use std::hash::{BuildHasher, RandomState};
use std::ops::Deref;
use std::sync::LazyLock;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::context::{self, Context};
use serde::{Deserialize, Serialize};

use crate::{Error, Organization, Project};

const ORGANIZATION: &str = "laravel_organization.organization";
const PROJECT: &str = "laravel_organization.project";
const GRANT: &str = "laravel_organization.grant";

tokio::task_local! {
    static ACROSS_TENANTS: ();
}

/// Runs `future` with every tenant's rows in reach: scoped models' queries and writes inside it
/// skip the current-tenant checks, as for an admin report or a seeder.
///
/// ```no_run
/// use laravel_organization::without_organization_scope;
/// # use laravel::model::model;
/// # #[laravel_organization::belongs_to_organization]
/// # #[model]
/// # pub struct Invoice { pub id: i64, pub organization_id: i64 }
///
/// # async fn example() -> laravel::Result<()> {
/// let every_invoice = without_organization_scope(Invoice::all()).await?;
/// # Ok(()) }
/// ```
///
/// Work it spawns with `laravel::task::spawn`, and jobs it dispatches, are scoped again.
pub async fn without_organization_scope<F: IntoFuture>(future: F) -> F::Output {
    ACROSS_TENANTS.scope((), future.into_future()).await
}

/// Whether the code runs inside [`without_organization_scope`].
pub(crate) fn across_tenants() -> bool {
    ACROSS_TENANTS.try_with(|()| ()).is_ok()
}

/// The one statement a model's hooks checked, which the guard lets through as the next statement
/// of the same task. Each names the table.
#[derive(Serialize, Deserialize)]
pub(crate) enum Grant {
    /// A create's insert.
    Insert(String),
    /// A model's update of its row, by key.
    Update(String),
    /// A model's delete of its row, by key.
    Delete(String),
    /// MySQL's read of the row a create just inserted, by key, from the create's call site.
    ReadBack(String, String),
}

/// Lets the next statement of this task through the guard if it's `grant`'s.
pub(crate) fn grant(grant: &Grant) {
    if Context::current().is_some() {
        context::add_hidden(&grant_key(), grant);
    }
}

/// This task's grant, which every statement takes, whether it's the one the grant is for or not:
/// a write that fails or is dropped before its statement leaves it to the next statement alone.
pub(crate) fn take_grant() -> Option<Grant> {
    Context::current()?;
    let key = grant_key();
    let grant = context::get_hidden(&key)?;
    context::forget_hidden(&key);
    Some(grant)
}

/// Tasks that share a context, as `laravel::task::spawn`'s do, each have a grant of their own. The
/// process's random number keeps a queued job, which takes its context's hidden values to the
/// worker, from finding one there.
fn grant_key() -> String {
    static PROCESS: LazyLock<u64> =
        LazyLock::new(|| RandomState::new().hash_one(std::process::id()));
    let task = tokio::task::try_id().map(|id| id.to_string());
    format!("{GRANT}.{}.{}", *PROCESS, task.unwrap_or_default())
}

pub(crate) fn organization() -> Option<Organization> {
    Context::current()?;
    context::get_hidden(ORGANIZATION)
}

pub(crate) fn project() -> Option<Project> {
    Context::current()?;
    context::get_hidden(PROJECT)
}

/// Makes `organization` current, or none. A current project of another organization stops
/// being current. Log lines carry `organization_id` and `project_id` while they're current.
pub(crate) fn set_organization(organization: Option<&Organization>) {
    match organization {
        Some(organization) => {
            context::add_hidden(ORGANIZATION, organization);
            context::add("organization_id", organization.id);
            if project().is_some_and(|project| project.organization_id != organization.id) {
                set_project(None);
            }
        }
        None => {
            context::forget_hidden(ORGANIZATION);
            context::forget("organization_id");
            set_project(None);
        }
    }
}

pub(crate) fn set_project(project: Option<&Project>) {
    match project {
        Some(project) => {
            context::add_hidden(PROJECT, project);
            context::add("project_id", project.id);
        }
        None => {
            context::forget_hidden(PROJECT);
            context::forget("project_id");
        }
    }
}

/// A span with the organization and project, for a request's or `execute`'s work, so traces
/// carry them as log lines do.
pub(crate) fn span(organization: &Organization, project: Option<&Project>) -> tracing::Span {
    tracing::info_span!(
        "organization",
        organization_id = organization.id,
        project_id = project.map(|project| project.id)
    )
}

/// Puts back the current organization and project when dropped, for `execute`.
pub(crate) struct Restore {
    organization: Option<Organization>,
    project: Option<Project>,
}

impl Restore {
    pub(crate) fn capture() -> Self {
        Self {
            organization: organization(),
            project: project(),
        }
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        if Context::current().is_some() {
            set_organization(self.organization.as_ref());
            set_project(self.project.as_ref());
        }
    }
}

/// The current [`Organization`] or [`Project`], as a handler argument. The request fails with
/// [`Error::NoCurrentOrganization`] or [`Error::NoCurrentProject`] when there's none, so the
/// route needs [`IdentifyOrganization`](crate::IdentifyOrganization):
///
/// ```no_run
/// use laravel_organization::{Current, Organization};
///
/// pub async fn dashboard(Current(organization): Current<Organization>) -> String {
///     format!("Welcome to {}", organization.name)
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Current<T>(pub T);

impl<T> Deref for Current<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Current<Organization> {
    type Rejection = laravel::Error;

    async fn from_request_parts(_parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        Ok(Self(organization().ok_or(Error::NoCurrentOrganization)?))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Current<Project> {
    type Rejection = laravel::Error;

    async fn from_request_parts(_parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        Ok(Self(project().ok_or(Error::NoCurrentProject)?))
    }
}
