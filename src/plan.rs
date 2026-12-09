use crate::Organization;

/// How many members each organization's plan allows, which invitations and
/// [`add_member`](crate::Tenant::add_member) check. Plans, limits and billing come in a later
/// version; until then, the default allows any number.
///
/// ```no_run
/// use laravel_organization::{Organization, PlanProvider, async_trait};
///
/// struct Plans;
///
/// #[async_trait]
/// impl PlanProvider for Plans {
///     async fn seats(&self, organization: &Organization) -> laravel::Result<Option<u64>> {
///         Ok(if organization.personal { Some(1) } else { Some(25) })
///     }
/// }
/// ```
///
/// Register it with [`OrganizationServiceProvider::plans`](crate::OrganizationServiceProvider::plans).
#[async_trait::async_trait]
pub trait PlanProvider: Send + Sync + 'static {
    /// How many members `organization` may have, counting its owner, or `None` for no limit.
    async fn seats(&self, organization: &Organization) -> laravel::Result<Option<u64>> {
        let _ = organization;
        Ok(None)
    }
}

/// The default [`PlanProvider`], which allows any number of members.
///
/// ```
/// let plans = laravel_organization::Unlimited;
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Unlimited;

impl PlanProvider for Unlimited {}
