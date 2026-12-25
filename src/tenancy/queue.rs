use laravel::queue::{Attempt, Middleware, Next};
use laravel::time::ZonedDateTimeArithmetic;
use tracing::Instrument;

use crate::{Error, Organization, Project, central, http::current};

/// Runs a queued job in the organization and project it was dispatched in, as they are when the
/// job runs. Return it from the job's `middleware`:
///
/// ```no_run
/// use laravel::queue::{Queueable, job};
/// use laravel_organization::prelude::*;
///
/// #[derive(Queueable)]
/// pub struct CountProjects;
///
/// #[job]
/// impl CountProjects {
///     fn middleware(&self) -> InOrganization {
///         InOrganization
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         let organization = Organization::current().expect("InOrganization made it current");
///         let projects = organization.projects().count().await?;
///         // ...
///         Ok(())
///     }
/// }
/// ```
///
/// A job's payload carries only the organization's and project's keys. Each attempt reads them
/// again, so the job sees a rename or a settings change made since it was dispatched, and fails
/// for good, without a retry, as a job whose model is gone does: with
/// [`TenantGone`](Error::TenantGone) when either is trashed or deleted, and with
/// [`Suspended`](Error::Suspended) when the organization is suspended. A job dispatched outside
/// any organization runs as it is.
///
/// Instead of failing, a job may be deleted when its tenant is missing, as Laravel's
/// `$deleteWhenMissingModels` deletes one, and put back on the queue while the organization is
/// suspended, as `$this->release()` does, which needs a job that may run more than once, as with
/// `retry_for`; a job may do both:
///
/// ```no_run
/// # use laravel::queue::{Queueable, job};
/// use laravel::time::ToSpan;
/// use laravel_organization::InOrganization;
/// # #[derive(Queueable)]
/// # pub struct SendInvoices;
///
/// #[job(retry_for = 1.days())]
/// impl SendInvoices {
///     fn middleware(&self) -> InOrganization {
///         InOrganization
///             .delete_when_missing()
///             .release_when_suspended(10.minutes())
///     }
///     # async fn handle(self) {}
/// }
/// ```
///
/// With [`row_level_security`](crate::OrganizationServiceProvider::row_level_security), the
/// attempt runs in a transaction that sets the organization for PostgreSQL's policies, as a
/// request does, and rolls back when the job fails.
///
/// A job without it runs in no organization, and its scoped queries fail with
/// [`JobNotInOrganization`](Error::JobNotInOrganization).
#[derive(Clone, Copy, Debug, Default)]
pub struct InOrganization {
    delete_when_missing: bool,
    release_when_suspended: Option<ZonedDateTimeArithmetic>,
}

/// The middleware that fails the job for good when its organization or project is gone or
/// suspended; see [`InOrganization`](struct@InOrganization).
// A value of the same name, so `InOrganization` alone still compiles, as when it was a unit struct...
#[allow(non_upper_case_globals)]
pub const InOrganization: InOrganization = InOrganization {
    delete_when_missing: false,
    release_when_suspended: None,
};

impl InOrganization {
    /// Deletes the job, without failing it or running its `failed` hook, when its organization or
    /// project has been trashed or deleted since it was dispatched, as Laravel's
    /// `$deleteWhenMissingModels` does.
    ///
    /// ```no_run
    /// # use laravel_organization::InOrganization;
    /// fn middleware() -> InOrganization {
    ///     InOrganization.delete_when_missing()
    /// }
    /// ```
    #[must_use]
    pub const fn delete_when_missing(mut self) -> Self {
        self.delete_when_missing = true;
        self
    }

    /// Puts the job back on its queue, to run again after `delay`, while its organization is
    /// suspended, as `$this->release()` does. Each run counts toward the job's tries, as releases
    /// do in Laravel, so give the job a window with `retry_for`, or `tries`: a job of the default
    /// one try fails for good on the run after its release, and one still suspended after its
    /// last try fails.
    ///
    /// ```no_run
    /// # use laravel::queue::{Queueable, job};
    /// use laravel::time::ToSpan;
    /// use laravel_organization::InOrganization;
    /// # #[derive(Queueable)]
    /// # pub struct SendInvoices;
    ///
    /// #[job(retry_for = 1.days())] // released every 10 minutes, for up to a day
    /// impl SendInvoices {
    ///     fn middleware(&self) -> InOrganization {
    ///         InOrganization.release_when_suspended(10.minutes())
    ///     }
    ///     # async fn handle(self) {}
    /// }
    /// ```
    #[must_use]
    pub fn release_when_suspended(mut self, delay: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.release_when_suspended = Some(delay.into());
        self
    }
}

