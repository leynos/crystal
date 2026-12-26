//! HTTP routes, split by the listener that serves them.
//!
//! Consumer routes trust their caller, so they must be served only on the
//! listener that Caddy protects with client certificates.

mod consumer;
mod ingress;
mod problem;

pub use consumer::router as consumer_router;
pub use ingress::{IngressLimits, router as ingress_router};
