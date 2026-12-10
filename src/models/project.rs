use std::hash::{BuildHasher, RandomState};

use laravel::feature::{HasFeatures, ScopeKey};
use laravel::model::{BelongsTo, Changes, Draft, Hooks, model, update};
use laravel::time::Timestamp;
use serde::Deserialize;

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
    /// Its place among the projects its organization's plan allows, unique in the organization,
    /// so the database refuses a project past the limit even when two servers create one at once.
    /// `None` while trashed, or while the plan doesn't limit projects.
    #[serde(skip)]
    pub plan_slot: Option<i64>,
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
        project.set(Self::plan_slot, place(&organization).await?);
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
        hooks::updating(self, changes).await?;
        if changes.has(Self::deleted_at) {
            // Trashed, it frees its place in the plan; brought back, it takes one again...
            self.plan_slot = None;
            if !self.trashed() {
                let organization =
                    central(|| Organization::find_or_fail(self.organization_id)).await?;
                self.plan_slot = place(&organization).await?;
                // Again, last, for the update...
                hooks::updating(self, changes).await?;
            }
        }
        Ok(())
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
    /// [`Organization::execute`] does, with the same shape:
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    /// # use laravel::model::model;
    /// # #[belongs_to_project]
    /// # #[model]
    /// # pub struct Task { pub id: i64, pub project_id: i64 }
    ///
    /// # async fn example(website: Project) -> laravel::Result<()> {
    /// let tasks = website.execute(|| Task::scoped().get()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// `work`'s errors, and the database's when the project's organization can't be loaded.
    pub async fn execute<T, F>(&self, work: impl FnOnce() -> F) -> laravel::Result<T>
    where
        F: IntoFuture<Output = laravel::Result<T>>,
    {
        let organization = central(|| Organization::find_or_fail(self.organization_id)).await?;
        current::execute(&organization, Some(self), Box::pin(async { work().await })).await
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
    /// [`PlanLimitReached`](crate::Error::PlanLimitReached) when the plan's `projects` are taken,
    /// by then: a restore that loses the race for the last place to another server looks again.
    pub async fn restore(&mut self) -> laravel::Result<()> {
        let (id, organization_id) = (self.id, self.organization_id);
        let row =
            || Self::query().filter(Self::organization_id.eq(organization_id) & Self::id.eq(id));
        let mut attempts = 0;
        while self.trashed() {
            // In a transaction, a savepoint inside a request's, so PostgreSQL's refusal doesn't end
            // that one; its first write locks the row, since SQLite takes its lock only for a
            // write. The `updating` hook takes the place...
            let restored = central(|| {
                laravel::db::transaction(async |_| {
                    update!(row() { updated_at: laravel::now() }).await?;
                    update!(self {
                        deleted_at: None::<Timestamp>
                    })
                    .await
                })
            })
            .await;
            match restored {
                // Another server took that place first: look again, a few times...
                Err(lost) if laravel::db::is_unique_violation(&lost) && attempts < 5 => {
                    attempts += 1;
                }
                restored => restored?,
            }
        }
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

/// The place a project takes among those the organization's plan allows, or `None` when the plan
/// doesn't limit projects. Refuses a project more than the plan allows, counting those not
/// trashed, with a place or without one, as those from before the place column or from before
/// the plan had a limit are.
async fn place(organization: &Organization) -> laravel::Result<Option<i64>> {
    let plan = organization.plan().await?;
    let Some(allowed) = plan.limit("projects") else {
        return Ok(None);
    };
    let places = central(|| {
        Project::query()
            .filter(Project::organization_id.eq(organization.id) & Project::deleted_at.is_null())
            .pluck(Project::plan_slot)
    })
    .await?;
    plan.authorize("projects", places.len() as u64 + 1)?;
    let pick = RandomState::new().hash_one(organization.id);
    Ok(Some(free_place(allowed, &places, pick)))
}

/// One of the lowest free places, as many as the plan has left once the projects in `places`
/// count, chosen by `pick` so creates at once rarely choose the same. Every server that reads the
/// same projects chooses among the same places, so however many create at once, the unique index
/// lets through no more than the plan has left.
fn free_place(allowed: u64, places: &[Option<i64>], pick: u64) -> i64 {
    let left = allowed - places.len() as u64;
    let mut taken: Vec<i64> = places.iter().flatten().copied().collect();
    taken.sort_unstable();
    // Choosing among fewer keeps the limit too, and the place within `i64`...
    let mut place = (pick % left.min(u32::MAX.into())) as i64 + 1;
    for slot in taken {
        if slot <= place {
            place += 1;
        }
    }
    place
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_takes_one_of_the_lowest_places_the_plan_has_left() {
        let free = |allowed, places: &[Option<i64>]| {
            let mut free: Vec<i64> = (0..10)
                .map(|pick| free_place(allowed, places, pick))
                .collect();
            free.sort_unstable();
            free.dedup();
            free
        };
        assert_eq!(free(5, &[Some(2), Some(3)]), [1, 4, 5]);
        // A project without a place counts, so one place is left, the lowest...
        assert_eq!(free(3, &[None, Some(1)]), [2]);
        // ...and so does one whose place is past a smaller plan's limit...
        assert_eq!(free(2, &[Some(5)]), [1]);
        // A plan with more places than `i64` has still gives one...
        assert_eq!(free(u64::MAX, &[Some(1)]).len(), 10);
    }
}
