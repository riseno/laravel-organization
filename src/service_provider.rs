use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use laravel::auth::Authenticatable;
use laravel::config::{Config, Env};
use laravel::container::{Container, Inject, Registrar};
use laravel::db::{self, col};
use laravel::event::Event;
use laravel::foundation::{Host, ServiceProvider};
use laravel::http::Request;
use laravel::model::{Created, Deleted, Model, Updated, create, update};
use laravel::rate_limit::Limit;
use laravel::time::ToSpan;
use serde_json::json;

use crate::console::{
    CreateOrganization, ListOrganizations, MakeKeys, MigrateOrganizations, PurgeOrganizations,
    VerifyDomains,
};
use crate::http::members::{self, Registered};
use crate::http::middleware::RememberSession;
use crate::models::membership::Membership;
use crate::models::organization::slug_taken;
use crate::scoping::isolation;
use crate::tenancy::plan::PlanProvider;
use crate::user::text_column;
use crate::{
    DatabasePerOrganization, Dns, Error, FakeDns, HasOrganizations, ImpersonationStarted,
    ImpersonationStopped, Isolation, MemberRemoved, Organization, OrganizationConfig,
    OrganizationCreated, OrganizationTrashed, OwnershipTransferred, Project, ProjectCreated, Role,
    RoleChanged, SharedDatabase, SystemDns, Tenant, Unlimited, central, models::audit, role,
    scoping::scope, tenancy::auto_join,
};

laravel::db::migrations!(fn migrations = "database/migrations");
laravel::db::migrations!(fn project_migrations = "database/projects");

/// Registers organizations with the application's user type: the migrations, the session that
/// [`switch_to`](HasOrganizations::switch_to) keeps, the invitation email's view, the events, the
/// `organization:*` commands, and the guard that fails unscoped queries of scoped models.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_organization::OrganizationServiceProvider;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_organization::HasOrganizations for User {}
///
/// Application::configure().with_providers(|providers| {
///     providers.add(OrganizationServiceProvider::<User>::new());
/// });
/// ```
pub struct OrganizationServiceProvider<U> {
    roles: Option<Vec<Role>>,
    permissions: HashMap<Role, Vec<String>>,
    plans: Arc<dyn PlanProvider>,
    isolation: Arc<dyn Isolation>,
    /// The isolation, when it's a `DatabasePerOrganization`, whose pools the boot sizes up.
    databases: Option<DatabasePerOrganization>,
    dns: Arc<dyn Dns>,
    /// The TXT record's name and value prefix, unless the environment says otherwise.
    verification_record: Option<(String, String)>,
    rls: bool,
    /// Whether the boot refuses, rather than warns, when row-level security can't hold, unless
    /// `ORGANIZATION_REQUIRE_RLS` says otherwise.
    require_rls: bool,
    code_limits: (Limit, Limit),
    /// The members guard.
    members: Option<Registered>,
    users: PhantomData<fn() -> U>,
}

