//! SaaS accounts and tenancy for Laravel Rust: organizations, their projects, members with
//! roles, invitations, the current tenant, and models scoped to it.
//!
//! Register [`OrganizationServiceProvider`] with your user type, implement [`HasOrganizations`]
//! for it, and run `migrate`. An [`Organization`] has an owner, members with a [`Role`], and
//! [`Project`]s, which inherit its members' roles unless a project overrides one. Members join
//! through [`Organization::invite`], an [`invite_link`](Organization::invite_link), or
//! [`add_member`](Tenant::add_member).
//!
//! [`IdentifyOrganization`](struct@IdentifyOrganization) makes the request's organization
//! current, from its domain, subdomain, path, header or session, and [`Organization::current`]
//! returns it. Models marked [`#[belongs_to_organization]`](belongs_to_organization) or
//! [`#[belongs_to_project]`](belongs_to_project) read the current tenant's rows through
//! [`scoped`](BelongsToTenant::scoped), and their creates fill it in. A query that forgets the
//! scope, such as `Invoice::all()`, fails with [`Error::UnscopedQuery`] rather than return
//! another organization's rows, and no tenant at all fails with
//! [`Error::NoCurrentOrganization`].
//!
//! Around them: [validation rules](OrganizationRules) within the tenant, [settings](HasSettings)
//! and feature flags, [plans](Plan) with seats and limits, [suspension, purging and
//! export](Organization::suspend), the [cache](cache()), [files](storage()) and
//! [broadcast channels](OrganizationChannels) of an organization, [impersonation](Impersonate)
//! with an [audit log](Audit), [custom domains](Domain) and [joining by email
//! domain](Organization::auto_join), PostgreSQL [row-level security](rls), and a
//! [database for each organization](DatabasePerOrganization).
//!
//! ```no_run
//! use laravel::model::{create, model};
//! use laravel_organization::prelude::*;
//!
//! #[belongs_to_organization]
//! #[model]
//! pub struct Invoice {
//!     pub id: i64,
//!     pub organization_id: i64,
//!     pub number: String,
//! }
//!
//! # async fn example(owner_id: i64) -> laravel::Result<()> {
//! let acme = create!(Organization { name: "Acme", owner_id }).await?;
//!
//! acme.execute(|| async {
//!     create!(Invoice { number: "1001" }).await?;
//!     let invoices = Invoice::scoped().get().await?;
//!     assert_eq!(invoices.len(), 1);
//!     Ok(())
//! })
//! .await?;
//! # Ok(()) }
//! ```
//!
//! # Features
//!
//! | Feature | Enables |
//! | --- | --- |
//! | `database` (default) | Everything: organizations live in the database. The application enables a driver, such as `laravel-rust`'s `database-postgres` |
//! | `inertia` | The current organization and project as Inertia shared props |

#![warn(missing_docs)]

extern crate self as laravel_organization;

#[cfg(not(feature = "database"))]
compile_error!(
    "laravel-organization keeps organizations in the database: keep its default `database` feature"
);

mod config;
mod console;
mod error;
mod events;
mod http;
mod models;
mod policies;
mod role;
mod scoping;
mod service_provider;
mod tenancy;
mod user;

pub use scoping::{hooks, rls};

/// Custom domains' DNS lookups, and the fake that tests look them up in.
pub mod dns {
    pub use crate::models::domains::{Dns, FakeDns, SystemDns, TxtRecord, fake};
}

pub use async_trait::async_trait;
pub use config::{OrganizationConfig, Resolver};
pub use error::Error;
pub use events::{
    DomainUnverified, DomainVerified, ImpersonationStarted, ImpersonationStopped,
    InvitationDeclined, InvitationRevoked, MemberInvited, MemberJoined, MemberRemoved,
    OrganizationCreated, OrganizationExported, OrganizationPurged, OrganizationRestored,
    OrganizationSuspended, OrganizationSwitched, OrganizationTrashed, OrganizationUnsuspended,
    OwnershipTransferred, ProjectCreated, ProjectRestored, ProjectTrashed, RoleChanged,
};
pub use http::current::{Current, without_organization_scope};
pub use http::members::{AuthenticateMember, MemberAuth, MemberGuard, PendingMemberAttempt};
pub use http::middleware::{IdentifyOrganization, RequirePermission, RequireRole, ScopeSession};
pub use models::audit::Audit;
pub use models::domains::{Dns, Domain, Domains, FakeDns, SystemDns, TxtRecord};
pub use models::invitation::{
    Invitation, InvitationKind, InvitationMail, NewInvitation, PendingInvitation,
    PendingInviteCode, PendingInviteLink,
};
pub use models::membership::{Member, MemberWithUser, Members};
pub use models::organization::Organization;
pub use models::project::Project;
pub use models::tenant::Tenant;
pub use policies::{OrganizationPolicy, ProjectPolicy};
pub use role::Role;
pub use scoping::isolation::{DatabasePerOrganization, Isolation, SharedDatabase, central};
pub use scoping::scope::{BelongsToProject, BelongsToTenant, Scoped};
pub use scoping::validation::{OrganizationRules, OrganizationSlug};
pub use service_provider::OrganizationServiceProvider;
pub use tenancy::auto_join::AutoJoin;
pub use tenancy::broadcast::OrganizationChannels;
pub use tenancy::cache::{OrganizationCache, cache};
pub use tenancy::encryption::encrypter;
pub use tenancy::impersonation::{
    Impersonate, Impersonation, ProtectFromImpersonation, impersonation, leave_impersonation,
};
pub use tenancy::lifecycle::{Export, ExportFile};
pub use tenancy::plan::{Plan, PlanProvider, Unlimited};
pub use tenancy::queue::InOrganization;
pub use tenancy::sealed::EncryptedStorage;
pub use tenancy::settings::{HasSettings, Settings, SettingsMut};
pub use tenancy::storage::{OrganizationStorage, storage};
pub use user::{HasOrganizations, UserKey};

