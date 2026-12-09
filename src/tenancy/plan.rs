use std::collections::BTreeMap;

use crate::{Error, Organization};

/// What an organization may have: seats, and named limits such as `projects`.
///
/// ```
/// use laravel_organization::Plan;
///
/// let free = Plan::new("free").seats(3).max("projects", 1);
///
/// assert_eq!(free.limit("projects"), Some(1));
/// assert!(free.allows("projects", 1));
/// assert!(!free.allows("projects", 2));
/// assert_eq!(free.limit("invoices"), None); // no limit
/// ```
///
/// The package checks `seats` when members join and `projects` when projects are created or
/// restored. Check your own limits with [`authorize`](Self::authorize).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The plan's name, as `free` or `pro`.
    pub name: String,
    limits: BTreeMap<String, u64>,
}

impl Plan {
    /// A plan with no limits yet.
    ///
    /// ```
    /// let pro = laravel_organization::Plan::new("pro");
    /// ```
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            limits: BTreeMap::new(),
        }
    }

    /// No limits at all, which [`Unlimited`] gives every organization.
    ///
    /// ```
    /// assert!(laravel_organization::Plan::unlimited().allows("seats", 1_000));
    /// ```
    #[must_use]
    pub fn unlimited() -> Self {
        Self::new("unlimited")
    }

    /// How many members the plan allows, counting the owner: the `seats` limit.
    ///
    /// ```
    /// let free = laravel_organization::Plan::new("free").seats(3);
    /// assert_eq!(free.limit("seats"), Some(3));
    /// ```
    #[must_use]
    pub fn seats(self, seats: u64) -> Self {
        self.max("seats", seats)
    }

    /// At most `allowed` of `limit`, such as `projects`.
    ///
    /// ```
    /// let free = laravel_organization::Plan::new("free").max("projects", 1);
    /// ```
    #[must_use]
    pub fn max(mut self, limit: impl Into<String>, allowed: u64) -> Self {
        self.limits.insert(limit.into(), allowed);
        self
    }

    /// How many of `limit` the plan allows, or `None` for no limit.
    ///
    /// ```
    /// let free = laravel_organization::Plan::new("free").max("projects", 1);
    /// assert_eq!(free.limit("projects"), Some(1));
    /// ```
    #[must_use]
    pub fn limit(&self, limit: &str) -> Option<u64> {
        self.limits.get(limit).copied()
    }

    /// Whether the plan allows having `count` of `limit`.
    ///
    /// ```
    /// let free = laravel_organization::Plan::new("free").max("projects", 1);
    /// assert!(!free.allows("projects", 2));
    /// ```
    #[must_use]
    pub fn allows(&self, limit: &str, count: u64) -> bool {
        self.limit(limit).is_none_or(|allowed| count <= allowed)
    }

    /// Fails unless the plan allows having `count` of `limit`, as a `Gate::authorize` does, for
    /// a limit of your own:
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization, invoices: u64) -> laravel::Result<()> {
    /// acme.plan().await?.authorize("invoices", invoices + 1)?;
    /// // Create the invoice...
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::PlanLimitReached`], a `403` that names the limit and how to raise it.
    pub fn authorize(&self, limit: &str, count: u64) -> laravel::Result<()> {
        match self.limit(limit) {
            Some(allowed) if count > allowed => Err(Error::PlanLimitReached {
                plan: self.name.clone(),
                limit: limit.to_owned(),
                allowed,
            }
            .into()),
            _ => Ok(()),
        }
    }
}

/// Where each organization's [`Plan`] comes from, which joins and project creates check.
///
/// A list of plans is one: an organization's plan is the one its `plan` setting names, else the
/// first.
///
/// ```no_run
/// use laravel_organization::{OrganizationServiceProvider, Plan};
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_organization::HasOrganizations for User {}
///
/// let provider = OrganizationServiceProvider::<User>::new().plans([
///     Plan::new("free").seats(3).max("projects", 1),
///     Plan::new("pro").seats(25).max("projects", 20),
/// ]);
/// ```
///
/// Implement it to read plans from elsewhere, such as your billing tables:
///
/// ```no_run
/// use laravel_organization::{Organization, Plan, PlanProvider, async_trait};
///
/// struct Billing;
///
/// #[async_trait]
/// impl PlanProvider for Billing {
///     async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> {
///         Ok(if organization.personal {
///             Plan::new("personal").seats(1)
///         } else {
///             Plan::new("team").seats(25).max("projects", 50)
///         })
///     }
/// }
/// ```
///
/// Register it with [`OrganizationServiceProvider::plans`](crate::OrganizationServiceProvider::plans).
#[async_trait::async_trait]
pub trait PlanProvider: Send + Sync + 'static {
    /// The organization's plan.
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan>;
}

/// The default [`PlanProvider`]: [`Plan::unlimited`] for every organization.
///
/// ```
/// let plans = laravel_organization::Unlimited;
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Unlimited;

#[async_trait::async_trait]
impl PlanProvider for Unlimited {
    async fn plan(&self, _organization: &Organization) -> laravel::Result<Plan> {
        Ok(Plan::unlimited())
    }
}

#[async_trait::async_trait]
impl PlanProvider for Vec<Plan> {
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> {
        named(self, organization)
    }
}

#[async_trait::async_trait]
impl<const N: usize> PlanProvider for [Plan; N] {
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> {
        named(self, organization)
    }
}

/// The plan the organization's `plan` setting names, else the first.
fn named(plans: &[Plan], organization: &Organization) -> laravel::Result<Plan> {
    let name = organization.settings.get("plan").map(|plan| {
        plan.as_str()
            .map_or_else(|| plan.to_string(), str::to_owned)
    });
    let plan = match &name {
        Some(name) => plans.iter().find(|plan| plan.name == *name),
        None => plans.first(),
    };
    plan.cloned().ok_or_else(|| {
        Error::UnknownPlan {
            plan: name.unwrap_or_default(),
            plans: plans
                .iter()
                .map(|plan| plan.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        }
        .into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_allows_up_to_each_limit() {
        let free = Plan::new("free").seats(3).max("projects", 1);
        assert!(free.allows("seats", 3));
        assert!(!free.allows("seats", 4));
        assert!(free.allows("invoices", u64::MAX));
        assert!(free.authorize("projects", 1).is_ok());
        let failure = free.authorize("projects", 2).unwrap_err();
        assert_eq!(
            failure.downcast_ref::<Error>(),
            Some(&Error::PlanLimitReached {
                plan: "free".into(),
                limit: "projects".into(),
                allowed: 1
            })
        );
        assert_eq!(failure.status().as_u16(), 403);
    }
}
