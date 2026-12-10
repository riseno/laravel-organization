use laravel::feature::{HasFeatures, ScopeKey};
use laravel::model::{BelongsTo, Changes, Draft, Hooks, model, update};
use laravel::time::Timestamp;
use serde::Deserialize;
use tracing::Instrument;

use crate::models::membership::Membership;
use crate::models::organization::{check_slug, unique_slug};
use crate::{
    Error, Organization, OrganizationConfig, ProjectRestored, ProjectTrashed, Tenant,
    belongs_to_organization, central, hooks, http::current,
};

/// The second level of the tenancy: a project of an organization, whose members it inherits.
///
/// Create one through its organization. The slug comes from the name, unique within the
/// organization, and the owner is the organization's unless the create names one:
///
/// ```no_run
/// use laravel::model::create;
/// use laravel_organization::Organization;
///
/// # async fn example(acme: Organization) -> laravel::Result<()> {
/// let website = create!(acme.projects() { name: "Website" }).await?;
/// assert_eq!(website.slug, "website");
/// # Ok(()) }
/// ```
///
/// A project belongs to its organization as a scoped model does: `Project::scoped()` reads the
/// current organization's projects, and `Project::all()` fails with
/// [`UnscopedQuery`](crate::Error::UnscopedQuery). It has [settings](crate::HasSettings) and
/// [feature flags](laravel::feature::HasFeatures) of its own, as an organization does.
#[belongs_to_organization(central)]
#[model(route_key = "slug", hooks)]
#[derive(Deserialize)]
pub struct Project {
    /// The project's key.
    pub id: i64,
    /// The organization it belongs to.
    pub organization_id: i64,
    /// The owner's user key, an owner in the project and the levels below it.
    pub owner_id: i64,
    /// The project's name.
    pub name: String,
    /// Unique within the organization, for URLs and the `X-Project` header: lowercase letters,
    /// digits and dashes.
    pub slug: String,
    /// The project's own settings, a JSON object.
    #[default]
    pub settings: serde_json::Value,
    /// When it was [trashed](Self::trash).
    pub deleted_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,

    /// Its organization: `project.organization()` queries it.
    #[belongs_to]
    pub organization: BelongsTo<Organization>,
}

impl Hooks for Project {
    async fn creating(project: &mut Draft<Self>) -> laravel::Result<()> {
        if !laravel::config().section::<OrganizationConfig>().projects {
            return Err(Error::ProjectsTurnedOff.into());
        }
        hooks::creating(project)?;
        let organization_id = *project
            .get(Self::organization_id)
            .expect("`hooks::creating` fills in the organization");

        let organization = central(|| Organization::find_or_fail(organization_id)).await?;
        check_limit(&organization).await?;
        if project.get(Self::owner_id).is_none() {
            project.set(Self::owner_id, organization.owner_id);
        }
        if let Some(slug) = project.get(Self::slug) {
            check_slug(slug)?;
        } else {
            let name = project.get(Self::name).cloned().unwrap_or_default();
            let slug = central(|| {
                unique_slug(&name, |slug| {
                    Self::query()
                        .filter(Self::organization_id.eq(organization_id) & Self::slug.eq(slug))
                })
            })
            .await?;
            project.set(Self::slug, slug);
        }
        // Again, last: what it checks lets through only the statement right after it, the insert...
        hooks::creating(project)
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes.has(Self::slug) {
            check_slug(&self.slug)?;
        }
        hooks::updating(self, changes).await
    }

    async fn deleting(&self) -> laravel::Result<()> {
        hooks::deleting(self).await?;
        central(|| {
            Membership::query()
                .filter(Membership::level.eq(Self::LEVEL) & Membership::tenant_id.eq(self.id))
                .delete()
        })
        .await?;
        // Again, last, for the delete...
        hooks::deleting(self).await
    }
}

