use laravel::db::DatabaseError;
use laravel::feature::{HasFeatures, ScopeKey};
use laravel::http::{IntoResponse, Json, Redirect, Request, Response, StatusCode};
use laravel::model::{Changes, Draft, HasMany, Hooks, model, update};
use laravel::str::Str;
use laravel::time::Timestamp;
use laravel::validation::InvalidInput;
use serde::Deserialize;
use serde_json::json;

use crate::models::invitation::{PendingInvitation, PendingInviteCode, PendingInviteLink};
use crate::models::membership::Membership;
use crate::{
    Audit, Error, HasOrganizations, Invitation, OrganizationRestored, OrganizationTrashed,
    OwnershipTransferred, Plan, Project, Role, Tenant, central, http::current, role,
    service_provider,
};

/// The top level of the tenancy: a company or team that owns projects and has members.
///
/// Create one as any model, with its owner. The slug comes from the name, made unique:
///
/// ```no_run
/// use laravel::model::create;
/// use laravel_organization::Organization;
///
/// # async fn example(user_id: i64) -> laravel::Result<()> {
/// let acme = create!(Organization { name: "Acme", owner_id: user_id }).await?;
/// assert_eq!(acme.slug, "acme");
/// # Ok(()) }
/// ```
///
/// Route model binding finds it by slug, as in `/{organization}/settings`. Members, roles and
/// invitations come from [`Tenant`] and the methods below, its settings from
/// [`HasSettings`](crate::HasSettings), and its feature flags from the framework's
/// [`HasFeatures`](laravel::feature::HasFeatures), with the organization as the scope:
///
/// ```no_run
/// use laravel::feature::{HasFeatures, flag};
/// use laravel_organization::Organization;
///
/// #[flag]
/// pub fn new_billing(organization: &Organization) -> bool {
///     !organization.personal
/// }
///
/// # async fn example(acme: Organization) -> laravel::Result<()> {
/// if acme.features().active(new_billing).await? {
///     // ...
/// }
/// # Ok(()) }
/// ```
#[model(route_key = "slug", hooks)]
#[derive(Deserialize)]
pub struct Organization {
    /// The organization's key.
    pub id: i64,
    /// The owner's user key. Change it with [`transfer_ownership`](Self::transfer_ownership).
    pub owner_id: i64,
    /// The organization's name.
    pub name: String,
    /// Unique across organizations, for URLs, subdomains and the `X-Organization` header:
    /// lowercase letters, digits and dashes.
    pub slug: String,
    /// The organization made for its owner at sign-up.
    #[default]
    pub personal: bool,
    /// The organization's own settings, a JSON object.
    #[default]
    pub settings: serde_json::Value,
    /// When it was [trashed](Self::trash).
    pub deleted_at: Option<Timestamp>,
    /// When it was [suspended](Self::suspend).
    pub suspended_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,

    /// Its projects: `organization.projects()` queries them.
    #[has_many]
    pub projects: HasMany<Project>,
    /// Its invitations: `organization.invitations()` queries them.
    #[has_many]
    pub invitations: HasMany<Invitation>,
    /// Its audit log: `organization.audit()` queries it.
    #[has_many]
    pub audit: HasMany<Audit>,
}

impl Hooks for Organization {
    async fn creating(organization: &mut Draft<Self>) -> laravel::Result<()> {
        match organization.get(Self::slug) {
            Some(slug) => check_slug(slug)?,
            None => {
                let name = organization.get(Self::name).cloned().unwrap_or_default();
                let slug = central(|| {
                    unique_slug(&name, |slug| Self::query().filter(Self::slug.eq(slug)))
                })
                .await?;
                organization.set(Self::slug, slug);
            }
        }
        Ok(())
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes.has(Self::slug) {
            check_slug(&self.slug)?;
        }
        Ok(())
    }
}

impl Organization {
    /// The organization the request or job is for, which
    /// [`IdentifyOrganization`](struct@crate::IdentifyOrganization),
    /// [`switch_to`](HasOrganizations::switch_to) or [`execute`](Self::execute) made current.
    ///
    /// ```no_run
    /// use laravel_organization::Organization;
    ///
    /// if let Some(organization) = Organization::current() {
    ///     println!("Working in {}", organization.name);
    /// }
    /// ```
    #[must_use]
    pub fn current() -> Option<Self> {
        current::organization()
    }