/// Scopes a model to the current organization. Put it above `#[model]`; the model needs a
/// `pub organization_id: i64` field.
///
/// ```no_run
/// use laravel::model::{create, model};
/// use laravel_organization::prelude::*;
///
/// #[belongs_to_organization]
/// #[model]
/// pub struct Invoice {
///     pub id: i64,
///     pub organization_id: i64,
///     pub number: String,
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// create!(Invoice { number: "1001" }).await?; // in the current organization
/// let invoices = Invoice::scoped().get().await?; // only its rows
/// # Ok(()) }
/// ```
///
/// It implements [`BelongsToTenant`], gives the model [`hooks`] that fill in and check the
/// organization on every write, and registers its table with the guard that fails unscoped
/// queries. A model with hooks of its own, `#[model(hooks)]`, calls [`hooks`] from them.
///
/// It goes above `#[model]`, which it gives the hooks to:
///
/// ```compile_fail
/// use laravel::model::model;
///
/// #[model]
/// #[laravel_organization::belongs_to_organization] // put it above `#[model]`
/// pub struct Invoice {
///     pub id: i64,
///     pub organization_id: i64,
/// }
/// ```
///
/// ```compile_fail
/// use laravel::model::model;
///
/// #[laravel_organization::belongs_to_organization] // needs a `pub organization_id: i64` field
/// #[model]
/// pub struct Invoice {
///     pub id: i64,
/// }
/// ```
pub use laravel_organization_macros::belongs_to_organization;

/// Scopes a model to the current project, as [`belongs_to_organization`] does to the current
/// organization. The model needs a `pub project_id: i64` field.
///
/// ```no_run
/// use laravel::model::model;
/// use laravel_organization::prelude::*;
///
/// #[belongs_to_project]
/// #[model]
/// pub struct Task {
///     pub id: i64,
///     pub project_id: i64,
///     pub title: String,
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// let tasks = Task::scoped().get().await?; // the current project's
/// let all = Task::without_project_scope().get().await?; // every project's in the organization
/// # Ok(()) }
/// ```
pub use laravel_organization_macros::belongs_to_project;

/// Keeps a model's table to each organization's database, with [`DatabasePerOrganization`]: a
/// query of it on the central database, or on another organization's, fails rather than read a
/// table of the same name there. Put it above `#[model]`; the model needs no `organization_id`,
/// as each database holds one organization's rows.
///
/// ```no_run
/// use laravel::model::model;
/// use laravel_organization::{Organization, central, in_organization_database};
///
/// #[in_organization_database]
/// #[model]
/// pub struct Member {
///     pub id: i64,
///     pub email: String,
/// }
///
/// # async fn example(acme: Organization) -> laravel::Result<()> {
/// let members = acme.execute(|| Member::query().get()).await?; // Acme's database
/// let refused = acme.execute(|| central(|| Member::query().get())).await;
/// assert!(refused.is_err()); // NotInOrganizationDatabase { table: "members" }
/// # Ok(()) }
/// ```
///
/// Outside any organization, as in a job without [`InOrganization`](struct@InOrganization) or a
/// command without [`execute`](Organization::execute), a query of it on the central database
/// fails with [`Error::NoCurrentOrganization`]; inside one, on any database but the
/// organization's own, with [`Error::NotInOrganizationDatabase`]. A connection made with
/// `db::manager().connect(..)`, as organizations' migrations run on, and
/// [`without_organization_scope`] let it through. The tables of scoped models,
/// [`#[belongs_to_organization]`](belongs_to_organization) and
/// [`#[belongs_to_project]`](belongs_to_project), count too. With [`SharedDatabase`] it does
/// nothing.
///
/// The guard knows a query's table, not its model, so the application doesn't boot with an
/// organization table named as the user model's or one of the package's: rename one of the two.
///
/// It goes above `#[model]`:
///
/// ```compile_fail
/// use laravel::model::model;
///
/// #[model]
/// #[laravel_organization::in_organization_database] // put it above `#[model]`
/// pub struct Member {
///     pub id: i64,
/// }
/// ```
pub use laravel_organization_macros::in_organization_database;

/// The traits and types most code uses, so their methods are in scope:
///
/// ```
/// use laravel_organization::prelude::*;
/// ```
pub mod prelude {
    pub use crate::{
        AuthenticateMember, BelongsToProject, BelongsToTenant, Current, HasOrganizations,
        HasSettings, IdentifyOrganization, Impersonate, InOrganization, Invitation, MemberAuth,
        Organization, OrganizationChannels, OrganizationPolicy, OrganizationRules, Project,
        ProjectPolicy, ProtectFromImpersonation, RequirePermission, RequireRole, Role,
        ScopeSession, Scoped, Tenant, belongs_to_organization, belongs_to_project, central,
        in_organization_database, without_organization_scope,
    };
}

#[doc(hidden)]
pub mod __private {
    pub use inventory;

    pub use crate::scoping::isolation::central_name;
    pub use crate::scoping::organization_tables::{
        OrganizationTable, export as export_organization_table,
    };
    pub use crate::scoping::scope::{Level, ScopedTable, TenantColumn, export, purge};
}
