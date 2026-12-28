//! Signed webhook delivery.
//!
//! * [`queue`] adds, orders, finishes and expires deliveries.
//! * [`worker`] sends them, per receiver, with back-off.
//! * [`relay`] sends them from another address, if one is configured.
//! * [`ssrf`] keeps receivers away from internal networks.
pub mod queue;
pub mod relay;
pub mod ssrf;
pub mod worker;

pub use worker::tick;