    /// The organization a host is for, as [`IdentifyOrganization`](struct@crate::IdentifyOrganization)'s
    /// `domain` and `subdomain` resolvers find it, those the configuration has: by a verified
    /// custom domain, as `app.acme.com`, or as a subdomain of `ORGANIZATION_DOMAIN`, as
    /// `acme.example.com`. Not a trashed one. For code that runs before the route's middleware, as
    /// a `web` group middleware that reads the organization's settings; it makes nothing current.
    ///
    /// ```no_run
    /// use laravel::http::Request;
    /// use laravel_organization::prelude::*;
    ///
    /// # async fn example(request: Request) -> laravel::Result<()> {
    /// let lifetime = match Organization::find_by_host(&request.host()).await? {
    ///     Some(organization) => organization.settings().get("session_lifetime")?,
    ///     None => None,
    /// };
    /// let minutes: u64 = lifetime.unwrap_or(120);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The database's errors.
    pub async fn find_by_host(host: &str) -> laravel::Result<Option<Self>> {
        central(|| crate::http::middleware::find_by_host(host)).await
    }

    /// The key of the organization the queued job was dispatched in, which its payload carries:
    /// in its `failed` hook too, which the queue runs outside
    /// [`InOrganization`](struct@crate::InOrganization), where [`current`](Self::current) is none;
    /// [`InOrganization::run`](crate::InOrganization::run) runs the hook's work in it. Elsewhere,
    /// the current organization's, which the jobs it dispatches carry.
    ///
    /// ```no_run
    /// if let Some(id) = laravel_organization::Organization::dispatched_in() {
    ///     println!("Organization {id}'s export failed");
    /// }
    /// ```
    #[must_use]
    pub fn dispatched_in() -> Option<i64> {
        current::organization_key()
    }

    /// Makes this the current organization for the rest of the request, command or job. Queued
    /// jobs dispatched afterwards run in it too. With
    /// [`DatabasePerOrganization`](crate::DatabasePerOrganization) it doesn't switch the database,
    /// as a request's middleware and [`execute`](Self::execute) do, so its tables' queries fail
    /// with `NotInOrganizationDatabase`: run the code inside `execute`.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// acme.make_current();
    /// # }
    /// ```
    pub fn make_current(&self) {
        current::set_organization(Some(self));
    }

    /// Leaves no organization current.
    ///
    /// ```no_run
    /// laravel_organization::Organization::forget_current();
    /// ```
    pub fn forget_current() {
        current::set_organization(None);
    }

    /// Runs `work` with this as the current organization, then puts back the one before, as a
    /// console command or a test does. `work` builds its queries once the organization is
    /// current, and returns a `laravel::Result`, as `db::transaction`'s callback does:
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    /// # use laravel::model::model;
    /// # #[belongs_to_organization]
    /// # #[model]
    /// # pub struct Invoice { pub id: i64, pub organization_id: i64 }
    ///
    /// # async fn example(acme: Organization) -> laravel::Result<()> {
    /// let invoices = acme.execute(|| Invoice::scoped().get()).await?;
    /// acme.execute(|| async {
    ///     // ...
    ///     Ok(())
    /// })
    /// .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The organization is current for `work` alone: `execute`s at once, as `join_all` over
    /// organizations runs them, each see their own, and so do the jobs they dispatch. A task that
    /// `work` spawns with `laravel::task::spawn` doesn't run in it: call `execute` inside the task.
    ///
    /// # Errors
    ///
    /// `work`'s errors.
    pub async fn execute<T, F>(&self, work: impl FnOnce() -> F) -> laravel::Result<T>
    where
        F: IntoFuture<Output = laravel::Result<T>>,
    {
        // Built inside, so its queries resolve their connection there, and boxed, since a
        // command's or a test's work can be a large future that would nest a few times...
        current::execute(self, None, Box::pin(async { work().await })).await
    }

    /// The organization's [`Plan`], from the application's
    /// [`PlanProvider`](crate::PlanProvider).
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let plan = acme.plan().await?;
    /// if plan.allows("projects", 5) {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The provider's errors, such as [`Error::UnknownPlan`].
    pub async fn plan(&self) -> laravel::Result<Plan> {
        service_provider::tenancy().await?.plans.plan(self).await
    }

    /// Whether the organization is trashed.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// assert!(!acme.trashed());
    /// # }
    /// ```
    #[must_use]
    pub fn trashed(&self) -> bool {
        self.deleted_at.is_some()
    }

