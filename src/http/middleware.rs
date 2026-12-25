use laravel::http::{Middleware, Next, Request, Response};
use laravel::session::Session;
use tracing::Instrument;

use crate::service_provider::{Tenancy, tenancy};
use crate::{
    Domain, Error, Organization, OrganizationConfig, Project, Resolver, Role, Tenant,
    http::current, models::membership,
};

/// The session key that keeps the organization the user switched to.
pub(crate) const SESSION_KEY: &str = "organization_id";

/// Finds the organization a request is for, checks that the signed-in user is a member, and makes
/// it current. It also finds the project the route's `{project}` or the `X-Project` header names.
///
/// The [resolvers](OrganizationConfig::resolvers) are tried in order, and the first that names an
/// organization decides: a custom domain, a subdomain, the route's `{organization}`, the
/// `X-Organization` header, then the session. Put it after `Authenticate`:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel::routing::Router;
/// use laravel_organization::IdentifyOrganization;
///
/// # async fn dashboard() {}
/// # async fn invoices() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
///         route.get("/dashboard", dashboard);
///         route.get("/{organization}/invoices", invoices);
///     });
/// }
/// ```
///
/// A route with `{organization}` is for that organization alone, whichever resolver named it, and
/// an impersonation reaches only its own organization.
///
/// Views get the organization and project as `organization` and `project`. With the `inertia`
/// feature, Inertia pages get what names them as shared props: their `id`, `name` and `slug`, and
/// the organization's `personal`.
///
/// Routes before sign-in, as the login form, take [`IdentifyOrganization::guests()`] instead,
/// which asks for no user.
///
/// # Errors
///
/// [`OrganizationNotFound`](Error::OrganizationNotFound) or
/// [`ProjectNotFound`](Error::ProjectNotFound), a `404`, for a name that matches nothing or a
/// route that names another organization, [`Unauthenticated`](Error::Unauthenticated) for a
/// guest, [`NotAMember`](Error::NotAMember) for a user who isn't a member,
/// [`CannotImpersonate`](Error::CannotImpersonate) for an impersonation of another organization's,
/// and [`Suspended`](Error::Suspended), a `403` page that says so, for a suspended organization.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentifyOrganization {
    guests: bool,
}

/// The middleware for members' routes; see [`IdentifyOrganization`](struct@IdentifyOrganization).
// A value of the same name, so `IdentifyOrganization` alone still compiles, as when it was a unit
// struct...
#[allow(non_upper_case_globals)]
pub const IdentifyOrganization: IdentifyOrganization = IdentifyOrganization { guests: false };

impl IdentifyOrganization {
    /// For routes before sign-in, such as the login form, SSO and metadata: it finds the
    /// organization by its domain, subdomain, path or header, not the session's, and asks for no
    /// user or membership. It makes it current, as for members, and runs the rest of the request on
    /// its database. A project is current only when the route's `{project}` names it, not the
    /// `X-Project` header.
    ///
    /// ```no_run
    /// use laravel::routing::Router;
    /// use laravel_organization::{Current, IdentifyOrganization, Organization};
    ///
    /// pub fn routes(route: &mut Router) {
    ///     route.middleware(IdentifyOrganization::guests()).group(|route| {
    ///         route.get("/login", login_form);
    ///     });
    /// }
    ///
    /// pub async fn login_form(Current(organization): Current<Organization>) -> String {
    ///     format!("Sign in to {}", organization.name)
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// [`NoOrganizationNamed`](Error::NoOrganizationNamed), a `404`, for a request that names no
    /// organization, [`OrganizationNotFound`](Error::OrganizationNotFound), a `404`, for a name that
    /// matches none or a trashed one, and [`Suspended`](Error::Suspended), a `403`, for a suspended
    /// organization.
    #[must_use]
    pub const fn guests() -> Self {
        Self { guests: true }
    }
}

