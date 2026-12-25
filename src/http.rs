//! The request side: the middleware that makes an organization current, and the extractors and
//! context that hold it.

pub(crate) mod current;
pub(crate) mod members;
pub(crate) mod middleware;