    /// Soft deletes the organization: it keeps its rows, but no request resolves to it until
    /// it's [restored](Self::restore). After `ORGANIZATION_PURGE_AFTER_DAYS` days, 30 by
    /// default, the daily `organization:purge` [purges](Self::purge) it.
    ///
    /// ```no_run
    /// # async fn example(mut acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.trash().await?;
    /// # Ok(()) }
    /// ```
    pub async fn trash(&mut self) -> laravel::Result<()> {
        central(|| {
            update!(self {
                deleted_at: laravel::now()
            })
        })
        .await?;
        OrganizationTrashed {
            organization: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Brings back a [trashed](Self::trash) organization, before it's purged.
    ///
    /// ```no_run
    /// # async fn example(mut acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.restore().await?;
    /// # Ok(()) }
    /// ```
    pub async fn restore(&mut self) -> laravel::Result<()> {
        central(|| {
            update!(self {
                deleted_at: None::<Timestamp>
            })
        })
        .await?;
        OrganizationRestored {
            organization: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Makes `user`, a member, the owner. The previous owner stays as the highest role below
    /// owner, `admin` by default.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Organization};
    /// # async fn example<U: HasOrganizations>(mut acme: Organization, dana: U) -> laravel::Result<()> {
    /// acme.transfer_ownership(&dana).await?;
    /// assert!(dana.owns(&acme));
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::NotAMember`] when `user` isn't a member, or stops being one meanwhile, and
    /// [`Error::OwnershipChanged`] when this copy's owner no longer owns the organization, as
    /// another transfer went first. Either changes nothing.
    pub async fn transfer_ownership(
        &mut self,
        user: &impl HasOrganizations,
    ) -> laravel::Result<()> {
        let (id, from, to) = (self.id, self.owner_id, user.user_id());
        if from == to {
            return Ok(());
        }
        let row = Membership::of(id, to, Self::LEVEL, id)
            .await?
            .ok_or(Error::NotAMember)?;
        let below_owner = role::configured()
            .into_iter()
            .find(|role| *role != Role::Owner)
            .unwrap_or(Role::Admin);

        // Each write checks the row is still as read, so a stale copy or a removal of the heir
        // meanwhile rolls back; then the model's own update stamps it and dispatches `Updated`.
        let mut organization = self.clone();
        central(|| {
            laravel::db::transaction(async |_| {
                let owner = Self::query().filter(Self::id.eq(id) & Self::owner_id.eq(from));
                if update!(owner { owner_id: to }).await? != 1 {
                    let name = organization.name.clone();
                    return Err(Error::OwnershipChanged { organization: name }.into());
                }
                let heir = Membership::query()
                    .filter(Membership::id.eq(row.id) & Membership::user_id.eq(to));
                if update!(heir {
                    user_id: from,
                    role: below_owner
                })
                .await?
                    != 1
                {
                    return Err(Error::NotAMember.into());
                }
                update!(organization { owner_id: to }).await
            })
        })
        .await?;
        *self = organization;
        OwnershipTransferred {
            organization: self.clone(),
            from,
            to,
        }
        .dispatch()
        .await
    }

    /// Starts an email invitation to `email`. [`send`](PendingInvitation::send) stores it and
    /// emails the link:
    ///
    /// ```no_run
    /// use laravel_organization::Role;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.invite("dana@example.com").as_role(Role::Admin).send().await?;
    /// # Ok(()) }
    /// ```
    pub fn invite(&self, email: impl Into<String>) -> PendingInvitation {
        PendingInvitation::new(self.clone(), email.into())
    }

    /// Starts an invitation link that anyone holding it may accept until it expires or is
    /// revoked. [`create`](PendingInviteLink::create) stores it:
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    /// use laravel_organization::Role;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let link = acme.invite_link().as_role(Role::Member).expires_in(7.days()).create().await?;
    /// let url = link.url();
    /// # Ok(()) }
    /// ```
    pub fn invite_link(&self) -> PendingInviteLink {
        PendingInviteLink::new(self.clone())
    }

    /// Starts a short code, as `PARK-4821`, that whoever types it may accept once, without an
    /// address to match, until it expires or is revoked: for an app's "join with a code".
    /// [`create`](PendingInviteCode::create) stores it, and
    /// [`Invitation::find_by_code`] finds it, in any letter case:
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    /// use laravel_organization::Role;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let invitation = acme
    ///     .invite_code()
    ///     .as_role(Role::Member)
    ///     .metadata(serde_json::json!({ "person_id": 7 }))
    ///     .expires_in(7.days())
    ///     .create()
    ///     .await?;
    /// let code = &invitation.plain_text_token; // "PARK-4821", shown this once
    /// # Ok(()) }
    /// ```
    pub fn invite_code(&self) -> PendingInviteCode {
        PendingInviteCode::new(self.clone())
    }
}

/// Its flags are kept as `Organization|{id}`.
impl HasFeatures for Organization {
    fn feature_key(&self) -> ScopeKey {
        ScopeKey::new("Organization", self.id)
    }
}

impl Tenant for Organization {
    const LEVEL: &'static str = "organization";

    fn organization_id(&self) -> i64 {
        self.id
    }

    fn owner_id(&self) -> i64 {
        self.owner_id
    }

    fn parents(&self) -> Vec<(&'static str, i64)> {
        Vec::new()
    }
}

/// Refuses a slug that isn't lowercase letters, digits and dashes: it goes in URLs, subdomains,
/// headers, channel names and, as a database's name, file paths.
pub(crate) fn check_slug(slug: &str) -> Result<(), Error> {
    let valid = |character: char| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    };
    if slug.is_empty() || !slug.chars().all(valid) {
        return Err(Error::InvalidSlug {
            slug: slug.to_owned(),
        });
    }
    Ok(())
}

/// Renders the database's refusal of a slug another create or rename took after the form's
/// `unique` rule passed, as the rule renders it: without this it's a `500`. Any other error is
/// left to the framework.
pub(crate) fn slug_taken(
    error: &DatabaseError,
    request: &Request,
    _: StatusCode,
) -> Option<Response> {
    let server = error.as_server_error()?;
    if !error.is_unique_violation()
        || !names_slug_index(server.constraint.as_deref(), &server.message)
    {
        return None;
    }
    let taken = laravel::lang::get!("The :attribute has already been taken.", attribute = "slug");
    let invalid = InvalidInput::new().with("slug", taken);
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    Some(if request.expects_json() {
        let body = json!({ "message": invalid.to_string(), "errors": invalid });
        (status, Json(body)).into_response()
    } else if request.session().is_ok() {
        Redirect::back()
            .with_errors(&invalid)
            .with_input(request)
            .into_response()
    } else {
        status.into_response()
    })
}

/// Whether a unique violation is of an organization's or a project's slug. PostgreSQL names the
/// `constraint`; MySQL's message ends with the index's name and SQLite's with its columns.
fn names_slug_index(constraint: Option<&str>, message: &str) -> bool {
    const NAMES: [&str; 2] = [
        "organizations_slug_unique",
        "projects_organization_id_slug_unique",
    ];
    const COLUMNS: [&str; 2] = [
        "organizations.slug",
        "projects.organization_id, projects.slug",
    ];
    if let Some(constraint) = constraint {
        return NAMES.contains(&constraint);
    }
    let message = message.trim_end_matches(['\'', '"']);
    NAMES.into_iter().chain(COLUMNS).any(|index| {
        // Not the end of a longer name, as `partner_organizations.slug`...
        message.strip_suffix(index).is_some_and(|before| {
            !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$')
        })
    })
}

/// `name` as a slug that no row `taken` finds has, with `-2`, `-3`... added while one does. It's
/// transliterated to ASCII first, as Laravel's `Str::slug` does, so "Café" is `cafe` and "北京"
/// `bei-jing`, then keeps what passes [`check_slug`].
pub(crate) async fn unique_slug<M: laravel::model::Model>(
    name: &str,
    taken: impl Fn(&str) -> laravel::db::Builder<M>,
) -> laravel::Result<String> {
    let base: String = deunicode::deunicode_with_tofu(name, "")
        .slug()
        .chars()
        .filter(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || *character == '-'
        })
        .collect();
    let base = if base.is_empty() {
        "organization".to_owned()
    } else {
        base
    };
    let mut slug = base.clone();
    let mut number = 1;
    while taken(&slug).exists().await? {
        number += 1;
        slug = format!("{base}-{number}");
    }
    Ok(slug)
}

#[cfg(test)]
mod tests {
    use super::names_slug_index;

    #[test]
    fn only_the_slug_indexes_are_a_taken_slug() {
        for message in [
            "UNIQUE constraint failed: organizations.slug",
            "UNIQUE constraint failed: projects.organization_id, projects.slug",
            "Duplicate entry 'acme' for key 'organizations.organizations_slug_unique'",
            "Duplicate entry '1-web' for key 'projects_organization_id_slug_unique'",
        ] {
            assert!(names_slug_index(None, message), "{message}");
        }
        for message in [
            "UNIQUE constraint failed: partner_organizations.slug",
            "Duplicate entry 'a' for key 'partner_organizations.partner_organizations_slug_unique'",
            "UNIQUE constraint failed: organizations.domain",
        ] {
            assert!(!names_slug_index(None, message), "{message}");
        }
        // PostgreSQL's, whatever language its message is in...
        assert!(names_slug_index(
            Some("organizations_slug_unique"),
            "doppelt"
        ));
        assert!(!names_slug_index(
            Some("partner_organizations_slug_unique"),
            "violates unique constraint \"partner_organizations_slug_unique\""
        ));
    }
}