impl Middleware for IdentifyOrganization {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = tenancy().await?;
        let config = laravel::config().section::<OrganizationConfig>().clone();
        let user = if self.guests {
            None
        } else {
            let user = (tenancy.users.current)(&request)
                .await?
                .ok_or(Error::Unauthenticated)?;
            crate::models::audit::remember_request(Some(user), request.ip().to_string());
            Some(user)
        };

        let organization = find(&request, &config, user).await?;
        let member = match user {
            Some(user) => {
                let rows = membership::rows_of(&organization, user).await?;
                let role = membership::role_from(&organization, &organization, user, &rows)
                    .ok_or(Error::NotAMember)?;
                crate::tenancy::impersonation::check_reach(&organization).await?;
                Some((user, rows, role))
            }
            None => None,
        };
        if organization.suspended() {
            return Err(Error::Suspended {
                organization: organization.name,
            }
            .into());
        }
        let slug = request
            .route("project")
            // A visitor's header names no project, so one who guesses a slug learns nothing of it...
            .or_else(|| {
                request
                    .header(config.project_header.as_str())
                    .filter(|_| !self.guests)
            })
            .filter(|_| config.projects)
            .map(str::to_owned);
        let project = match slug {
            Some(slug) => Some(
                organization
                    .projects()
                    .filter(Project::slug.eq(slug.as_str()) & Project::deleted_at.is_null())
                    .first()
                    .await?
                    .ok_or(Error::ProjectNotFound(slug))?,
            ),
            None => None,
        };

        current::set_organization(Some(&organization));
        current::set_project(project.as_ref());
        if let Some((user, rows, role)) = member {
            let role = project
                .as_ref()
                .and_then(|project| membership::role_from(&organization, project, user, &rows))
                .unwrap_or(role);
            current::set_role(user, role);
        }
        laravel::view::share("organization", &organization);
        laravel::view::share("project", &project);
        #[cfg(feature = "inertia")]
        share_props(&organization, project.as_ref());

        let span = current::span(&organization, project.as_ref());
        let work =
            crate::scoping::isolation::within(&organization, next.run(request)).instrument(span);
        crate::rls::within_request(organization.id, work).await
    }
}

/// Shares the organization and project with the page, on routes with Inertia's middleware: what
/// names them, not their settings, which every member's browser would get. While an
/// impersonation lasts, it shares who's signed in as whom, and where: here, since route
/// middleware runs inside the `web` group's Inertia middleware, and [`RememberSession`] may not.
#[cfg(feature = "inertia")]
fn share_props(organization: &Organization, project: Option<&Project>) {
    if let Some(impersonation) = crate::impersonation() {
        let impersonation = serde_json::json!({
            "impersonator_id": impersonation.impersonator_id,
            "user_id": impersonation.user_id,
            "organization": impersonation.organization,
        });
        let _ = laravel::inertia::share("impersonation", impersonation);
    }
    let organization = serde_json::json!({
        "id": organization.id,
        "name": organization.name,
        "slug": organization.slug,
        "personal": organization.personal,
    });
    let project = project.map_or(serde_json::Value::Null, |project| {
        serde_json::json!({ "id": project.id, "name": project.name, "slug": project.slug })
    });
    let _ = laravel::inertia::share("organization", organization);
    let _ = laravel::inertia::share("project", project);
}

