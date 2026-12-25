use laravel::db::Value;
use laravel::model::Model;

use crate::service_provider::tenancy;
use crate::{
    Error, Member, Organization, OrganizationSwitched, Role, Tenant, http::middleware,
    models::membership, tenancy::auto_join,
};

/// The model's text column named `column`, for code that only knows `M: Model`.
pub(crate) fn text_column<M: Model>(model: &M, column: &str) -> Option<String> {
    let field = M::META.columns.iter().find(|field| field.name == column)?;
    match (field.value)(model) {
        Value::Text(Some(text)) => Some(text.into_owned()),
        _ => None,
    }
}

/// The key of a user model, `u64` as `laravel new` generates it, or `i64`. The package keeps it as
/// an `i64`, as its tables' `user_id` columns do.
///
/// ```
/// use laravel_organization::UserKey;
///
/// assert_eq!(42_u64.to_i64(), 42);
/// assert_eq!(u64::from_i64(42), 42);
/// ```
pub trait UserKey: Copy + Send + Sync + 'static + private::Sealed {
    /// The key as the package keeps it.
    fn to_i64(self) -> i64;

    /// The key the package kept, back as the model's.
    fn from_i64(key: i64) -> Self;
}

impl UserKey for i64 {
    fn to_i64(self) -> i64 {
        self
    }

    fn from_i64(key: i64) -> Self {
        key
    }
}

// The cast is a bijection, so a key past `i64::MAX`, which no database's sequence reaches, still
// names one user...
impl UserKey for u64 {
    fn to_i64(self) -> i64 {
        self.cast_signed()
    }

    fn from_i64(key: i64) -> Self {
        key.cast_unsigned()
    }
}

mod private {
    pub trait Sealed {}
    impl Sealed for i64 {}
    impl Sealed for u64 {}
}

/// The application's user, as a member of organizations. Implement it with an empty `impl`, for a
/// user keyed by the `u64` that `laravel new` generates or by an `i64`:
///
/// ```no_run
/// use laravel::auth::Authenticatable;
/// use laravel::model::model;
/// use laravel_organization::HasOrganizations;
///
/// #[model]
/// #[derive(Authenticatable)]
/// pub struct User {
///     pub id: u64,
///     pub email: String,
///     #[serde(skip)]
///     pub password: laravel::hash::PasswordHash,
///     #[serde(skip)]
///     pub remember_token: Option<laravel::auth::RememberToken>,
/// }
///
/// impl HasOrganizations for User {}
/// ```
pub trait HasOrganizations: Model<Key: UserKey> {
    /// The address an email invitation must have been sent to for this user to accept it: the
    /// `email` column. Override it when the address lives elsewhere.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # fn example<U: HasOrganizations>(user: U) {
    /// let email = user.invitation_email();
    /// # }
    /// ```
    fn invitation_email(&self) -> Option<String> {
        text_column(self, "email")
    }

    /// Whether the user's address is verified, which joining by email domain needs: the
    /// `email_verified_at` column of the framework's `MustVerifyEmail` is set. Override it when
    /// verification lives elsewhere.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # fn example<U: HasOrganizations>(user: U) {
    /// let may_join = user.email_verified();
    /// # }
    /// ```
    fn email_verified(&self) -> bool {
        Self::META
            .columns
            .iter()
            .find(|field| field.name == "email_verified_at")
            .is_some_and(|field| {
                matches!(
                    (field.value)(self),
                    Value::Timestamp(Some(_)) | Value::DateTime(Some(_))
                )
            })
    }

    /// The user's key as the package keeps it, an `i64`, whether the model's is that or the `u64`
    /// `laravel new` generates: what an organization's `owner_id`, a [`Member`]'s `user_id` and the
    /// events' `user_id` hold.
    ///
    /// ```no_run
    /// use laravel::model::create;
    /// use laravel_organization::{HasOrganizations, Organization};
    ///
    /// # async fn example<U: HasOrganizations>(user: U) -> laravel::Result<()> {
    /// let acme = create!(Organization { name: "Acme", owner_id: user.user_id() }).await?;
    /// # Ok(()) }
    /// ```
    fn user_id(&self) -> i64 {
        Self::META.key.get(self).to_i64()
    }

