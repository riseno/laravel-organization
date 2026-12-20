use std::hash::{BuildHasher, RandomState};

use laravel::db::{self, col, values};
use laravel::feature::{HasFeatures, ScopeKey};
use laravel::model::{BelongsTo, Changes, Draft, Hooks, model, update};
use laravel::time::{Timestamp, ToSpan, ZonedDateTime};
use serde::Deserialize;

use crate::models::membership::Membership;
use crate::models::organization::{check_slug, unique_slug};
use crate::{
    BelongsToTenant, Error, Organization, OrganizationConfig, ProjectRestored, ProjectTrashed,
    Tenant, belongs_to_organization, central, hooks, http::current,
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
/// current organization's projects that aren't [trashed](Self::trash), as Laravel's soft deletes
/// do, [`with_trashed`](Self::with_trashed) and [`only_trashed`](Self::only_trashed) the others,
/// and `Project::all()` fails with [`UnscopedQuery`](crate::Error::UnscopedQuery). It has
/// [settings](crate::HasSettings) and [feature flags](laravel::feature::HasFeatures) of its own,
/// as an organization does.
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
        if organization.trashed() {
            return Err(Error::OrganizationNotFound(organization.slug).into());
        }
        if organization.suspended() {
            return Err(Error::Suspended {
                organization: organization.name,
            }
            .into());
        }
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
        // The claim last, so a failure before it leaves no place claimed...
        project.set(Self::plan_slot, place(&organization).await?);
        // Again, last: what it checks lets through only the statement right after it, the insert...
        hooks::creating(project)
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        if changes.has(Self::slug) {
            check_slug(&self.slug)?;
        }
        hooks::updating(self, changes).await?;
        if changes.has(Self::deleted_at) {
            // Trashed, it frees its place in the plan; brought back, it claims one again...
            if let Some(place) = self.plan_slot.take() {
                free(self.organization_id, place).await?;
            }
            if !self.trashed() {
                let organization =
                    central(|| Organization::find_or_fail(self.organization_id)).await?;
                self.plan_slot = place(&organization).await?;
            }
            // Again, last, for the update...
            hooks::updating(self, changes).await?;
        }
        Ok(())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        hooks::deleting(self).await?;
        central(|| {
            Membership::query()
                .filter(
                    Membership::organization_id.eq(self.organization_id)
                        & Membership::level.eq(Self::LEVEL)
                        & Membership::tenant_id.eq(self.id),
                )
                .delete()
        })
        .await?;
        if let Some(place) = self.plan_slot {
            free(self.organization_id, place).await?;
        }
        // Again, last, for the delete...
        hooks::deleting(self).await
    }
}

impl Project {
    /// The project the request is for, which [`IdentifyOrganization`](struct@crate::IdentifyOrganization)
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

    /// The current organization's projects, trashed ones too, as Laravel's `withTrashed()`:
    /// [`scoped()`](crate::BelongsToTenant::scoped) leaves those out.
    ///
    /// ```no_run
    /// use laravel_organization::Project;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let every = Project::with_trashed().get().await?;
    /// # Ok(()) }
    /// ```
    pub fn with_trashed() -> laravel::db::Builder<Self> {
        Self::__query().filter(Self::tenant_scope())
    }

