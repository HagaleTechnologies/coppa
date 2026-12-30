//! Measurement harness for Coppa's PHY modes: BER / frame-error-rate / goodput vs SNR.

pub mod adaptive_goodput;
pub mod afsk_direwolf;
pub mod compare;
pub mod cp_arm;
pub mod efficiency;
pub mod floor_candidate;
pub mod floor_sweep;
pub mod ground_truth;
pub mod impairment;
pub mod metrics;
pub mod per_frame_link;
pub mod profile_ab;
pub mod rate_replay;
pub mod report;
pub mod runner;
pub mod scenario;
pub mod sync_threshold;
pub mod transfer;

pub mod session_harq;
pub mod session_rate;

// COP-283: this crate's own lib tests count allocations through the scoped
// allocator. Only under `cfg(test)`: other crates link this lib as a
// dev-dependency and keep their own allocator.
#[cfg(test)]
#[global_allocator]
static GLOBAL: efficiency::alloc::ScopedCounting = efficiency::alloc::ScopedCounting;
