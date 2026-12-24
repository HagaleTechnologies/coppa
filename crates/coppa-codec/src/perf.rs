//! Release-profile timing instrumentation for the OFDM sync path (COP-285).
//!
//! Only compiled with the crate's non-default `perf-instrument` feature.
//! Read by `crates/coppa-protocol/examples/confirm_perf.rs`, the measurement
//! driver behind the ticket's "confirmation under 5% of a decode" acceptance
//! bar. Nothing in the library reads these counters without the feature,
//! and the instrumented paths use relaxed atomics so they stay wait-free.
//!
//! Counters are process-global and never reset by library code: a caller
//! snapshots before and after the region it wants to measure (or calls
//! [`reset_detect_calls`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `SyncDetector::detect_all` + `SyncDetector::detect_first` calls so far:
/// the number of full preamble searches run.
static DETECT_CALLS: AtomicU64 = AtomicU64::new(0);
/// Confirmations completed by the FFT fast path so far.
static CONFIRMATIONS: AtomicU64 = AtomicU64::new(0);
/// Total time spent confirming so far: each confirmation is timed whole,
/// from the window copy (including first-use transform planning and the
/// analytic-signal pass) to candidate selection.
static CONFIRM_NANOS: AtomicU64 = AtomicU64::new(0);

/// Number of preamble searches (`detect_all` + `detect_first`) so far.
pub fn detect_calls() -> u64 {
    DETECT_CALLS.load(Ordering::Relaxed)
}

/// Reset the preamble-search counter (the confirm-time counters have no
/// reset; snapshot them instead).
pub fn reset_detect_calls() {
    DETECT_CALLS.store(0, Ordering::Relaxed);
}

/// Confirmations completed so far.
pub fn confirmations() -> u64 {
    CONFIRMATIONS.load(Ordering::Relaxed)
}

/// Total time spent confirming preambles so far.
pub fn confirmation_time() -> Duration {
    Duration::from_nanos(CONFIRM_NANOS.load(Ordering::Relaxed))
}

pub(crate) fn note_detect_call() {
    DETECT_CALLS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_confirmation(elapsed: Duration) {
    CONFIRMATIONS.fetch_add(1, Ordering::Relaxed);
    CONFIRM_NANOS.fetch_add(
        elapsed.as_nanos().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
}
