use laravel::db::Value;
use laravel::model::Column;
use laravel::validation::{DatabaseRules, Exists, Field, Rule, RuleError, Unique, ValidationRule};
use serde::de::DeserializeOwned;

use crate::BelongsToTenant;
use crate::models::organization::check_slug;

/// The `unique` and `exists` rules within the current tenant, for a scoped model's column, as
/// the framework's [`DatabaseRules`] gives them for any table. The prelude imports it:
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel::validation::{Rule, Rules, ValidatesRequest};
/// use laravel_organization::prelude::*;
/// # use laravel::model::model;
/// # #[belongs_to_organization]
/// # #[model]
/// # pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String, pub customer_id: i64 }
/// # #[belongs_to_organization]
/// # #[model]
/// # pub struct Customer { pub id: i64, pub organization_id: i64 }
///
/// #[laravel::input]
/// pub struct UpdateInvoice {
///     number: String,
///     customer_id: i64,
/// }
///
/// impl ValidatesRequest for UpdateInvoice {
///     async fn authorize(request: &Request) -> laravel::Result<bool> {
///         request.authenticated().await
///     }
///
///     // PUT /invoices/{invoice}
///     async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
///         let invoice = request.route("invoice").and_then(|id| id.parse::<i64>().ok());
///         Ok(rules
///             .field("number", [Rule::unique_in_organization(Invoice::number).ignore(invoice)])
///             .field("customer_id", [Rule::exists_in_organization(Customer::id)]))
///     }
/// }
/// ```
///
/// In a `#[validate(..)]` attribute, give the framework's rules the model's
/// [`tenant_scope`](BelongsToTenant::tenant_scope) as their filter:
///
/// ```no_run
/// use laravel_organization::prelude::*;
/// # use laravel::model::model;
/// # #[belongs_to_organization]
/// # #[model]
/// # pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String }
///
/// #[laravel::input]
/// #[validate(authenticated)]
/// pub struct StoreInvoice {
///     #[validate(required, unique(Invoice::number, filter = Invoice::tenant_scope()))]
///     number: String,
/// }
/// ```
///
/// The rules read the current tenant's rows: the current project's for a
/// [`#[belongs_to_project]`](crate::belongs_to_project) model. With no tenant current, they fail
/// with [`Error::NoCurrentOrganization`](crate::Error::NoCurrentOrganization), and a plain
/// `unique` or `exists` of a scoped table fails with
/// [`Error::UnscopedQuery`](crate::Error::UnscopedQuery), as any unscoped query does.
pub trait OrganizationRules {
    /// Requires a value that no row of the current tenant has in `column`, such as an invoice
    /// number another organization may use too. It's the framework's [`Unique`] builder, so
    /// `ignore` and `filter` work on it.
    ///
    /// ```no_run
    /// use laravel::validation::{Rule, Rules};
    /// use laravel_organization::OrganizationRules;
    /// # use laravel::model::model;
    /// # #[laravel_organization::belongs_to_organization]
    /// # #[model]
    /// # pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String }
    ///
    /// let rules = Rules::new().field("number", [Rule::unique_in_organization(Invoice::number)]);
    /// ```
    #[track_caller]
    fn unique_in_organization<M, C>(column: Column<M, C>) -> Unique
    where
        M: BelongsToTenant,
        C: DeserializeOwned + Into<Value<'static>>;

    /// Requires a value that a row of the current tenant has in `column`, such as the key of one
    /// of its customers. It's the framework's [`Exists`] builder, so `filter` works on it.
    ///
    /// ```no_run
    /// use laravel::validation::{Rule, Rules};
    /// use laravel_organization::OrganizationRules;
    /// # use laravel::model::model;
    /// # #[laravel_organization::belongs_to_organization]
    /// # #[model]
    /// # pub struct Customer { pub id: i64, pub organization_id: i64 }
    ///
    /// let rules = Rules::new().field("customer_id", [Rule::exists_in_organization(Customer::id)]);
    /// ```
    #[track_caller]
    fn exists_in_organization<M, C>(column: Column<M, C>) -> Exists
    where
        M: BelongsToTenant,
        C: DeserializeOwned + Into<Value<'static>>;
}

impl OrganizationRules for Rule {
    #[track_caller]
    fn unique_in_organization<M, C>(column: Column<M, C>) -> Unique
    where
        M: BelongsToTenant,
        C: DeserializeOwned + Into<Value<'static>>,
    {
        Self::unique(column).filter(M::tenant_scope())
    }

    #[track_caller]
    fn exists_in_organization<M, C>(column: Column<M, C>) -> Exists
    where
        M: BelongsToTenant,
        C: DeserializeOwned + Into<Value<'static>>,
    {
        Self::exists(column).filter(M::tenant_scope())
    }
}

/// The rule an organization's or a project's slug follows: lowercase letters, digits and dashes,
/// as `acme-inc`, since it goes in URLs, subdomains and database names. Creating one with another
/// fails with [`Error::InvalidSlug`](crate::Error::InvalidSlug); this rule refuses it on the form
/// first. Add `unique` for a slug that must be free:
///
/// ```no_run
/// use laravel_organization::{Organization, OrganizationSlug};
///
/// #[laravel::input]
/// #[validate(authenticated)]
/// pub struct StoreOrganization {
///     #[validate(required, max_length(255))]
///     name: String,
///     #[validate(required, OrganizationSlug, unique(Organization::slug))]
///     slug: String,
/// }
/// ```
///
/// With [`Rules`](laravel::validation::Rules), it's `Rule::custom(OrganizationSlug)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OrganizationSlug;

impl ValidationRule for OrganizationSlug {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(slug) if check_slug(slug).is_ok() => Ok(()),
            _ => Err(field.reject(
                "The :attribute field must be lowercase letters, digits and dashes, as acme-inc.",
            )),
        }
    }
}