/// The organization the first resolver that names one names. A route's `{organization}` is for
/// that one alone, so any resolver, before or after, that names another is a `404`; the session
/// only falls back, and only for a signed-in `user`.
async fn find(
    request: &Request,
    config: &OrganizationConfig,
    user: Option<i64>,
) -> laravel::Result<Organization> {
    let route = request.route("organization");
    let mut found = None;
    for resolver in &config.resolvers {
        if found.is_some() && (route.is_none() || *resolver == Resolver::Session) {
            continue;
        }
        let Some(named) = name(*resolver, request, config, user).await? else {
            continue;
        };
        let slug = match &named {
            Named::Slug(slug) => slug,
            Named::Organization(organization) => &organization.slug,
        };
        if let Some(route) = route
            && slug != route
        {
            return Err(Error::OrganizationNotFound(route.to_owned()).into());
        }
        if found.is_none() {
            found = Some(match named {
                Named::Organization(organization) => *organization,
                Named::Slug(slug) => active()
                    .filter(Organization::slug.eq(slug.as_str()))
                    .first()
                    .await?
                    .ok_or(Error::OrganizationNotFound(slug))?,
            });
        }
    }
    found.ok_or_else(|| Error::NoOrganizationNamed.into())
}

/// What a resolver names: a slug, or the organization it found itself.
enum Named {
    Slug(String),
    Organization(Box<Organization>),
}

/// What `resolver` names for the request, if anything. A host that isn't a verified domain names
/// nothing, and the session names nothing for a guest.
async fn name(
    resolver: Resolver,
    request: &Request,
    config: &OrganizationConfig,
    user: Option<i64>,
) -> laravel::Result<Option<Named>> {
    let named = match resolver {
        Resolver::Domain | Resolver::Subdomain => {
            return name_by_host(resolver, &request.host(), config).await;
        }
        Resolver::Path => request
            .route("organization")
            .map(|slug| Named::Slug(slug.to_owned())),
        Resolver::Header => request
            .header(config.header.as_str())
            .map(|slug| Named::Slug(slug.to_owned())),
        Resolver::Session => match (user, request.session()) {
            (Some(user), Ok(session)) => from_session(session, user)
                .await?
                .map(|organization| Named::Organization(Box::new(organization))),
            _ => None,
        },
    };
    Ok(named)
}

/// The organization the first of the configured `domain` and `subdomain` resolvers that names one
/// for `host` names, if it isn't trashed.
pub(crate) async fn find_by_host(host: &str) -> laravel::Result<Option<Organization>> {
    let config = laravel::config().section::<OrganizationConfig>().clone();
    for resolver in &config.resolvers {
        match name_by_host(*resolver, host, &config).await? {
            Some(Named::Organization(organization)) => return Ok(Some(*organization)),
            Some(Named::Slug(slug)) => {
                return active()
                    .filter(Organization::slug.eq(slug.as_str()))
                    .first()
                    .await;
            }
            None => {}
        }
    }
    Ok(None)
}

/// What the `domain` or `subdomain` resolver names for `host`; the others name nothing by it.
async fn name_by_host(
    resolver: Resolver,
    host: &str,
    config: &OrganizationConfig,
) -> laravel::Result<Option<Named>> {
    // Domains are kept in lower case, and a client other than a browser may not lower the host...
    let host = host.to_ascii_lowercase();
    let domain = config.domain.clone().unwrap_or_else(app_host);
    let named = match resolver {
        Resolver::Domain => {
            if host == domain || host.ends_with(&format!(".{domain}")) {
                return Ok(None);
            }
            let verified = Domain::query()
                .filter(Domain::domain.eq(host.as_str()) & Domain::verified_at.is_not_null())
                .first()
                .await?;
            let Some(verified) = verified else {
                return Ok(None);
            };
            active()
                .filter(Organization::id.eq(verified.organization_id))
                .first()
                .await?
                .map(|organization| Named::Organization(Box::new(organization)))
        }
        Resolver::Subdomain => match host.strip_suffix(&format!(".{domain}")) {
            Some(label) if !label.contains('.') && label != "www" => {
                Some(Named::Slug(label.to_owned()))
            }
            _ => None,
        },
        Resolver::Path | Resolver::Header | Resolver::Session => None,
    };
    Ok(named)
}

