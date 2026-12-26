//! What a scanner remembers between steps (in memory only; nothing here is authoritative).
use super::MAX_BLOCKS_PER_STEP;
use crate::config::Chain;
use std::time::Instant;

/// Adaptive state of one chain scanner.
#[derive(Default)]
pub struct ScanState {
    pub(super) last_head: Option<i64>,
    pub(super) last_check: Option<Instant>,
    /// `chain_state.healthy` is known to be 1, so idle polls need not write it again.
    pub healthy_marked: bool,
    /// When to check the deployed factory again, including after a successful verification.
    pub(super) verify_after: Option<Instant>,
    /// A block the node reported but could not return yet, and since when.
    pub(super) missing: Option<(i64, Instant)>,
    /// Requests in flight at once (0: not set yet): halves when endpoints push back and
    /// grows by one after every clean window, up to the chain's `max_concurrency`.
    pub(super) in_flight: usize,
    /// Blocks per `eth_getLogs` range (0: not set yet); halves when a node refuses a range.
    pub(super) log_blocks: i64,
}
impl ScanState {
    pub(super) fn concurrency(&self, chain: &Chain) -> usize {
        match self.in_flight {
            0 => chain.max_concurrency(),
            n => n.min(chain.max_concurrency()),
        }
    }
    pub(super) fn adapt(&mut self, pushed_back: bool, chain: &Chain) {
        let now = self.concurrency(chain);
        self.in_flight = if pushed_back {
            (now / 2).max(1)
        } else {
            (now + 1).min(chain.max_concurrency())
        };
    }
    pub(super) fn log_span(&self) -> i64 {
        match self.log_blocks {
            0 => MAX_BLOCKS_PER_STEP as i64,
            n => n,
        }
    }
    pub(super) fn adapt_span(&mut self, split: bool, used: i64) {
        self.log_blocks = if split {
            (used / 2).max(1)
        } else {
            (used * 2).min(MAX_BLOCKS_PER_STEP as i64)
        };
    }
}