impl Project {
    /// The project the request is for, which [`IdentifyOrganization`](crate::IdentifyOrganization)
    /// found from the route's `{project}` or the `X-Project` header, or that
    /// [`execute`](Self::execute) made current.
    ///
    /// ```no_run
    /// let website = laravel_organization::Project::current();
    /// ```
    #[must_use]
    pub fn current() -> Option<Self> {
        current::project()
    }

    /// Runs `work` with this project and its organization current, for `work` alone, as
    /// [`Organization::execute`] does.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    /// # use laravel::model::model;
    /// # #[belongs_to_project]
    /// # #[model]
    /// # pub struct Task { pub id: i64, pub project_id: i64 }
    ///
    /// # async fn example(website: Project) -> laravel::Result<()> {
    /// let tasks = website.execute(|| Task::scoped().get()).await??;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the project's organization can't be loaded.
    pub async fn execute<F: IntoFuture>(
        &self,
        work: impl FnOnce() -> F,
    ) -> laravel::Result<F::Output> {
        let organization = central(|| Organization::find_or_fail(self.organization_id)).await?;
        let work = crate::scoping::isolation::within(&organization, async { work().await });
        Ok(current::executing(&organization, Some(self), work)
            .instrument(current::span(&organization, Some(self)))
            .await)
    }

    /// Whether the project is trashed.
    ///
    /// ```no_run
    /// # fn example(website: laravel_organization::Project) {
    /// assert!(!website.trashed());
    /// # }
    /// ```
    #[must_use]
    pub fn trashed(&self) -> bool {
        self.deleted_at.is_some()
    }

    /// Soft deletes the project: it keeps its rows, but no request resolves to it until it's
    /// [restored](Self::restore).
    ///
    /// ```no_run
    /// # async fn example(mut website: laravel_organization::Project) -> laravel::Result<()> {
    /// website.trash().await?;
    /// # Ok(()) }
    /// ```
    pub async fn trash(&mut self) -> laravel::Result<()> {
        central(|| {
            update!(self {
                deleted_at: laravel::now()
            })
        })
        .await?;
        ProjectTrashed {
            project: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Brings back a [trashed](Self::trash) project, if the organization's plan has room for it.
    ///
    /// ```no_run
    /// # async fn example(mut website: laravel_organization::Project) -> laravel::Result<()> {
    /// website.restore().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`PlanLimitReached`](crate::Error::PlanLimitReached) when the plan's `projects` are taken.
    pub async fn restore(&mut self) -> laravel::Result<()> {
        if self.trashed() {
            check_limit(&central(|| Organization::find_or_fail(self.organization_id)).await?)
                .await?;
        }
        central(|| {
            update!(self {
                deleted_at: None::<Timestamp>
            })
        })
        .await?;
        ProjectRestored {
            project: self.clone(),
        }
        .dispatch()
        .await
    }
}

/// Its flags are kept as `Project|{id}`.
impl HasFeatures for Project {
    fn feature_key(&self) -> ScopeKey {
        ScopeKey::new("Project", self.id)
    }
}

/// Refuses a project more than the organization's plan allows, counting those not trashed.
// ponytail: checked before the insert, so two creates at once can both take the last one; a
// per-organization lock around the create if that matters.
async fn check_limit(organization: &Organization) -> laravel::Result<()> {
    let plan = organization.plan().await?;
    if plan.limit("projects").is_none() {
        return Ok(());
    }
    let projects = central(|| {
        Project::query()
            .filter(Project::organization_id.eq(organization.id) & Project::deleted_at.is_null())
            .count()
    })
    .await?;
    plan.authorize("projects", projects + 1)
}

impl Tenant for Project {
    const LEVEL: &'static str = "project";

    fn organization_id(&self) -> i64 {
        self.organization_id
    }

    fn owner_id(&self) -> i64 {
        self.owner_id
    }

    fn parents(&self) -> Vec<(&'static str, i64)> {
        vec![(Organization::LEVEL, self.organization_id)]
    }
}
