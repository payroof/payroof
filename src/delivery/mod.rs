//! Signed webhook delivery.
//!
//! * [`queue`] adds deliveries when a transfer changes state.
//! * [`worker`] sends them: per receiver, in order, one at a time, with back-off.
//! * [`ssrf`] keeps receivers away from internal networks.
pub mod queue;
pub mod ssrf;
mod worker;

pub use worker::{MAX_ATTEMPTS, tick};
