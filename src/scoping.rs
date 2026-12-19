//! Keeping tenants apart: the scope and its guard, the write hooks, validation within the tenant,
//! row-level security, and a database for each organization, with the guard of its tables.

pub mod hooks;
pub(crate) mod isolation;
mod lock;
pub(crate) mod organization_tables;
pub mod rls;
pub(crate) mod scope;
pub(crate) mod validation;