    /// The organizations the user may [join](Self::join) by their verified address's domain.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # async fn example<U: HasOrganizations>(user: U) -> laravel::Result<()> {
    /// for organization in user.joinable_organizations().await? {
    ///     println!("Join {}", organization.name);
    /// }
    /// # Ok(()) }
    /// ```
    fn joinable_organizations(
        &self,
    ) -> impl Future<Output = laravel::Result<Vec<Organization>>> + Send {
        let domain = auto_join::verified_domain(self);
        let user = self.user_id();
        async move {
            let Some(domain) = domain else {
                return Ok(Vec::new());
            };
            let Some((_, organization)) = auto_join::joinable(&domain).await? else {
                return Ok(Vec::new());
            };
            let member = membership::role_of(&organization, user).await?.is_some();
            Ok(if member {
                Vec::new()
            } else {
                vec![organization]
            })
        }
    }

    /// Joins `organization` by the domain of the user's verified address, with the role its
    /// [`auto_join`](Organization::auto_join) gives.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # async fn example<U: HasOrganizations>(user: U, acme: Organization) -> laravel::Result<()> {
    /// let member = user.join(&acme).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::EmailNotVerified`], [`Error::CannotJoin`] when the organization doesn't take the
    /// address's domain, [`Error::AlreadyAMember`] and [`Error::SeatLimitReached`].
    fn join(
        &self,
        organization: &Organization,
    ) -> impl Future<Output = laravel::Result<Member>> + Send {
        auto_join::join(
            organization,
            self.user_id(),
            auto_join::verified_domain(self),
        )
    }

    /// The organizations the user owns or is a member of, oldest first, without trashed ones.
    ///
    /// ```no_run
    /// # use laravel_organization::HasOrganizations;
    /// # async fn example<U: HasOrganizations>(user: U) -> laravel::Result<()> {
    /// for organization in user.organizations().await? {
    ///     println!("{}", organization.name);
    /// }
    /// # Ok(()) }
    /// ```
    fn organizations(&self) -> impl Future<Output = laravel::Result<Vec<Organization>>> + Send {
        membership::organizations_of(self.user_id())
    }