/// The organization in the session, if the user is still a member, else their personal one, else
/// the first they joined, which the session keeps from then on.
pub(crate) async fn from_session(
    session: &Session,
    user: i64,
) -> laravel::Result<Option<Organization>> {
    let organizations = membership::organizations_of(user).await?;
    let chosen = session
        .get::<i64>(SESSION_KEY)
        .and_then(|id| {
            organizations
                .iter()
                .find(|organization| organization.id == id)
        })
        .or_else(|| {
            organizations
                .iter()
                .find(|organization| organization.personal && organization.owner_id == user)
        })
        .or_else(|| organizations.first())
        .cloned();
    if let Some(organization) = &chosen {
        session.put(SESSION_KEY, organization.id);
    }
    Ok(chosen)
}

fn active() -> laravel::db::Builder<Organization> {
    Organization::query().filter(Organization::deleted_at.is_null())
}

/// `APP_URL`'s host, without its port.
fn app_host() -> String {
    let url = laravel::config().app.url.clone();
    let host = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = host.split(['/', ':']).next().unwrap_or_default();
    host.to_owned()
}

/// Lets through only members whose role in the current project, else the current organization,
/// is `role` or a higher one, as [`has_role_in`](crate::HasOrganizations::has_role_in) asks, like
/// spatie's `role:` middleware. Put it after
/// [`IdentifyOrganization`](struct@IdentifyOrganization), on a route or a group:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel::routing::Router;
/// use laravel_organization::{IdentifyOrganization, RequireRole, Role};
///
/// # async fn settings() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
///         route.get("/settings", settings).middleware(RequireRole(Role::Admin));
///     });
/// }
/// ```
///
/// A role of an application's own enum works too, through `From<YourRole> for Role`.
///
/// # Errors
///
/// [`MissingRole`](Error::MissingRole), a `403` that names the role, for a member below it,
/// [`UnknownRole`](Error::UnknownRole) for a role that isn't configured, and
/// [`NoCurrentOrganization`](Error::NoCurrentOrganization) without `IdentifyOrganization` before
/// it.
#[derive(Clone, Copy, Debug)]
pub struct RequireRole<R = Role>(pub R);

impl<R: Into<Role> + Clone + Send + Sync + 'static> Middleware for RequireRole<R> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let required = Role::from_name(self.0.clone().into().name())?;
        let (role, level) = role_here(&*tenancy().await?, &request).await?;
        if !role.is_at_least(required) {
            return Err(Error::MissingRole {
                role: required.name(),
                level,
            }
            .into());
        }
        Ok(next.run(request).await)
    }
}

/// Lets through only members whose role in the current project, else the current organization,
/// has the permission, as [`has_permission_in`](crate::HasOrganizations::has_permission_in) asks,
/// like spatie's `permission:` middleware. Put it after
/// [`IdentifyOrganization`](struct@IdentifyOrganization), on a route or a group:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel::routing::Router;
/// use laravel_organization::{IdentifyOrganization, RequirePermission};
///
/// # async fn update() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
///         route.put("/invoices/{invoice}", update).middleware(RequirePermission("invoices:update"));
///     });
/// }
/// ```
///
/// # Errors
///
/// [`MissingPermission`](Error::MissingPermission), a `403` that names the permission, for a
/// member whose role doesn't have it, and
/// [`NoCurrentOrganization`](Error::NoCurrentOrganization) without `IdentifyOrganization` before
/// it.
#[derive(Clone, Copy, Debug)]
pub struct RequirePermission(pub &'static str);

impl Middleware for RequirePermission {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = tenancy().await?;
        let (role, level) = role_here(&tenancy, &request).await?;
        if !tenancy.grants(role, self.0) {
            let owner_only = !crate::role::configured()
                .into_iter()
                .any(|role| role != Role::Owner && tenancy.grants(role, self.0));
            return Err(Error::MissingPermission {
                permission: self.0,
                level,
                owner_only,
            }
            .into());
        }
        Ok(next.run(request).await)
    }
}

