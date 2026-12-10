//! The tenant checks of a scoped model's writes.
//!
//! `#[belongs_to_organization]` and `#[belongs_to_project]` run them as the model's
//! [`Hooks`](laravel::model::Hooks). A model with hooks of its own, `#[model(hooks)]`, calls them
//! from its own, last: what they check lets through only the statement right after them, the
//! write, so a query after them uses it up and the write fails.
//!
//! ```no_run
//! use laravel::model::{Changes, Draft, Hooks, model};
//! use laravel_organization::{belongs_to_organization, hooks};
//!
//! #[belongs_to_organization]
//! #[model(hooks)]
//! pub struct Invoice {
//!     pub id: i64,
//!     pub organization_id: i64,
//!     pub number: String,
//! }
//!
//! impl Hooks for Invoice {
//!     async fn creating(invoice: &mut Draft<Self>) -> laravel::Result<()> {
//!         // Your own...
//!         hooks::creating(invoice)
//!     }
//!
//!     async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
//!         hooks::updating(self, changes)
//!     }
//!
//!     async fn deleting(&self) -> laravel::Result<()> {
//!         hooks::deleting(self)
//!     }
//! }
//! ```

use laravel::model::{Changes, Draft};

use crate::Error;
use crate::http::current::{self, Grant};
use crate::scoping::scope::{BelongsToTenant, TenantColumn};

/// Fills in the current tenant, and refuses a row for another tenant than the current one. Call
/// it last in a model's own `creating` hook, as the [module](self)'s example does.
///
/// # Errors
///
/// [`Error::NoCurrentOrganization`] or [`Error::NoCurrentProject`] when the create doesn't name
/// the tenant and none is current, and [`Error::CrossTenantWrite`] when it names another one.
pub fn creating<M: BelongsToTenant>(draft: &mut Draft<M>) -> laravel::Result<()> {
    let TenantColumn { level, column } = M::__TENANT;
    match (draft.get(column).copied(), level.current()) {
        (None, Some(current)) => draft.set(column, current),
        (None, None) => return Err(level.none_current().into()),
        (Some(given), Some(current)) if given != current && !current::across_tenants() => {
            return Err(cross_tenant::<M>().into());
        }
        // A create that names its tenant outside of any, as a console command does...
        _ => {}
    }
    current::grant(&Grant::Insert(M::META.table.to_owned()));
    Ok(())
}

/// Refuses to change a row of another tenant than the current one, or to move a row to another.
/// Call it last in a model's own `updating` hook, as the [module](self)'s example does.
///
/// # Errors
///
/// [`Error::CrossTenantWrite`].
pub fn updating<M: BelongsToTenant>(model: &M, changes: &Changes<M>) -> laravel::Result<()> {
    let column = M::__TENANT.column;
    let before = if changes.has(column) {
        *changes.old(column)
    } else {
        *column.get(model)
    };
    check_tenant::<M>(&[before, *column.get(model)])?;
    current::grant(&Grant::Update(M::META.table.to_owned()));
    Ok(())
}

/// Refuses to delete a row of another tenant than the current one. Call it last in a model's own
/// `deleting` hook, as the [module](self)'s example does.
///
/// # Errors
///
/// [`Error::CrossTenantWrite`].
pub fn deleting<M: BelongsToTenant>(model: &M) -> laravel::Result<()> {
    check_tenant::<M>(&[*M::__TENANT.column.get(model)])?;
    current::grant(&Grant::Delete(M::META.table.to_owned()));
    Ok(())
}

fn check_tenant<M: BelongsToTenant>(tenants: &[i64]) -> laravel::Result<()> {
    let allowed = match M::__TENANT.level.current() {
        Some(current) => {
            current::across_tenants() || tenants.iter().all(|tenant| *tenant == current)
        }
        // Writes outside of any tenant name their rows themselves...
        None => true,
    };
    if !allowed {
        return Err(cross_tenant::<M>().into());
    }
    Ok(())
}

fn cross_tenant<M: BelongsToTenant>() -> Error {
    Error::CrossTenantWrite {
        model: M::META.name,
        level: M::__TENANT.level.name(),
    }
}
