use std::cell::{Cell, RefCell};
use std::hash::{BuildHasher, RandomState};
use std::ops::Deref;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::context::{self, Context};
use laravel_core::context::Internals as _;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use crate::{Error, Organization, Project, Role};

const ORGANIZATION: &str = "laravel_organization.organization";
const PROJECT: &str = "laravel_organization.project";
const GRANT: &str = "laravel_organization.grant";

tokio::task_local! {
    static ACROSS_TENANTS: ();
    /// What `execute` made current, for its own future alone.
    static EXECUTING: RefCell<CurrentTenant>;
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

/// The current organization and project. The context keeps them in memory, for its own tasks
/// alone, and their keys as hidden values, which are all that a queued job dispatched takes
/// along, and as log context.
#[derive(Clone, Default)]
struct CurrentTenant {
    organization: Option<Organization>,
    project: Option<Project>,
}

/// The context's own [`CurrentTenant`], which a queued job's context doesn't get.
#[derive(Default)]
struct InContext(Mutex<CurrentTenant>);

impl CurrentTenant {
    fn of_context() -> Self {
        Context::current()
            .map(|context| lock(&context.local::<InContext>()).clone())
            .unwrap_or_default()
    }

    fn put_in_context(&self) {
        let Some(context) = Context::current() else {
            return;
        };
        lock(&context.local::<InContext>()).clone_from(self);
        for (key, id, logged) in [
            (
                ORGANIZATION,
                self.organization.as_ref().map(|it| it.id),
                "organization_id",
            ),
            (PROJECT, self.project.as_ref().map(|it| it.id), "project_id"),
        ] {
            match id {
                Some(id) => {
                    context::add_hidden(key, id);
                    context::add(logged, id);
                }
                None => {
                    context::forget_hidden(key);
                    context::forget(logged);
                }
            }
        }
    }
}

fn lock(tenant: &InContext) -> MutexGuard<'_, CurrentTenant> {
    tenant.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The current tenant: `execute`'s, inside its work, else the context's.
fn current() -> Option<CurrentTenant> {
    Context::current()?;
    Some(
        EXECUTING
            .try_with(|tenant| tenant.borrow().clone())
            .unwrap_or_else(|_| CurrentTenant::of_context()),
    )
}

/// Changes the current tenant where [`current`] reads it, and the context, which a poll of
/// `execute`'s work holds its tenant in.
fn change(change: impl FnOnce(&mut CurrentTenant)) {
    if Context::current().is_none() {
        return;
    }
    if EXECUTING.try_with(|_| ()).is_ok() {
        EXECUTING.with(|tenant| {
            let mut tenant = tenant.borrow_mut();
            change(&mut tenant);
            tenant.put_in_context();
        });
    } else {
        let mut tenant = CurrentTenant::of_context();
        change(&mut tenant);
        tenant.put_in_context();
    }
}

pub(crate) fn organization() -> Option<Organization> {
    current()?.organization
}

/// The keys of the organization and project a queued job was dispatched in, which its context
/// carries until [`InOrganization`](struct@crate::InOrganization) reloads them: none once its
/// context has a tenant. `execute`'s doesn't count, as a job run inside its work, on the `sync`
/// queue or by a test's `app.job`, has a context of its own.
pub(crate) fn dispatched_in() -> Option<(i64, Option<i64>)> {
    Context::current()?;
    if CurrentTenant::of_context().organization.is_some() {
        return None;
    }
    Some((
        context::get_hidden(ORGANIZATION)?,
        context::get_hidden(PROJECT),
    ))
}

/// The key of the organization the context's queued job was dispatched in, or of the current
/// one, which the jobs it dispatches carry.
pub(crate) fn organization_key() -> Option<i64> {
    Context::current()?;
    context::get_hidden(ORGANIZATION)
}

/// Runs a queued job's `work` with `organization` and `project` current: in the job's context, as
/// `IdentifyOrganization` makes them a request's, and for `work` itself, so a job run inside
/// `execute`'s work neither sees `execute`'s tenant nor changes it.
pub(crate) async fn in_job<F: Future>(
    organization: &Organization,
    project: Option<&Project>,
    work: F,
) -> F::Output {
    let tenant = CurrentTenant {
        organization: Some(organization.clone()),
        project: project.cloned(),
    };
    tenant.put_in_context();
    EXECUTING.scope(RefCell::new(tenant), work).await
}

pub(crate) fn project() -> Option<Project> {
    current()?.project
}

/// Makes `organization` current, or none. A current project of another organization stops
/// being current. Log lines carry `organization_id` and `project_id` while they're current.
pub(crate) fn set_organization(organization: Option<&Organization>) {
    change(|tenant| {
        if tenant
            .project
            .as_ref()
            .map(|project| project.organization_id)
            != organization.map(|organization| organization.id)
        {
            tenant.project = None;
        }
        tenant.organization = organization.cloned();
    });
}

pub(crate) fn set_project(project: Option<&Project>) {
    change(|tenant| tenant.project = project.cloned());
}

/// Whose role and where: the user's key, and the organization's and project's.
type Whose = (i64, (i64, Option<i64>));

/// The role `IdentifyOrganization` found.
#[derive(Default)]
struct FoundRole(Mutex<Option<(Whose, Role)>>);

/// Keeps `user`'s role in the current tenant, for the route middleware after it.
pub(crate) fn set_role(user: i64, role: Role) {
    let (Some(context), Some(tenant)) = (Context::current(), tenant_keys()) else {
        return;
    };
    let found = context.local::<FoundRole>();
    *found.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(((user, tenant), role));
}

/// `user`'s role that [`set_role`] kept, unless the current tenant changed since.
pub(crate) fn role(user: i64) -> Option<Role> {
    let whose = (user, tenant_keys()?);
    let found = Context::current()?.local::<FoundRole>();
    let (kept, role) = (*found.0.lock().unwrap_or_else(PoisonError::into_inner))?;
    (kept == whose).then_some(role)
}

/// The current organization's key and project's.
pub(crate) fn tenant_keys() -> Option<(i64, Option<i64>)> {
    let tenant = current()?;
    Some((
        tenant.organization?.id,
        tenant.project.map(|project| project.id),
    ))
}

/// Runs `work` with `organization` and `project` current for it alone, as `execute` does: its
/// queries read them from a task-local, and each of its polls puts them in the context, for the
/// jobs it dispatches and its log lines, then puts back what was there. So `execute`s at once,
/// in one task or in several of one context, each see their own.
pub(crate) async fn executing<F: Future>(
    organization: &Organization,
    project: Option<&Project>,
    work: F,
) -> F::Output {
    let tenant = CurrentTenant {
        organization: Some(organization.clone()),
        project: project.cloned(),
    };
    // Boxed, as `central`'s is, since it nests deep inside other futures...
    let mut work = Box::pin(work);
    let polls = std::future::poll_fn(|cx| {
        if Context::current().is_none() {
            return work.as_mut().poll(cx);
        }
        let _polling = Polling::lock();
        let outside = Outside(CurrentTenant::of_context());
        EXECUTING.with(|tenant| tenant.borrow().put_in_context());
        let polled = work.as_mut().poll(cx);
        drop(outside);
        polled
    });
    EXECUTING.scope(RefCell::new(tenant), polls).await
}

/// Puts the context's tenant back when dropped, after a poll of `execute`'s work, a panicking one
/// too.
struct Outside(CurrentTenant);

impl Drop for Outside {
    fn drop(&mut self) {
        self.0.put_in_context();
    }
}

// ponytail: one lock for every context's `execute` polls, so one task's swap of the context can't
// interleave with another's of the same context; key it by context if requests' executes contend.
static POLLING: Mutex<()> = Mutex::new(());

thread_local! {
    /// Whether this thread holds `POLLING`, as an `execute` inside another's work does.
    static HOLDS_POLLING: Cell<bool> = const { Cell::new(false) };
}

/// `POLLING` for one poll, unless this thread holds it already.
struct Polling(Option<MutexGuard<'static, ()>>);

impl Polling {
    fn lock() -> Self {
        if HOLDS_POLLING.get() {
            return Self(None);
        }
        let guard = POLLING.lock().unwrap_or_else(PoisonError::into_inner);
        HOLDS_POLLING.set(true);
        Self(Some(guard))
    }
}

impl Drop for Polling {
    fn drop(&mut self) {
        if self.0.is_some() {
            HOLDS_POLLING.set(false);
        }
    }
}

/// Runs `work` as `execute` does, with `organization` and `project` current for it alone, on
/// the organization's connection, in its span, and with row-level security set when the
/// application turned it on.
pub(crate) async fn execute<T>(
    organization: &Organization,
    project: Option<&Project>,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let work = crate::scoping::isolation::within(organization, work);
    let work = crate::rls::within(organization.id, work);
    executing(organization, project, work)
        .instrument(span(organization, project))
        .await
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

/// The current [`Organization`] or [`Project`], as a handler argument. The request fails with
/// [`Error::NoCurrentOrganization`] or [`Error::NoCurrentProject`] when there's none, so the
/// route needs [`IdentifyOrganization`](struct@crate::IdentifyOrganization):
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
