use crate::Organization;

/// How organizations' data is kept apart.
///
/// [`SharedDatabase`], the only mode so far, keeps every organization in the same tables and
/// scopes their rows by `organization_id`. A database for each organization comes in a later
/// version through this trait: the connection each organization's queries run on, and no row
/// scoping.
///
/// ```
/// use laravel_organization::{Isolation, Organization, SharedDatabase};
///
/// fn connection_of(isolation: &dyn Isolation, acme: &Organization) -> Option<String> {
///     isolation.connection(acme)
/// }
/// ```
pub trait Isolation: Send + Sync + 'static {
    /// The connection the organization's queries run on, or `None` for the default connection.
    ///
    /// ```
    /// # use laravel_organization::{Isolation, Organization, SharedDatabase};
    /// # fn example(acme: &Organization) {
    /// assert_eq!(SharedDatabase.connection(acme), None);
    /// # }
    /// ```
    fn connection(&self, organization: &Organization) -> Option<String>;

    /// Whether scoped models' queries must name their tenant, as in a shared database.
    ///
    /// ```
    /// use laravel_organization::{Isolation, SharedDatabase};
    ///
    /// assert!(SharedDatabase.scopes_rows());
    /// ```
    fn scopes_rows(&self) -> bool;
}

/// Every organization in the same database and tables, with scoped models' rows filtered by
/// their `organization_id` or `project_id`.
///
/// ```
/// use laravel_organization::{Isolation, SharedDatabase};
///
/// assert!(SharedDatabase.scopes_rows());
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedDatabase;

impl Isolation for SharedDatabase {
    fn connection(&self, _organization: &Organization) -> Option<String> {
        None
    }

    fn scopes_rows(&self) -> bool {
        true
    }
}

/// Runs `future` on the organization's connection.
pub(crate) async fn within<F: Future>(organization: &Organization, future: F) -> F::Output {
    let connection = match laravel::resolve::<crate::service_provider::Tenancy>().await {
        Ok(tenancy) => tenancy.isolation.connection(organization),
        Err(_) => None,
    };
    match connection {
        Some(name) => laravel::db::using_connection(name, future).await,
        None => future.await,
    }
}
