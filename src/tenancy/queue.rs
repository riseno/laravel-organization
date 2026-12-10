use laravel::queue::{Attempt, Middleware, Next};
use laravel::time::ZonedDateTimeArithmetic;
use tracing::Instrument;

use crate::{Error, Organization, Project, central, http::current, service_provider};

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
        let Some((organization, project)) = current::dispatched_in() else {
            return next.run().await;
        };
        let (organization, project) = match reload(organization, project).await? {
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
        // The job's context is its own, so the tenant is current for all of it, as a request's...
        current::set_organization(Some(&organization));
        current::set_project(project.as_ref());
        let span = current::span(&organization, project.as_ref());
        let work = crate::scoping::isolation::within(&organization, next.run()).instrument(span);
        if service_provider::tenancy().await?.rls {
            return crate::rls::within(organization.id, work).await;
        }
        work.await
    }
}

/// The organization and project as they are now, or why the job can't run in them.
async fn reload(
    organization: i64,
    project: Option<i64>,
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
    if found.trashed() {
        return Ok(Err(gone("organization", organization)));
    }
    if found.suspended() {
        return Ok(Err(Error::Suspended {
            organization: found.name,
        }));
    }
    let Some(id) = project else {
        return Ok(Ok((found, None)));
    };
    let project = central(|| found.projects().filter(Project::id.eq(id)).first()).await?;
    match project {
        Some(project) if !project.trashed() => Ok(Ok((found, Some(project)))),
        _ => Ok(Err(gone("project", id))),
    }
}
