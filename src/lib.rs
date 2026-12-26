//! Durable relay that stores GitHub webhook deliveries for one consumer.
//!
//! The crate follows ports and adapters. [`domain`] and [`service`] hold the
//! relay's rules, [`queue`] is the storage port, and [`adapters`] connects them
//! to HTTP and disk. See `docs/crystal-design.md` for the guarantees.

pub mod adapters;
pub mod config;
pub mod domain;
pub mod queue;
pub mod server;
pub mod service;