impl<U: HasOrganizations + Authenticatable> OrganizationServiceProvider<U> {
    /// The provider with the default roles, no seat limit, and a shared database.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            roles: None,
            permissions: HashMap::new(),
            plans: Arc::new(Unlimited),
            isolation: Arc::new(SharedDatabase),
            databases: None,
            dns: Arc::new(SystemDns),
            verification_record: None,
            rls: false,
            require_rls: false,
            code_limits: (Limit::per_hour(10), Limit::per_hour(50)),
            members: None,
            users: PhantomData,
        }
    }

    /// The application's roles, highest first. `Role::Owner` must be one of them, and the
    /// highest after it is what a previous owner becomes.
    ///
    /// ```no_run
    /// use laravel_organization::{OrganizationServiceProvider, Role};
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    ///
    /// const BILLING: Role = Role::custom("billing");
    ///
    /// let provider = OrganizationServiceProvider::<User>::new()
    ///     .roles([Role::Owner, Role::Admin, BILLING, Role::Member]);
    /// ```
    #[must_use]
    pub fn roles(mut self, roles: impl IntoIterator<Item = impl Into<Role>>) -> Self {
        self.roles = Some(roles.into_iter().map(Into::into).collect());
        self
    }

    /// What members with `role` may do, as Jetstream's `Jetstream::role` lists it, for
    /// [`has_permission_in`](HasOrganizations::has_permission_in) and
    /// [`RequirePermission`](crate::RequirePermission). A permission is parts separated by `:`,
    /// such as `invoices:update`; a `*` part stands for any one part, and a last `*` for all the
    /// rest, so `invoices:*` covers every invoice permission and `*` every permission.
    ///
    /// ```no_run
    /// use laravel_organization::{OrganizationServiceProvider, Role};
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    ///
    /// const BILLING: Role = Role::custom("billing");
    ///
    /// let provider = OrganizationServiceProvider::<User>::new()
    ///     .roles([Role::Owner, Role::Admin, BILLING, Role::Member])
    ///     .permissions(Role::Admin, ["*"])
    ///     .permissions(BILLING, ["invoices:*", "plan:update"])
    ///     .permissions(Role::Member, ["invoices:view", "tasks:create"]);
    /// ```
    ///
    /// The owner has every permission, and a role has those listed for it, not those of the roles
    /// below it. A role without a list has none, so without this, only the owner has any. A second
    /// list for the same role replaces the first. A list for a role [`roles`](Self::roles)
    /// doesn't have, for `Role::Owner`, or with an empty part, as `invoices:`, stops the
    /// application from booting.
    #[must_use]
    pub fn permissions(
        mut self,
        role: impl Into<Role>,
        permissions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let permissions = permissions.into_iter().map(Into::into).collect();
        self.permissions.insert(role.into(), permissions);
        self
    }

    /// Where each organization's [`Plan`](crate::Plan), its seats and limits, comes from: a
    /// list of plans, or a [`PlanProvider`] of your own. No limits by default.
    ///
    /// ```no_run
    /// use laravel_organization::Plan;
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new().plans([
    ///     Plan::new("free").seats(3).max("projects", 1),
    ///     Plan::new("pro").seats(25),
    /// ]);
    /// ```
    #[must_use]
    pub fn plans(mut self, plans: impl PlanProvider) -> Self {
        self.plans = Arc::new(plans);
        self
    }

    /// How organizations' data is kept apart: [`SharedDatabase`] by default, or
    /// [`DatabasePerOrganization`](crate::DatabasePerOrganization).
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// // laravel::db::migrations!(fn tenant_migrations = "database/tenant");
    /// # laravel::db::migrations!(fn tenant_migrations = "tests/tenant-migrations");
    ///
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new().isolation(
    ///     laravel_organization::DatabasePerOrganization::new().migrations(tenant_migrations()),
    /// );
    /// ```
    #[must_use]
    pub fn isolation(mut self, isolation: impl Isolation) -> Self {
        let any: &dyn std::any::Any = &isolation;
        self.databases = any.downcast_ref::<DatabasePerOrganization>().cloned();
        self.isolation = Arc::new(isolation);
        self
    }
}

impl<U: HasOrganizations + Authenticatable> OrganizationServiceProvider<U> {
    /// Where custom domains' TXT records are looked up: the system's resolver by default, and a
    /// [`FakeDns`](crate::FakeDns), though tests take [`dns::fake`](crate::dns::fake).
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new()
    ///     .dns(laravel_organization::FakeDns::default());
    /// ```
    #[must_use]
    pub fn dns(mut self, dns: impl Dns) -> Self {
        self.dns = Arc::new(dns);
        self
    }

    /// The TXT record that verifies a custom domain, so your customers' DNS names your
    /// application: it goes under `{name}.{domain}` and holds `prefix` then the domain's token.
    /// `_laravel-organization` and `laravel-organization-verification=` by default.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new()
    ///     .verification_record("_acme-verify", "acme-verification=");
    /// // _acme-verify.app.customer.com TXT "acme-verification=4f9c.."
    /// ```
    ///
    /// `ORGANIZATION_VERIFICATION_RECORD` and `ORGANIZATION_VERIFICATION_PREFIX` override either.
    /// A record under the default name, with the default prefix, still verifies a domain, so
    /// domains verified or pending before you set this keep working. Names you configured
    /// before aren't looked up: after changing them, a pending domain stays pending until its
    /// organization publishes the new [`txt_record`](crate::Domain::txt_record), and a verified
    /// one is unverified by the next `organization:verify-domains` unless it has by then.
    #[must_use]
    pub fn verification_record(
        mut self,
        name: impl Into<String>,
        prefix: impl Into<String>,
    ) -> Self {
        self.verification_record = Some((name.into(), prefix.into()));
        self
    }

    /// Runs each request behind [`IdentifyOrganization`](struct@crate::IdentifyOrganization), each
    /// attempt of a job with [`InOrganization`](struct@crate::InOrganization), and the work of
    /// [`execute`](crate::Organization::execute) in a transaction that sets the organization for
    /// PostgreSQL's row-level security, which [`rls::enable`](crate::rls::enable) gives a table. A
    /// job or `execute` that fails rolls back, and so does a request that ends in an error, as an
    /// abort, but not one whose handler returns a response, whatever its status. On MySQL and
    /// SQLite it does nothing.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new().row_level_security();
    /// ```
    ///
    /// The request holds its connection until it's done, and a task it spawns with
    /// `laravel::task::spawn` can't query, as in any transaction; a statement that fails on
    /// PostgreSQL ends the transaction for the rest of the request. With
    /// [`DatabasePerOrganization`](crate::DatabasePerOrganization), whose databases each hold one
    /// organization's rows, the application doesn't boot with it.
    ///
    /// A server that starts with it on PostgreSQL logs a warning when the policies can't hold: its
    /// database role is a superuser or has `BYPASSRLS`, which no policy applies to, a table still
    /// has the policy from before 0.4, which shows every row with no organization set, or a scoped
    /// table has no policy.
    /// [`require_row_level_security`](Self::require_row_level_security) refuses to start instead.
    #[must_use]
    pub fn row_level_security(mut self) -> Self {
        self.rls = true;
        self
    }

    /// [`row_level_security`](Self::row_level_security), on a server that refuses to start on
    /// PostgreSQL when the policies can't hold, where it would warn: its database role is a
    /// superuser or has `BYPASSRLS`, as a hosting provider's owner role often is, a table still
    /// has the policy from before 0.4, or a scoped table has none, as [`rls::enable`](crate::rls::enable)
    /// never ran for it, and the error names each table. So a `DATABASE_URL` left on the owner, or
    /// a table left out of the migrations, fails the deploy, rather than serve every
    /// organization's rows to each one's requests with nothing in the way but the guard.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider =
    ///     laravel_organization::OrganizationServiceProvider::<User>::new().require_row_level_security();
    /// ```
    ///
    /// `ORGANIZATION_REQUIRE_RLS` overrides it either way: `true` requires it of a provider with
    /// `row_level_security()` alone, as in production's environment, and `false` lets a command
    /// that runs as the database's owner start, as `ORGANIZATION_REQUIRE_RLS=false laravel migrate`,
    /// or a development database's superuser. It does nothing on MySQL and SQLite.
    #[must_use]
    pub fn require_row_level_security(mut self) -> Self {
        self.rls = true;
        self.require_rls = true;
        self
    }

    /// How many code lookups, [`Invitation::find_by_code`](crate::Invitation::find_by_code), a
    /// signed-in user and an IP address may each make: 10 an hour for a user and 50 for an
    /// address, as several people share one behind a mobile carrier's NAT, by default. An IPv6
    /// address counts by its /64, which one host has to itself.
    ///
    /// ```no_run
    /// use laravel::rate_limit::Limit;
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new()
    ///     .invitation_code_limits(Limit::per_hour(5), Limit::per_hour(100));
    /// ```
    ///
    /// The counts live in the default cache store, so servers share them when it's shared, as
    /// `database` or `redis` is.
    #[must_use]
    pub fn invitation_code_limits(mut self, per_user: Limit, per_ip: Limit) -> Self {
        self.code_limits = (per_user, per_ip);
        self
    }

    /// Signs in members kept in each organization's database, as stancl's tenant `users`, with
    /// [`MemberAuth`](crate::MemberAuth) and [`AuthenticateMember`](struct@crate::AuthenticateMember):
    /// a model of yours that derives `Authenticatable`, which `#[in_organization_database]` keeps
    /// there, or `#[belongs_to_organization]` keeps to its organization in a shared database.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_organization::HasOrganizations for User {}
    /// # #[laravel_organization::in_organization_database]
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct Member { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// let provider = laravel_organization::OrganizationServiceProvider::<User>::new().members::<Member>();
    /// ```
    #[must_use]
    pub fn members<M: Model + Authenticatable<Id = <M as Model>::Key>>(mut self) -> Self {
        self.members = Some(Registered::of::<M>());
        self
    }
}

impl<U: HasOrganizations + Authenticatable> Default for OrganizationServiceProvider<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U: HasOrganizations + Authenticatable> ServiceProvider for OrganizationServiceProvider<U> {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
        config.section_mut::<OrganizationConfig>().own_databases = !self.isolation.scopes_rows();
        if let Some((name, prefix)) = &self.verification_record {
            let section = config.section_mut::<OrganizationConfig>();
            section
                .verification_record
                .get_or_insert_with(|| name.clone());
            section
                .verification_prefix
                .get_or_insert_with(|| prefix.clone());
        }
        if !self.isolation.scopes_rows() {
            crate::scoping::isolation::pin_stores(config);
        }
        if let Some(roles) = &self.roles {
            config
                .section_mut::<OrganizationConfig>()
                .roles
                .clone_from(roles);
        }
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config().section::<OrganizationConfig>();
        let (personal, projects) = (config.personal, config.projects);
        app.instance(Tenancy {
            users: Users::of::<U>(),
            permissions: self.permissions.clone(),
            plans: Arc::clone(&self.plans),
            isolation: Arc::clone(&self.isolation),
            dns: Arc::clone(&self.dns),
            fake_dns: Mutex::default(),
            rls: self.rls,
            code_limits: self.code_limits,
            members: self.members,
            test_copy: OnceLock::new(),
        });
        if let Some(members) = self.members {
            (members.register)(app);
        }
        // A refusal's message is the end user's; what the developer can do goes to the log...
        app.errors().render(|error: &Error, _: &Request, _| {
            if let Some(hint) = error.hint() {
                tracing::debug!(target: "laravel_organization", hint, "{error}");
            }
            None::<laravel::http::Response>
        });
        app.errors().render(slug_taken);
        app.migrations().add(migrations());
        if projects {
            app.migrations().add(project_migrations());
        }
        app.middleware().web(|web| {
            web.append(RememberSession);
        });
        app.views()
            .namespace("organization", laravel::embed!("resources/views"));
        app.commands()
            .add::<CreateOrganization>()
            .add::<ListOrganizations>()
            .add::<MakeKeys>()
            .add::<PurgeOrganizations>()
            .add::<MigrateOrganizations>()
            .add::<VerifyDomains>();
        let schedule = app.schedule();
        schedule
            .command("organization:purge")
            .daily()
            .on_one_runner();
        schedule
            .command("organization:verify-domains")
            .daily()
            .on_one_runner();

        let events = app.events();
        events.listen(async |event: Event<Created<Organization>>| {
            // Its key commits or rolls back with its row: one made later, in a transaction that
            // rolls back, would leave what it encrypted there, as a file, unreadable. Outside a
            // transaction its row is in already, so it goes again, and a retry gets its slug;
            // inside one, the delete may fail with the transaction, which then rolls it back...
            if let Err(error) = event.model.encrypter().await {
                let id = event.model.id;
                let _ = central(|| {
                    Organization::query()
                        .filter(Organization::id.eq(id))
                        .delete()
                })
                .await;
                return Err(error);
            }
            // Taking turns with `organization:migrate`, and registering the connection here...
            let isolation = &tenancy().await?.isolation;
            isolation::prepare(&**isolation, &event.model, true).await?;
            OrganizationCreated {
                organization: event.model.clone(),
            }
            .dispatch()
            .await
        });
        events.listen(async |event: Event<Created<Project>>| {
            ProjectCreated {
                project: event.model.clone(),
            }
            .dispatch()
            .await
        });
        events.listen(async |event: Event<RoleChanged>| {
            let details = json!({
                "level": event.level,
                "tenant_id": event.tenant_id,
                "from": event.from,
                "to": event.to,
            });
            audit::record(
                event.organization.id,
                "role.changed",
                None,
                Some(event.user_id),
                details,
            )
            .await
        });
        events.listen(async |event: Event<OwnershipTransferred>| {
            let details = json!({ "from": event.from, "to": event.to });
            audit::record(
                event.organization.id,
                "ownership.transferred",
                None,
                Some(event.to),
                details,
            )
            .await
        });
        events.listen(async |event: Event<MemberRemoved>| {
            audit::record(
                event.organization.id,
                "member.removed",
                None,
                Some(event.user_id),
                json!({}),
            )
            .await
        });
        events.listen(async |event: Event<ImpersonationStarted>| {
            let actor = Some(event.impersonator_id);
            audit::record(
                event.organization.id,
                "impersonation.started",
                actor,
                Some(event.user_id),
                json!({}),
            )
            .await
        });
        events.listen(async |event: Event<ImpersonationStopped>| {
            let actor = Some(event.impersonator_id);
            audit::record(
                event.organization.id,
                "impersonation.stopped",
                actor,
                Some(event.user_id),
                json!({}),
            )
            .await
        });
        events.listen(async |event: Event<Deleted<U>>| user_deleted(event.model.user_id()).await);
        if personal {
            events.listen(async |event: Event<Created<U>>| create_personal(&event.model).await);
        }
        events.listen(async |event: Event<Created<U>>| auto_join::at_signup(&event.model).await);
        events.listen(async |event: Event<Updated<U>>| {
            if event
                .changes
                .columns()
                .any(|column| column == "email_verified_at")
            {
                auto_join::at_signup(&event.model).await?;
            }
            Ok(())
        });
        if !self.isolation.scopes_rows() {
            // A worker reads a job's models again from their connections, organizations' created
            // on other servers too, before the job's middleware could register them...
            app.ticks()
                .every(1.minutes(), isolation::register_connections)
                .name("laravel-organization:connections")
                .immediately()
                .when(Host::is_worker);
        }
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        let config = laravel::config();
        let roles = &config.section::<OrganizationConfig>().roles;
        role::check(roles)
            .and_then(|()| role::check_permissions(roles, &self.permissions))
            .map_err(|message| laravel::abort_with(500, message))?;
        self.isolation
            .check()
            .map_err(|message| laravel::abort_with(500, message))?;
        if self.rls && !self.isolation.scopes_rows() {
            return Err(laravel::abort_with(500, RLS_WITH_OWN_DATABASES));
        }
        let required = config
            .section::<OrganizationConfig>()
            .require_row_level_security
            .unwrap_or(self.require_rls);
        if required && !self.rls {
            return Err(laravel::abort_with(500, RLS_REQUIRED_WITHOUT_IT));
        }
        if required {
            crate::rls::refuse_when_it_cant_hold().await?;
        } else if self.rls {
            crate::rls::warn_when_it_cant_hold();
        }
        if self.isolation.scopes_rows() {
            if let Some(members) = &self.members {
                members::check(members).map_err(|message| laravel::abort_with(500, message))?;
            }
            db::manager().before_executing(scope::guard);
            db::manager().listen(scope::inserted);
        } else {
            use crate::scoping::organization_tables;
            organization_tables::check(&config, U::META.name, U::META.table)
                .map_err(|message| laravel::abort_with(500, message))?;
            let isolation = Arc::clone(&self.isolation);
            db::manager()
                .before_executing(move |query| organization_tables::guard(query, &*isolation));
            isolation::boot(self.databases.clone()).await?;
        }
        Ok(())
    }
}

const RLS_REQUIRED_WITHOUT_IT: &str = "`ORGANIZATION_REQUIRE_RLS` asks the server not to start where row-level security can't hold, but the provider doesn't turn it on: add `.row_level_security()` to the provider, or unset `ORGANIZATION_REQUIRE_RLS`.";

const RLS_WITH_OWN_DATABASES: &str = "`row_level_security()` keeps organizations apart within one database, but with `DatabasePerOrganization` each has its own, and it would only open a transaction for every request: remove `.row_level_security()`.";

/// What a deleted user leaves: the organizations they own are trashed, as Jetstream's
/// `DeleteUser` deletes their teams, so they can still be restored until the purge, and their
/// memberships elsewhere are removed. All at once, then the events: the framework's `Deleted` comes
/// after the user row's commit, so a failure here can't keep the user, but leaves no half.
async fn user_deleted(user: i64) -> laravel::Result<()> {
    let mut owned = central(|| {
        Organization::query()
            .filter(Organization::owner_id.eq(user) & Organization::deleted_at.is_null())
            .get()
    })
    .await?;
    central(|| {
        db::transaction(async |_| {
            for organization in &mut owned {
                update!(organization {
                    deleted_at: laravel::now()
                })
                .await?;
            }
            Membership::query()
                .filter(Membership::user_id.eq(user))
                .delete()
                .await
        })
    })
    .await?;
    for organization in owned {
        OrganizationTrashed { organization }.dispatch().await?;
    }
    Ok(())
}

/// The personal organization a new user gets with `ORGANIZATION_PERSONAL=true`, named after
/// their first name, or their address.
async fn create_personal<U: HasOrganizations>(user: &U) -> laravel::Result<()> {
    let first = text_column(user, "name")
        .and_then(|name| name.split_whitespace().next().map(str::to_owned))
        .or_else(|| {
            text_column(user, "email").and_then(|email| email.split('@').next().map(str::to_owned))
        })
        .unwrap_or_else(|| "My".to_owned());
    create!(Organization {
        name: format!("{first}'s Organization"),
        owner_id: user.user_id(),
        personal: true,
    })
    .await
    .map(drop)
}

/// What the package needs from the application: its user type, its roles' permissions, plans
/// and isolation.
pub(crate) struct Tenancy {
    pub(crate) users: Users,
    /// Each role's permissions, but the owner's.
    pub(crate) permissions: HashMap<Role, Vec<String>>,
    pub(crate) plans: Arc<dyn PlanProvider>,
    pub(crate) isolation: Arc<dyn Isolation>,
    pub(crate) dns: Arc<dyn Dns>,
    /// What [`dns::fake`](crate::dns::fake) gave the application's lookups instead of `dns`.
    pub(crate) fake_dns: Mutex<Option<FakeDns>>,
    /// Whether requests set the organization for row-level security.
    pub(crate) rls: bool,
    /// How many code lookups a user, then an IP address, may make.
    pub(crate) code_limits: (Limit, Limit),
    /// The members guard, if the application signs members in.
    pub(crate) members: Option<Registered>,
    /// The name of the copy of the central database that `refresh_database` gave the test, once
    /// it's read, which organizations' databases are named after.
    pub(crate) test_copy: OnceLock<Option<String>>,
}

impl Tenancy {
    /// The permissions members with `role` have: every one for the owner.
    pub(crate) fn permissions_of(&self, role: Role) -> Vec<String> {
        if role == Role::Owner {
            return vec!["*".to_owned()];
        }
        self.permissions.get(&role).cloned().unwrap_or_default()
    }

    /// Whether members with `role` have `permission`.
    pub(crate) fn grants(&self, role: Role, permission: &str) -> bool {
        self.permissions_of(role)
            .iter()
            .any(|granted| role::covers(granted, permission))
    }

    /// Where the application looks custom domains' TXT records up.
    pub(crate) fn dns(&self) -> Arc<dyn Dns> {
        match &*self.fake_dns.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(fake) => Arc::new(fake.clone()),
            None => Arc::clone(&self.dns),
        }
    }
}

pub(crate) async fn tenancy() -> laravel::Result<Inject<Tenancy>> {
    laravel::resolve::<Tenancy>().await
}

/// The application's user type, without its type.
pub(crate) struct Users {
    /// The signed-in user's key.
    pub(crate) current: for<'a> fn(&'a Request) -> BoxFuture<'a, laravel::Result<Option<i64>>>,
    /// The key of the user with this address.
    pub(crate) find_by_email: fn(String) -> BoxFuture<'static, laravel::Result<Option<i64>>>,
    /// The address of the user with this key.
    pub(crate) email_of: fn(i64) -> BoxFuture<'static, laravel::Result<Option<String>>>,
}