/// The signed-in user's role in the current project, else the current organization, and that
/// level's name: the role `IdentifyOrganization` found, unless the tenant changed since.
async fn role_here(tenancy: &Tenancy, request: &Request) -> laravel::Result<(Role, &'static str)> {
    let user = (tenancy.users.current)(request)
        .await?
        .ok_or(Error::Unauthenticated)?;
    if let Some(role) = current::role(user) {
        let level = Project::current().map_or(Organization::LEVEL, |_| Project::LEVEL);
        return Ok((role, level));
    }
    let (role, level) = match Project::current() {
        Some(project) => (membership::role_of(&project, user).await?, Project::LEVEL),
        None => {
            let organization = Organization::current().ok_or(Error::NoCurrentOrganization)?;
            let role = membership::role_of(&organization, user).await?;
            (role, Organization::LEVEL)
        }
    };
    Ok((role.ok_or(Error::NotAMember)?, level))
}

/// The session key that keeps the organization [`ScopeSession`] bound the session to.
const SCOPED_TO: &str = "laravel_organization.session_organization";

/// Binds the session to the current organization, and refuses a session bound to another, as
/// stancl's `ScopeSessions` does: the first request through it binds the session. Put it after
/// either [`IdentifyOrganization`](struct@IdentifyOrganization), on the routes of members kept in
/// each organization's database and on the login route, so a member's session is bound before
/// they sign in:
///
/// ```no_run
/// use laravel::routing::Router;
/// use laravel_organization::{IdentifyOrganization, ScopeSession};
///
/// # async fn login() {}
/// # async fn dashboard() {}
/// pub fn routes(route: &mut Router) {
///     route.middleware(IdentifyOrganization::guests()).group(|route| {
///         route.post("/login", login).middleware(ScopeSession);
///     });
///     route.middleware((IdentifyOrganization::guests(), ScopeSession)).group(|route| {
///         route.get("/dashboard", dashboard);
///     });
/// }
/// ```
///
/// A member's key names a row in one organization's database alone, so a session copied to
/// another organization's host must not sign in as the member with that key there. Routes of
/// central users, who switch organizations in one session, don't take it.
///
/// # Errors
///
/// [`SessionOfAnotherOrganization`](Error::SessionOfAnotherOrganization), a `403`, for a session
/// bound to another organization, [`NoCurrentOrganization`](Error::NoCurrentOrganization) without
/// `IdentifyOrganization` before it, and the framework's `500` on a route without a session.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScopeSession;

impl Middleware for ScopeSession {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let organization = current::organization().ok_or(Error::NoCurrentOrganization)?;
        scope_session(request.session()?, &organization, true)?;
        Ok(next.run(request).await)
    }
}

/// Refuses a session bound to another organization than `organization`, and binds one bound to
/// none to it when `bind`.
pub(crate) fn scope_session(
    session: &Session,
    organization: &Organization,
    bind: bool,
) -> Result<(), Error> {
    match session.get::<i64>(SCOPED_TO) {
        None if bind => session.put(SCOPED_TO, organization.id),
        Some(id) if id != organization.id => return Err(Error::SessionOfAnotherOrganization),
        _ => {}
    }
    Ok(())
}

tokio::task_local! {
    static SESSION: Session;
}

/// Keeps the request's session within reach of code without the request, such as `switch_to`,
/// and its IP for the audit log, and shares the impersonation in progress with views. The
/// provider puts it in the `web` group.
pub(crate) struct RememberSession;

impl Middleware for RememberSession {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        crate::models::audit::remember_request(None, request.ip().to_string());
        let Ok(session) = request.session().cloned() else {
            return Ok(next.run(request).await);
        };
        Ok(SESSION
            .scope(session, async {
                laravel::view::share("impersonation", crate::impersonation());
                next.run(request).await
            })
            .await)
    }
}

pub(crate) fn session() -> Option<Session> {
    SESSION.try_with(Session::clone).ok()
}