    /// The current organization's trashed projects, as Laravel's `onlyTrashed()`, such as for a
    /// page that restores them:
    ///
    /// ```no_run
    /// use laravel_organization::Project;
    ///
    /// # async fn example(id: i64) -> laravel::Result<()> {
    /// let mut docs = Project::only_trashed().find_or_fail(id).await?;
    /// docs.restore().await?;
    /// # Ok(()) }
    /// ```
    pub fn only_trashed() -> laravel::db::Builder<Self> {
        Self::with_trashed().filter(Self::deleted_at.is_not_null())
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
        if self.trashed() {
            let (id, organization_id) = (self.id, self.organization_id);
            let row = || {
                Self::query().filter(Self::organization_id.eq(organization_id) & Self::id.eq(id))
            };
            // Its first write locks the row, so a restore of it at once on another server waits
            // for this one. The `updating` hook claims the place...
            central(|| {
                laravel::db::transaction(async |_| {
                    update!(row() { updated_at: laravel::now() }).await?;
                    update!(self {
                        deleted_at: None::<Timestamp>
                    })
                    .await
                })
            })
            .await?;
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

/// The claims on the places of the organizations' plans, one row each.
const SLOTS: &str = "project_plan_slots";

/// How long a claim waits for its project's write: one older that no project holds was left by a
/// create whose insert failed after its hook, and another create or restore may take it.
// ponytail: the servers' clocks; ones more than this apart could claim one place twice, and the
// unique `(organization_id, plan_slot)` refuses the second project. Upgrade: the database's clock.
const CLAIM_LASTS: i64 = 1;

/// The place a project takes among those the organization's plan allows, or `None` when the plan
/// doesn't limit projects. Refuses a project more than the plan allows, counting those not
/// trashed, with a place or without one, as those from before the place column or from before
/// the plan had a limit are, and the places other creates and restores have claimed meanwhile.
///
/// The place is claimed before the project's own write, which the package can't wrap: a claim
/// another server took first counts, and the next pick leaves it out, until one is claimed or
/// none is left. So a create that loses the race for the last place fails with
/// `PlanLimitReached`, and nothing fails at the database, which would end a transaction around
/// it, a request's with row-level security.
async fn place(organization: &Organization) -> laravel::Result<Option<i64>> {
    let plan = organization.plan().await?;
    let Some(allowed) = plan.limit("projects") else {
        return Ok(None);
    };
    let mut lost = Vec::new();
    loop {
        let now = laravel::now();
        let stale = now.checked_sub(CLAIM_LASTS.minutes())?;
        let mut places = held(organization.id, &stale).await?;
        places.extend(lost.iter().copied().map(Some));
        // A project and its claim hold one place, which counts once...
        places.sort_unstable();
        places.dedup_by(|place, other| place.is_some() && place == other);
        plan.authorize("projects", places.len() as u64 + 1)?;
        let pick = RandomState::new().hash_one(organization.id);
        let place = free_place(allowed, &places, pick);
        if claim(organization.id, place, &now, &stale).await? {
            return Ok(Some(place));
        }
        lost.push(place);
    }
}

/// The places of the organization's projects not trashed, `None` for one without a place, and
/// those claimed since `stale`, in one read, so a project and its claim are seen together.
async fn held(organization: i64, stale: &ZonedDateTime) -> laravel::Result<Vec<Option<i64>>> {
    let rows = central(|| {
        let projects = db::table("projects")
            .filter(col("organization_id").eq(organization) & col("deleted_at").is_null())
            .select(["plan_slot"]);
        let claimed = db::table(SLOTS)
            .filter(col("organization_id").eq(organization) & col("claimed_at").gt(stale))
            .select(["slot"]);
        db::union_all([projects, claimed]).get::<(Option<i64>,)>()
    })
    .await?;
    Ok(rows.into_iter().map(|(place,)| place).collect())
}

/// Claims `place` in the organization's plan: a new claim, or one from before `stale` that no
/// project holds. Never fails at the database when another server has it, so a transaction
/// around it goes on.
async fn claim(
    organization: i64,
    place: i64,
    now: &ZonedDateTime,
    stale: &ZonedDateTime,
) -> laravel::Result<bool> {
    // Two keys and a timestamp, none of them NULL or a string, so `insert_or_ignore` skips only a
    // duplicate on every driver.
    let claim = values! { organization_id: organization, slot: place, claimed_at: now };
    if central(|| db::table(SLOTS).insert_or_ignore(claim)).await? == 1 {
        return Ok(true);
    }
    // A plain read first, so only a stale claim is written to: creates at once that all write to
    // a fresh one deadlock on MySQL...
    let stale_claim = central(|| {
        slot(organization, place)
            .filter(col("claimed_at").le(stale))
            .exists()
    })
    .await?;
    if !stale_claim {
        return Ok(false);
    }
    let taken_over = central(|| {
        let project = db::table("projects").filter(
            col("organization_id").eq(organization)
                & col("plan_slot").eq(place)
                & col("deleted_at").is_null(),
        );
        slot(organization, place)
            .filter(col("claimed_at").le(stale) & !db::exists(project))
            .update(values! { claimed_at: now })
    })
    .await?;
    Ok(taken_over == 1)
}

/// Frees the claim on `place` of a project trashed or deleted.
async fn free(organization: i64, place: i64) -> laravel::Result<()> {
    central(|| slot(organization, place).delete())
        .await
        .map(drop)
}

/// The claim on `place` in the organization's plan.
fn slot(organization: i64, place: i64) -> db::Builder {
    db::table(SLOTS).filter(col("organization_id").eq(organization) & col("slot").eq(place))
}

/// One of the lowest free places, as many as the plan has left once the projects in `places`
/// count, chosen by `pick` so creates at once rarely choose the same. Every server that reads the
/// same projects chooses among the same places, so however many create at once, the claims, one
/// per place, let through no more than the plan has left.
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