impl Users {
    fn of<U: HasOrganizations + Authenticatable>() -> Self {
        Self {
            current: |request| {
                Box::pin(async move { Ok(request.user::<U>().await?.map(|user| user.user_id())) })
            },
            find_by_email: |email| {
                Box::pin(async move {
                    let users = || db::table(U::META.table);
                    let key = U::META.key.name();
                    if let Some(id) = users()
                        .filter(col("email").eq(email.clone()))
                        .value(key)
                        .await?
                    {
                        return Ok(Some(id));
                    }
                    // Else stored in another case, which PostgreSQL and SQLite compare apart...
                    // ponytail: a miss scans the users there, an index on lower(email) would serve it.
                    users()
                        .filter(db::expr(db::raw!("lower(email)")).eq(email))
                        .value(key)
                        .await
                })
            },
            email_of: |id| {
                Box::pin(async move {
                    db::table(U::META.table)
                        .filter(col(U::META.key.name()).eq(id))
                        .value("email")
                        .await
                })
            },
        }
    }
}

pub(crate) async fn user_by_email(email: &str) -> laravel::Result<Option<i64>> {
    let find_by_email = tenancy().await?.users.find_by_email;
    central(|| find_by_email(email.trim().to_lowercase())).await
}

/// Runs `work`, which checks and takes the organization's seats, while no other `work` for the
/// same organization runs, on every server that shares the cache store. So two people can't
/// both take its last seat.
pub(crate) async fn one_join_at_a_time<T, Fut>(
    organization: &Organization,
    work: impl FnOnce() -> Fut,
) -> laravel::Result<T>
where
    Fut: Future<Output = laravel::Result<T>>,
{
    let name = format!("laravel_organization:joins:{}", organization.id);
    // Waiters that arrive together look again together, so one gets through per attempt: every
    // 25 ms lets 400 through the wait, where the default quarter second let 40...
    // ponytail: joins to one organization stay one at a time without a seat limit too, since the
    // lock also keeps an email invitation to one use and a second join to `AlreadyAMember`.
    // Upgrade: a lock per user without a limit, with those two guarded in the database.
    laravel::cache::lock(&name, Duration::from_secs(30))?
        .between_attempts(Duration::from_millis(25))
        .block(Duration::from_secs(10))
        .get(work)
        .await
}

/// Refuses `joining` more members than the organization's plan allows.
pub(crate) async fn check_seats(organization: &Organization, joining: u64) -> laravel::Result<()> {
    let Some(seats) = organization.plan().await?.limit("seats") else {
        return Ok(());
    };
    let members = central(|| {
        Membership::query()
            .filter(
                Membership::organization_id.eq(organization.id)
                    & Membership::level.eq(Organization::LEVEL),
            )
            .count()
    })
    .await?
        + 1;
    if members + joining > seats {
        return Err(Error::SeatLimitReached {
            organization: organization.name.clone(),
            seats,
        }
        .into());
    }
    Ok(())
}
