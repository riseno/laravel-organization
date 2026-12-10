use laravel::http::{Middleware, Next, Request, Response};
use laravel::session::Session;
use tracing::Instrument;

use crate::service_provider::tenancy;
use crate::{
    Domain, Error, Organization, OrganizationConfig, Project, Resolver, http::current,
    models::membership,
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
/// # Errors
///
/// [`OrganizationNotFound`](Error::OrganizationNotFound) or
/// [`ProjectNotFound`](Error::ProjectNotFound), a `404`, for a name that matches nothing or a
/// route that names another organization, [`Unauthenticated`](Error::Unauthenticated) for a
/// guest, [`NotAMember`](Error::NotAMember) for a user who isn't a member,
/// [`CannotImpersonate`](Error::CannotImpersonate) for an impersonation of another organization's,
/// and [`Suspended`](Error::Suspended), a `403` page that says so, for a suspended organization.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentifyOrganization;

impl Middleware for IdentifyOrganization {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let tenancy = tenancy().await?;
        let config = laravel::config().section::<OrganizationConfig>().clone();
        let user = (tenancy.users.current)(&request)
            .await?
            .ok_or(Error::Unauthenticated)?;

        crate::models::audit::remember_request(Some(user), request.ip().to_string());
        let organization = find(&request, &config, user).await?;
        // A route that names its organization is for that one, whichever resolver decided...
        if let Some(slug) = request.route("organization")
            && slug != organization.slug
        {
            return Err(Error::OrganizationNotFound(slug.to_owned()).into());
        }
        if membership::role_of(&organization, user).await?.is_none() {
            return Err(Error::NotAMember {
                organization: organization.name,
            }
            .into());
        }
        crate::tenancy::impersonation::check_reach(&organization).await?;
        if organization.suspended() {
            return Err(Error::Suspended {
                organization: organization.name,
            }
            .into());
        }
        let slug = request
            .route("project")
            .or_else(|| request.header(config.project_header.as_str()))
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
        laravel::view::share("organization", &organization);
        laravel::view::share("project", &project);
        #[cfg(feature = "inertia")]
        share_props(&organization, project.as_ref());

        let span = current::span(&organization, project.as_ref());
        let work =
            crate::scoping::isolation::within(&organization, next.run(request)).instrument(span);
        if tenancy.rls {
            return crate::rls::within(organization.id, work).await;
        }
        Ok(work.await)
    }
}

/// Shares the organization and project with the page, on routes with Inertia's middleware: what
/// names them, not their settings, which every member's browser would get.
#[cfg(feature = "inertia")]
fn share_props(organization: &Organization, project: Option<&Project>) {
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

/// The organization the first resolver that names one names.
async fn find(
    request: &Request,
    config: &OrganizationConfig,
    user: i64,
) -> laravel::Result<Organization> {
    let host = request.host();
    let domain = config.domain.clone().unwrap_or_else(app_host);
    for resolver in &config.resolvers {
        let slug = match resolver {
            Resolver::Domain => {
                if host == domain || host.ends_with(&format!(".{domain}")) {
                    continue;
                }
                let verified = Domain::query()
                    .filter(Domain::domain.eq(host.as_str()) & Domain::verified_at.is_not_null())
                    .first()
                    .await?;
                let Some(verified) = verified else {
                    continue;
                };
                match active()
                    .filter(Organization::id.eq(verified.organization_id))
                    .first()
                    .await?
                {
                    Some(organization) => return Ok(organization),
                    None => continue,
                }
            }
            Resolver::Subdomain => match host.strip_suffix(&format!(".{domain}")) {
                Some(label) if !label.contains('.') && label != "www" => label.to_owned(),
                _ => continue,
            },
            Resolver::Path => match request.route("organization") {
                Some(slug) => slug.to_owned(),
                None => continue,
            },
            Resolver::Header => match request.header(config.header.as_str()) {
                Some(slug) => slug.to_owned(),
                None => continue,
            },
            Resolver::Session => match from_session(request, user).await? {
                Some(organization) => return Ok(organization),
                None => continue,
            },
        };
        return active()
            .filter(Organization::slug.eq(slug.as_str()))
            .first()
            .await?
            .ok_or_else(|| Error::OrganizationNotFound(slug).into());
    }
    Err(Error::NoOrganizationNamed.into())
}

/// The organization in the session, if the user is still a member, else their personal one, else
/// the first they joined, which the session keeps from then on.
async fn from_session(request: &Request, user: i64) -> laravel::Result<Option<Organization>> {
    let Ok(session) = request.session() else {
        return Ok(None);
    };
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
                let impersonation = crate::impersonation();
                laravel::view::share("impersonation", &impersonation);
                #[cfg(feature = "inertia")]
                if let Ok(impersonation) = serde_json::to_value(&impersonation) {
                    let _ = laravel::inertia::share("impersonation", impersonation);
                }
                next.run(request).await
            })
            .await)
    }
}

pub(crate) fn session() -> Option<Session> {
    SESSION.try_with(Session::clone).ok()
}