    /// The user's role in an organization, a project or another level: the override set there,
    /// else the nearest level above's, else their organization role. `None` when they aren't a
    /// member. A trashed or suspended organization keeps its roles, so check `trashed()` and
    /// `suspended()` where it matters, as `IdentifyOrganization` does.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Project, Role};
    /// # async fn example<U: HasOrganizations>(user: U, website: Project) -> laravel::Result<()> {
    /// if user.role_in(&website).await? == Some(Role::Admin) {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    fn role_in<T: Tenant>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = laravel::Result<Option<Role>>> + Send {
        membership::role_of(tenant, self.user_id())
    }

    /// Whether the user's role there is `role` or ranks above it, as an owner does above an
    /// admin. Policies check abilities with it.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Project, Role};
    /// # async fn example<U: HasOrganizations>(user: U, website: Project) -> laravel::Result<()> {
    /// let can_manage = user.has_role_in(&website, Role::Admin).await?;
    /// # Ok(()) }
    /// ```
    fn has_role_in<T: Tenant>(
        &self,
        tenant: &T,
        role: impl Into<Role>,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let role = role.into();
        let user = self.user_id();
        async move {
            let actual = membership::role_of(tenant, user).await?;
            Ok(actual.is_some_and(|actual| actual.is_at_least(role)))
        }
    }

    /// Whether the user's role there has `permission`, as Jetstream's `hasTeamPermission` asks:
    /// the permissions [`OrganizationServiceProvider::permissions`](crate::OrganizationServiceProvider::permissions)
    /// lists for it, where `invoices:*` covers `invoices:update`. The owner has every permission,
    /// and someone who isn't a member none. Policies check abilities with it:
    ///
    /// ```no_run
    /// use laravel::auth::policy;
    /// use laravel_organization::{HasOrganizations, Project};
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl HasOrganizations for User {}
    ///
    /// pub struct TaskPolicy;
    ///
    /// #[policy]
    /// impl TaskPolicy {
    ///     pub async fn create(user: &User, project: &Project) -> laravel::Result<bool> {
    ///         user.has_permission_in(project, "tasks:create").await
    ///     }
    /// }
    /// ```
    fn has_permission_in<T: Tenant>(
        &self,
        tenant: &T,
        permission: &str,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let user = self.user_id();
        async move {
            let Some(role) = membership::role_of(tenant, user).await? else {
                return Ok(false);
            };
            Ok(tenancy().await?.grants(role, permission))
        }
    }

    /// The permissions the user's role there has, as Jetstream's `teamPermissions` lists them:
    /// `["*"]` for the owner, none for someone who isn't a member.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Project};
    /// # async fn example<U: HasOrganizations>(user: U, website: Project) -> laravel::Result<()> {
    /// let permissions = user.permissions_in(&website).await?; // ["invoices:view", "tasks:create"]
    /// # Ok(()) }
    /// ```
    fn permissions_in<T: Tenant>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = laravel::Result<Vec<String>>> + Send {
        let user = self.user_id();
        async move {
            let Some(role) = membership::role_of(tenant, user).await? else {
                return Ok(Vec::new());
            };
            Ok(tenancy().await?.permissions_of(role))
        }
    }

    /// Whether the user has any role there.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # async fn example<U: HasOrganizations>(user: U, acme: Organization) -> laravel::Result<()> {
    /// assert!(user.is_member_of(&acme).await?);
    /// # Ok(()) }
    /// ```
    fn is_member_of<T: Tenant>(
        &self,
        tenant: &T,
    ) -> impl Future<Output = laravel::Result<bool>> + Send {
        let user = self.user_id();
        async move { Ok(membership::role_of(tenant, user).await?.is_some()) }
    }

    /// Whether the user owns the organization.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # fn example<U: HasOrganizations>(user: U, acme: Organization) {
    /// assert!(user.owns(&acme));
    /// # }
    /// ```
    fn owns(&self, organization: &Organization) -> bool {
        organization.owner_id == self.user_id()
    }

    /// Makes `organization` the user's current one, for this request and, through the session,
    /// the next ones that resolve it from the session.
    ///
    /// ```no_run
    /// use laravel::auth::Authenticated;
    /// use laravel::http::Redirect;
    /// use laravel_organization::{HasOrganizations, Organization};
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl HasOrganizations for User {}
    ///
    /// // POST /organizations/{organization}/switch
    /// pub async fn switch(user: Authenticated<User>, organization: Organization) -> laravel::Result<Redirect> {
    ///     user.switch_to(&organization).await?;
    ///     Ok(Redirect::to("/dashboard"))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NotAMember`](Error::NotAMember), [`CannotImpersonate`](Error::CannotImpersonate) while
    /// impersonating in another organization, and [`NoSession`](Error::NoSession) on a route
    /// without a session.
    fn switch_to(
        &self,
        organization: &Organization,
    ) -> impl Future<Output = laravel::Result<()>> + Send {
        let user = self.user_id();
        async move {
            if organization.trashed() || membership::role_of(organization, user).await?.is_none() {
                return Err(Error::NotAMember.into());
            }
            crate::tenancy::impersonation::check_reach(organization).await?;
            let session = middleware::session().ok_or(Error::NoSession)?;
            session.put(middleware::SESSION_KEY, organization.id);
            organization.make_current();
            OrganizationSwitched {
                organization: organization.clone(),
                user_id: user,
            }
            .dispatch()
            .await
        }
    }

    /// The organization the session keeps for the user, as Jetstream's `currentTeam`: the one
    /// [`switch_to`](Self::switch_to) chose, else their personal one, else the first they
    /// joined, as [`IdentifyOrganization`](struct@crate::IdentifyOrganization)'s session resolver
    /// picks it. For a page without that middleware, as an account page's organization switcher;
    /// behind it, [`Organization::current()`] is the one the request is for, which a subdomain or
    /// the path may name instead. `None` when the user is in no organization.
    ///
    /// ```no_run
    /// use laravel::auth::Authenticated;
    /// use laravel_organization::HasOrganizations;
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl HasOrganizations for User {}
    ///
    /// // GET /account
    /// pub async fn account(user: Authenticated<User>) -> laravel::Result<String> {
    ///     Ok(match user.current_organization().await? {
    ///         Some(organization) => format!("Working in {}", organization.name),
    ///         None => "Create your first organization".to_owned(),
    ///     })
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NoSession`](Error::NoSession) on a route without a session.
    fn current_organization(
        &self,
    ) -> impl Future<Output = laravel::Result<Option<Organization>>> + Send {
        let user = self.user_id();
        async move {
            let session = middleware::session().ok_or(Error::NoSession)?;
            middleware::from_session(&session, user).await
        }
    }
}