impl Middleware for InOrganization {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        let Some((organization, project)) = job_tenant() else {
            return next.run().await;
        };
        let (organization, project) = match reload(organization, project, true).await? {
            Ok(tenant) => tenant,
            Err(refused) => {
                match (&refused, self.release_when_suspended) {
                    (Error::TenantGone { .. }, _) if self.delete_when_missing => attempt.delete(),
                    (Error::Suspended { .. }, Some(delay)) => attempt.release(delay),
                    _ => attempt.fail(refused),
                }
                return Ok(());
            }
        };
        run_in(&organization, project.as_ref(), next.run()).await
    }
}

impl InOrganization {
    /// Runs `work` in the organization and project the job was dispatched in, on its database,
    /// as the middleware runs `handle`: for the job's `failed` hook, which the queue runs outside
    /// its middleware, as Laravel does. A trashed or suspended organization's job runs it too, as
    /// one may have failed for that; [`Organization::dispatched_in`] is the organization's key.
    ///
    /// ```no_run
    /// # use laravel::queue::{Queueable, job};
    /// # use laravel::model::model;
    /// use laravel_organization::prelude::*;
    /// # #[belongs_to_organization]
    /// # #[model]
    /// # pub struct Export { pub id: i64, pub organization_id: i64, pub failed: bool }
    /// # #[derive(Queueable)]
    /// # pub struct BuildExport { pub export_id: i64 }
    ///
    /// #[job]
    /// impl BuildExport {
    ///     fn middleware(&self) -> InOrganization {
    ///         InOrganization
    ///     }
    ///     # async fn handle(self) {}
    ///
    ///     async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
    ///         InOrganization::run(|| async {
    ///             let mut export = Export::scoped().find_or_fail(self.export_id).await?;
    ///             laravel::model::update!(export { failed: true }).await?;
    ///             Ok(())
    ///         })
    ///         .await
    ///     }
    /// }
    /// ```
    ///
    /// A job dispatched outside any organization runs `work` as it is.
    ///
    /// # Errors
    ///
    /// `work`'s errors, and [`TenantGone`](Error::TenantGone) when the organization or project
    /// has been deleted.
    pub async fn run<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
    where
        F: IntoFuture<Output = laravel::Result<T>>,
    {
        let Some((id, project)) = job_tenant() else {
            return work().await;
        };
        let (organization, project) = reload(id, project, false).await??;
        // Built inside, so its queries resolve their connection there, as `execute`'s work...
        run_in(
            &organization,
            project.as_ref(),
            Box::pin(async { work().await }),
        )
        .await
    }
}

/// The keys of the organization and project the job was dispatched in. A test's `app.job` inside
/// `execute`'s work made its payload in a fresh context, without them: it's the job of `execute`'s
/// organization.
fn job_tenant() -> Option<(i64, Option<i64>)> {
    current::dispatched_in().or_else(current::tenant_keys)
}

/// Runs a job's `work` in `organization` and `project`, on its connection, in its span, and with
/// row-level security set when the application turned it on.
async fn run_in<T>(
    organization: &Organization,
    project: Option<&Project>,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let span = current::span(organization, project);
    let work = crate::scoping::isolation::within(organization, work).instrument(span);
    current::in_job(
        organization,
        project,
        crate::rls::within(organization.id, work),
    )
    .await
}

/// The organization and project as they are now, or why the job can't run in them: deleted, or,
/// with `refuse_closed`, trashed or suspended.
async fn reload(
    organization: i64,
    project: Option<i64>,
    refuse_closed: bool,
) -> laravel::Result<Result<(Organization, Option<Project>), Error>> {
    let gone = |level: &'static str, id: i64| Error::TenantGone { level, id };
    let Some(found) = central(|| {
        Organization::query()
            .filter(Organization::id.eq(organization))
            .first()
    })
    .await?
    else {
        return Ok(Err(gone("organization", organization)));
    };
    if refuse_closed && found.trashed() {
        return Ok(Err(gone("organization", organization)));
    }
    if refuse_closed && found.suspended() {
        return Ok(Err(Error::Suspended {
            organization: found.name,
        }));
    }
    let Some(id) = project else {
        return Ok(Ok((found, None)));
    };
    let project = central(|| found.projects().filter(Project::id.eq(id)).first()).await?;
    match project {
        Some(project) if !(refuse_closed && project.trashed()) => Ok(Ok((found, Some(project)))),
        _ => Ok(Err(gone("project", id))),
    }
}
