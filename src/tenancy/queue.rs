use laravel::queue::{Attempt, Middleware, Next};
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
/// A job without it runs in no organization, and its scoped queries fail with
/// [`JobNotInOrganization`](Error::JobNotInOrganization).
#[derive(Clone, Copy, Debug, Default)]
pub struct InOrganization;

impl Middleware for InOrganization {
    async fn handle(self, attempt: &Attempt, next: Next) -> laravel::Result<()> {
        let Some((organization, project)) = current::dispatched_in() else {
            return next.run().await;
        };
        let (organization, project) = match reload(organization, project).await? {
            Ok(tenant) => tenant,
            Err(gone) => {
                attempt.fail(gone);
                return Ok(());
            }
        };
        // The job's context is its own, so the tenant is current for all of it, as a request's...
        current::set_organization(Some(&organization));
        current::set_project(project.as_ref());
        let span = current::span(&organization, project.as_ref());
        crate::scoping::isolation::within(&organization, next.run())
            .instrument(span)
            .await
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
