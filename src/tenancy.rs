//! What an organization has beyond its members: plans, settings, its lifecycle, joining by email
//! domain, impersonation, its queued jobs, its data key, and its cache, files and broadcast
//! channels.

pub(crate) mod auto_join;
pub(crate) mod broadcast;
pub(crate) mod cache;
pub(crate) mod encryption;
pub(crate) mod impersonation;
pub(crate) mod lifecycle;
pub(crate) mod plan;
pub(crate) mod queue;
pub(crate) mod sealed;
pub(crate) mod settings;
pub(crate) mod storage;
mod zip;
