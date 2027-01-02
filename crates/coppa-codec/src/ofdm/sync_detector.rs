//! Streaming O(1) synchronization detector.
//!
//! Replaces the batch, O(N) full-search `detect_coppa_sync` (see `sync.rs`, removed
//! in the same change that introduced this module) with a detector that:
//! - Maintains a streaming analytic (complex) signal via a 129-tap Hilbert FIR
//!   (constant 64-sample group delay, absorbed below).
//! - Maintains the Schmidl-Cox `P`, `E1`, `E2` sliding sums with O(1) per-sample
//!   ring-buffer updates (no re-scanning old samples), evaluating the normalized
//!   metric `M = |P|^2/(E1*E2)` only every `STRIDE` samples.
//! - Opens/closes a candidate plateau on `M` crossing 0.5, then CONFIRMS the
//!   candidate against the cached clean preamble (rejecting steady tones and
//!   other non-preamble self-similar signals) and refines timing to the
//!   *strongest* multipath arrival, falling back to the *first* arrival only
//!   when the two are separated by more than half the cyclic prefix (see
//!   `docs/adr/004-strongest-path-timing.md`: anchoring on a weak-but-earliest
//!   tap under realistic HF Watterson fading measurably wrecked the sparse-pilot
//!   protected header's channel estimate; Task 5 originally anchored on the
//!   first arrival unconditionally, which is what this ADR corrects).
//!
//! See `docs/adr/004-strongest-path-timing.md` for the timing-anchor
//! correction applied on top of the original Phase 1 Task 5 locked algorithm.
//!
//! # Two front ends
//!
//! [`SyncDetector::new`] (and [`SyncDetector::detect_all`]) runs the coarse
//! plateau search on its input as given. Use it when the input is already
//! band-pass filtered, as the batch receive path (`CoppaTransceiver`) does.
//!
//! [`SyncDetector::new_prefiltered`] is for a caller that feeds raw receiver
//! audio, such as the streaming receiver. On an HF profile it band-passes a
//! copy of the input to 250-2850 Hz (the HF RX filter's passband) and
//! decimates it by 4, and the Schmidl-Cox plateau search runs on that copy at a
//! quarter of the sample rate. Without the filter, the plateau test sees noise
//! across the whole 24 kHz band, about 9 dB more than the batch path sees.
//! The confirm and strongest-path timing steps run at the full sample rate on
//! the raw input in both front ends, so candidate coordinates are the same
//! (`docs/adr/011-cop126-decimated-sync-prefilter.md`).
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use coppa_dsp::fft::FftProcessor;
use num_complex::Complex32;

use coppa_dsp::fir::{design_bandpass, design_hilbert, DecimatingFir, StreamingFir};

use super::sync::shared_preamble;
use super::CoppaProfile;

/// Hilbert FIR tap count (odd; group delay = (HILBERT_TAPS-1)/2 = 64 samples).
const HILBERT_TAPS: usize = 129;
/// Constant group delay introduced by the streaming analytic signal (samples).
const GROUP_DELAY: u64 = (HILBERT_TAPS as u64 - 1) / 2;
/// The Schmidl-Cox metric is only evaluated (division + threshold check) every
/// `STRIDE` samples; the O(1) sliding sums themselves update every sample.
const STRIDE: u64 = 16;
/// Plateau open/close threshold on the normalized Schmidl-Cox metric M.
const PLATEAU_THRESHOLD: f32 = 0.5;
/// Recheck a potential plateau when either window's energy falls below this
/// fraction of the peak since the last direct sum. Rounding residue in the
/// sliding sums can dominate the true window energy after a frame ends and
/// make the normalized metric report a plateau in silence.
/// `RESUM_INTERVAL` keeps the residue below this fraction however long the
/// detector runs.
const SUM_DRIFT_FRACTION: f32 = 1e-3;
/// Exact re-sum interval of the sliding Schmidl-Cox sums, in coarse-stage
/// windows (COP-361). The silence recheck compares `e1` and `e2` with
/// `energy_peak`, so their rounding error is what must stay under
/// `SUM_DRIFT_FRACTION`. The error in `p` does not matter, because the
/// recheck re-adds all three sums. With u = 2^-24, the `e1` or `e2` error
/// since the last exact sum has three parts, each bounded here against
/// `energy_peak` to first order in u:
///
/// - The exact sum adds `lag` terms in turn, so it leaves up to
///   (lag - 1) * u of that window's energy.
/// - Each O(1) update rounds twice. Adding the difference to the running sum
///   rounds by up to u of the new window's energy. Over n updates that is u
///   times the sum of n consecutive window energies. `energy_peak` samples
///   only every `stride`-th window, n / stride + 1 of them since the exact
///   sum. No term lies in more than lag / floor(lag / stride) times as many
///   of the n windows as of the sampled ones, so with
///   g = stride * floor(lag / stride) the sum is at most
///   (lag / g) * (n + stride) * `energy_peak`.
/// - Forming the difference of the entering and leaving terms rounds by up
///   to u of the larger term. Each of the two runs of n terms fits in
///   ceil(n / g) + 1 sampled windows, so this part adds at most
///   2 * (ceil(n / g) + 1) * u of `energy_peak`.
///
/// The recheck runs on sampled windows, so n is at most
/// `RESUM_INTERVAL - stride`. For the longest lag (1260, raw front end,
/// stride 16) the total is under 9600 * u, or 5.8e-4 of `energy_peak`, even
/// if every rounding goes the same way. The pre-filtered front end (lag 315
/// or less, stride 4) stays under 8700 * u, or 5.2e-4. Both stay under
/// `SUM_DRIFT_FRACTION`, so the silence recheck keeps working at any uptime.
/// `resum_interval_bound_stays_under_the_silence_recheck` checks these
/// numbers for every profile.
///
/// A re-sum runs `lag` ring iterations. Each one is a complex conjugate
/// multiply-accumulate plus two squared norms: 8 real multiplications and 8
/// real additions or subtractions. Every 8192 windows that averages about
/// 0.15 ring iterations per input sample on the raw front end (lag 1260) and
/// 0.01 on the pre-filtered one (lag 315, one window per 4 input samples).
/// It is keyed on the absolute window index, so push chunking does not move
/// it.
const RESUM_INTERVAL: u64 = 8192;
const _: () = assert!(
    RESUM_INTERVAL % STRIDE == 0,
    "re-sum must land on an evaluated window"
);
/// Tap count of `new_prefiltered`'s coarse-stage band-pass (odd, so it is
/// linear phase with a whole-sample group delay of 60). 121 taps came within
/// 0.01 dB of the sync threshold a full-rate filter reaches, and the decimated
/// detector still costs less per sample than the unfiltered one (COP-126
/// sweep, BENCHMARKS.md "COP-126").
const PREFILTER_TAPS: usize = 121;
/// Decimation factor of `new_prefiltered`'s coarse stage. Every HF profile's
/// FFT size, cyclic prefix and sample rate divide by 4, and 12 kHz still
/// holds the 2850 Hz band edge well below Nyquist.
const PREFILTER_DECIMATION: NonZeroUsize = match NonZeroUsize::new(4) {
    Some(d) => d,
    None => panic!("decimation factor must be non-zero"),
};
/// Lower edge (Hz) of the coarse-stage band-pass: the HF RX filter's passband,
/// the same band as `CoppaModem`'s `tx_bpf` and `CoppaTransceiver`'s `rx_bpf`.
const PREFILTER_LO_HZ: f32 = 250.0;
/// Upper edge (Hz) of the coarse-stage band-pass (see `PREFILTER_LO_HZ`).
const PREFILTER_HI_HZ: f32 = 2850.0;
/// Fine wrap ±Δ/2 plus four steps each way covers ±4.5Δ:
/// ±171.4 Hz on HF, ±195.7 Hz short-CP, ±211.8 Hz VHF.
const CFO_HYPOTHESIS_STEPS: i32 = 4;

/// Confirmation threshold, rejecting tones and non-preamble self-similar signals.
const CONFIRM_THRESHOLD: f32 = 0.25;
/// Chunk size `SyncDetector::detect_first` feeds its internal detector
/// (COP-285). Any fixed size preserves equivalence; 4096 keeps per-chunk
/// bookkeeping negligible while stopping the scan soon after a frame's
/// confirm window.
const DETECT_FIRST_CHUNK: usize = 4096;
/// COP-285: maximum allowed disagreement between the FFT confirmation's
/// normalized score and the retained time-domain reference's, on windows
/// above the energy floor (scores are 0..1). The plan derived 2.5e-6 from
/// the research prototype's measurements, but that number sits exactly at
/// the reference's own arithmetic noise floor: its 2520-term f32 dot
/// products accumulate ~sqrt(2520)·eps ≈ 3e-6 of relative rounding, and one
/// noisy rate-test seed measured a 3.0e-6 disagreement with no decision
/// difference (same j, frame start and accept). 1e-5 keeps the comparator
/// far above that floor while still an order of magnitude below the
/// smallest real defect (a wrong timing position moves the score by
/// >1e-3; a wrong hypothesis is pinned separately by the CFO equality).
/// > COP-375 reuses this tolerance for adjacent-position ties: a real one-sample
/// > error moves the score by more than 1e-3.
const CONFIRM_SCORE_TOLERANCE: f32 = 1e-5;
/// COP-285: a correlation position whose derotated window energy is at or
/// below this fraction of the hypothesis's largest window energy scores 0.
/// The FFT correlation over near-silence carries rounding noise of about
/// 1e-7 of the window's total energy; dividing it by a near-zero window
/// energy produces a false high score the direct-sum reference cannot
/// produce (measured: one 0.66-scoring false candidate in a -80 dB tail).
/// Direct-sum arithmetic bottoms out at exact zeros instead, so on real
/// signal windows this floor never engages.
const CONFIRM_ENERGY_FLOOR: f64 = 1e-9;
/// First-path local-peak acceptance fraction of the window's global xcorr max.
/// Only used to compute the FALLBACK anchor when the strongest tap is too far
/// from the earliest one to trust (see `docs/adr/004-strongest-path-timing.md`);
/// the strongest tap itself is preferred whenever it's within `cp/2` of first path.
const FIRST_PATH_FRACTION: f32 = 0.5;
/// Backoff (samples) from the detected timing anchor into the cyclic
/// prefix, giving the downstream FFT window margin against timing jitter.
///
/// `pub` since COP-285: `coppa-protocol`'s `StreamingReceiver` needs it for
/// its candidate-reuse guard (a confirmed `frame_start` below this value may
/// have come from a saturated `saturating_sub` and cannot be trusted as a
/// decode anchor; see the `SYNC_LEAD_MARGIN` doc in `coppa_modem.rs`).
///
/// DEVIATION FROM THE TASK 5 SPEC (documented per its "not to be changed
/// without a very good reason" rule): the plan's value was 60 (matching VHF
/// profiles' own `cp_samples`). Measured directly: with 60, the existing,
/// previously-passing `test_transceiver_16qam_rate_1_2_loopback` (a *clean*
/// channel, HF standard profile, no impairments) fails with
/// `LdpcNotConverged` — the 2D-pooled pilot-interpolation channel estimator
/// cannot fully null out the per-carrier linear phase ramp a 60-sample
/// constant timing offset introduces at 16-QAM's decision-region density
/// (BPSK/QPSK/8PSK tolerate it fine; verified by a binary search that the
/// pass/fail boundary sits between 50 and 52 samples on this profile/speed
/// level). This is a pre-existing equalizer limitation, not a sync bug —
/// tracking/correcting a larger, constant phase ramp across frequency is
/// exactly what denser pilots or higher-order (not just linear) interpolation
/// would fix, which is out of Task 5's scope (sync/detection only). 30 keeps
/// a comfortable margin below the measured 50-51 breaking point while still
/// giving real cyclic-prefix headroom for timing jitter; all of
/// `cargo test -p coppa-codec -p coppa-protocol --lib` passes at this value.
///
/// CONFIRMED VHF BUG, FIXED ELSEWHERE, NOT HERE (see
/// `docs/analysis/2026-08-01-vhf-timing-backoff-fix-report.md`): this constant itself
/// does not need to scale with `cp_samples` (an earlier fix attempt tried
/// exactly that and, measured directly, did NOT fix the bug — see the report).
/// The 30-sample linear phase ramp it introduces is a fixed number of
/// *samples* (independent of CP length, since every profile shares the same
/// `fft_size`), and is meant to be fully compensated by
/// `CoppaModem::calibrated_bias`, measured once per profile at construction
/// (`measure_bulk_bias`) and applied every frame via `bounded_coarse_delay`.
/// The real bug was that whether `local_peak_abs.saturating_sub(TIMING_BACKOFF)`
/// actually saturates to 0 depends on how much leading margin the buffer handed
/// to `SyncDetector::detect_all` happens to have — HF profiles' 601-tap TX
/// bandpass filter (`tx_bpf`) supplies a ~300-sample group delay that always
/// avoids this, but VHF profiles have none, so a position-0 buffer saturates
/// (no real backoff applied) while a buffer with `>= TIMING_BACKOFF` leading
/// samples does not (full backoff applied) — two different phase-ramp outcomes
/// for the same frame depending purely on incidental buffer framing, and BOTH
/// are real, currently-used call patterns (see the report). Fixed by
/// `CoppaModem::SYNC_LEAD_MARGIN`: guaranteeing the same fixed, comfortable
/// leading margin before every `SyncDetector::detect_all` call on a
/// caller-supplied buffer (both `measure_bulk_bias`'s one-time calibration
/// frame and `demodulate_frame_impl`'s real per-frame decode), making the
/// saturation outcome buffer-framing-invariant, rather than by changing this
/// constant.
pub const TIMING_BACKOFF: u64 = 30;

/// A confirmed synchronization candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncCandidate {
    /// Sample index (in the coordinate system of all samples ever pushed) of the
    /// preamble start, after strongest/first-path timing refinement and
    /// TIMING_BACKOFF (see `docs/adr/004-strongest-path-timing.md`).
    pub frame_start: u64,
    /// Two-stage Moose CFO estimate (Hz), from `estimate_cfo_two_stage` run on the
    /// coarse plateau peak's analytic window. The modem removes this from the whole
    /// buffer once (only when `|cfo_hz| > 0.5` Hz) before symbol demod.
    pub cfo_hz: f32,
    /// Normalized confirmation cross-correlation (0..1) — quality metric.
    /// COP-294: when the real-part and magnitude scores pick the same CFO
    /// hypothesis this is the real-part score, which matches the pre-COP-294
    /// detector to within `CONFIRM_SCORE_TOLERANCE` near stream start
    /// (COP-295 computes the derotation phase in `f64`, so its bits can
    /// differ by rounding); when they disagree it is the magnitude winner's
    /// complex-correlation magnitude score (see `SyncDetector::try_resolve_one`).
    pub confirm_xcorr: f32,
}

/// Streaming preamble sync detector with O(1) sliding updates, low-energy
/// rechecks, thresholded confirmation, and strongest-path timing.
/// It falls back to first-path timing when the paths are separated by more
/// than half the cyclic prefix (see
/// `docs/adr/004-strongest-path-timing.md`).
#[derive(Debug)]
pub struct SyncDetector {
    profile: CoppaProfile,
    /// Parameters of the Schmidl-Cox plateau search (stage 1). `new` sets the
    /// identity stage (full rate, no filter); `new_prefiltered` may install a
    /// band-pass decimated stage.
    coarse: CoarseStage,
    /// Cached clean 2-symbol preamble (length `2*symbol_len`), used for the
    /// confirm and first-path cross-correlations. Shared process-wide per
    /// profile and version (`sync::shared_preamble`).
    reference: Arc<[f32]>,
    ref_energy: f32,

    /// Pure O(1) delay line producing x[n - GROUP_DELAY], kept exactly
    /// time-aligned with the Hilbert filter's own output delay. (Not a
    /// `StreamingFir` with a delta-impulse coefficient vector: that would
    /// spend a full O(taps) convolution per sample computing what is,
    /// mathematically, a plain shift — measurably doubling `push`'s per-sample
    /// cost for no benefit; see the perf check in Task 5's report.)
    delay: DelayLine,
    /// 129-tap Hilbert transformer producing the quadrature component.
    hilbert: StreamingFir,

    /// Ring of up to `2*coarse.lag + 1` most recent analytic samples, used to
    /// maintain the O(1) sliding Schmidl-Cox sums. Created with capacity
    /// `2*coarse.lag + 2`, so neither `push_back` nor `make_contiguous` (in
    /// `estimate_fine_from_ring`) ever reallocates it.
    ring: VecDeque<Complex32>,
    bootstrapped: bool,
    p: Complex32,
    e1: f32,
    e2: f32,
    /// Largest window energy at a metric evaluation since the last direct sum.
    energy_peak: f32,
    /// Current Schmidl-Cox window-start index (valid once bootstrapped), in
    /// coarse-stage samples. It starts at 0 from `new`, which is the first
    /// window's start at bootstrap (a test can move that origin with
    /// `starting_at`).
    d: u64,

    in_plateau: bool,
    plateau_best_m: f32,
    plateau_best_d: u64,
    /// Wrapped fine CFO estimate captured at `plateau_best_d`'s analytic window (see
    /// `estimate_fine_from_ring`); disambiguated during confirmation.
    plateau_best_fine: f32,

    /// Raw (real) sample history, needed for the confirm/first-path steps
    /// (which correlate against the real-valued cached preamble).
    history: VecDeque<f32>,
    /// Absolute sample index of `history`'s front element.
    history_base: u64,
    /// How many trailing samples of raw history to retain.
    retain_samples: u64,

    /// COP-285: lazily-planned FFT confirmation scratch (transform pair,
    /// reference spectrum, packing buffer), reused across this detector's
    /// confirmations so no per-confirmation FFT planning happens.
    confirm_scratch: Option<ConfirmScratch>,

    /// Coarse peak estimates (raw-domain) awaiting enough future samples to
    /// run the confirm + first-path refinement steps, paired with the
    /// fine CFO estimate captured when each peak was recorded.
    pending: VecDeque<(u64, f32)>,

    /// Total raw samples ever pushed.
    total_pushed: u64,

    /// COP-347: per-push buffers (decimated input, delayed and quadrature
    /// components), reused so a steady chunk size allocates nothing. Each is
    /// empty between calls to `push`.
    push_decimated: Vec<f32>,
    push_delayed: Vec<f32>,
    push_quadrature: Vec<f32>,

    /// Test-only (COP-294 AC4): when set, confirmation uses
    /// `pre_cop294_hypothesis_search`, a copy of the pre-COP-294 real-part
    /// selection, so a test can compare both on the same platform.
    #[cfg(test)]
    pre_cop294_reference: bool,
}

impl SyncDetector {
    /// Creates a detector for `profile`'s preamble at protocol `version`, in the
    /// idle state with no samples pushed. Precomputes the reference preamble
    /// and the 129-tap Hilbert transformer.
    pub fn new(profile: CoppaProfile, version: u8) -> Self {
        let symbol_len = profile.fft_size + profile.cp_samples;
        let two_l = 2 * symbol_len;
        let reference = shared_preamble(&profile, version);
        let ref_energy: f32 = reference.iter().map(|x| x * x).sum();

        let hilbert_coeffs = design_hilbert(HILBERT_TAPS);
        let retain_samples = (4 * two_l).max(HILBERT_TAPS) as u64;

        let coarse = CoarseStage {
            prefilter: None,
            decimation: 1,
            prefilter_delay: 0,
            lag: symbol_len,
            fft_size: profile.fft_size,
            cp_samples: profile.cp_samples,
            sample_rate: profile.sample_rate as f32,
            stride: STRIDE,
        };

        Self {
            profile,
            coarse,
            reference,
            ref_energy,
            delay: DelayLine::new(GROUP_DELAY as usize),
            hilbert: StreamingFir::new(hilbert_coeffs),
            ring: VecDeque::with_capacity(two_l + 2),
            bootstrapped: false,
            p: Complex32::new(0.0, 0.0),
            e1: 0.0,
            e2: 0.0,
            energy_peak: 0.0,
            d: 0,
            in_plateau: false,
            plateau_best_m: 0.0,
            plateau_best_d: 0,
            plateau_best_fine: 0.0,
            history: VecDeque::with_capacity(retain_samples as usize + 64),
            history_base: 0,
            retain_samples,
            confirm_scratch: None,
            pending: VecDeque::new(),
            total_pushed: 0,
            push_decimated: Vec::new(),
            push_delayed: Vec::new(),
            push_quadrature: Vec::new(),
            #[cfg(test)]
            pre_cop294_reference: false,
        }
    }

    /// Creates a detector for a caller that feeds it raw receiver audio, such
    /// as `coppa_protocol::modem::streaming::StreamingReceiver`.
    ///
    /// For an HF profile (`phy_mode == 0`), the Schmidl-Cox plateau search
    /// runs on a copy of the input that is band-passed to 250-2850 Hz (the HF
    /// RX filter's passband) and decimated by 4. The confirm and
    /// strongest-path timing steps still run at the full sample rate on the
    /// raw input, so `SyncCandidate::frame_start` uses the same coordinates as
    /// `new`, and on a clean frame it has the same value. On white noise this
    /// detector finds a preamble at about 10 dB lower SNR than `new` (see
    /// BENCHMARKS.md, "COP-126").
    ///
    /// A VHF profile gets exactly `new`. So does a profile whose geometry does
    /// not suit a factor of 4: an FFT size, cyclic prefix or sample rate that
    /// does not divide by 4, a quarter FFT size that is odd (the CFO estimate
    /// needs a whole half-symbol lag), or a sample rate too low to decimate
    /// without folding noise into the passband. Use `new` or `detect_all`
    /// when the input is already band-pass filtered, as the batch receive
    /// path does.
    pub fn new_prefiltered(profile: CoppaProfile, version: u8) -> Self {
        let mut detector = Self::new(profile, version);
        let d = PREFILTER_DECIMATION.get();
        let p = &detector.profile;
        let divides = p.fft_size % d == 0
            && (p.fft_size / d) % 2 == 0
            && p.cp_samples % d == 0
            && p.sample_rate % d as u32 == 0;
        let fs = p.sample_rate as f32;
        let coarse_rate = fs / d as f32;
        // After decimation, noise at input frequency `f` folds to
        // `coarse_rate - f`. It stays out of the passband when the filter's
        // stopband edge (`PREFILTER_HI_HZ` plus the Blackman transition width,
        // about 5.5 * fs / taps) lies below `coarse_rate - PREFILTER_HI_HZ`.
        let stopband_edge = PREFILTER_HI_HZ + 5.5 * fs / PREFILTER_TAPS as f32;
        let no_alias = stopband_edge <= coarse_rate - PREFILTER_HI_HZ;
        if p.phy_mode != 0 || !divides || !no_alias {
            return detector;
        }
        let fir = DecimatingFir::new(
            design_bandpass(PREFILTER_TAPS, fs, PREFILTER_LO_HZ, PREFILTER_HI_HZ),
            PREFILTER_DECIMATION,
        );
        let fft_size = p.fft_size / d;
        let cp_samples = p.cp_samples / d;
        detector.coarse = CoarseStage {
            prefilter_delay: fir.group_delay() as u64,
            prefilter: Some(fir),
            decimation: d as u64,
            lag: fft_size + cp_samples,
            fft_size,
            cp_samples,
            sample_rate: coarse_rate,
            stride: (STRIDE / d as u64).max(1),
        };
        detector.ring = VecDeque::with_capacity(2 * detector.coarse.lag + 2);
        detector
    }

    /// Push samples; returns any candidates confirmed in this block (candidates
    /// whose coarse timing was found earlier but needed more future samples to
    /// confirm are resolved on a later `push` once enough history has arrived).
    pub fn push(&mut self, samples: &[f32]) -> Vec<SyncCandidate> {
        let mut out = Vec::new();
        if samples.is_empty() {
            return out;
        }

        for &s in samples {
            self.history.push_back(s);
        }
        self.total_pushed += samples.len() as u64;

        self.resolve_pending(&mut out);

        // Stage 1 runs on the decimated band-pass copy when a pre-filter is
        // installed, and on the input itself otherwise.
        // COP-347: the three buffers are moved out of `self` for the call,
        // because `ingest_analytic_sample` borrows `self` mutably, and moved
        // back empty at the end. `take` leaves an empty `Vec`, which does not
        // allocate.
        let mut decimated = std::mem::take(&mut self.push_decimated);
        let mut delayed = std::mem::take(&mut self.push_delayed);
        let mut quadrature = std::mem::take(&mut self.push_quadrature);
        decimated.clear();
        delayed.clear();
        quadrature.clear();
        let front: &[f32] = match self.coarse.prefilter.as_mut() {
            Some(fir) => {
                fir.process(samples, &mut decimated);
                &decimated
            }
            None => samples,
        };

        self.delay.process(front, &mut delayed);
        self.hilbert.process(front, &mut quadrature);

        for k in 0..front.len() {
            let z = Complex32::new(delayed[k], quadrature[k]);
            self.ingest_analytic_sample(z, &mut out);
        }

        decimated.clear();
        delayed.clear();
        quadrature.clear();
        self.push_decimated = decimated;
        self.push_delayed = delayed;
        self.push_quadrature = quadrature;

        self.evict_history();

        out
    }

    /// Batch convenience for the transceiver's one-shot path: `samples` must
    /// contain the full candidate window (coarse timing plus enough trailing
    /// samples to cover the confirm/first-path search), matching the
    /// requirement the old batch `detect_coppa_sync` also had.
    pub fn detect_all(profile: &CoppaProfile, version: u8, samples: &[f32]) -> Vec<SyncCandidate> {
        #[cfg(debug_assertions)]
        debug::note_detect_call();
        #[cfg(feature = "perf-instrument")]
        crate::perf::note_detect_call();
        let mut detector = Self::new(profile.clone(), version);
        detector.push(samples)
    }

    /// COP-285: batch entry that stops at the FIRST confirmed candidate
    /// instead of scanning the whole buffer. Equivalent to
    /// `detect_all(samples).into_iter().next()` for every caller that only
    /// consumes the first candidate: `push` resolves plateaus in
    /// plateau-close order, a plateau that closes always resolves as soon as
    /// enough history exists (`resolve_pending` runs at the top of the next
    /// push, before that push's own plateaus close), and a candidate that
    /// cannot resolve within the buffer is dropped in both schemes — so the
    /// first candidate of a chunked scan is exactly `detect_all`'s first
    /// (pinned bit-exactly by `detect_first_returns_detect_alls_first_candidate`).
    ///
    /// The whole-buffer plateau/Hilbert scan is the dominant remaining
    /// `detect_all` cost once the confirmation itself is an FFT (the scan
    /// pushes every sample through the 129-tap Hilbert FIR and the
    /// Schmidl-Cox sums although only the first candidate is used), so the
    /// batch decode path (`CoppaModem::demodulate_frame_impl`) and
    /// `diagnose_drift_tracking` use this instead.
    pub fn detect_first(
        profile: &CoppaProfile,
        version: u8,
        samples: &[f32],
    ) -> Option<SyncCandidate> {
        #[cfg(debug_assertions)]
        debug::note_detect_call();
        #[cfg(feature = "perf-instrument")]
        crate::perf::note_detect_call();
        let mut detector = Self::new(profile.clone(), version);
        // 4096 samples: large enough that the per-chunk bookkeeping is
        // noise, small enough that the scan stops shortly after the frame's
        // own confirm window rather than paying the whole tail.
        for chunk in samples.chunks(DETECT_FIRST_CHUNK) {
            if let Some(candidate) = detector.push(chunk).into_iter().next() {
                return Some(candidate);
            }
        }
        None
    }

    /// COP-285 narrow re-confirmation (the candidate-reuse fallback): instead
    /// of trusting a caller-supplied anchor verbatim — or re-running a full
    /// plateau search over the frame — correlate the reference preamble over
    /// a ±cp window around `frame_start`, at `cfo_hz` and its two
    /// neighbouring hypotheses, with the same FFT confirmation, anchor rule
    /// and threshold the search's own confirm step uses. Returns the
    /// re-confirmed `(frame_start, cfo_hz)` (what a full search's confirm
    /// would have produced on this window, to within FFT-vs-direct rounding),
    /// or `None` when the window does not fit in `samples` or nothing above
    /// `CONFIRM_THRESHOLD` confirms there — in which case the caller keeps
    /// its trusted anchor. A few hundred thousand multiply-adds: no plateau
    /// scan, no Hilbert pass, no second search over the frame.
    ///
    /// `samples` must be in the frame the anchor is expressed in — after any
    /// RX band-pass and after the VHF `SYNC_LEAD_MARGIN` pad the modem's
    /// trusted-sync entry applies.
    pub fn refine_anchor(
        &mut self,
        samples: &[f32],
        frame_start: u64,
        cfo_hz: f32,
    ) -> Option<(u64, f32)> {
        let cp = self.profile.cp_samples as u64;
        let ref_len = self.reference.len() as u64;
        let lo = frame_start.saturating_sub(cp);
        let hi = frame_start + cp;
        let needed_end = hi + ref_len;
        if needed_end > samples.len() as u64 {
            return None;
        }
        let window_len = (needed_end - lo) as usize;
        let raw_window = &samples[lo as usize..needed_end as usize];
        // Same analytic-signal/transform and buffer reuse as the streaming
        // confirm (COP-301: no per-call allocation of the window).
        let params = self.confirm_params();
        let full = window_len == params.window_size;
        let analytic = if full {
            let scratch = confirm_scratch_slot(&mut self.confirm_scratch, params, &self.reference);
            scratch.full_window_analytic(raw_window.iter().copied())
        } else {
            super::sync::analytic_signal(raw_window)
        };
        // The trusted candidate's own hypothesis and its two neighbours.
        let js: [i32; 3] = [-1, 0, 1];
        let search = self.confirm_hypotheses_fft_at(&analytic, lo, hi, cfo_hz, &js, window_len);
        if full {
            self.return_analytic(analytic);
        }
        confirm_candidate(search, lo, cp).map(|c| (c.frame_start, c.cfo_hz))
    }

    fn ingest_analytic_sample(&mut self, z: Complex32, out: &mut Vec<SyncCandidate>) {
        let l = self.coarse.lag;
        let two_l = 2 * l;

        self.ring.push_back(z);

        if !self.bootstrapped {
            if self.ring.len() == two_l {
                self.sum_ring();
                self.bootstrapped = true;
                self.evaluate_metric(out);
            }
            return;
        }

        debug_assert_eq!(self.ring.len(), two_l + 1);
        // ring[0] = z[d-1], ring[l] = z[d+L-1], ring[2L] = z[d+2L-1], for the
        // NEW window start d = (old d) + 1. See the locked recurrence in the
        // task brief / module docs.
        let z_old_start = self.ring[0];
        let z_mid = self.ring[l];
        let z_new_end = self.ring[two_l];

        self.p += z_mid.conj() * z_new_end - z_old_start.conj() * z_mid;
        self.e1 += z_mid.norm_sqr() - z_old_start.norm_sqr();
        self.e2 += z_new_end.norm_sqr() - z_mid.norm_sqr();

        self.ring.pop_front();
        self.d += 1;
        self.evaluate_metric(out);
    }

    fn evaluate_metric(&mut self, out: &mut Vec<SyncCandidate>) {
        if self.d % self.coarse.stride != 0 {
            return;
        }
        if self.d % RESUM_INTERVAL == 0 {
            self.sum_ring();
        }
        self.energy_peak = self.energy_peak.max(self.e1).max(self.e2);
        let mut m = self.metric();
        if m >= PLATEAU_THRESHOLD && self.e1.min(self.e2) <= SUM_DRIFT_FRACTION * self.energy_peak {
            self.sum_ring();
            m = self.metric();
        }

        if m >= PLATEAU_THRESHOLD {
            if !self.in_plateau || m > self.plateau_best_m {
                self.plateau_best_m = m;
                self.plateau_best_d = self.d;
                self.plateau_best_fine = self.estimate_fine_from_ring();
            }
            self.in_plateau = true;
        } else if self.in_plateau {
            self.in_plateau = false;
            // `plateau_best_d - GROUP_DELAY` is the plateau peak in coarse-stage
            // samples (the Hilbert/delay-line pair delays the analytic signal
            // by GROUP_DELAY coarse samples). Coarse sample `k` is the
            // pre-filter's output at input index `k * decimation`, whose
            // content is the input near `k * decimation - prefilter_delay`.
            // With the identity stage (decimation 1, delay 0) this is the
            // plain `plateau_best_d - GROUP_DELAY`.
            let coarse_peak = (self.plateau_best_d.saturating_sub(GROUP_DELAY)
                * self.coarse.decimation)
                .saturating_sub(self.coarse.prefilter_delay);
            let cfo_hz = self.plateau_best_fine;
            if !self.try_resolve_one(coarse_peak, cfo_hz, out) {
                self.pending.push_back((coarse_peak, cfo_hz));
            }
        }
    }

    /// The normalized Schmidl-Cox metric `M = |P|^2/(E1*E2)` from the current
    /// sums.
    fn metric(&self) -> f32 {
        let denom = (self.e1 * self.e2).max(1e-20);
        self.p.norm_sqr() / denom
    }

    /// Rebuild the sliding sums and their energy peak from the current ring.
    fn sum_ring(&mut self) {
        let l = self.coarse.lag;
        let mut p = Complex32::new(0.0, 0.0);
        let mut e1 = 0.0f32;
        let mut e2 = 0.0f32;
        for m in 0..l {
            let a = self.ring[m];
            let b = self.ring[m + l];
            p += a.conj() * b;
            e1 += a.norm_sqr();
            e2 += b.norm_sqr();
        }
        self.p = p;
        self.e1 = e1;
        self.e2 = e2;
        self.energy_peak = e1.max(e2);
    }

    /// Fine CFO estimate (`estimate_cfo_fine`) from the ring's CURRENT
    /// contents. Whenever `evaluate_metric` runs, `self.ring` holds exactly
    /// `2*coarse.lag` analytic samples spanning the window `[self.d, self.d+2*coarse.lag)`
    /// (see the recurrence comment in `ingest_analytic_sample`), which is exactly the
    /// analytic window `estimate_cfo_fine` needs for `coarse_start = 0`. The
    /// coarse stage's FFT size, cyclic prefix and sample rate all scale by the
    /// same decimation factor, so the bin spacing and the estimate's ambiguity
    /// step are the same as at the full rate.
    ///
    /// Reads the ring in place: `make_contiguous` rotates the storage without
    /// allocating (the ring never outgrows its capacity) and leaves the
    /// logical order, which every other ring access uses, unchanged.
    fn estimate_fine_from_ring(&mut self) -> f32 {
        let symbol_len = self.coarse.fft_size + self.coarse.cp_samples;
        let sample_rate = self.coarse.sample_rate;
        super::sync::estimate_cfo_fine(self.ring.make_contiguous(), 0, symbol_len, sample_rate)
    }

    /// Try to resolve any pending candidates now that more history may have
    /// arrived. Leaves still-unresolvable entries in place for a future call.
    fn resolve_pending(&mut self, out: &mut Vec<SyncCandidate>) {
        let mut i = 0;
        while i < self.pending.len() {
            let (peak, cfo_hz) = self.pending[i];
            if self.try_resolve_one(peak, cfo_hz, out) {
                self.pending.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Attempt confirm + first-path refinement for a coarse peak estimate.
    /// Returns `true` if resolved (whether accepted or rejected — in which
    /// case nothing is pushed to `out`), or `false` if more future samples
    /// are still needed (caller should keep it pending).
    ///
    /// `fine_hz` is the wrapped fine CFO estimate captured at this peak (see
    /// `estimate_fine_from_ring`); per the locked order (coarse peak -> CFO
    /// estimate -> derotate -> confirm/refine), the confirmation window is
    /// derotated by each integer-step hypothesis BEFORE correlating against the cached
    /// reference preamble, so a real mistune doesn't rot the confirm xcorr.
    ///
    /// COP-294: each hypothesis gets two scores from one fused loop. The
    /// real-part score `|corr| / sqrt(ref_energy * sig_e)` is the pre-COP-294
    /// one, and it depends on the residual carrier phase at the window's
    /// absolute stream position. The magnitude score
    /// `|corr + j*corr_im| / sqrt(ref_energy * H)`, with `H` the window's
    /// `0.5 * |z|^2` energy, does not. Both scores pick a winner over the
    /// hypotheses with the same tie rule. When the winners agree, the
    /// real-part winner is used unchanged; otherwise the magnitude winner's
    /// score, timing and CFO are used. Without this, on `vhf_wide` the
    /// j = +/-2 hypotheses (94.1 Hz away, near one period of the even-bin
    /// preamble comb) out-scored the truth for about half of all frames on a
    /// long-lived receiver (`docs/adr/012-cop128-cfo-hypothesis-search.md`).
    ///
    /// Fast path (COP-285): the hypothesis search runs as an FFT
    /// cross-correlation (see `confirm_hypotheses_fft`); in debug builds a
    /// dual-run comparator re-checks every decision against the retained
    /// time-domain reference implementation below. The FFT path computes
    /// both COP-294 scores per hypothesis from one complex correlation and
    /// applies the same agreement rule.
    fn try_resolve_one(
        &mut self,
        coarse_peak: u64,
        fine_hz: f32,
        out: &mut Vec<SyncCandidate>,
    ) -> bool {
        let cp = self.profile.cp_samples as u64;
        let ref_len = self.reference.len() as u64;
        let lo = coarse_peak.saturating_sub(cp);
        let hi = coarse_peak + cp;
        let needed_end = hi + ref_len;

        if needed_end > self.total_pushed {
            return false;
        }
        let lo = lo.max(self.history_base);
        if lo > hi {
            // Already evicted the data we would have needed (shouldn't happen
            // given `retain_samples`'s margin) — drop rather than search a
            // backwards/empty range.
            return true;
        }

        // `perf-instrument`: time the WHOLE confirmation (window copy,
        // scratch acquisition, analytic-signal pass, hypothesis search and
        // candidate selection), not only the hypothesis search. The batch
        // path builds a fresh detector per decode, so whatever a detector
        // acquires belongs in the measured share. The transforms and
        // rotation tables are planned once per process (`shared_confirm_plan`)
        // and the working buffers come from a per-thread pool (COP-301), so
        // neither is a per-decode cost after the first decode on a thread.
        #[cfg(feature = "perf-instrument")]
        let confirm_started = std::time::Instant::now();

        let window_start = (lo - self.history_base) as usize;
        let window_len = (needed_end - lo) as usize;
        // Absolute (not window-local) sample index as the phase origin. The
        // real-part score falls with the cosine of the residual carrier phase,
        // and the COP-285 and COP-294 pins and the golden vectors were recorded
        // with this origin (ADR-012); COP-295 computes it exactly in `f64`. The
        // modem's later `remove_cfo` counts from its own slice's index 0 and the
        // decoder's pilots absorb a constant phase, so decoding does not depend
        // on this choice; only this confirm score does.
        //
        // COP-285: a full-length confirm window reuses the shared plan's
        // exact-length transform for the analytic-signal pass (`ref_len +
        // 2*cp`); COP-301 copies it straight from the history into a pooled
        // buffer. A clamped-short window (rare, only when history eviction
        // ate the front of the search range) falls back to planning one of
        // its own, as before.
        let params = self.confirm_params();
        let full = window_len == params.window_size;
        let window = self.history.range(window_start..window_start + window_len);
        let analytic = if full {
            let scratch = confirm_scratch_slot(&mut self.confirm_scratch, params, &self.reference);
            scratch.full_window_analytic(window.copied())
        } else {
            let raw_window: Vec<f32> = window.copied().collect();
            super::sync::analytic_signal(&raw_window)
        };
        let search = self.confirm_hypotheses_fft(&analytic, lo, hi, fine_hz, window_len);
        if full {
            self.return_analytic(analytic);
        }

        #[cfg(debug_assertions)]
        let fast_scores = search.scores.clone();
        let candidate = confirm_candidate(search, lo, cp);
        #[cfg(feature = "perf-instrument")]
        crate::perf::note_confirmation(confirm_started.elapsed());

        #[cfg(debug_assertions)]
        self.debug_compare_with_reference(
            coarse_peak,
            fine_hz,
            candidate.as_ref(),
            &fast_scores,
            lo,
        );

        if let Some(candidate) = candidate {
            out.push(candidate);
        }
        true
    }

    /// Debug-only dual-run comparator (COP-285, COP-375). Accept/reject and
    /// CFO must match exactly, and best scores within CONFIRM_SCORE_TOLERANCE.
    /// Frame starts must match except for adjacent positions that both paths
    /// score within that tolerance. Release builds run only the fast path.
    #[cfg(debug_assertions)]
    fn debug_compare_with_reference(
        &mut self,
        coarse_peak: u64,
        fine_hz: f32,
        fast: Option<&SyncCandidate>,
        fast_scores: &[f32],
        lo: u64,
    ) {
        let (reference, reference_scores) = self.try_resolve_one_reference(coarse_peak, fine_hz);
        if let Err(message) =
            compare_confirmations(fast, fast_scores, reference.as_ref(), &reference_scores, lo)
        {
            panic!("COP-285 comparator: {message} (coarse_peak {coarse_peak}, fine {fine_hz})");
        }
    }

    /// The retained time-domain reference confirmation (COP-285). This is the
    /// original `try_resolve_one` loop, moved here verbatim when the FFT fast
    /// path replaced it, and kept as the scenario-2 oracle: the debug
    /// comparator above and the `fast_confirmation_matches_reference` test
    /// both check the fast path against it. Compiled in release too (so the
    /// release test run can still exercise it), but outside tests and debug
    /// builds nothing calls it.
    #[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
    fn try_resolve_one_reference(
        &mut self,
        coarse_peak: u64,
        fine_hz: f32,
    ) -> (Option<SyncCandidate>, Vec<f32>) {
        let cp = self.profile.cp_samples as u64;
        let ref_len = self.reference.len() as u64;
        let lo = coarse_peak.saturating_sub(cp);
        let hi = coarse_peak + cp;
        let needed_end = hi + ref_len;

        if needed_end > self.total_pushed {
            return (None, Vec::new());
        }
        let lo = lo.max(self.history_base);
        if lo > hi {
            // Already evicted the data we would have needed (shouldn't happen
            // given `retain_samples`'s margin) — drop rather than search a
            // backwards/empty range.
            return (None, Vec::new());
        }

        let window_start = (lo - self.history_base) as usize;
        let window_len = (needed_end - lo) as usize;
        let raw_window: Vec<f32> = self
            .history
            .iter()
            .skip(window_start)
            .take(window_len)
            .copied()
            .collect();
        // Absolute (not window-local) sample index as the phase origin, the
        // same as the fast path (see `try_resolve_one`): the real-part score
        // depends on it, and the recorded pins use it (ADR-012, COP-295).
        let analytic = super::sync::analytic_signal(&raw_window);
        let search = self.confirm_hypotheses_reference(&analytic, lo, hi, fine_hz);
        let scores = search.scores.clone();
        (confirm_candidate(search, lo, cp), scores)
    }

    /// The retained time-domain hypothesis search (COP-285): for each of the
    /// nine CFO hypotheses, derotate the analytic window and correlate the
    /// reference preamble at every timing position by direct summation,
    /// recomputing the window energy at every position. This is main's
    /// COP-294 dual-score loop verbatim (real-part and magnitude winners,
    /// agreement rule), so it is the oracle the FFT fast path is checked
    /// against; ~27 million multiply-adds per call on `hf_standard`.
    #[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
    fn confirm_hypotheses_reference(
        &self,
        analytic: &[Complex32],
        lo: u64,
        hi: u64,
        fine_hz: f32,
    ) -> HypothesisWinner {
        let delta =
            self.coarse.sample_rate / (self.coarse.fft_size + self.coarse.cp_samples) as f32;
        let n_positions = (hi - lo + 1) as usize;
        let span = self.reference.len();
        // `H(start)`: the analytic window's `0.5 * |z|^2` energy over one
        // reference span. Derotation does not change `|z|`, so one prefix sum
        // serves every hypothesis.
        let mut half_energy_prefix = Vec::with_capacity(analytic.len() + 1);
        let mut acc = 0.0f64;
        half_energy_prefix.push(acc);
        for z in analytic {
            acc += 0.5 * f64::from(z.norm_sqr());
            half_energy_prefix.push(acc);
        }
        let half_energy =
            |start: usize| (half_energy_prefix[start + span] - half_energy_prefix[start]) as f32;
        let mut real_winner = HypothesisWinner::new(fine_hz);
        let mut mag_winner = HypothesisWinner::new(fine_hz);
        for j in -CFO_HYPOTHESIS_STEPS..=CFO_HYPOTHESIS_STEPS {
            let hypothesis = fine_hz + j as f32 * delta;
            let derotated =
                derotate_window(analytic, lo, hypothesis, self.profile.sample_rate as f32);
            let mut real_scores = Vec::with_capacity(n_positions);
            let mut mag_scores = Vec::with_capacity(n_positions);
            for start in 0..n_positions {
                let mut corr = 0.0f32;
                let mut sig_e = 0.0f32;
                let mut corr_im = 0.0f32;
                for (i, &r) in self.reference.iter().enumerate() {
                    let z = derotated[start + i];
                    let s = z.re;
                    // The pre-COP-294 accumulations, in the same order, so the
                    // real-part score differs from the pre-COP-294 search only
                    // by the `f64` derotation's rounding (COP-295).
                    corr += s * r;
                    sig_e += s * s;
                    corr_im += z.im * r;
                }
                real_scores.push(corr.abs() / (self.ref_energy * sig_e).sqrt().max(1e-20));
                mag_scores.push(
                    (corr * corr + corr_im * corr_im).sqrt()
                        / (self.ref_energy * half_energy(start)).sqrt().max(1e-20),
                );
            }
            real_winner.track(j, hypothesis, &mut real_scores);
            mag_winner.track(j, hypothesis, &mut mag_scores);
        }
        let chosen = if real_winner.j == mag_winner.j {
            real_winner
        } else {
            mag_winner
        };
        #[cfg(test)]
        let chosen = if self.pre_cop294_reference {
            self.pre_cop294_hypothesis_search(analytic, lo, fine_hz, delta, n_positions)
        } else {
            chosen
        };
        chosen
    }

    /// COP-285 fast path, restructured by COP-301: FFT cross-correlation of
    /// the reference preamble against every CFO hypothesis. The reference
    /// is real, so one complex correlation per hypothesis gives both COP-294
    /// inputs at every timing position: its real part is the real-part
    /// correlation and its magnitude is the complex-correlation magnitude.
    ///
    /// COP-301 rotates the reference instead of the window (the modulation
    /// property of correlation): the window is derotated once by `fine_hz`
    /// and transformed once, in `CONFIRM_PARTITIONS` overlapping segments,
    /// and each hypothesis correlates against the reference rotated by its
    /// offset from `fine_hz`, whose partition spectra the shared plan holds.
    /// One output phasor per position restores the absolute phase origin
    /// (COP-295). Each hypothesis then costs one short inverse transform.
    /// Only `2*cp + 1` lags are scored, so no partition's circular
    /// correlation wraps onto a scored lag. Window energies are `f64`
    /// sliding sums and near-silent positions are floored to a zero score
    /// (see `CONFIRM_ENERGY_FLOOR`). A clamped-short window (rare: only when
    /// history eviction ate the front of the search range) is zero-padded.
    fn confirm_hypotheses_fft(
        &mut self,
        analytic: &[Complex32],
        lo: u64,
        hi: u64,
        fine_hz: f32,
        window_len: usize,
    ) -> HypothesisWinner {
        const JS: [i32; (2 * CFO_HYPOTHESIS_STEPS + 1) as usize] = {
            let mut js = [0i32; (2 * CFO_HYPOTHESIS_STEPS + 1) as usize];
            let mut k = 0;
            while k < js.len() {
                js[k] = k as i32 - CFO_HYPOTHESIS_STEPS;
                k += 1;
            }
            js
        };
        #[cfg(debug_assertions)]
        debug::note_fast_confirmation();
        let chosen = self.confirm_hypotheses_fft_at(analytic, lo, hi, fine_hz, &JS, window_len);
        #[cfg(test)]
        let chosen = if self.pre_cop294_reference {
            let delta =
                self.coarse.sample_rate / (self.coarse.fft_size + self.coarse.cp_samples) as f32;
            let n_positions = (hi - lo + 1) as usize;
            self.pre_cop294_hypothesis_search(analytic, lo, fine_hz, delta, n_positions)
        } else {
            chosen
        };
        chosen
    }

    /// The FFT confirmation over a caller-chosen hypothesis set: `js` are
    /// integer steps around `base_cfo` (`base_cfo + j*delta` each). The
    /// standard confirmation passes the full ±4 set; the narrow
    /// re-confirmation passes the trusted candidate's step and its two
    /// neighbours. Selection follows COP-294: a real-part winner and a
    /// magnitude winner, the real-part one when they agree on `j`.
    fn confirm_hypotheses_fft_at(
        &mut self,
        analytic: &[Complex32],
        lo: u64,
        hi: u64,
        base_cfo: f32,
        js: &[i32],
        window_len: usize,
    ) -> HypothesisWinner {
        let params = self.confirm_params();
        debug_assert!(
            window_len <= params.window_size && window_len <= analytic.len(),
            "confirm window longer than the transform"
        );
        let n_positions = (hi - lo + 1) as usize;
        let ref_len = self.reference.len();
        let ref_energy = self.ref_energy;
        let scratch = confirm_scratch_slot(&mut self.confirm_scratch, params, &self.reference);
        let window = &analytic[..window_len];
        scratch.prepare_window(window, lo, base_cfo, params.sample_rate);

        // `H(start)` for the magnitude score (COP-294): the analytic
        // window's `0.5 * |z|^2` energy over one reference span. Derotation
        // does not change `|z|`, so it is shared by every hypothesis, and so
        // is the magnitude denominator `sqrt(ref_energy * H)`.
        let ConfirmBuffers {
            squares,
            energies,
            mag_denoms,
            real_scores,
            mag_scores,
            ..
        } = &mut scratch.bufs;
        for (sq, z) in squares.iter_mut().zip(window) {
            *sq = 0.5 * f64::from(z.norm_sqr());
        }
        sliding_energies(
            &squares[..window_len],
            ref_len,
            &mut energies[..n_positions],
        );
        let half_floor = CONFIRM_ENERGY_FLOOR
            * energies[..n_positions]
                .iter()
                .fold(0.0f64, |m, &e| m.max(e));
        // Stored as reciprocals, so each hypothesis multiplies instead of
        // dividing; 0 marks a floored position.
        for (md, &h) in mag_denoms.iter_mut().zip(&energies[..n_positions]) {
            *md = if h <= half_floor {
                0.0
            } else {
                1.0 / (f64::from(ref_energy) * h).sqrt().max(1e-20) as f32
            };
        }
        let mut mag_scores = std::mem::take(mag_scores);
        let mut real_scores = std::mem::take(real_scores);

        // Every searched hypothesis's real-part energies first, `j` and
        // `-j` in one pass (COP-301 Phase 5); then the scoring loop runs in
        // the order of `js`, which the tie rule depends on.
        let mut origins = [Complex32::new(1.0, 0.0); HYPOTHESES];
        for &j in js {
            debug_assert!(
                j.abs() <= CFO_HYPOTHESIS_STEPS,
                "hypothesis step {j} outside the planned tables"
            );
            let hypothesis = base_cfo + j as f32 * params.delta;
            origins[(j + CFO_HYPOTHESIS_STEPS) as usize] =
                origin_phasor(hypothesis, base_cfo, lo, params.sample_rate);
        }
        scratch.fill_hypothesis_energies(js, &origins, window_len, n_positions);

        let mut real_winner = HypothesisWinner::new(base_cfo);
        let mut mag_winner = HypothesisWinner::new(base_cfo);
        for &j in js {
            let hypothesis = base_cfo + j as f32 * params.delta;
            let ji = (j + CFO_HYPOTHESIS_STEPS) as usize;
            let origin = origins[ji];
            scratch.correlate_hypothesis(j);

            let plan = &**scratch.plan;
            let bufs = &scratch.bufs;
            let stride = bufs.hyp_energies.len() / HYPOTHESES;
            let energies = &bufs.hyp_energies[ji * stride..][..n_positions];
            let floor = CONFIRM_ENERGY_FLOOR * energies.iter().fold(0.0f64, |m, &e| m.max(e));
            let turn = &plan.turns[j.unsigned_abs() as usize][..n_positions];
            let sign = if j < 0 { -1.0f32 } else { 1.0 };
            real_scores.resize(n_positions, 0.0);
            mag_scores.resize(n_positions, 0.0);
            // c_j[n] = origin * T_j[n] * q[n]; the factor has unit modulus,
            // so the magnitude is |q[n]| (`norm_sqr().sqrt()`, not the
            // `hypot` behind `Complex32::norm`).
            for (((((real, mag), q), t), &energy), &md) in real_scores
                .iter_mut()
                .zip(mag_scores.iter_mut())
                .zip(&bufs.q[..n_positions])
                .zip(turn)
                .zip(energies)
                .zip(&bufs.mag_denoms[..n_positions])
            {
                // `md` is the reciprocal magnitude denominator (0 = floored).
                let u = origin * Complex32::new(t.re, sign * t.im);
                let re = u.re * q.re - u.im * q.im;
                *real = if energy <= floor {
                    0.0
                } else {
                    re.abs() / (ref_energy * energy as f32).sqrt().max(1e-20)
                };
                *mag = q.norm_sqr().sqrt() * md;
            }
            real_winner.track(j, hypothesis, &mut real_scores);
            mag_winner.track(j, hypothesis, &mut mag_scores);
        }
        scratch.bufs.real_scores = real_scores;
        scratch.bufs.mag_scores = mag_scores;
        if real_winner.j == mag_winner.j {
            real_winner
        } else {
            mag_winner
        }
    }

    /// The confirmation geometry and hypothesis spacing this detector's
    /// plan is keyed by (COP-301).
    fn confirm_params(&self) -> ConfirmParams {
        ConfirmParams {
            window_size: self.reference.len() + 2 * self.profile.cp_samples,
            delta: self.coarse.sample_rate / (self.coarse.fft_size + self.coarse.cp_samples) as f32,
            sample_rate: self.profile.sample_rate as f32,
        }
    }

    /// Hand a full-length analytic window taken by
    /// `ConfirmScratch::full_window_analytic` back to the scratch's pool.
    fn return_analytic(&mut self, analytic: Vec<Complex32>) {
        if let Some(scratch) = self.confirm_scratch.as_mut() {
            scratch.bufs.analytic = analytic;
        }
    }

    fn evict_history(&mut self) {
        let default_keep_from = self.total_pushed.saturating_sub(self.retain_samples);
        let cp = self.profile.cp_samples as u64;
        let earliest_pending = self
            .pending
            .iter()
            .map(|&(p, _)| p.saturating_sub(cp))
            .min()
            .unwrap_or(u64::MAX);
        let keep_from = default_keep_from.min(earliest_pending);
        while self.history_base < keep_from && !self.history.is_empty() {
            self.history.pop_front();
            self.history_base += 1;
        }
    }
}

/// Most distinct confirmation plans the process-wide cache keeps (COP-285).
/// One plan exists per (profile, protocol version) preamble actually
/// confirmed against; a process uses one or two. The cap only bounds a
/// pathological caller cycling through many synthetic profiles: past it the
/// oldest plan is dropped and replanned on next use.
const CONFIRM_PLAN_CACHE_CAP: usize = 16;

/// How many segments the COP-301 confirmation splits the reference preamble
/// into. Each hypothesis's correlation is one inverse transform of the
/// summed segment products (partitioned convolution), at
/// `fast_transform_size(ceil(ref_len / 4) + 2*cp)` points: 1280 on
/// `hf_standard` against 3200 for the whole window.
const CONFIRM_PARTITIONS: usize = 4;

/// The number of CFO hypotheses the plan holds tables for, `-STEPS..=STEPS`.
const HYPOTHESES: usize = (2 * CFO_HYPOTHESIS_STEPS + 1) as usize;

/// What a confirmation plan is keyed by besides the reference (COP-301):
/// the confirm window size `ref_len + 2*cp`, the hypothesis spacing `delta`
/// and the sample rate the rotation tables are computed at.
#[derive(Debug, Clone, Copy)]
struct ConfirmParams {
    window_size: usize,
    delta: f32,
    sample_rate: f32,
}

/// The immutable half of the FFT confirmation (COP-285, restructured by
/// COP-301): the exact-length analytic-signal transform, the partition
/// transform, each hypothesis's rotation table, and the partition spectra
/// of the reference rotated by each hypothesis offset. Built once per
/// distinct (reference, window size, `delta`, sample rate) and shared by
/// every detector through `shared_confirm_plan`: the batch decode path
/// builds a fresh `SyncDetector` per decode, so planning these per detector
/// would be a per-decode cost (COP-296 decision, option B).
#[derive(Debug)]
struct ConfirmPlan {
    /// The reference preamble the spectra were computed from, the cache key
    /// together with `analytic_fft`'s size and the two bit patterns below.
    reference: Vec<f32>,
    /// `delta.to_bits()` and `sample_rate.to_bits()` of `ConfirmParams`.
    delta_bits: u32,
    rate_bits: u32,
    /// Transform of exactly the confirm window's length (`ref_len + 2*cp`),
    /// for the analytic-signal pass, whose output must match the
    /// reference implementation's `analytic_signal` on the same window
    /// (a 5-smooth size moves two pinned VHF scores; COP-301). Used only
    /// for an odd window size; its size is also the cache key.
    analytic_fft: FftProcessor,
    /// The same exact-length analytic signal from two half-length
    /// transforms (real-FFT packing, COP-301 Phase 5), for an even window
    /// size (every shipped profile). `None` for an odd size.
    real_analytic: Option<super::sync::RealAnalytic>,
    /// Partition transform: `fast_transform_size(part_len + 2*cp)` points.
    part_fft: FftProcessor,
    /// Number of reference segments (`CONFIRM_PARTITIONS`).
    parts: usize,
    /// Reference samples per segment, `ceil(ref_len / parts)`.
    part_len: usize,
    /// `turns[j][m] = e^{-i 2 pi e_j m / fs}` for `j` in `0..=STEPS` and
    /// `m` below the window size, with `e_j = f64(j as f32 * delta)`.
    /// `T_{-j}` is `conj(T_j)` exactly, because `f32` negation is exact.
    turns: Vec<Vec<Complex32>>,
    /// `S_{j,k} = conj(FFT(conj(r[kP..kP+P] * T_j)))`, zero-padded, for all
    /// nine `j` (index `(j + STEPS) * parts + k`, each `part_fft.size()`
    /// long). Conjugating the transform of the conjugate is what makes the
    /// product a correlation against `r * T_j`; `r * conj(T_j)` would pick
    /// the mirror hypothesis.
    spectra: Vec<Complex32>,
}

impl ConfirmPlan {
    fn new(window_size: usize, reference: &[f32], delta: f32, sample_rate: f32) -> Self {
        use num_complex::Complex64;
        use std::f64::consts::TAU;
        let ref_len = reference.len();
        let lags = window_size.saturating_sub(ref_len);
        let parts = CONFIRM_PARTITIONS;
        let part_len = ref_len.div_ceil(parts).max(1);
        let part_fft = FftProcessor::new(fast_transform_size(part_len + lags));
        let np = part_fft.size();
        let turns: Vec<Vec<Complex32>> = (0..=CFO_HYPOTHESIS_STEPS)
            .map(|j| {
                let offset = f64::from(j as f32 * delta);
                let step = -TAU * offset / f64::from(sample_rate);
                let advance = Complex64::from_polar(1.0, step);
                let mut phasor = Complex64::new(1.0, 0.0);
                (0..window_size)
                    .map(|m| {
                        // Re-anchor the f64 recurrence every 512 samples.
                        if m % 512 == 0 {
                            phasor = Complex64::from_polar(1.0, step * m as f64);
                        }
                        let t = Complex32::new(phasor.re as f32, phasor.im as f32);
                        phasor *= advance;
                        t
                    })
                    .collect()
            })
            .collect();
        let hypotheses = (2 * CFO_HYPOTHESIS_STEPS + 1) as usize;
        let mut spectra = vec![Complex32::new(0.0, 0.0); hypotheses * parts * np];
        let mut segment = vec![Complex32::new(0.0, 0.0); np];
        let mut scratch = vec![Complex32::new(0.0, 0.0); part_fft.scratch_len()];
        for (ji, j) in (-CFO_HYPOTHESIS_STEPS..=CFO_HYPOTHESIS_STEPS).enumerate() {
            for k in 0..parts {
                segment.fill(Complex32::new(0.0, 0.0));
                for (t, s) in segment.iter_mut().enumerate().take(part_len) {
                    let i = k * part_len + t;
                    if i >= ref_len {
                        break;
                    }
                    *s = (turn_at(&turns, j, i) * reference[i]).conj();
                }
                let out = &mut spectra[(ji * parts + k) * np..][..np];
                part_fft.forward_into(&segment, out, &mut scratch);
                for v in out.iter_mut() {
                    *v = v.conj();
                }
            }
        }
        Self {
            reference: reference.to_vec(),
            delta_bits: delta.to_bits(),
            rate_bits: sample_rate.to_bits(),
            analytic_fft: FftProcessor::new(window_size),
            real_analytic: super::sync::RealAnalytic::new(window_size),
            part_fft,
            parts,
            part_len,
            turns,
            spectra,
        }
    }

    /// Partition spectrum `S_{j,k}`.
    fn spectrum(&self, j: i32, k: usize) -> &[Complex32] {
        let np = self.part_fft.size();
        let ji = (j + CFO_HYPOTHESIS_STEPS) as usize;
        &self.spectra[(ji * self.parts + k) * np..][..np]
    }
}

/// `T_j[m]` from tables stored for `j >= 0` only.
#[inline]
fn turn_at(turns: &[Vec<Complex32>], j: i32, m: usize) -> Complex32 {
    let t = turns[j.unsigned_abs() as usize][m];
    if j < 0 {
        t.conj()
    } else {
        t
    }
}

/// The phasor `e^{-i 2 pi frac(d lo / fs)}` that carries a reference-rotated
/// correlation from window-local phase to the absolute stream origin
/// (COP-295), with `d = f64(hypothesis) - f64(base_cfo)` reduced in `f64`
/// like `window_phase`.
fn origin_phasor(hypothesis: f32, base_cfo: f32, lo: u64, sample_rate: f32) -> Complex32 {
    use std::f64::consts::TAU;
    let offset = f64::from(hypothesis) - f64::from(base_cfo);
    let cycles = (offset / f64::from(sample_rate) * lo as f64).rem_euclid(1.0);
    let ph = -TAU * cycles;
    Complex32::new(ph.cos() as f32, ph.sin() as f32)
}

/// `out[n] = sum_{i < span} a[n + i]` in `f64` as a sliding sum: eight
/// accumulators for the first span, then one add of the independent
/// difference `a[n + span - 1] - a[n - 1]` per position (one dependent add,
/// not two). `a` must hold at least `out.len() + span - 1` values.
fn sliding_energies(a: &[f64], span: usize, out: &mut [f64]) {
    if out.is_empty() {
        return;
    }
    let mut lanes = [0.0f64; 8];
    let head = &a[..span];
    let mut chunks = head.chunks_exact(8);
    for c in &mut chunks {
        for (lane, &v) in lanes.iter_mut().zip(c) {
            *lane += v;
        }
    }
    for (lane, &v) in lanes.iter_mut().zip(chunks.remainder()) {
        *lane += v;
    }
    let mut acc = ((lanes[0] + lanes[1]) + (lanes[2] + lanes[3]))
        + ((lanes[4] + lanes[5]) + (lanes[6] + lanes[7]));
    out[0] = acc;
    for ((o, &new), &old) in out.iter_mut().skip(1).zip(&a[span..]).zip(a) {
        acc += new - old;
        *o = acc;
    }
}

/// The smallest multiple of 64 at or above `min` whose factors are all 2, 3
/// and 5 (COP-285): a size the FFT splits into small, mostly radix-2 stages.
/// Measured in release on x86-64: 3200 points transform in about 5 us,
/// against 12 us for `hf_standard`'s exact 3120 (a factor of 13) and 10 us
/// for 3125 (5^5). Correlating at a size above the confirm window only adds
/// zero padding: every scored position reads samples below the window
/// length, so the circular correlation never wraps.
fn fast_transform_size(min: usize) -> usize {
    let is_5_smooth = |mut n: usize| {
        for p in [2, 3, 5] {
            while n % p == 0 {
                n /= p;
            }
        }
        n == 1
    };
    (min.max(1).div_ceil(64)..)
        .map(|m| 64 * m)
        .find(|&n| is_5_smooth(n))
        .expect("5-smooth multiples of 64 are unbounded")
}

/// The process-wide confirmation plan for `params` against `reference`,
/// planned on first use and shared afterwards. A plan is immutable once
/// built, so a poisoned lock (a panic in another thread while it held the
/// list) leaves nothing half-written and is recovered.
fn shared_confirm_plan(params: ConfirmParams, reference: &[f32]) -> Arc<ConfirmPlan> {
    static PLANS: OnceLock<Mutex<Vec<Arc<ConfirmPlan>>>> = OnceLock::new();
    let plans = PLANS.get_or_init(|| Mutex::new(Vec::new()));
    let mut plans = plans.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(plan) = plans.iter().find(|p| {
        p.analytic_fft.size() == params.window_size
            && p.delta_bits == params.delta.to_bits()
            && p.rate_bits == params.sample_rate.to_bits()
            && p.reference == reference
    }) {
        return Arc::clone(plan);
    }
    let plan = Arc::new(ConfirmPlan::new(
        params.window_size,
        reference,
        params.delta,
        params.sample_rate,
    ));
    if plans.len() >= CONFIRM_PLAN_CACHE_CAP {
        plans.remove(0);
    }
    plans.push(Arc::clone(&plan));
    plan
}

/// The confirmation's working buffers (COP-301). Every buffer is fully
/// written before it is read on each use. No `Drop` of its own: the pool
/// slot holds one, and a `Drop` here would recurse when the slot is full.
#[derive(Debug, Default)]
struct ConfirmBuffers {
    /// Full-length window: real input, then its analytic signal.
    analytic: Vec<Complex32>,
    /// Analytic-signal spectrum.
    spectrum: Vec<Complex32>,
    /// rustfft scratch for `analytic_fft`.
    analytic_scratch: Vec<Complex32>,
    /// The window derotated by the base CFO estimate.
    base: Vec<Complex32>,
    /// One zero-padded segment of `base`, staged for its transform.
    segment: Vec<Complex32>,
    /// The `parts` segment spectra, back to back.
    packed: Vec<Complex32>,
    /// Sum of the segment spectra times one hypothesis's spectra.
    acc: Vec<Complex32>,
    /// Inverse of `acc`: the reference-rotated correlation `q`.
    q: Vec<Complex32>,
    /// rustfft scratch for `part_fft`.
    part_scratch: Vec<Complex32>,
    /// Per-sample energies feeding `sliding_energies`: `0.5 * |z|^2` of
    /// the window, then a hypothesis's squared real part.
    squares: Vec<f64>,
    /// The squared real parts of hypothesis `-j` in the paired pass.
    squares_neg: Vec<f64>,
    /// Per-position half energies `H[n]` of the window.
    energies: Vec<f64>,
    /// Per-position real-part energies of every hypothesis, at
    /// `(j + STEPS) * positions` (filled before the scoring loop).
    hyp_energies: Vec<f64>,
    /// Hoisted reciprocal magnitude-score denominators (0 where floored).
    mag_denoms: Vec<f32>,
    /// Score buffers swapped with the winners' (`HypothesisWinner::track`).
    real_scores: Vec<f32>,
    mag_scores: Vec<f32>,
}

impl ConfirmBuffers {
    /// Lengths `new` gives the fixed-size buffers for `plan`.
    fn sizes(plan: &ConfirmPlan) -> [usize; 13] {
        let w = plan.analytic_fft.size();
        let np = plan.part_fft.size();
        let positions = w.saturating_sub(plan.reference.len()) + 1;
        let analytic_scratch = plan.analytic_fft.scratch_len().max(
            plan.real_analytic
                .as_ref()
                .map_or(0, super::sync::RealAnalytic::scratch_len),
        );
        [
            w,
            w,
            analytic_scratch,
            w,
            np,
            plan.parts * np,
            np,
            np,
            plan.part_fft.scratch_len(),
            w,
            positions,
            w,
            HYPOTHESES * positions,
        ]
    }

    fn lens(&self) -> [usize; 13] {
        [
            self.analytic.len(),
            self.spectrum.len(),
            self.analytic_scratch.len(),
            self.base.len(),
            self.segment.len(),
            self.packed.len(),
            self.acc.len(),
            self.q.len(),
            self.part_scratch.len(),
            self.squares.len(),
            self.energies.len().min(self.mag_denoms.len()),
            self.squares_neg.len(),
            self.hyp_energies.len(),
        ]
    }

    fn new(plan: &ConfirmPlan) -> Self {
        let [w, _, analytic_scratch, _, np, packed, _, _, part_scratch, _, positions, _, hyp] =
            Self::sizes(plan);
        let zero = Complex32::new(0.0, 0.0);
        Self {
            analytic: vec![zero; w],
            spectrum: vec![zero; w],
            analytic_scratch: vec![zero; analytic_scratch],
            base: vec![zero; w],
            segment: vec![zero; np],
            packed: vec![zero; packed],
            acc: vec![zero; np],
            q: vec![zero; np],
            part_scratch: vec![zero; part_scratch],
            squares: vec![0.0; w],
            squares_neg: vec![0.0; w],
            energies: vec![0.0; positions],
            hyp_energies: vec![0.0; hyp],
            mag_denoms: vec![0.0; positions],
            real_scores: Vec::with_capacity(positions),
            mag_scores: Vec::with_capacity(positions),
        }
    }
}

thread_local! {
    /// One spare set of confirmation buffers per thread (COP-301). Batch
    /// decode builds a fresh detector per decode; the next detector on the
    /// thread takes the previous one's buffers instead of allocating.
    static SPARE_CONFIRM_BUFFERS: std::cell::RefCell<Option<ConfirmBuffers>> =
        const { std::cell::RefCell::new(None) };
}

/// The detector's confirmation scratch, created on first use.
fn confirm_scratch_slot<'a>(
    slot: &'a mut Option<ConfirmScratch>,
    params: ConfirmParams,
    reference: &[f32],
) -> &'a mut ConfirmScratch {
    slot.get_or_insert_with(|| ConfirmScratch::new(params, reference))
}

/// Per-detector FFT confirmation scratch (COP-285, COP-301): the shared
/// plan and this detector's working buffers, which come from and go back
/// to a one-slot per-thread pool.
#[derive(Debug)]
struct ConfirmScratch {
    /// rustfft's `Arc<dyn Fft<f32>>` plans are not `UnwindSafe` or
    /// `RefUnwindSafe`, and holding them bare would strip both traits from
    /// the public `SyncDetector` (a semver break). The assertion holds
    /// because a panic cannot leave this scratch in a state a later call
    /// reads: the plan is immutable once built and only used through `&`,
    /// and every buffer in `bufs` is fully written before it is read.
    plan: AssertUnwindSafe<Arc<ConfirmPlan>>,
    bufs: ConfirmBuffers,
}

impl ConfirmScratch {
    fn new(params: ConfirmParams, reference: &[f32]) -> Self {
        let plan = shared_confirm_plan(params, reference);
        let wanted = ConfirmBuffers::sizes(&plan);
        let spare = SPARE_CONFIRM_BUFFERS
            .try_with(|slot| {
                let mut slot = slot.try_borrow_mut().ok()?;
                if slot.as_ref().is_some_and(|b| b.lens() == wanted) {
                    slot.take()
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        let bufs = spare.unwrap_or_else(|| ConfirmBuffers::new(&plan));
        Self {
            plan: AssertUnwindSafe(plan),
            bufs,
        }
    }

    /// Copy a full-length window (exactly the plan's window size) into the
    /// pooled buffer, compute its analytic signal there and hand the buffer
    /// out for the search; `SyncDetector::return_analytic` puts it back.
    /// An even window takes the half-length real-input path (COP-301
    /// Phase 5): same spectrum mask, real part exact, imaginary part equal
    /// to the oracle's `analytic_signal` to `f32` rounding.
    fn full_window_analytic(&mut self, samples: impl Iterator<Item = f32>) -> Vec<Complex32> {
        let mut buf = std::mem::take(&mut self.bufs.analytic);
        let w = self.plan.analytic_fft.size();
        if buf.len() != w {
            buf = vec![Complex32::new(0.0, 0.0); w];
        }
        for (z, s) in buf.iter_mut().zip(samples) {
            *z = Complex32::new(s, 0.0);
        }
        if let Some(real) = &self.plan.real_analytic {
            real.analytic_into(
                &mut buf,
                &mut self.bufs.spectrum,
                &mut self.bufs.analytic_scratch,
            );
        } else {
            super::sync::analytic_signal_into(
                &self.plan.analytic_fft,
                &mut buf,
                &mut self.bufs.spectrum,
                &mut self.bufs.analytic_scratch,
            );
        }
        buf
    }

    /// Once per confirmation: derotate the window by `base_cfo` from the
    /// exact absolute origin and transform its `parts` segments.
    fn prepare_window(&mut self, window: &[Complex32], lo: u64, base_cfo: f32, sample_rate: f32) {
        let plan = &**self.plan;
        let bufs = &mut self.bufs;
        let np = plan.part_fft.size();
        let w = window.len();
        let base = &mut bufs.base[..w];
        derotate_window_fast(window, lo, base_cfo, sample_rate, base);
        for k in 0..plan.parts {
            let start = k * plan.part_len;
            bufs.segment.fill(Complex32::new(0.0, 0.0));
            if start < w {
                let end = (start + np).min(w);
                bufs.segment[..end - start].copy_from_slice(&base[start..end]);
            }
            plan.part_fft.forward_into(
                &bufs.segment,
                &mut bufs.packed[k * np..][..np],
                &mut bufs.part_scratch,
            );
            #[cfg(debug_assertions)]
            debug::note_confirm_forward();
        }
    }

    /// One hypothesis `j`: `q[n] = sum_i base[n+i] r[i] T_j[i]` into
    /// `bufs.q` (one inverse transform of the summed segment products).
    fn correlate_hypothesis(&mut self, j: i32) {
        let plan = &**self.plan;
        let bufs = &mut self.bufs;
        let np = plan.part_fft.size();
        for k in 0..plan.parts {
            let spectrum = plan.spectrum(j, k);
            let segment = &bufs.packed[k * np..][..np];
            if k == 0 {
                for ((a, x), s) in bufs.acc.iter_mut().zip(segment).zip(spectrum) {
                    *a = x * s;
                }
            } else {
                for ((a, x), s) in bufs.acc.iter_mut().zip(segment).zip(spectrum) {
                    *a += x * s;
                }
            }
        }
        plan.part_fft
            .inverse_into(&bufs.acc, &mut bufs.q, &mut bufs.part_scratch);
        #[cfg(debug_assertions)]
        debug::note_confirm_inverse();
    }

    /// The per-hypothesis kernel (COP-301 Phase 2): the real-part energies
    /// `E_j[n] = sum_i re(base[n+i] T_j[n+i] o)^2` of one hypothesis into
    /// `bufs.energies`, for `n < n_positions`. The scoring loop uses
    /// `fill_hypothesis_energies`; this is the reference the tests check
    /// it and the partitioned correlation against.
    #[cfg(test)]
    fn hypothesis_energies(
        &mut self,
        j: i32,
        origin: Complex32,
        window_len: usize,
        n_positions: usize,
    ) {
        let plan = &**self.plan;
        let bufs = &mut self.bufs;
        real_part_squares(
            &bufs.base[..window_len],
            &plan.turns[j.unsigned_abs() as usize][..window_len],
            if j < 0 { -1.0 } else { 1.0 },
            origin,
            &mut bufs.squares[..window_len],
        );
        sliding_energies(
            &bufs.squares[..window_len],
            plan.reference.len(),
            &mut bufs.energies[..n_positions],
        );
    }

    /// Fill `bufs.hyp_energies` for every `j` in `js` before the scoring
    /// loop (COP-301 Phase 5). `origins` is indexed by `j + STEPS`. For a
    /// step `m > 0` whose `m` and `-m` are both searched, one pass forms
    /// `base * T_m` and `base * conj(T_m)` from the same four products, so
    /// both energy vectors equal the per-hypothesis kernel's bit for bit.
    fn fill_hypothesis_energies(
        &mut self,
        js: &[i32],
        origins: &[Complex32; HYPOTHESES],
        window_len: usize,
        n_positions: usize,
    ) {
        let plan = &**self.plan;
        let bufs = &mut self.bufs;
        let ref_len = plan.reference.len();
        let stride = bufs.hyp_energies.len() / HYPOTHESES;
        let index = |j: i32| (j + CFO_HYPOTHESIS_STEPS) as usize;
        for m in 0..=CFO_HYPOTHESIS_STEPS {
            let pos = js.contains(&m);
            let neg = m != 0 && js.contains(&-m);
            let turn = &plan.turns[m as usize][..window_len];
            let base = &bufs.base[..window_len];
            match (pos, neg) {
                (true, true) => {
                    paired_real_part_squares(
                        base,
                        turn,
                        origins[index(m)],
                        origins[index(-m)],
                        &mut bufs.squares[..window_len],
                        &mut bufs.squares_neg[..window_len],
                    );
                    sliding_energies(
                        &bufs.squares[..window_len],
                        ref_len,
                        &mut bufs.hyp_energies[index(m) * stride..][..n_positions],
                    );
                    sliding_energies(
                        &bufs.squares_neg[..window_len],
                        ref_len,
                        &mut bufs.hyp_energies[index(-m) * stride..][..n_positions],
                    );
                }
                (true, false) | (false, true) => {
                    let j = if pos { m } else { -m };
                    real_part_squares(
                        base,
                        turn,
                        if j < 0 { -1.0 } else { 1.0 },
                        origins[index(j)],
                        &mut bufs.squares[..window_len],
                    );
                    sliding_energies(
                        &bufs.squares[..window_len],
                        ref_len,
                        &mut bufs.hyp_energies[index(j) * stride..][..n_positions],
                    );
                }
                (false, false) => {}
            }
        }
    }
}

/// `squares[m] = re(base[m] * T * origin)^2` in `f64`, with `T` the turn
/// table entry (`sign` -1 conjugates it: `T_{-j} = conj(T_j)`). Each `f32`
/// real part squares exactly in `f64`.
fn real_part_squares(
    base: &[Complex32],
    turn: &[Complex32],
    sign: f32,
    origin: Complex32,
    squares: &mut [f64],
) {
    for ((sq, z), t) in squares.iter_mut().zip(base).zip(turn) {
        let y = z * Complex32::new(t.re, sign * t.im);
        let v = f64::from(y.re * origin.re - y.im * origin.im);
        *sq = v * v;
    }
}

/// [`real_part_squares`] for `T` and `conj(T)` at once (COP-301 Phase 5).
/// With `z = a + ib` and `T = c + id`, `z T = (ac - bd) + i(ad + bc)` and
/// `z conj(T) = (ac + bd) + i(bc - ad)`. IEEE negation is exact, so these
/// equal the products `real_part_squares` forms bit for bit (Rust never
/// fuses the multiply-adds).
fn paired_real_part_squares(
    base: &[Complex32],
    turn: &[Complex32],
    origin_pos: Complex32,
    origin_neg: Complex32,
    squares_pos: &mut [f64],
    squares_neg: &mut [f64],
) {
    for (((sp, sn), z), t) in squares_pos
        .iter_mut()
        .zip(squares_neg.iter_mut())
        .zip(base)
        .zip(turn)
    {
        let ac = z.re * t.re;
        let bd = z.im * t.im;
        let ad = z.re * t.im;
        let bc = z.im * t.re;
        let (pr, pi) = (ac - bd, ad + bc);
        let (nr, ni) = (ac + bd, bc - ad);
        let vp = f64::from(pr * origin_pos.re - pi * origin_pos.im);
        let vn = f64::from(nr * origin_neg.re - ni * origin_neg.im);
        *sp = vp * vp;
        *sn = vn * vn;
    }
}

impl Drop for ConfirmScratch {
    fn drop(&mut self) {
        let bufs = std::mem::take(&mut self.bufs);
        // `try_with`/`try_borrow_mut`: thread teardown and re-entrancy are
        // no-ops (the buffers are then just freed).
        let _ = SPARE_CONFIRM_BUFFERS.try_with(|slot| {
            if let Ok(mut slot) = slot.try_borrow_mut() {
                if slot.is_none() {
                    *slot = Some(bufs);
                }
            }
        });
    }
}

/// Apply the (unchanged) threshold and timing-anchor rules to a hypothesis
/// search's outcome: reject below `CONFIRM_THRESHOLD`, then prefer the
/// STRONGEST tap as the timing anchor (the composite channel's
/// energy-weighted arrival point) over the earliest-arriving one, UNLESS the
/// two are separated by more than half the cyclic prefix — see
/// `docs/adr/004-strongest-path-timing.md` for the full evidence trail.
/// Anchoring at the strongest tap keeps the 2D-pooled, sparse-pilot header
/// estimator's linear interpolation tracking a much better-conditioned
/// per-carrier response than anchoring at a possibly-much-weaker first
/// arrival does — measured directly to cut Watterson-Moderate/Poor header
/// decode failures on `hf_standard` levels 1-2 from a hard ~30% FER floor
/// back to matching (or beating) pre-Phase-1 levels, with real but
/// smaller/partial gains for levels 3-4, and zero AWGN cost (a single
/// dominant path, where the two anchors coincide). The `cp/2` bound
/// preserves the original first-path SAFETY intent (never anchor on a late,
/// dominant echo that could carry the FFT window dangerously close to
/// running out of cyclic-prefix margin) for delay spreads beyond anything
/// this codebase's own HF channel models produce (Watterson Poor's modeled
/// delay is 96 samples on this profile's 300-sample CP).
fn confirm_candidate(search: HypothesisWinner, lo: u64, cp: u64) -> Option<SyncCandidate> {
    let HypothesisWinner {
        score: best,
        idx: best_idx,
        j: _,
        cfo_hz,
        scores: xcorr,
    } = search;
    if best < CONFIRM_THRESHOLD {
        return None;
    }
    let strongest_abs = lo + best_idx as u64;
    let first_path_abs = find_first_path(&xcorr, lo, best);
    let local_peak_abs = if strongest_abs.abs_diff(first_path_abs) > cp / 2 {
        first_path_abs
    } else {
        strongest_abs
    };
    let frame_start = local_peak_abs.saturating_sub(TIMING_BACKOFF);
    Some(SyncCandidate {
        frame_start,
        cfo_hz,
        confirm_xcorr: best,
    })
}

/// Check that two confirmation paths agree, allowing only a scored adjacent tie.
#[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
fn compare_confirmations(
    fast: Option<&SyncCandidate>,
    fast_scores: &[f32],
    reference: Option<&SyncCandidate>,
    reference_scores: &[f32],
    lo: u64,
) -> Result<(), String> {
    let (fast, reference) = match (fast, reference) {
        (None, None) => return Ok(()),
        (Some(fast), Some(reference)) => (fast, reference),
        (fast, reference) => {
            return Err(format!(
                "accept/reject mismatch, fast candidate {fast:?}, reference candidate {reference:?}"
            ));
        }
    };
    if fast.cfo_hz.to_bits() != reference.cfo_hz.to_bits() {
        return Err(format!(
            "FFT confirmation CFO {} != reference {} (implies a different selected hypothesis j)",
            fast.cfo_hz, reference.cfo_hz
        ));
    }
    let score_delta = (fast.confirm_xcorr - reference.confirm_xcorr).abs();
    if !score_delta.is_finite() || score_delta > CONFIRM_SCORE_TOLERANCE {
        return Err(format!(
            "FFT confirmation score {} vs reference {} exceeds tolerance {CONFIRM_SCORE_TOLERANCE}",
            fast.confirm_xcorr, reference.confirm_xcorr
        ));
    }
    if fast.frame_start == reference.frame_start {
        return Ok(());
    }
    let anchors = || {
        let anchor = |frame_start: u64| {
            frame_start
                .checked_add(TIMING_BACKOFF)?
                .checked_sub(lo)
                .and_then(|index| usize::try_from(index).ok())
        };
        Some((anchor(fast.frame_start)?, anchor(reference.frame_start)?))
    };
    if let Some((a, b)) = anchors() {
        if let (Some(&fa), Some(&fb), Some(&ra), Some(&rb)) = (
            fast_scores.get(a),
            fast_scores.get(b),
            reference_scores.get(a),
            reference_scores.get(b),
        ) {
            if fast.frame_start > 0
                && reference.frame_start > 0
                && fast.frame_start.abs_diff(reference.frame_start) == 1
                && (fa - fb).abs() <= CONFIRM_SCORE_TOLERANCE
                && (ra - rb).abs() <= CONFIRM_SCORE_TOLERANCE
            {
                return Ok(());
            }
            return Err(format!(
                "FFT confirmation frame start {} != reference {}; not a tie: FFT scores {fa} at {a} and {fb} at {b}, reference scores {ra} at {a} and {rb} at {b}",
                fast.frame_start, reference.frame_start
            ));
        }
    }
    Err(format!(
        "FFT confirmation frame start {} != reference {}",
        fast.frame_start, reference.frame_start
    ))
}

/// Parameters of the coarse (Schmidl-Cox plateau) stage. `SyncDetector::new`
/// builds the identity stage: full rate, no filter. `new_prefiltered` builds a
/// band-pass decimated one with every length and rate divided by `decimation`.
#[derive(Debug)]
struct CoarseStage {
    /// Band-pass decimator ahead of the plateau search, if any.
    prefilter: Option<DecimatingFir>,
    /// Input samples per coarse-stage sample (1 with no pre-filter).
    decimation: u64,
    /// The pre-filter's group delay in input samples (0 with no pre-filter).
    prefilter_delay: u64,
    /// The Schmidl-Cox lag `L`, one OFDM symbol in coarse-stage samples.
    lag: usize,
    /// FFT size in coarse-stage samples, for the CFO estimate.
    fft_size: usize,
    /// Cyclic prefix in coarse-stage samples, for the CFO estimate.
    cp_samples: usize,
    /// Coarse-stage sample rate (Hz), for the CFO estimate.
    sample_rate: f32,
    /// Evaluate the metric every `stride` coarse-stage samples, which is one
    /// evaluation per `STRIDE` input samples in both stages.
    stride: u64,
}

/// Phase origin of one derotation window (COP-295): the phase at
/// `abs_start` in cycles, reduced to one cycle, and the hypothesis in cycles
/// per sample, both in `f64`. `abs_start as f64` is exact below 2^53, and
/// within ±250 Hz the reduced phase stays within 1e-6 cycles of the exact
/// value up to 2^40 samples (about 265 days at 48 kHz).
fn window_phase(abs_start: u64, cfo_hz: f32, sample_rate: f32) -> (f64, f64) {
    let cycles_per_sample = f64::from(cfo_hz) / f64::from(sample_rate);
    let start_cycles = (cycles_per_sample * abs_start as f64).rem_euclid(1.0);
    (start_cycles, cycles_per_sample)
}

/// De-rotate an analytic window by `e^{-j*2*pi*cfo_hz*t/sample_rate}`, using
/// `t = abs_start + i`, the ABSOLUTE stream sample index, as the phase
/// origin, not a window-local `i` starting at 0. `analytic[0]` is sample
/// `abs_start` of the overall stream.
///
/// The origin is computed exactly at any uptime (COP-295): `window_phase`
/// reduces the phase at `abs_start` to one cycle in `f64`, and each sample's
/// phase and `sin`/`cos` are `f64` too, so a receiver that has run for days
/// derotates a window to within `f32` rounding of a fresh one. Before
/// COP-295 the index and the phase were `f32`, and by 2^30 samples (6.2 h)
/// a 150 Hz hypothesis's phasor pointed the wrong way (ADR-012).
///
/// Returns the full complex product (COP-294): the confirm step's real-part
/// score reads its real part and its magnitude score the whole correlation.
fn derotate_window(
    analytic: &[Complex32],
    abs_start: u64,
    cfo_hz: f32,
    sample_rate: f32,
) -> Vec<Complex32> {
    use std::f64::consts::TAU;
    let (start, step) = window_phase(abs_start, cfo_hz, sample_rate);
    analytic
        .iter()
        .enumerate()
        .map(|(i, &z)| {
            let ph = -TAU * (start + step * i as f64);
            z * Complex32::new(ph.cos() as f32, ph.sin() as f32)
        })
        .collect()
}

/// `derotate_window` for the FFT fast path (COP-285), written into `out`
/// (COP-301). The per-sample `sin`/`cos` of `derotate_window` costs more
/// than the correlations themselves, so the phasor is advanced by `f64`
/// complex multiplies instead, as four interleaved chains each stepped by
/// four samples' rotation (independent chains pipeline). Each chain starts
/// from the same exact `window_phase` origin at every stream position
/// (COP-295), so the result differs from `derotate_window` only by rounding:
/// within 1e-6 per sample over a 3120-sample window
/// (`derotation_is_exact_at_every_stream_position`). Panics if `out` is
/// shorter than `analytic`.
fn derotate_window_fast(
    analytic: &[Complex32],
    abs_start: u64,
    cfo_hz: f32,
    sample_rate: f32,
    out: &mut [Complex32],
) {
    use num_complex::Complex64;
    use std::f64::consts::TAU;
    let out = &mut out[..analytic.len()];
    let (start, step) = window_phase(abs_start, cfo_hz, sample_rate);
    let mut chains: [Complex64; 4] =
        std::array::from_fn(|k| Complex64::from_polar(1.0, -TAU * (start + step * k as f64)));
    let advance = Complex64::from_polar(1.0, -TAU * 4.0 * step);
    let mut zs = analytic.chunks_exact(4);
    let mut os = out.chunks_exact_mut(4);
    for (z, o) in (&mut zs).zip(&mut os) {
        for k in 0..4 {
            let p = chains[k];
            o[k] = z[k] * Complex32::new(p.re as f32, p.im as f32);
            chains[k] = p * advance;
        }
    }
    for ((z, o), p) in zs.remainder().iter().zip(os.into_remainder()).zip(chains) {
        *o = z * Complex32::new(p.re as f32, p.im as f32);
    }
}

/// The best CFO hypothesis under one confirm score (COP-294): its peak
/// score, the peak's index in the window, its step `j`, its CFO and the score
/// at every timing position.
#[derive(Debug)]
struct HypothesisWinner {
    score: f32,
    idx: usize,
    j: i32,
    cfo_hz: f32,
    scores: Vec<f32>,
}

impl HypothesisWinner {
    /// No hypothesis tracked yet: score 0 at `j = 0` and the fine estimate.
    fn new(fine_hz: f32) -> Self {
        Self {
            score: 0.0,
            idx: 0,
            j: 0,
            cfo_hz: fine_hz,
            scores: Vec::new(),
        }
    }

    /// Offer hypothesis `j` (CFO `hypothesis`) with its per-position
    /// `scores`. Its peak is the first strict maximum above 0. It wins when
    /// the peak beats the current one by more than 1e-6, or ties within 1e-6
    /// with a smaller `|j|`, which is the pre-COP-294 rule. A winning
    /// `scores` buffer is swapped into the winner (COP-301), so the caller
    /// gets the previous winner's buffer back, possibly empty.
    fn track(&mut self, j: i32, hypothesis: f32, scores: &mut Vec<f32>) {
        let mut peak = 0.0f32;
        let mut peak_idx = 0;
        for (start, &nc) in scores.iter().enumerate() {
            if nc > peak {
                peak = nc;
                peak_idx = start;
            }
        }
        if peak > self.score + 1e-6 || ((peak - self.score).abs() <= 1e-6 && j.abs() < self.j.abs())
        {
            self.score = peak;
            self.idx = peak_idx;
            self.j = j;
            self.cfo_hz = hypothesis;
            std::mem::swap(&mut self.scores, scores);
        }
    }
}

/// The pre-COP-294 confirm selection, copied from `origin/main` at `d713756`
/// with only its inputs and return value adapted. The COP-294 AC4 test runs
/// it on the same platform as the current rule and compares the two bit for
/// bit, because `f32` results from `sin`, `cos` and the FFT differ by a few
/// ULP between platforms, so bits recorded on one host cannot be compared on
/// another.
#[cfg(test)]
impl SyncDetector {
    /// The pre-COP-294 hypothesis loop: real-part score only, same peak and
    /// tie rule. Returns its winner as a `HypothesisWinner`.
    fn pre_cop294_hypothesis_search(
        &self,
        analytic: &[Complex32],
        lo: u64,
        fine_hz: f32,
        delta: f32,
        n_positions: usize,
    ) -> HypothesisWinner {
        let mut best = 0.0f32;
        let mut best_idx = 0usize;
        let mut best_j = 0i32;
        let mut cfo_hz = fine_hz;
        let mut xcorr = Vec::new();
        for j in -CFO_HYPOTHESIS_STEPS..=CFO_HYPOTHESIS_STEPS {
            let hypothesis = fine_hz + j as f32 * delta;
            let derotated = pre_cop294_derotate_window(
                analytic,
                lo,
                hypothesis,
                self.profile.sample_rate as f32,
            );
            let mut scores = Vec::with_capacity(n_positions);
            let mut peak = 0.0f32;
            let mut peak_idx = 0;
            for start in 0..n_positions {
                let mut corr = 0.0f32;
                let mut sig_e = 0.0f32;
                for (i, &r) in self.reference.iter().enumerate() {
                    let s = derotated[start + i];
                    corr += s * r;
                    sig_e += s * s;
                }
                let nc = corr.abs() / (self.ref_energy * sig_e).sqrt().max(1e-20);
                scores.push(nc);
                if nc > peak {
                    peak = nc;
                    peak_idx = start;
                }
            }
            if peak > best + 1e-6 || ((peak - best).abs() <= 1e-6 && j.abs() < best_j.abs()) {
                best = peak;
                best_idx = peak_idx;
                best_j = j;
                cfo_hz = hypothesis;
                xcorr = scores;
            }
        }
        HypothesisWinner {
            score: best,
            idx: best_idx,
            j: best_j,
            cfo_hz,
            scores: xcorr,
        }
    }
}

/// Test-only stream-position hook (COP-295).
#[cfg(test)]
impl SyncDetector {
    /// A fresh detector that numbers its samples from `origin`, as if
    /// `origin` samples had already passed, without pushing them. Every
    /// absolute index it reports (`frame_start`, the confirm window's phase
    /// origin) is offset by `origin`.
    ///
    /// `origin` must be a multiple of `STRIDE * coarse.decimation`, so that
    /// the metric is evaluated at the same window starts as on a detector
    /// whose counter started at 0.
    #[must_use]
    fn starting_at(mut self, origin: u64) -> Self {
        assert_eq!(self.total_pushed, 0, "starting_at needs a fresh detector");
        assert_eq!(
            origin % (STRIDE * self.coarse.decimation),
            0,
            "origin {origin} is not a multiple of STRIDE * decimation"
        );
        self.total_pushed = origin;
        self.history_base = origin;
        self.d = origin / self.coarse.decimation;
        self
    }
}

/// The pre-COP-294 `derotate_window`, which kept only the real part.
#[cfg(test)]
fn pre_cop294_derotate_window(
    analytic: &[Complex32],
    abs_start: u64,
    cfo_hz: f32,
    sample_rate: f32,
) -> Vec<f32> {
    use std::f32::consts::TAU;
    analytic
        .iter()
        .enumerate()
        .map(|(i, &z)| {
            let t = abs_start as f32 + i as f32;
            let ph = -TAU * cfo_hz * t / sample_rate;
            (z * Complex32::new(ph.cos(), ph.sin())).re
        })
        .collect()
}

/// A plain O(1)-per-sample delay line: `process` emits `x[n - delay]` for each
/// pushed `x[n]`, carrying state across calls exactly like `StreamingFir` does,
/// but without spending a full convolution to compute a shift.
#[derive(Debug)]
struct DelayLine {
    buf: VecDeque<f32>,
}

impl DelayLine {
    fn new(delay: usize) -> Self {
        Self {
            buf: VecDeque::from(vec![0.0f32; delay]),
        }
    }

    fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        out.reserve(x.len());
        for &s in x {
            self.buf.push_back(s);
            // `buf` always holds exactly `delay` samples before/after this pair,
            // so `pop_front` always succeeds once primed with `delay` zeros in `new`.
            out.push(self.buf.pop_front().expect("delay buffer never empties"));
        }
    }
}

/// Find the earliest local peak in `xcorr` (indexed from absolute sample
/// `lo_abs`) whose value is at least `FIRST_PATH_FRACTION` of `global_max`. A
/// local peak is strictly greater than both neighbors on the sample-by-sample
/// grid. Falls back to the position of `global_max` if no interior local peak
/// clears the threshold.
fn find_first_path(xcorr: &[f32], lo_abs: u64, global_max: f32) -> u64 {
    if xcorr.is_empty() {
        return lo_abs;
    }
    let threshold = FIRST_PATH_FRACTION * global_max;
    for i in 1..xcorr.len().saturating_sub(1) {
        if xcorr[i] > xcorr[i - 1] && xcorr[i] > xcorr[i + 1] && xcorr[i] >= threshold {
            return lo_abs + i as u64;
        }
    }
    let mut best_idx = 0usize;
    let mut best_val = xcorr[0];
    for (i, &v) in xcorr.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }
    lo_abs + best_idx as u64
}

/// Test/diagnostic hooks (COP-285): a detect-call counter incremented by
/// both `detect_all` and `detect_first`, so a test can prove that decoding a
/// frame the streaming receiver already located runs no second preamble
/// search (the ticket's third scenario). Debug builds only: zero cost in
/// release. `CoppaTransceiver::new` runs one `detect_all`
/// (`measure_bulk_bias`), so reset after constructing the receiver under
/// test. Thread-local: the Rust test harness runs tests concurrently on
/// separate threads, and a process-global counter would count other tests'
/// searches as well.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub mod debug {
    use std::cell::Cell;

    thread_local! {
        static DETECT_CALLS: Cell<u64> = const { Cell::new(0) };
    }

    /// Number of `detect_all`/`detect_first` calls on this thread since the
    /// last reset.
    pub fn detect_calls() -> u64 {
        DETECT_CALLS.with(|c| c.get())
    }

    /// Reset this thread's detect-call counter.
    pub fn reset_detect_calls() {
        DETECT_CALLS.with(|c| c.set(0));
    }

    pub(super) fn note_detect_call() {
        DETECT_CALLS.with(|c| c.set(c.get() + 1));
    }

    thread_local! {
        /// COP-301: full-hypothesis-set FFT confirmations, partition
        /// forward transforms and per-hypothesis inverse transforms.
        static CONFIRM_COUNTS: Cell<(u64, u64, u64)> = const { Cell::new((0, 0, 0)) };
    }

    /// `(full confirmations, forward transforms, inverse transforms)` the
    /// FFT confirmation ran on this thread since the last reset.
    #[cfg(test)]
    pub(super) fn confirm_counts() -> (u64, u64, u64) {
        CONFIRM_COUNTS.with(|c| c.get())
    }

    /// Reset this thread's confirmation counters.
    #[cfg(test)]
    pub(super) fn reset_confirm_counts() {
        CONFIRM_COUNTS.with(|c| c.set((0, 0, 0)));
    }

    pub(super) fn note_fast_confirmation() {
        CONFIRM_COUNTS.with(|c| {
            let (k, f, i) = c.get();
            c.set((k + 1, f, i));
        });
    }

    pub(super) fn note_confirm_forward() {
        CONFIRM_COUNTS.with(|c| {
            let (k, f, i) = c.get();
            c.set((k, f + 1, i));
        });
    }

    pub(super) fn note_confirm_inverse() {
        CONFIRM_COUNTS.with(|c| {
            let (k, f, i) = c.get();
            c.set((k, f, i + 1));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ofdm::coppa_modem::CoppaModem;
    use crate::ofdm::coppa_modem::SPEED_LEVELS;
    use crate::ofdm::frame::{CoppaFrameType, CoppaHeader};
    use crate::ofdm::sync::generate_coppa_preamble;
    use num_complex::Complex32;

    fn tie_inputs() -> (SyncCandidate, SyncCandidate, Vec<f32>, Vec<f32>) {
        let mut fast_scores = vec![0.1; 601];
        let mut reference_scores = vec![0.1; 601];
        fast_scores[272..=275].copy_from_slice(&[0.8530081, 0.8949341, 0.89493597, 0.85545415]);
        reference_scores[272..=275]
            .copy_from_slice(&[0.8530087, 0.8949359, 0.89493525, 0.85545444]);
        (
            SyncCandidate {
                frame_start: 24185210,
                cfo_hz: 0.3,
                confirm_xcorr: 0.89493597,
            },
            SyncCandidate {
                frame_start: 24185209,
                cfo_hz: 0.3,
                confirm_xcorr: 0.8949359,
            },
            fast_scores,
            reference_scores,
        )
    }

    #[test]
    fn comparator_rule_accepts_one_sample_tie() {
        let (fast, reference, fs, rs) = tie_inputs();
        let lo = 24184966;
        assert!(compare_confirmations(None, &[], None, &[], lo).is_ok());
        assert!(compare_confirmations(Some(&fast), &fs, Some(&fast), &fs, lo).is_ok());
        assert!(compare_confirmations(Some(&fast), &fs, Some(&reference), &rs, lo).is_ok());
        assert!(compare_confirmations(Some(&reference), &rs, Some(&fast), &fs, lo).is_ok());
    }

    #[test]
    fn comparator_rule_rejects_real_disagreements() {
        let (fast, reference, fs, rs) = tie_inputs();
        let lo = 24184966;
        let check = |f: Option<&SyncCandidate>,
                     f_scores: &[f32],
                     r: Option<&SyncCandidate>,
                     r_scores: &[f32],
                     expected: &str| {
            let error = compare_confirmations(f, f_scores, r, r_scores, lo).unwrap_err();
            assert!(error.contains(expected), "{error}");
        };
        let mut bad_fs = fs.clone();
        bad_fs[273] = 0.855;
        check(Some(&fast), &bad_fs, Some(&reference), &rs, "frame start");
        let mut bad_rs = rs.clone();
        bad_rs[274] = 0.855;
        check(Some(&fast), &fs, Some(&reference), &bad_rs, "frame start");
        let mut two_away = reference;
        two_away.frame_start -= 1;
        let mut flat = fs.clone();
        flat[272..=276].fill(0.894935);
        check(Some(&fast), &flat, Some(&two_away), &flat, "frame start");
        let mut wrong_cfo = reference;
        wrong_cfo.cfo_hz += 0.1;
        check(Some(&fast), &fs, Some(&wrong_cfo), &rs, "CFO");
        let mut wrong_score = reference;
        wrong_score.confirm_xcorr += 2e-5;
        check(Some(&fast), &fs, Some(&wrong_score), &rs, "score");
        check(Some(&fast), &fs, None, &[], "accept/reject");
        check(None, &[], Some(&reference), &rs, "accept/reject");
        let mut zero = fast;
        zero.frame_start = 0;
        let mut one = reference;
        one.frame_start = 1;
        check(Some(&zero), &fs, Some(&one), &rs, "frame start");
    }

    /// Seed 4351 on x86_64 Linux at 8627287 chose fast 24185210 and
    /// reference 24185209; the old debug comparator panicked. Other SIMD
    /// paths may round to the same position, so this asserts the result.
    #[test]
    fn debug_comparator_accepts_recorded_one_sample_tie() {
        let profile = CoppaProfile::hf_standard();
        let frame = test_frame(&profile);
        let power = coppa_channel::mean_power(&frame);
        let sym = profile.fft_size + profile.cp_samples;
        let mut clean = vec![0.0f32; 30_000];
        clean.extend(frame);
        clean.extend(vec![0.0f32; 4 * sym]);
        let noisy = coppa_channel::awgn_ref_seeded(&clean, 30.0, power, 48_000.0, 1000 + 4351);
        let filtered = coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
            601, 48_000.0, 250.0, 2850.0,
        ))
        .filter_block(&noisy);
        let origin = 2_900_000 + 4351 * 977 * 5;
        let coarse = 30_600 + 4351 % 40;
        let needed =
            coarse + profile.cp_samples as u64 + generate_coppa_preamble(&profile, 1).len() as u64;
        let mut detector = SyncDetector::new(profile, 1).starting_at(origin - origin % 16);
        assert!(detector.push(&vec![0.0; (origin % 16) as usize]).is_empty());
        assert!(detector.push(&filtered[..needed as usize]).is_empty());
        let mut out = Vec::new();
        assert!(detector.try_resolve_one(origin + coarse, 0.3, &mut out));
        assert_eq!(out.len(), 1);
        assert!([24185209, 24185210].contains(&out[0].frame_start));
    }

    /// `SyncDetector` is public API: dropping one of these auto traits is a
    /// semver break that cargo-semver-checks reports. COP-285's lazily-built
    /// confirmation scratch holds rustfft's `Arc<dyn Fft<f32>>` plans,
    /// which are neither `UnwindSafe` nor `RefUnwindSafe`.
    #[test]
    fn sync_detector_keeps_its_auto_traits() {
        fn assert_auto<
            T: Send + Sync + Unpin + std::panic::UnwindSafe + std::panic::RefUnwindSafe,
        >() {
        }
        assert_auto::<SyncDetector>();
    }

    /// The TX bandpass filter's group delay for HF profiles (`phy_mode == 0`).
    /// `CoppaModem::modulate_mapped` runs the WHOLE frame — including the
    /// preamble — through a 601-tap bandpass (see `CoppaModem::tx_bpf`), which,
    /// being linear-phase, delays every sample by `(taps-1)/2` uniformly. Since
    /// `SyncDetector` correlates against the *unfiltered* reference preamble
    /// (`generate_coppa_preamble`), its correct answer is the preamble's
    /// filtered (delayed) position, not its pre-filter one — a real, physical
    /// property of the TX chain, not a detector approximation. (Found by direct
    /// measurement while writing these tests: the coarse+refine pipeline was
    /// initially "off by exactly 300 samples" on `hf_standard` until this delay
    /// was accounted for; VHF profiles have no TX bandpass, hence zero delay.)
    fn tx_bpf_group_delay(profile: &CoppaProfile) -> i64 {
        if profile.phy_mode == 0 {
            coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
                601,
                profile.sample_rate as f32,
                250.0,
                2850.0,
            ))
            .group_delay() as i64
        } else {
            0
        }
    }

    fn test_frame(profile: &CoppaProfile) -> Vec<f32> {
        let modem = CoppaModem::new(profile.clone(), 1);
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level: 2,
            seq_num: 0,
            payload_len: 60,
            codewords: 1,
        };
        // Random (not smoothly-rotating) payload phases: real payload data is
        // LDPC-coded/scrambled noise-like bits, so this is the representative
        // choice (a slowly-varying rotation is a less realistic corner case and
        // was ruled out, by direct measurement, as the source of an early
        // debugging surprise below — see `TX_BPF_GROUP_DELAY`).
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(7);
        let symbols: Vec<Complex32> = (0..480)
            .map(|_| {
                let a: f32 = rng.random_range(0.0..std::f32::consts::TAU);
                Complex32::new(a.cos(), a.sin()) * std::f32::consts::FRAC_1_SQRT_2
            })
            .collect();
        modem.modulate_mapped(&header, &symbols, 6.0)
    }

    #[test]
    fn detector_finds_frame_in_stream_chunks() {
        let profile = CoppaProfile::hf_standard();
        let frame = test_frame(&profile);
        let frame_power = coppa_channel::mean_power(&frame);

        let lead = 30_000usize;
        let mut clean = vec![0.0f32; lead];
        clean.extend_from_slice(&frame);
        clean.extend(std::iter::repeat_n(
            0.0f32,
            4 * (profile.fft_size + profile.cp_samples),
        ));

        let noisy = coppa_channel::awgn_ref_seeded(
            &clean,
            10.0,
            frame_power,
            profile.sample_rate as f32,
            42,
        );

        // `awgn_ref_seeded`'s "10 dB" figure is referenced to a 3 kHz noise
        // bandwidth (see its doc comment) — i.e. it assumes a receiver that
        // rejects out-of-passband noise the way `CoppaTransceiver::receive`
        // does with its RX bandpass *before* calling into sync/demod. Skipping
        // that step and pushing the full-bandwidth noisy signal straight into
        // the detector is a materially harsher (~9 dB worse) test than intended
        // (measured directly: the coarse metric then never even crosses the
        // 0.5 plateau threshold). Apply the same RX bandpass `CoppaTransceiver`
        // would, to test what `SyncDetector` actually sees in the real pipeline.
        let rx_bpf = coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
            601,
            profile.sample_rate as f32,
            250.0,
            2850.0,
        ));
        let filtered = rx_bpf.filter_block(&noisy);

        let mut detector = SyncDetector::new(profile.clone(), 1);
        let mut candidates = Vec::new();
        for chunk in filtered.chunks(512) {
            candidates.extend(detector.push(chunk));
        }

        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );
        // Expected position: the preamble's TRUE arrival (delayed by BOTH the TX
        // bandpass baked into `frame` and the RX bandpass applied above) minus
        // the deliberate TIMING_BACKOFF — see `tx_bpf_group_delay`.
        let expected = lead as i64 + 2 * tx_bpf_group_delay(&profile) - TIMING_BACKOFF as i64;
        let err = (candidates[0].frame_start as i64 - expected).abs();
        assert!(
            err <= 90,
            "frame_start {} should be within 90 samples of {expected} (backoff {TIMING_BACKOFF} + slack), err={err}",
            candidates[0].frame_start
        );
    }

    #[test]
    fn detector_rejects_steady_tone() {
        let profile = CoppaProfile::hf_standard();
        let sr = profile.sample_rate as f32;
        let n = (5.0 * sr) as usize;
        let tone: Vec<f32> = (0..n)
            .map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / sr).sin())
            .collect();

        let mut detector = SyncDetector::new(profile, 1);
        let mut candidates = Vec::new();
        for chunk in tone.chunks(512) {
            candidates.extend(detector.push(chunk));
        }

        assert!(
            candidates.is_empty(),
            "steady tone must not produce sync candidates, got {candidates:?}"
        );
    }

    /// Two-tap test signal: `clean` delayed by `delay` samples and scaled by
    /// `echo_amp`, added to `direct_amp * clean`.
    fn two_tap(clean: &[f32], direct_amp: f32, echo_amp: f32, delay: usize) -> Vec<f32> {
        let mut rx = vec![0.0f32; clean.len()];
        for k in 0..clean.len() {
            let echo = if k >= delay {
                echo_amp * clean[k - delay]
            } else {
                0.0
            };
            rx[k] = direct_amp * clean[k] + echo;
        }
        rx
    }

    /// Leading gap + preamble/frame + tail (room for the confirm/refine window).
    /// The lead must comfortably exceed the streaming detector's bootstrap
    /// window (2*symbol_len analytic samples) so the very first Schmidl-Cox
    /// window is pure silence (M ~ 0) rather than already straddling the
    /// preamble.
    fn leading_clean_frame(profile: &CoppaProfile) -> (usize, Vec<f32>) {
        let frame = test_frame(profile);
        let lead = 4 * (profile.fft_size + profile.cp_samples);
        let mut clean = vec![0.0f32; lead];
        clean.extend_from_slice(&frame);
        clean.extend(std::iter::repeat_n(
            0.0f32,
            4 * (profile.fft_size + profile.cp_samples),
        ));
        (lead, clean)
    }

    /// **Corrected behavior (see `docs/adr/004-strongest-path-timing.md`)**: at a
    /// delay spread on the scale this codebase's own Watterson HF channel models
    /// actually produce (96 samples = Watterson-Poor's modeled 2 ms delay spread
    /// on this 48 kHz profile), the detector must anchor on the STRONGER tap, not
    /// the earliest one. Task 5 originally required the opposite (see the removed
    /// `detector_locks_first_path_not_strongest` test this replaces) on the theory
    /// that first-path anchoring is always safer; measured directly (paired,
    /// same-seed Watterson-Moderate bench + a same-seed bit-error comparison) that
    /// anchoring on a weak-but-earliest tap at this delay scale corrupts the
    /// protected header's sparse-pilot (4-pilot `hf_standard`) 2D channel estimate
    /// badly enough to floor FER at ~30% regardless of SNR (level 1, BPSK 1/4), while
    /// anchoring on the strongest tap restores the pre-Phase-1 ~2-5% FER there. Levels
    /// 3-4 recover most but not all of the gap. The two anchors coincide
    /// (no behavior change at all) whenever one tap dominates, which is why AWGN
    /// and the VHF (denser-pilot) levels were and remain unaffected.
    #[test]
    fn detector_prefers_strongest_path_at_realistic_hf_delay() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);

        // Two-tap channel: a WEAKER direct path plus a STRONGER echo +96 samples
        // later (Watterson-Poor's modeled delay spread on this profile). The
        // detector must now lock onto the stronger echo, not the weaker direct
        // arrival.
        let delay = 96usize;
        let rx = two_tap(&clean, 0.6, 1.0, delay);

        let candidates = SyncDetector::detect_all(&profile, 1, &rx);
        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );

        // Expected position: the ECHO's TRUE (post-TX-bandpass) arrival minus the
        // deliberate TIMING_BACKOFF — see `tx_bpf_group_delay`.
        let expected =
            lead as i64 + tx_bpf_group_delay(&profile) + delay as i64 - TIMING_BACKOFF as i64;
        let err = (candidates[0].frame_start as i64 - expected).abs();
        assert!(
            err <= 30,
            "frame_start {} should be within 30 of the STRONGER echo's arrival - backoff \
             ({expected}), not the weaker direct path; err={err}",
            candidates[0].frame_start
        );
    }

    /// The original first-path SAFETY property is still preserved for delay
    /// spreads well beyond anything this codebase's HF channel models produce:
    /// once the stronger tap is more than half the cyclic prefix away from the
    /// earliest one, anchoring on it would risk running the FFT window too close
    /// to (or past) the edge of the cyclic-prefix-protected, ISI-free region, so
    /// the detector falls back to the earliest (direct) arrival instead.
    #[test]
    fn detector_falls_back_to_first_path_beyond_half_cp() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);

        // Delay well beyond cp/2 (150 samples on this profile) but still within
        // one cyclic prefix (300 samples), so the confirm/refine search window
        // (+/- cp around the coarse peak) still covers both taps.
        let delay = profile.cp_samples * 3 / 4;
        let rx = two_tap(&clean, 0.6, 1.0, delay);

        let candidates = SyncDetector::detect_all(&profile, 1, &rx);
        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );

        let expected = lead as i64 + tx_bpf_group_delay(&profile) - TIMING_BACKOFF as i64;
        let err = (candidates[0].frame_start as i64 - expected).abs();
        assert!(
            err <= 30,
            "frame_start {} should be within 30 of the DIRECT path's arrival - backoff \
             ({expected}), not the far, stronger echo; err={err}",
            candidates[0].frame_start
        );
    }

    /// Push `x` into `detector` in `chunk`-sample pieces and collect every
    /// candidate.
    fn push_chunked(detector: &mut SyncDetector, x: &[f32], chunk: usize) -> Vec<SyncCandidate> {
        let mut out = Vec::new();
        for c in x.chunks(chunk) {
            out.extend(detector.push(c));
        }
        out
    }

    /// Clean frame with 4 symbols of leading and 4 of trailing silence, pushed
    /// in 512-sample chunks: the pre-filtered detector times it exactly like
    /// the raw one on every HF profile.
    #[test]
    fn prefiltered_detector_times_clean_frames_like_the_raw_detector() {
        for (name, profile) in [
            ("hf_standard", CoppaProfile::hf_standard()),
            ("hf_robust", CoppaProfile::hf_robust()),
            ("hf_narrow", CoppaProfile::hf_narrow()),
            ("hf_wide", CoppaProfile::hf_wide()),
            ("hf_standard_short_cp", CoppaProfile::hf_standard_short_cp()),
        ] {
            let (_, clean) = leading_clean_frame(&profile);
            let raw = push_chunked(&mut SyncDetector::new(profile.clone(), 1), &clean, 512);
            let pre = push_chunked(
                &mut SyncDetector::new_prefiltered(profile.clone(), 1),
                &clean,
                512,
            );
            assert_eq!(raw.len(), 1, "{name}: raw candidates {raw:?}");
            assert_eq!(pre.len(), 1, "{name}: prefiltered candidates {pre:?}");
            assert_eq!(
                raw[0].frame_start, pre[0].frame_start,
                "{name}: raw {raw:?} vs prefiltered {pre:?}"
            );
        }
    }

    #[test]
    fn narrow_frame_is_detected_once_with_trailing_silence() {
        let profile = CoppaProfile::hf_narrow();
        let (_, clean) = leading_clean_frame(&profile);
        // Gain 0.26 reproduced the macOS test's extra candidate at sample 105675.
        // At gain 0.85, the extra candidate appeared only with the narrow TX filter.
        for gain in [0.26, 0.85] {
            let signal: Vec<_> = clean.iter().map(|sample| sample * gain).collect();
            let mut detector = SyncDetector::new_prefiltered(profile.clone(), 1);
            let found = push_chunked(&mut detector, &signal, 512);
            assert_eq!(found.len(), 1, "gain {gain}: {found:?}");
            assert!(!detector.in_plateau, "gain {gain}: plateau open in silence");
        }
    }

    #[test]
    fn prefiltered_detector_prefers_strongest_path_at_realistic_hf_delay() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);
        let delay = 96usize;
        let rx = two_tap(&clean, 0.6, 1.0, delay);

        let candidates = SyncDetector::new_prefiltered(profile.clone(), 1).push(&rx);
        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );
        let expected =
            lead as i64 + tx_bpf_group_delay(&profile) + delay as i64 - TIMING_BACKOFF as i64;
        let err = (candidates[0].frame_start as i64 - expected).abs();
        assert!(
            err <= 30,
            "frame_start {} should be within 30 of the STRONGER echo's arrival - backoff \
             ({expected}); err={err}",
            candidates[0].frame_start
        );
    }

    #[test]
    fn prefiltered_detector_falls_back_to_first_path_beyond_half_cp() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);
        let delay = profile.cp_samples * 3 / 4;
        let rx = two_tap(&clean, 0.6, 1.0, delay);

        let candidates = SyncDetector::new_prefiltered(profile.clone(), 1).push(&rx);
        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );
        let expected = lead as i64 + tx_bpf_group_delay(&profile) - TIMING_BACKOFF as i64;
        let err = (candidates[0].frame_start as i64 - expected).abs();
        assert!(
            err <= 30,
            "frame_start {} should be within 30 of the DIRECT path's arrival - backoff \
             ({expected}); err={err}",
            candidates[0].frame_start
        );
    }

    /// Full-band white noise at 6 dB (3 kHz convention) with no RX filter:
    /// the raw plateau test never fires, and the pre-filtered one does.
    #[test]
    fn prefiltered_detector_finds_a_frame_the_raw_detector_misses_in_full_band_noise() {
        let profile = CoppaProfile::hf_standard();
        let frame = test_frame(&profile);
        let frame_power = coppa_channel::mean_power(&frame);
        let lead = 30_000usize;
        let mut clean = vec![0.0f32; lead];
        clean.extend_from_slice(&frame);
        clean.extend(std::iter::repeat_n(
            0.0f32,
            4 * (profile.fft_size + profile.cp_samples),
        ));

        let reference = push_chunked(
            &mut SyncDetector::new_prefiltered(profile.clone(), 1),
            &clean,
            512,
        );
        assert_eq!(reference.len(), 1, "clean candidates {reference:?}");

        let noisy = coppa_channel::awgn_ref_seeded(&clean, 6.0, frame_power, 48_000.0, 0xC0FFEE);
        let pre = push_chunked(
            &mut SyncDetector::new_prefiltered(profile.clone(), 1),
            &noisy,
            512,
        );
        let raw = push_chunked(&mut SyncDetector::new(profile, 1), &noisy, 512);
        assert_eq!(pre.len(), 1, "prefiltered candidates {pre:?}");
        let err = pre[0].frame_start.abs_diff(reference[0].frame_start);
        assert!(err <= 60, "prefiltered timing off by {err}: {pre:?}");
        assert!(raw.is_empty(), "raw detector should miss at 6 dB: {raw:?}");
    }

    #[test]
    fn prefiltered_detector_rejects_steady_tone_and_white_noise() {
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let profile = CoppaProfile::hf_standard();
        let sr = profile.sample_rate as f32;
        let tone: Vec<f32> = (0..(5.0 * sr) as usize)
            .map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / sr).sin())
            .collect();
        let mut rng = StdRng::seed_from_u64(11);
        let noise: Vec<f32> = (0..(10.0 * sr) as usize)
            .map(|_| rng.random_range(-1.0f32..1.0))
            .collect();
        for (name, x) in [("tone", &tone), ("noise", &noise)] {
            let candidates = push_chunked(
                &mut SyncDetector::new_prefiltered(profile.clone(), 1),
                x,
                512,
            );
            assert!(candidates.is_empty(), "{name}: {candidates:?}");
        }
    }

    #[test]
    fn prefiltered_detector_output_does_not_depend_on_chunk_size() {
        let profile = CoppaProfile::hf_standard();
        let frame = test_frame(&profile);
        let frame_power = coppa_channel::mean_power(&frame);
        let sym = profile.fft_size + profile.cp_samples;
        let mut clean = vec![0.0f32; 4 * sym];
        clean.extend_from_slice(&frame[..(6 * sym).min(frame.len())]);
        clean.extend(std::iter::repeat_n(0.0f32, 4 * sym));
        let noisy = coppa_channel::awgn_ref_seeded(&clean, 10.0, frame_power, 48_000.0, 5);

        let whole = SyncDetector::new_prefiltered(profile.clone(), 1).push(&noisy);
        assert!(!whole.is_empty(), "expected a candidate at 10 dB");
        for chunk in [1usize, 7, 512, 4800] {
            let got = push_chunked(
                &mut SyncDetector::new_prefiltered(profile.clone(), 1),
                &noisy,
                chunk,
            );
            assert_eq!(
                got.len(),
                whole.len(),
                "chunk {chunk}: {got:?} vs {whole:?}"
            );
            for (a, b) in got.iter().zip(&whole) {
                assert_eq!(a.frame_start, b.frame_start, "chunk {chunk}");
                assert!((a.cfo_hz - b.cfo_hz).abs() < 1e-6, "chunk {chunk}");
                assert!(
                    (a.confirm_xcorr - b.confirm_xcorr).abs() < 1e-6,
                    "chunk {chunk}"
                );
            }
        }
    }

    /// COP-347: `push` reuses its buffers, so chunks that shrink and grow
    /// through one detector must give exactly the candidates of one push.
    #[test]
    fn detector_reusing_its_buffers_matches_a_single_push() {
        let profile = CoppaProfile::hf_standard();
        let frame = test_frame(&profile);
        let frame_power = coppa_channel::mean_power(&frame);
        let sym = profile.fft_size + profile.cp_samples;
        let mut clean = vec![0.0f32; 4 * sym];
        clean.extend_from_slice(&frame[..(6 * sym).min(frame.len())]);
        clean.extend(std::iter::repeat_n(0.0f32, 4 * sym));
        // 20 dB: the detector without the prefilter needs about 10 dB more
        // SNR on full-band noise than the prefiltered one.
        let noisy = coppa_channel::awgn_ref_seeded(&clean, 20.0, frame_power, 48_000.0, 5);
        for prefiltered in [false, true] {
            let make = || {
                if prefiltered {
                    SyncDetector::new_prefiltered(profile.clone(), 1)
                } else {
                    SyncDetector::new(profile.clone(), 1)
                }
            };
            let whole = make().push(&noisy);
            assert!(!whole.is_empty(), "prefiltered {prefiltered}: no candidate");
            let mut detector = make();
            let mut got = Vec::new();
            let mut pos = 0;
            for &size in [4_800usize, 1, 960, 37, 4_096, 100].iter().cycle() {
                if pos >= noisy.len() {
                    break;
                }
                let end = (pos + size).min(noisy.len());
                got.extend(detector.push(&noisy[pos..end]));
                assert!(
                    detector.push_decimated.is_empty()
                        && detector.push_delayed.is_empty()
                        && detector.push_quadrature.is_empty(),
                    "prefiltered {prefiltered}: push kept samples"
                );
                pos = end;
            }
            assert_eq!(got.len(), whole.len(), "prefiltered {prefiltered}");
            for (a, b) in got.iter().zip(&whole) {
                assert_eq!(a.frame_start, b.frame_start, "prefiltered {prefiltered}");
                assert_eq!(
                    a.cfo_hz.to_bits(),
                    b.cfo_hz.to_bits(),
                    "prefiltered {prefiltered}"
                );
                assert_eq!(
                    a.confirm_xcorr.to_bits(),
                    b.confirm_xcorr.to_bits(),
                    "prefiltered {prefiltered}"
                );
            }
        }
    }

    fn check_distant_cfo(prefiltered: bool, offsets: &[f32]) {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        for &off in offsets {
            let shifted = coppa_channel::frequency_shift(&clean, off, 48_000.0);
            let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
            let mut detector = if prefiltered {
                SyncDetector::new_prefiltered(profile.clone(), 1)
            } else {
                SyncDetector::new(profile.clone(), 1)
            };
            let candidates = push_chunked(&mut detector, &noisy, 512);
            eprintln!("prefiltered={prefiltered} CFO {off}: {candidates:?}");
            assert_eq!(candidates.len(), 1, "CFO {off}: {candidates:?}");
            assert!(
                (candidates[0].cfo_hz - off).abs() <= 2.0,
                "CFO {off}: {candidates:?}"
            );
        }
    }

    #[test]
    fn detector_resolves_distant_cfo_estimates() {
        check_distant_cfo(false, &[-150.0, -100.0, -60.0, 60.0, 100.0, 150.0]);
    }

    #[test]
    fn prefiltered_detector_resolves_distant_cfo() {
        check_distant_cfo(true, &[-150.0, -100.0, -60.0, 150.0]);
        // Non-gating band-edge measurement: narrow loses its lowest carriers
        // at -150 Hz through the fixed 250 Hz prefilter edge.
        let profile = CoppaProfile::hf_narrow();
        let (_, clean) = leading_clean_frame(&profile);
        let shifted = coppa_channel::frequency_shift(&clean, -150.0, 48_000.0);
        let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
        let candidates = push_chunked(&mut SyncDetector::new_prefiltered(profile, 1), &noisy, 512);
        eprintln!("hf_narrow prefiltered CFO -150: {candidates:?}");
    }

    #[test]
    fn prefiltered_detector_estimates_an_injected_cfo() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let shifted = super::super::sync::remove_cfo(&clean, -15.0, profile.sample_rate as f32);
        let candidates = push_chunked(
            &mut SyncDetector::new_prefiltered(profile, 1),
            &shifted,
            512,
        );
        assert_eq!(candidates.len(), 1, "candidates {candidates:?}");
        assert!(
            (candidates[0].cfo_hz - 15.0).abs() < 1.0,
            "cfo estimate {} should be within 1 Hz of 15",
            candidates[0].cfo_hz
        );
    }

    #[test]
    fn prefiltered_detector_on_vhf_is_the_raw_detector() {
        let profile = CoppaProfile::vhf_wide();
        let (_, clean) = leading_clean_frame(&profile);
        let frame_power = coppa_channel::mean_power(&clean);
        let noisy = coppa_channel::awgn_ref_seeded(&clean, 6.0, frame_power, 48_000.0, 3);
        for x in [&clean, &noisy] {
            let raw = push_chunked(&mut SyncDetector::new(profile.clone(), 1), x, 512);
            let pre = push_chunked(
                &mut SyncDetector::new_prefiltered(profile.clone(), 1),
                x,
                512,
            );
            assert_eq!(raw, pre);
        }
        let clean_raw = SyncDetector::new(profile, 1).push(&clean);
        assert_eq!(clean_raw.len(), 1, "clean VHF candidates {clean_raw:?}");
    }

    /// A geometry that does not suit a factor of 4 gets the plain detector.
    #[test]
    fn prefiltered_detector_falls_back_when_the_geometry_does_not_fit() {
        let hf = CoppaProfile::hf_standard();
        assert!(SyncDetector::new_prefiltered(hf.clone(), 1)
            .coarse
            .prefilter
            .is_some());
        let low_rate = CoppaProfile {
            sample_rate: 16_000,
            ..hf.clone()
        };
        let odd_quarter_fft = CoppaProfile {
            fft_size: 964,
            ..hf.clone()
        };
        let odd_cp = CoppaProfile {
            cp_samples: 301,
            ..hf
        };
        for profile in [low_rate, odd_quarter_fft, odd_cp] {
            let detector = SyncDetector::new_prefiltered(profile, 1);
            assert!(detector.coarse.prefilter.is_none());
            assert_eq!(detector.coarse.decimation, 1);
        }
    }

    // -----------------------------------------------------------------------
    // COP-285: golden pins (AC1), hazard cases (AC3), the FFT-vs-reference
    // equivalence test (AC2) and the first-candidate early stop (AC4).
    // -----------------------------------------------------------------------

    /// One (frame_start, cfo_hz, confirm_xcorr) triple, for the golden pins.
    fn golden_triple(candidates: &[SyncCandidate]) -> (u64, f32, f32) {
        assert_eq!(
            candidates.len(),
            1,
            "expected exactly one candidate, got {candidates:?}"
        );
        let c = &candidates[0];
        (c.frame_start, c.cfo_hz, c.confirm_xcorr)
    }

    /// Golden pins for the multipath scenario of
    /// `detector_prefers_strongest_path_at_realistic_hf_delay` (weaker direct
    /// path + stronger +96-sample echo, raw front end): recorded from the
    /// retained reference implementation before the FFT confirmation landed.
    #[test]
    fn golden_multipath_timing_and_cfo() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);
        let delay = 96usize;
        let rx = two_tap(&clean, 0.6, 1.0, delay);
        let candidates = SyncDetector::detect_all(&profile, 1, &rx);
        let (frame_start, cfo_hz, confirm_xcorr) = golden_triple(&candidates);
        // Recorded from the retained reference implementation at 551d02c
        // (COP-285 Phase 1) before the FFT confirmation landed.
        assert_eq!(
            frame_start, 5406,
            "multipath frame start must be bit-stable (lead {lead}, delay {delay})"
        );
        assert!(
            (cfo_hz - 0.012_254_914).abs() <= 0.1,
            "multipath CFO {cfo_hz} moved from the recorded 0.012254914"
        );
        assert!(
            (confirm_xcorr - 0.857_377).abs() <= 1e-4,
            "multipath score {confirm_xcorr} moved from the recorded 0.857377"
        );
    }

    /// Golden pins for the distant-CFO scenarios of
    /// `detector_resolves_distant_cfo_estimates` (clean frame shifted by each
    /// offset, 20 dB AWGN, raw front end).
    #[test]
    fn golden_distant_cfo_timing_and_cfo() {
        let profile = CoppaProfile::hf_standard();
        let offsets = [-150.0f32, -100.0, -60.0, 60.0, 100.0, 150.0];
        // (frame_start, cfo_hz, confirm_xcorr) per offset, recorded from the
        // retained reference implementation at 551d02c (COP-285 Phase 1).
        let recorded: Vec<(u64, f32, f32)> = vec![
            (5310, -149.990_2, 0.991_021_16),
            (5310, -99.984_89, 0.990_655_24),
            (5310, -59.974_167, 0.990_923_94),
            (5310, 60.033_2, 0.990_235_3),
            (5310, 100.002_32, 0.991_263_33),
            (5310, 149.995_44, 0.991_463_07),
        ];
        for (i, &off) in offsets.iter().enumerate() {
            let (_, clean) = leading_clean_frame(&profile);
            let shifted = coppa_channel::frequency_shift(&clean, off, 48_000.0);
            let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
            let candidates = SyncDetector::detect_all(&profile, 1, &noisy);
            let (frame_start, cfo_hz, confirm_xcorr) = golden_triple(&candidates);
            let (want_start, want_cfo, want_xcorr) = recorded[i];
            assert_eq!(
                frame_start, want_start,
                "CFO {off}: frame start must be bit-stable"
            );
            assert!(
                (cfo_hz - want_cfo).abs() <= 0.1,
                "CFO {off}: estimate {cfo_hz} moved from the recorded {want_cfo}"
            );
            assert!(
                (confirm_xcorr - want_xcorr).abs() <= 1e-4,
                "CFO {off}: score {confirm_xcorr} moved from the recorded {want_xcorr}"
            );
        }
    }

    /// Golden pins for the prefiltered multipath scenario of
    /// `prefiltered_detector_prefers_strongest_path_at_realistic_hf_delay`
    /// (same two-tap channel through `new_prefiltered`'s decimated front
    /// end).
    #[test]
    fn golden_prefiltered_timing_and_cfo() {
        let profile = CoppaProfile::hf_standard();
        let (lead, clean) = leading_clean_frame(&profile);
        let delay = 96usize;
        let rx = two_tap(&clean, 0.6, 1.0, delay);
        let candidates = SyncDetector::new_prefiltered(profile, 1).push(&rx);
        let (frame_start, cfo_hz, confirm_xcorr) = golden_triple(&candidates);
        // Recorded from the retained reference implementation at 551d02c
        // (COP-285 Phase 1) before the FFT confirmation landed.
        assert_eq!(
            frame_start, 5406,
            "prefiltered multipath frame start must be bit-stable (lead {lead}, delay {delay})"
        );
        assert!(
            (cfo_hz - 0.026_538_828).abs() <= 0.1,
            "prefiltered multipath CFO {cfo_hz} moved from the recorded 0.026538828"
        );
        assert!(
            (confirm_xcorr - 0.857_238_3).abs() <= 1e-4,
            "prefiltered multipath score {confirm_xcorr} moved from the recorded 0.8572383"
        );
    }

    /// AC3: a clean frame followed by exact zeros confirms no candidate
    /// inside the zeros. The FFT confirmation's rounding noise over the
    /// zeros is divided by a near-zero window energy without the energy
    /// floor; with it those positions score 0, exactly like the direct-sum
    /// reference (which bottoms out at 0/1e-20 = 0 there).
    #[test]
    fn confirm_rejects_frame_followed_by_exact_zeros() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let sym = profile.fft_size + profile.cp_samples;
        let mut stream = clean.clone();
        stream.extend(std::iter::repeat_n(0.0f32, 8 * sym));

        let candidates = SyncDetector::detect_all(&profile, 1, &stream);
        assert_eq!(
            candidates.len(),
            1,
            "the frame, and nothing inside the exact zeros: {candidates:?}"
        );

        // And the confirm step itself, aimed deep inside the zeros.
        let mut detector = SyncDetector::new(profile, 1);
        detector.push(&stream);
        let peak_in_zeros = stream.len() as u64 - 4000;
        let mut out = Vec::new();
        assert!(detector.try_resolve_one(peak_in_zeros, 0.0, &mut out));
        assert!(
            out.is_empty(),
            "a confirm window inside exact zeros must not confirm: {out:?}"
        );
    }

    /// AC3: a frame whose tail is near-silent (-80 dB of the frame's power)
    /// confirms nothing there. Same guard, exercised on non-zero content:
    /// the floor must not zero real-signal positions (the frame itself still
    /// confirms) while still pinning the near-silence to zero.
    #[test]
    fn confirm_rejects_near_silent_tail() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let sym = profile.fft_size + profile.cp_samples;
        let frame_rms = (coppa_channel::mean_power(&clean)).sqrt();
        let tail_amp = frame_rms * 10.0f32.powf(-80.0 / 20.0);
        // Deterministic tiny "noise", not a tone: a steady tone opens a
        // Schmidl-Cox plateau on its own and would test the tone rejection
        // instead of the near-silence floor.
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0xC0F5);
        let mut stream = clean.clone();
        stream.extend((0..8 * sym).map(|_| rng.random_range(-tail_amp..tail_amp)));

        let candidates = SyncDetector::detect_all(&profile, 1, &stream);
        assert_eq!(
            candidates.len(),
            1,
            "the frame, and nothing inside the near-silent tail: {candidates:?}"
        );

        let mut detector = SyncDetector::new(profile, 1);
        detector.push(&stream);
        let peak_in_tail = stream.len() as u64 - 4000;
        let mut out = Vec::new();
        assert!(detector.try_resolve_one(peak_in_tail, 0.0, &mut out));
        assert!(
            out.is_empty(),
            "a confirm window inside a near-silent tail must not confirm: {out:?}"
        );
    }

    /// AC2: the FFT confirmation makes the same decisions as the retained
    /// time-domain reference on in-line confirmation windows: identical
    /// selected hypothesis `j`, peak position and CFO, and per-position
    /// scores within `CONFIRM_SCORE_TOLERANCE` on every position the energy
    /// floor did not zero.
    ///
    /// COP-301: over the three profile families, plus a clamped-short
    /// window (front `cp/2` samples evicted) and a long-uptime origin.
    #[test]
    fn fast_confirmation_matches_reference() {
        for profile in [
            CoppaProfile::hf_standard(),
            CoppaProfile::hf_standard_short_cp(),
            CoppaProfile::vhf_wide(),
        ] {
            fast_confirmation_matches_reference_on(profile);
        }
    }

    fn fast_confirmation_matches_reference_on(profile: CoppaProfile) {
        let mut detector = SyncDetector::new(profile.clone(), 1);
        let reference = detector.reference.to_vec();
        let cp = profile.cp_samples;
        let window_len = reference.len() + 2 * cp;
        let family = format!("fft {} cp {}", profile.fft_size, cp);

        // Each case: (name, window, fine_hz, lo). The preamble sits at the
        // position the search is expected to lock; tails exercise the floor.
        let mut cases: Vec<(&str, Vec<f32>, f32, u64)> = Vec::new();
        let lo = 10_000u64;

        // Clean: preamble centered.
        let mut clean = vec![0.0f32; cp];
        clean.extend_from_slice(&reference);
        clean.resize(window_len, 0.0);
        cases.push(("clean", clean.clone(), 0.0, lo));

        // Two-tap multipath: weaker direct + stronger echo, delayed by
        // 96 samples (or a third of the CP when that is shorter).
        let delayed = two_tap(&clean, 0.6, 1.0, 96.min(cp / 3));
        cases.push(("multipath", delayed, 0.0, lo));

        // Distant CFO: the window shifted by +100 Hz (remove -100).
        let shifted = super::super::sync::remove_cfo(&clean, -100.0, profile.sample_rate as f32);
        cases.push(("distant_cfo", shifted.clone(), 0.0, lo));

        // Exact-zero tail: preamble at the very start, zeros after.
        let mut zero_tail = reference.clone();
        zero_tail.resize(window_len, 0.0);
        cases.push(("zero_tail", zero_tail, 0.0, lo));

        // Near-silent tail: preamble, then -80 dB noise.
        let frame_rms =
            (reference.iter().map(|x| x * x).sum::<f32>() / reference.len() as f32).sqrt();
        let tail_amp = frame_rms * 10.0f32.powf(-80.0 / 20.0);
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0xF10C);
        let mut quiet_tail = reference.clone();
        quiet_tail.resize(window_len, 0.0);
        for s in quiet_tail.iter_mut().skip(reference.len()) {
            *s = rng.random_range(-tail_amp..tail_amp);
        }
        cases.push(("quiet_tail", quiet_tail, 0.0, lo));

        // Clamped-short: history eviction ate the front cp/2 samples.
        cases.push((
            "clamped_short",
            shifted[cp / 2..].to_vec(),
            0.0,
            lo + (cp / 2) as u64,
        ));

        // Long uptime: the distant-CFO window at 2^32 samples.
        cases.push(("long_uptime", shifted, 0.0, 1u64 << 32));

        for (name, window, fine_hz, case_lo) in &cases {
            let hi = case_lo + (window.len() - reference.len()) as u64;
            let analytic = super::super::sync::analytic_signal(window);
            let fast =
                detector.confirm_hypotheses_fft(&analytic, *case_lo, hi, *fine_hz, window.len());
            let reference_out =
                detector.confirm_hypotheses_reference(&analytic, *case_lo, hi, *fine_hz);
            assert_eq!(fast.j, reference_out.j, "{family} {name}: hypothesis j");
            assert_eq!(
                fast.idx, reference_out.idx,
                "{family} {name}: peak position"
            );
            assert_eq!(fast.cfo_hz, reference_out.cfo_hz, "{family} {name}: cfo_hz");
            assert_eq!(
                fast.scores.len(),
                reference_out.scores.len(),
                "{family} {name}: score length"
            );
            for (pos, (f, r)) in fast.scores.iter().zip(&reference_out.scores).enumerate() {
                if *f == 0.0 {
                    // Floored (near-silent) position: the reference may read
                    // a small non-zero noise score there; the floor pins it
                    // to zero. Only the accept/reject consequence is pinned
                    // (by the comparator across the lib suites).
                    continue;
                }
                assert!(
                    (f - r).abs() <= CONFIRM_SCORE_TOLERANCE,
                    "{family} {name}: score at position {pos}: fft {f} vs reference {r}"
                );
            }
        }
    }

    /// COP-301 AC5: the partitioned, reference-rotated correlation is the
    /// textbook correlation. For every profile family, every hypothesis
    /// step, a full and a clamped-short window and three stream origins,
    /// `origin * T_j[n] * q[n]` equals the direct complex sum
    /// `sum_i w_j[n+i] r[i]` (with `w_j` from `derotate_window` at the `f32`
    /// hypothesis) to 1e-5 of the largest correlation magnitude, and the
    /// real-part energies match the direct sums to 1e-5 of the largest.
    #[test]
    fn partitioned_correlation_matches_direct_sum() {
        let mut failures = Vec::new();
        for profile in [
            CoppaProfile::hf_standard(),
            CoppaProfile::hf_standard_short_cp(),
            CoppaProfile::vhf_wide(),
        ] {
            let mut detector = SyncDetector::new(profile.clone(), 1);
            let reference = detector.reference.to_vec();
            let ref_len = reference.len();
            let cp = profile.cp_samples;
            let window_len = ref_len + 2 * cp;
            let params = detector.confirm_params();
            let mut clean = vec![0.0f32; cp];
            clean.extend_from_slice(&reference);
            clean.resize(window_len, 0.0);
            let shifted = coppa_channel::frequency_shift(&clean, 37.0, params.sample_rate);
            let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0x301);
            let base_cfo = 36.2f32;
            for short in [false, true] {
                let skip = if short { cp / 2 } else { 0 };
                let window = super::super::sync::analytic_signal(&noisy[skip..]);
                let n_positions = window.len() - ref_len + 1;
                for lo in [0u64, 10_000, 1 << 32] {
                    let lo = lo + skip as u64;
                    let scratch = confirm_scratch_slot(
                        &mut detector.confirm_scratch,
                        params,
                        &detector.reference,
                    );
                    scratch.prepare_window(&window, lo, base_cfo, params.sample_rate);
                    for j in -CFO_HYPOTHESIS_STEPS..=CFO_HYPOTHESIS_STEPS {
                        let hypothesis = base_cfo + j as f32 * params.delta;
                        let origin = origin_phasor(hypothesis, base_cfo, lo, params.sample_rate);
                        scratch.correlate_hypothesis(j);
                        scratch.hypothesis_energies(j, origin, window.len(), n_positions);
                        let w = derotate_window(&window, lo, hypothesis, params.sample_rate);
                        let direct: Vec<(num_complex::Complex64, f64)> = (0..n_positions)
                            .map(|n| {
                                let mut c = num_complex::Complex64::new(0.0, 0.0);
                                let mut e = 0.0f64;
                                for (i, &r) in reference.iter().enumerate() {
                                    let z = w[n + i];
                                    c += num_complex::Complex64::new(
                                        f64::from(z.re),
                                        f64::from(z.im),
                                    ) * f64::from(r);
                                    e += f64::from(z.re) * f64::from(z.re);
                                }
                                (c, e)
                            })
                            .collect();
                        let c_max = direct.iter().fold(0.0f64, |m, (c, _)| m.max(c.norm()));
                        let e_max = direct.iter().fold(0.0f64, |m, &(_, e)| m.max(e));
                        for (n, (c, e)) in direct.iter().enumerate() {
                            let fast =
                                origin * turn_at(&scratch.plan.turns, j, n) * scratch.bufs.q[n];
                            let err = (num_complex::Complex64::new(
                                f64::from(fast.re),
                                f64::from(fast.im),
                            ) - c)
                                .norm();
                            let e_err = (scratch.bufs.energies[n] - e).abs();
                            if err > 1e-5 * c_max || e_err > 1e-5 * e_max {
                                failures.push(format!(
                                    "fft {} cp {cp} short {short} lo {lo} j {j} n {n}: \
                                     correlation error {err} of {c_max}, energy error \
                                     {e_err} of {e_max}",
                                    profile.fft_size
                                ));
                                break;
                            }
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// COP-301 Phase 5: the paired pass fills `j` and `-j`'s real-part
    /// energies bit for bit equal to the per-hypothesis kernel on the same
    /// inputs, for the full nine-hypothesis set and for `refine_anchor`'s
    /// three, on all three profile families and a long-uptime origin.
    #[test]
    fn paired_energies_match_unpaired() {
        for profile in [
            CoppaProfile::hf_standard(),
            CoppaProfile::hf_standard_short_cp(),
            CoppaProfile::vhf_wide(),
        ] {
            let mut detector = SyncDetector::new(profile.clone(), 1);
            let ref_len = detector.reference.len();
            let cp = profile.cp_samples;
            let window_len = ref_len + 2 * cp;
            let params = detector.confirm_params();
            let mut clean = vec![0.0f32; cp];
            clean.extend_from_slice(&detector.reference);
            clean.resize(window_len, 0.0);
            let shifted = coppa_channel::frequency_shift(&clean, -71.0, params.sample_rate);
            let noisy = coppa_channel::awgn_seeded(&shifted, 15.0, 0x5301);
            let window = super::super::sync::analytic_signal(&noisy);
            let n_positions = window_len - ref_len + 1;
            let base_cfo = -70.4f32;
            let all: Vec<i32> = (-CFO_HYPOTHESIS_STEPS..=CFO_HYPOTHESIS_STEPS).collect();
            for lo in [0u64, 1 << 32] {
                for js in [&all[..], &[-1, 0, 1][..]] {
                    let scratch = confirm_scratch_slot(
                        &mut detector.confirm_scratch,
                        params,
                        &detector.reference,
                    );
                    scratch.prepare_window(&window, lo, base_cfo, params.sample_rate);
                    let mut origins = [Complex32::new(1.0, 0.0); HYPOTHESES];
                    for &j in js {
                        let hypothesis = base_cfo + j as f32 * params.delta;
                        origins[(j + CFO_HYPOTHESIS_STEPS) as usize] =
                            origin_phasor(hypothesis, base_cfo, lo, params.sample_rate);
                    }
                    scratch.fill_hypothesis_energies(js, &origins, window_len, n_positions);
                    let paired = scratch.bufs.hyp_energies.clone();
                    let stride = paired.len() / HYPOTHESES;
                    for &j in js {
                        let ji = (j + CFO_HYPOTHESIS_STEPS) as usize;
                        scratch.hypothesis_energies(j, origins[ji], window_len, n_positions);
                        for n in 0..n_positions {
                            let (p, u) = (paired[ji * stride + n], scratch.bufs.energies[n]);
                            assert_eq!(
                                p.to_bits(),
                                u.to_bits(),
                                "fft {} lo {lo} j {j} n {n}: paired {p} != unpaired {u}",
                                profile.fft_size
                            );
                        }
                    }
                }
            }
        }
    }

    /// COP-301 AC4: every full confirmation transforms the window's
    /// partitions forward once (`CONFIRM_PARTITIONS`) and runs one inverse
    /// transform per hypothesis; `refine_anchor` runs the same forward pass
    /// and three inverses. The counters exist in debug builds only.
    #[cfg(debug_assertions)]
    #[test]
    fn confirmation_shares_one_forward_pass_across_hypotheses() {
        let hypotheses = (2 * CFO_HYPOTHESIS_STEPS + 1) as u64;
        let parts = CONFIRM_PARTITIONS as u64;
        for profile in [CoppaProfile::hf_standard(), CoppaProfile::vhf_wide()] {
            let (_, clean) = leading_clean_frame(&profile);
            debug::reset_confirm_counts();
            let mut detector = SyncDetector::new(profile.clone(), 1);
            let found = detector.push(&clean);
            assert_eq!(found.len(), 1, "{found:?}");
            let (k, forward, inverse) = debug::confirm_counts();
            assert!(k >= 1, "no full confirmation counted");
            assert_eq!(
                forward,
                parts * k,
                "forward transforms over {k} confirmations"
            );
            assert_eq!(
                inverse,
                hypotheses * k,
                "inverse transforms over {k} confirmations"
            );

            debug::reset_confirm_counts();
            let _ = detector.refine_anchor(&clean, found[0].frame_start, found[0].cfo_hz);
            assert_eq!(
                debug::confirm_counts(),
                (0, parts, 3),
                "refine_anchor: one forward pass and three hypotheses"
            );
        }
    }

    /// COP-301 AC6: a detector confirming on a thread after another one was
    /// dropped there reuses that one's working buffers instead of
    /// allocating its own.
    #[test]
    fn confirm_buffers_are_reused_across_detectors_on_one_thread() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let packed_of = |detector: &SyncDetector| {
            detector
                .confirm_scratch
                .as_ref()
                .expect("a confirmed frame acquires the confirmation scratch")
                .bufs
                .packed
                .as_ptr()
        };
        let mut first = SyncDetector::new(profile.clone(), 1);
        assert_eq!(first.push(&clean).len(), 1);
        let first_packed = packed_of(&first);
        drop(first);
        let mut second = SyncDetector::new(profile, 1);
        assert_eq!(second.push(&clean).len(), 1);
        assert_eq!(
            packed_of(&second),
            first_packed,
            "the second detector allocated its own confirmation buffers"
        );
    }

    /// COP-295 AC3: both derotations keep the absolute phase origin and
    /// compute it exactly at every stream position. Each equals the start-0
    /// derotation times the constant phasor
    /// `exp(-j*2*pi*frac(cfo_hz*abs_start/sample_rate))`, and the two agree
    /// with each other, to within 1e-6 per sample.
    #[test]
    fn derotation_is_exact_at_every_stream_position() {
        let window: Vec<Complex32> = (0..3120)
            .map(|i| Complex32::from_polar(1.0, i as f32 * 0.37))
            .collect();
        let starts: [u64; 8] = [
            0,
            2_000,
            10_000,
            1 << 24,
            1 << 28,
            1 << 30,
            1 << 32,
            1 << 40,
        ];
        let mut failures = Vec::new();
        for cfo_hz in [190.0f32, -190.0, 150.0, -152.4, 38.1, 30.0, 0.1] {
            let base = derotate_window(&window, 0, cfo_hz, 48_000.0);
            for abs_start in starts {
                let cycles = (f64::from(cfo_hz) / 48_000.0 * abs_start as f64).rem_euclid(1.0);
                let ph = -std::f64::consts::TAU * cycles;
                let rot = Complex32::new(ph.cos() as f32, ph.sin() as f32);
                let reference = derotate_window(&window, abs_start, cfo_hz, 48_000.0);
                let mut fast = vec![Complex32::new(0.0, 0.0); window.len()];
                derotate_window_fast(&window, abs_start, cfo_hz, 48_000.0, &mut fast);
                let exact = reference
                    .iter()
                    .zip(&base)
                    .map(|(r, b)| (r - b * rot).norm())
                    .fold(0.0f32, f32::max);
                let agree = fast
                    .iter()
                    .zip(&reference)
                    .map(|(f, r)| (f - r).norm())
                    .fold(0.0f32, f32::max);
                if exact > 1e-6 || agree > 1e-6 {
                    failures.push(format!(
                        "{cfo_hz} Hz at {abs_start}: against the exact rotation {exact}, \
                         fast against reference {agree}"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// COP-295 AC1, the ticket scenario: on `hf_standard`, a frame with a
    /// large carrier offset at 20 dB confirms at a long-uptime stream
    /// position exactly as it does at position zero (same hypothesis, same
    /// timing, score within 0.01), when it carries the same carrier phase
    /// against the receiver's absolute phase reference. The frame at
    /// position `n0` is the position-zero window rotated by
    /// `2*pi*frac(cfo_hz*n0/48000)` for the confirmed hypothesis `cfo_hz`
    /// (see ADR-012's COP-295 update on why the phase is matched). Checks
    /// the FFT path and the retained reference path.
    #[test]
    fn long_uptime_confirm_matches_position_zero() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let cp = profile.cp_samples;
        let win_len = generate_coppa_preamble(&profile, 1).len() + 2 * cp;
        let positions: [u64; 5] = [1 << 24, 1 << 28, 1 << 30, 1 << 31, 1 << 32];
        let mut detector = SyncDetector::new(profile.clone(), 1);
        let mut failures = Vec::new();
        for off in [150.0f32, -150.0, 30.0] {
            let shifted = coppa_channel::frequency_shift(&clean, off, 48_000.0);
            let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
            let found = SyncDetector::new_prefiltered(profile.clone(), 1).push(&noisy);
            assert_eq!(found.len(), 1, "CFO {off}: {found:?}");
            let c0 = found[0];
            let lo = (c0.frame_start + TIMING_BACKOFF) as usize - cp;
            let analytic0 = super::super::sync::analytic_signal(&noisy[lo..lo + win_len]);
            for fast in [true, false] {
                let path = if fast { "fft" } else { "reference" };
                // (j, peak index, candidate) of one confirmation at `abs_lo`.
                let mut confirm = |analytic: &[Complex32], abs_lo: u64| {
                    let hi = abs_lo + 2 * cp as u64;
                    let search = if fast {
                        detector.confirm_hypotheses_fft(analytic, abs_lo, hi, c0.cfo_hz, win_len)
                    } else {
                        detector.confirm_hypotheses_reference(analytic, abs_lo, hi, c0.cfo_hz)
                    };
                    let (j, idx) = (search.j, search.idx);
                    let candidate = confirm_candidate(search, abs_lo, cp as u64)
                        .unwrap_or_else(|| panic!("CFO {off} {path} at {abs_lo}: rejected"));
                    (j, idx, candidate)
                };
                let (j0, idx0, pos0) = confirm(&analytic0, lo as u64);
                for n0 in positions {
                    let cycles = (f64::from(pos0.cfo_hz) / 48_000.0 * n0 as f64).rem_euclid(1.0);
                    let phi = std::f64::consts::TAU * cycles;
                    let turn = Complex32::new(phi.cos() as f32, phi.sin() as f32);
                    let rotated: Vec<Complex32> = analytic0.iter().map(|&z| z * turn).collect();
                    let (j, idx, c) = confirm(&rotated, lo as u64 + n0);
                    if j != j0
                        || idx != idx0
                        || c.cfo_hz.to_bits() != pos0.cfo_hz.to_bits()
                        || c.frame_start != pos0.frame_start + n0
                        || (c.confirm_xcorr - pos0.confirm_xcorr).abs() > 0.01
                    {
                        failures.push(format!(
                            "CFO {off} {path} at {n0}: j {j}, idx {idx}, {c:?}; position zero \
                             j {j0}, idx {idx0}, {pos0:?}"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// COP-295 AC2: a whole detector whose sample counter starts at a
    /// long-uptime position (`starting_at`), fed a frame with no phase
    /// matching, confirms it exactly once at the true offset, close to the
    /// position-zero timing and with a score inside the range the same frame
    /// spans across carrier phases at position zero (0.787 to 0.991,
    /// timing within 7 samples; ADR-012's COP-295 update).
    #[test]
    fn long_uptime_detector_confirms_the_true_offset() {
        let cases: [(&str, bool, &[f32]); 3] = [
            (
                "hf_standard",
                true,
                &[-150.0, -100.0, -30.0, 0.1, 30.0, 100.0, 150.0],
            ),
            ("hf_standard", false, &[-150.0, 150.0]),
            ("vhf_wide", false, &[-150.0, -80.0, 30.0, 120.0]),
        ];
        let positions: [u64; 5] = [1 << 24, 1 << 28, 1 << 30, 1 << 31, 1 << 32];
        let mut failures = Vec::new();
        for (name, prefiltered, offsets) in cases {
            let profile = match name {
                "hf_standard" => CoppaProfile::hf_standard(),
                "vhf_wide" => CoppaProfile::vhf_wide(),
                other => panic!("unknown profile {other}"),
            };
            let (_, clean) = leading_clean_frame(&profile);
            let fresh = || {
                if prefiltered {
                    SyncDetector::new_prefiltered(profile.clone(), 1)
                } else {
                    SyncDetector::new(profile.clone(), 1)
                }
            };
            for &off in offsets {
                let shifted = coppa_channel::frequency_shift(&clean, off, 48_000.0);
                let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
                let found = push_chunked(&mut fresh(), &noisy, 512);
                assert_eq!(found.len(), 1, "{name} {off} Hz at 0: {found:?}");
                assert!(
                    (found[0].cfo_hz - off).abs() <= 2.0,
                    "{name} {off} Hz at 0: {found:?}"
                );
                let start0 = found[0].frame_start;
                for n0 in positions {
                    let got = push_chunked(&mut fresh().starting_at(n0), &noisy, 512);
                    let ok = got.len() == 1
                        && (got[0].cfo_hz - off).abs() <= 2.0
                        && got[0].frame_start >= n0
                        && (got[0].frame_start - n0).abs_diff(start0) <= 16
                        && got[0].confirm_xcorr >= 0.70;
                    if !ok {
                        failures.push(format!(
                            "{name} prefiltered={prefiltered} {off} Hz at {n0}: {got:?} \
                             (position zero frame start {start0})"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} cases failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// COP-285: the correlation transform size is the next 5-smooth multiple
    /// of 64 at or above the confirm window.
    #[test]
    fn fast_transform_size_is_next_5_smooth_multiple_of_64() {
        assert_eq!(fast_transform_size(3120), 3200);
        assert_eq!(fast_transform_size(3200), 3200);
        assert_eq!(fast_transform_size(1), 64);
        assert_eq!(fast_transform_size(65), 128);
        assert_eq!(fast_transform_size(4097), 4608);
    }

    /// COP-285 (COP-296 decision, option B): the confirmation's FFT plan and
    /// reference spectrum are planned once per preamble and shared, so a
    /// fresh detector per batch decode does not replan them. Two detectors
    /// that each confirm a frame hold the same plan.
    #[test]
    fn confirm_plan_is_shared_across_detectors() {
        let profile = CoppaProfile::hf_standard();
        let (_, clean) = leading_clean_frame(&profile);
        let plan_of = |detector: &SyncDetector| {
            Arc::clone(
                &detector
                    .confirm_scratch
                    .as_ref()
                    .expect("a confirmed frame plans the confirmation")
                    .plan,
            )
        };
        let mut first = SyncDetector::new(profile.clone(), 1);
        assert_eq!(first.push(&clean).len(), 1);
        let mut second = SyncDetector::new(profile, 1);
        assert_eq!(second.push(&clean).len(), 1);
        assert!(
            Arc::ptr_eq(&plan_of(&first), &plan_of(&second)),
            "each detector planned its own confirmation transform"
        );
        // COP-301: the rotation tables and rotated reference spectra live in
        // that shared plan, one table per non-negative step.
        let plan = plan_of(&first);
        assert_eq!(plan.turns.len(), (CFO_HYPOTHESIS_STEPS + 1) as usize);
        assert_eq!(
            plan.spectra.len(),
            (2 * CFO_HYPOTHESIS_STEPS + 1) as usize * plan.parts * plan.part_fft.size()
        );
        assert!(std::ptr::eq(
            plan_of(&second).turns.as_ptr(),
            plan.turns.as_ptr()
        ));
    }

    /// AC4: `detect_first` returns exactly `detect_all`'s first candidate,
    /// bit-identically, across levels, channels and seeds.
    #[test]
    fn detect_first_returns_detect_alls_first_candidate() {
        let profile = CoppaProfile::hf_standard();
        let cp = profile.cp_samples;
        let sym = profile.fft_size + profile.cp_samples;
        for level in [1u8, 4, 8, 9] {
            let bits = SPEED_LEVELS
                .iter()
                .find(|s| s.level == level)
                .expect("level on the ladder")
                .bits_per_symbol as usize;
            let symbols: Vec<Complex32> = (0..1944usize.div_ceil(bits))
                .map(|i| {
                    let a = (i as f32 * 0.7).fract() * std::f32::consts::TAU;
                    Complex32::new(a.cos(), a.sin()) * std::f32::consts::FRAC_1_SQRT_2
                })
                .collect();
            let modem = CoppaModem::new(profile.clone(), 1);
            let header = CoppaHeader {
                version: 1,
                phy_mode: 0,
                frame_type: CoppaFrameType::Data,
                bandwidth: 1,
                fec_type: 0,
                speed_level: level,
                seq_num: 0,
                payload_len: 60,
                codewords: 1,
            };
            let frame = modem.modulate_mapped(&header, &symbols, 6.0);
            let frame_power = coppa_channel::mean_power(&frame);
            for seed in 0..3u64 {
                let mut clean = vec![0.0f32; 4 * sym];
                clean.extend_from_slice(&frame);
                clean.extend(std::iter::repeat_n(0.0f32, 4 * sym));
                for (channel, x) in [
                    ("clean", clean.clone()),
                    (
                        "awgn6",
                        coppa_channel::awgn_ref_seeded(
                            &clean,
                            6.0,
                            frame_power,
                            profile.sample_rate as f32,
                            0xA11CE + seed,
                        ),
                    ),
                    ("multipath", two_tap(&clean, 0.6, 1.0, 96)),
                ] {
                    let _ = cp;
                    let all = SyncDetector::detect_all(&profile, 1, &x);
                    let first = SyncDetector::detect_first(&profile, 1, &x);
                    assert_eq!(
                        first,
                        all.into_iter().next(),
                        "level {level}, {channel}, seed {seed}: detect_first must return \
                         detect_all's first candidate bit-identically"
                    );
                }
            }
        }
    }

    /// COP-294 AC4: where the real-part and magnitude scores pick the same CFO
    /// hypothesis, the detector's output matches the pre-COP-294 detector.
    /// Each fixture sits near stream position zero, where the two scores
    /// agree.
    ///
    /// Two checks per fixture:
    /// - Against `pre_cop294_hypothesis_search`, the pre-COP-294 selection
    ///   copied into this module, run on the same platform: `frame_start` and
    ///   `cfo_hz` bit for bit, `confirm_xcorr` within
    ///   `CONFIRM_SCORE_TOLERANCE`. The detector confirms by FFT
    ///   cross-correlation (COP-285), whose score differs from the direct
    ///   sum by rounding only; the debug comparator checks the FFT path
    ///   against the retained direct-sum dual-score search on every
    ///   confirmation.
    /// - Against the values recorded on the pre-fix base, `origin/main` at
    ///   `d713756`: `frame_start` exactly, `cfo_hz` within 1e-3 Hz and
    ///   `confirm_xcorr` within 1e-4. Exact bits are not portable: `f32`
    ///   `sin`, `cos` and FFT results differ by a few ULP between platforms.
    ///   On PR #345's CI, macOS drifted by up to 8.8e-8 Hz and 5.4e-7, and a
    ///   Linux runner by 1.1e-8 Hz. A different hypothesis would move
    ///   `cfo_hz` by a whole step: 38.1 Hz on `hf_standard`, 47.1 Hz on
    ///   `vhf_wide`.
    #[test]
    fn confirm_matches_pre_cop294_pins_when_choices_agree() {
        /// Tolerances against the recorded `d713756` values (see above).
        const CFO_TOL_HZ: f32 = 1e-3;
        const XCORR_TOL: f32 = 1e-4;
        // (profile, fixture, frame_start, cfo_hz bits, confirm_xcorr bits)
        const PINS: [(&str, &str, u64, u32, u32); 20] = [
            ("hf_standard", "clean raw", 5310, 0x3c9b_d2c5, 0x3f7e_60b3),
            (
                "hf_standard",
                "clean prefiltered",
                5310,
                0x3cda_8909,
                0x3f7e_5701,
            ),
            ("hf_standard", "two-tap raw", 5406, 0x3c48_c908, 0x3f5b_7cf7),
            (
                "hf_standard",
                "two-tap prefiltered",
                5406,
                0x3cd9_67e1,
                0x3f5b_73f4,
            ),
            (
                "hf_standard",
                "cfo -150 raw",
                5310,
                0xc315_fd7e,
                0x3f7d_b38b,
            ),
            (
                "hf_standard",
                "cfo -100 raw",
                5310,
                0xc2c7_f844,
                0x3f7d_9b95,
            ),
            ("hf_standard", "cfo -60 raw", 5310, 0xc26f_e58c, 0x3f7d_ad1c),
            ("hf_standard", "cfo +60 raw", 5310, 0x4270_21ff, 0x3f7d_8017),
            (
                "hf_standard",
                "cfo +100 raw",
                5310,
                0x42c8_0130,
                0x3f7d_c367,
            ),
            (
                "hf_standard",
                "cfo +150 raw",
                5310,
                0x4315_fed5,
                0x3f7d_d07d,
            ),
            ("vhf_wide", "clean raw", 4050, 0xbdb0_eed5, 0x3f7d_4fe0),
            (
                "vhf_wide",
                "clean prefiltered",
                4050,
                0xbdb0_eed5,
                0x3f7d_4fe0,
            ),
            ("vhf_wide", "two-tap raw", 4146, 0xbd79_5406, 0x3f59_7092),
            (
                "vhf_wide",
                "two-tap prefiltered",
                4146,
                0xbd79_5406,
                0x3f59_7092,
            ),
            ("vhf_wide", "cfo -150 raw", 4050, 0xc316_0c28, 0x3f7c_862a),
            ("vhf_wide", "cfo -100 raw", 4050, 0xc2c8_260c, 0x3f7c_d97b),
            ("vhf_wide", "cfo -60 raw", 4050, 0xc270_5617, 0x3f7c_bca7),
            ("vhf_wide", "cfo +60 raw", 4050, 0x426f_a838, 0x3f7c_a7d5),
            ("vhf_wide", "cfo +100 raw", 4050, 0x42c7_cec3, 0x3f7c_a9b4),
            ("vhf_wide", "cfo +150 raw", 4050, 0x4315_e0e6, 0x3f7c_65cf),
        ];
        /// Run one fixture through the current rule, or with `reference` set
        /// through the pre-COP-294 selection.
        fn run_fixture(
            profile: &CoppaProfile,
            fixture: &str,
            clean: &[f32],
            reference: bool,
        ) -> Vec<SyncCandidate> {
            let detector = |prefiltered: bool| {
                let mut d = if prefiltered {
                    SyncDetector::new_prefiltered(profile.clone(), 1)
                } else {
                    SyncDetector::new(profile.clone(), 1)
                };
                d.pre_cop294_reference = reference;
                d
            };
            match fixture {
                "clean raw" => push_chunked(&mut detector(false), clean, 512),
                "clean prefiltered" => push_chunked(&mut detector(true), clean, 512),
                "two-tap raw" => {
                    let x = two_tap(clean, 0.6, 1.0, 96);
                    if reference {
                        // `detect_all` is `new` plus one `push`.
                        detector(false).push(&x)
                    } else {
                        SyncDetector::detect_all(profile, 1, &x)
                    }
                }
                "two-tap prefiltered" => {
                    push_chunked(&mut detector(true), &two_tap(clean, 0.6, 1.0, 96), 512)
                }
                cfo => {
                    let off: f32 = cfo
                        .strip_prefix("cfo ")
                        .and_then(|r| r.strip_suffix(" raw"))
                        .and_then(|v| v.trim_start_matches('+').parse().ok())
                        .unwrap_or_else(|| panic!("unknown fixture {cfo}"));
                    let shifted = coppa_channel::frequency_shift(clean, off, 48_000.0);
                    let noisy = coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF);
                    push_chunked(&mut detector(false), &noisy, 512)
                }
            }
        }

        let bits =
            |c: &SyncCandidate| (c.frame_start, c.cfo_hz.to_bits(), c.confirm_xcorr.to_bits());
        let show = |c: &SyncCandidate| {
            let (start, cfo, xcorr) = bits(c);
            format!(
                "({start}, {cfo:#010x}, {xcorr:#010x}) = ({start}, {} Hz, {})",
                c.cfo_hz, c.confirm_xcorr
            )
        };
        let mut mismatches = Vec::new();
        for &(name, fixture, frame_start, cfo_bits, xcorr_bits) in &PINS {
            let profile = match name {
                "hf_standard" => CoppaProfile::hf_standard(),
                "vhf_wide" => CoppaProfile::vhf_wide(),
                other => panic!("unknown profile {other}"),
            };
            let (_, clean) = leading_clean_frame(&profile);
            let candidates = run_fixture(&profile, fixture, &clean, false);
            let reference = run_fixture(&profile, fixture, &clean, true);
            assert_eq!(candidates.len(), 1, "{name} {fixture}: {candidates:?}");
            assert_eq!(
                reference.len(),
                1,
                "{name} {fixture} reference: {reference:?}"
            );
            let (c, r) = (candidates[0], reference[0]);
            if c.frame_start != r.frame_start
                || c.cfo_hz.to_bits() != r.cfo_hz.to_bits()
                || (c.confirm_xcorr - r.confirm_xcorr).abs() > CONFIRM_SCORE_TOLERANCE
            {
                mismatches.push(format!(
                    "{name} {fixture}: got {}, pre-COP-294 selection on this platform {}",
                    show(&c),
                    show(&r)
                ));
            }
            let (pin_cfo, pin_xcorr) = (f32::from_bits(cfo_bits), f32::from_bits(xcorr_bits));
            if c.frame_start != frame_start
                || (c.cfo_hz - pin_cfo).abs() > CFO_TOL_HZ
                || (c.confirm_xcorr - pin_xcorr).abs() > XCORR_TOL
            {
                mismatches.push(format!(
                    "{name} {fixture}: got ({}, {} Hz, {}), recorded on d713756 \
                     ({frame_start}, {pin_cfo} Hz, {pin_xcorr}), tolerance \
                     {CFO_TOL_HZ} Hz and {XCORR_TOL}",
                    c.frame_start, c.cfo_hz, c.confirm_xcorr
                ));
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    /// COP-294 stream for the AC3 tests: 24 copies of the `vhf_wide` test
    /// frame, 0.37 s apart, so the copies land at varied stream positions.
    /// Returns the clean stream, the frame's mean power and each copy's
    /// expected `frame_start`.
    fn vhf_frame_train() -> (Vec<f32>, f32, Vec<i64>) {
        let profile = CoppaProfile::vhf_wide();
        let frame = test_frame(&profile);
        let gap = 17_760usize; // 0.37 s
        let frames = 24usize;
        let mut clean = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..frames {
            clean.extend(std::iter::repeat_n(0.0f32, gap));
            expected.push(clean.len() as i64 - TIMING_BACKOFF as i64);
            clean.extend_from_slice(&frame);
        }
        clean.extend(std::iter::repeat_n(0.0f32, gap));
        (clean, coppa_channel::mean_power(&frame), expected)
    }

    /// Run one long-lived `vhf_wide` detector over `stream` and return every
    /// expected frame that does not get exactly one candidate within 8
    /// samples of its expected `frame_start` and within 2 Hz of `want_cfo`.
    fn vhf_wrong_frames(
        stream: &[f32],
        expected: &[i64],
        want_cfo: f32,
    ) -> Vec<(usize, i64, Vec<SyncCandidate>)> {
        let candidates = push_chunked(
            &mut SyncDetector::new(CoppaProfile::vhf_wide(), 1),
            stream,
            960,
        );
        let mut wrong = Vec::new();
        for (k, &want) in expected.iter().enumerate() {
            let near: Vec<SyncCandidate> = candidates
                .iter()
                .filter(|c| (c.frame_start as i64 - want).abs() <= 1_000)
                .copied()
                .collect();
            let ok = near.len() == 1
                && (near[0].cfo_hz - want_cfo).abs() < 2.0
                && (near[0].frame_start as i64 - want).abs() <= 8;
            if !ok {
                wrong.push((k, want, near));
            }
        }
        wrong
    }

    /// COP-294 AC3: on `vhf_wide` the even-bin comb preamble makes the
    /// j = +/-2 hypotheses (94.1 Hz away) near-aliases of the true one. One
    /// long-lived detector must pick the true hypothesis for a frame at every
    /// stream position, not only near position zero.
    #[test]
    fn vhf_detector_picks_the_true_cfo_hypothesis_at_every_stream_position() {
        let (clean, power, expected) = vhf_frame_train();
        let noisy = coppa_channel::awgn_ref_seeded(&clean, 40.0, power, 48_000.0, 294);
        let wrong = vhf_wrong_frames(&noisy, &expected, 0.0);
        assert!(
            wrong.is_empty(),
            "{} of {} frames wrong: {wrong:?}",
            wrong.len(),
            expected.len()
        );
    }

    /// COP-294 AC3: the same long-lived `vhf_wide` stream, shifted by an
    /// injected carrier offset, resolves that offset for every frame.
    #[test]
    fn vhf_detector_resolves_injected_cfo_at_every_stream_position() {
        let (clean, power, expected) = vhf_frame_train();
        let mut counts = Vec::new();
        for off in [-150.0f32, -80.0, 30.0, 120.0] {
            let shifted = coppa_channel::frequency_shift(&clean, off, 48_000.0);
            let noisy = coppa_channel::awgn_ref_seeded(&shifted, 40.0, power, 48_000.0, 294);
            let wrong = vhf_wrong_frames(&noisy, &expected, off);
            counts.push((off, wrong.len()));
        }
        assert!(
            counts.iter().all(|&(_, n)| n == 0),
            "wrong frames per injected offset (of {}): {counts:?}",
            expected.len()
        );
    }

    /// AC10: the fine CFO estimate read from the ring in place
    /// (`make_contiguous`) equals the estimate from a collected copy of the
    /// same window, bit for bit, once the ring's storage has wrapped. Covers
    /// the full-rate detector and the decimated prefiltered one.
    #[test]
    fn fine_estimate_from_contiguous_ring_matches_collected_window() {
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let profile = CoppaProfile::hf_standard();
        let fs = profile.sample_rate as f32;
        let preamble = generate_coppa_preamble(&profile, 1);
        let shifted = super::super::sync::remove_cfo(&preamble, -7.0, fs);
        let mut rng = StdRng::seed_from_u64(10);
        let noise: Vec<f32> = (0..7_000)
            .map(|_| 0.05 * rng.random_range(-1.0f32..1.0))
            .collect();
        let mut stream = noise.clone();
        stream.extend(&shifted);
        stream.extend(&noise);

        for prefiltered in [false, true] {
            let mut det = if prefiltered {
                SyncDetector::new_prefiltered(profile.clone(), 1)
            } else {
                SyncDetector::new(profile.clone(), 1)
            };
            let max_len = 2 * det.coarse.lag + 1;
            assert!(
                det.ring.capacity() >= max_len,
                "ring capacity {} below its maximum length {max_len}",
                det.ring.capacity()
            );
            let symbol_len = det.coarse.fft_size + det.coarse.cp_samples;
            let sample_rate = det.coarse.sample_rate;
            let mut wrapped_checks = 0usize;
            let mut nonzero_checks = 0usize;
            for chunk in stream.chunks(97) {
                det.push(chunk);
                if !det.bootstrapped || det.ring.as_slices().1.is_empty() {
                    continue;
                }
                let collected: Vec<Complex32> = det.ring.iter().copied().collect();
                let capacity = det.ring.capacity();
                let expected =
                    super::super::sync::estimate_cfo_fine(&collected, 0, symbol_len, sample_rate);
                let actual = det.estimate_fine_from_ring();
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "prefiltered={prefiltered}: in-place {actual} != collected {expected}"
                );
                assert_eq!(det.ring.capacity(), capacity, "make_contiguous reallocated");
                assert!(
                    det.ring.iter().copied().eq(collected.iter().copied()),
                    "make_contiguous changed the ring's logical order"
                );
                wrapped_checks += 1;
                if expected != 0.0 {
                    nonzero_checks += 1;
                }
            }
            assert!(
                wrapped_checks > 10 && nonzero_checks > 10,
                "prefiltered={prefiltered}: too few wrapped checks \
                 ({wrapped_checks}, {nonzero_checks} non-zero)"
            );
        }
    }

    /// COP-361: a detector that has run for hours carries rounding residue in
    /// its sliding sums. A residue ten times the COP-279 guard's bound stands
    /// in for that uptime. After noise, a clean frame and digital silence, the
    /// detector must report the same candidates as one without the residue and
    /// leave no plateau open in the silence.
    #[test]
    fn long_running_detector_opens_no_plateau_in_digital_silence() {
        let mut failures = Vec::new();
        for (name, profile) in [
            ("hf_narrow", CoppaProfile::hf_narrow()),
            ("vhf_wide", CoppaProfile::vhf_wide()),
        ] {
            let frame = test_frame(&profile);
            let power = coppa_channel::mean_power(&frame);
            let rate = profile.sample_rate as usize;
            let noise =
                coppa_channel::awgn_ref_seeded(&vec![0.0f32; 3 * rate], 10.0, power, 48_000.0, 361);
            let sym = profile.fft_size + profile.cp_samples;
            let mut tail = frame;
            tail.extend(std::iter::repeat_n(0.0f32, 8 * sym));
            // Reference: same stream, no residue. Also measures the frame's
            // window energy.
            let mut reference = SyncDetector::new_prefiltered(profile.clone(), 1);
            let mut want = push_chunked(&mut reference, &noise, 512);
            let mut frame_peak = 0.0f32;
            for chunk in tail.chunks(512) {
                want.extend(reference.push(chunk));
                frame_peak = frame_peak.max(reference.e1).max(reference.e2);
            }
            assert_eq!(want.len(), 1, "{name}: reference {want:?}");
            // Stand-in for hours of input: a residue the COP-279 guard cannot
            // clear.
            let residue = 10.0 * SUM_DRIFT_FRACTION * frame_peak;
            let mut detector = SyncDetector::new_prefiltered(profile.clone(), 1);
            let mut got = push_chunked(&mut detector, &noise[..rate / 2], 512);
            detector.p += Complex32::new(residue, 0.0);
            detector.e1 += residue;
            detector.e2 += residue;
            got.extend(push_chunked(&mut detector, &noise[rate / 2..], 512));
            got.extend(push_chunked(&mut detector, &tail, 512));
            if got != want || detector.in_plateau {
                failures.push(format!(
                    "{name}: got {got:?}, want {want:?}, plateau open {}",
                    detector.in_plateau
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// COP-361: 6 h of a steady tone accumulates real sliding-sum residue,
    /// with nothing injected. Without the periodic re-sum, the `hf_narrow`
    /// case reports its frame and then leaves the plateau open in the silence.
    #[test]
    #[ignore = "pushes 6 h of 48 kHz audio per case, about 3 min in release: cargo test --release -p coppa-codec --lib long_running_tone -- --ignored"]
    fn long_running_tone_leaves_no_plateau_open_in_digital_silence() {
        let cases = [
            ("vhf_wide", CoppaProfile::vhf_wide(), 0.8955f64, 1170.4f64),
            ("hf_narrow", CoppaProfile::hf_narrow(), 0.45, 1400.9),
        ];
        let failures: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = cases
                .iter()
                .map(|(name, profile, amp, hz)| {
                    scope.spawn(move || -> Option<String> {
                        let rate = 48_000u64;
                        let tone_len = 6 * 3600 * rate;
                        let mut detector = SyncDetector::new_prefiltered(profile.clone(), 1);
                        let mut found = Vec::new();
                        let mut chunk = vec![0.0f32; rate as usize];
                        let mut n = 0u64;
                        while n < tone_len {
                            for (i, sample) in chunk.iter_mut().enumerate() {
                                let cycles = hz * (n + i as u64) as f64 / rate as f64;
                                *sample =
                                    (amp * (std::f64::consts::TAU * cycles.fract()).sin()) as f32;
                            }
                            found.extend(detector.push(&chunk));
                            n += rate;
                        }
                        if !found.is_empty() {
                            return Some(format!("{name}: candidates in the tone {found:?}"));
                        }
                        let sym = profile.fft_size + profile.cp_samples;
                        let mut tail = test_frame(profile);
                        tail.extend(std::iter::repeat_n(0.0f32, 8 * sym));
                        found.extend(push_chunked(&mut detector, &tail, 512));
                        let expected = tone_len as i64 + tx_bpf_group_delay(profile);
                        let near = found.len() == 1
                            && (found[0].frame_start as i64 - expected).abs()
                                <= profile.cp_samples as i64;
                        if !near || detector.in_plateau {
                            return Some(format!(
                                "{name}: got {found:?}, want one near {expected}, plateau open {}",
                                detector.in_plateau
                            ));
                        }
                        None
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().expect("tone case panicked"))
                .collect()
        });
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// COP-361: the numbers in `RESUM_INTERVAL`'s comment. One sliding update
    /// rounds twice, so it can leave more than u = 2^-24 of the new sum. The
    /// documented worst case, from each coarse stage's real lag and stride,
    /// stays under the caps the comment states and under `SUM_DRIFT_FRACTION`.
    #[test]
    fn resum_interval_bound_stays_under_the_silence_recheck() {
        let u = f64::from(f32::EPSILON) / 2.0;
        // Outgoing, retained and incoming samples of a two-term window, updated
        // the way `ingest_analytic_sample` updates `e1`.
        let [out, kept, new] = [0x3ea2_9fcc_u32, 0x3f21_2583, 0x3f4f_bf10]
            .map(|bits| Complex32::new(f32::from_bits(bits), 0.0).norm_sqr());
        let sum = out + kept;
        assert_eq!(f64::from(sum), f64::from(out) + f64::from(kept));
        let slid = sum + (new - out);
        let error = (f64::from(slid) - (f64::from(kept) + f64::from(new))).abs();
        assert!(error > u * f64::from(slid), "error {error:e}");
        assert!(error <= u * (f64::from(slid) + f64::from(new.max(out))));

        let mut longest = 0;
        for profile in [
            CoppaProfile::hf_standard(),
            CoppaProfile::hf_robust(),
            CoppaProfile::hf_narrow(),
            CoppaProfile::hf_wide(),
            CoppaProfile::hf_standard_short_cp(),
            CoppaProfile::vhf_narrow(),
            CoppaProfile::vhf_wide(),
        ] {
            for detector in [
                SyncDetector::new(profile.clone(), 1),
                SyncDetector::new_prefiltered(profile.clone(), 1),
            ] {
                let (lag, stride) = (detector.coarse.lag as u64, detector.coarse.stride);
                let g = stride * (lag / stride);
                let n = RESUM_INTERVAL - stride;
                let bound = (lag - 1) as f64
                    + lag as f64 / g as f64 * (n + stride) as f64
                    + 2.0 * (n.div_ceil(g) + 1) as f64;
                let cap = if stride == STRIDE { 9600.0 } else { 8700.0 };
                assert!(
                    bound < cap && bound * u < f64::from(SUM_DRIFT_FRACTION),
                    "lag {lag}, stride {stride}: {bound} u"
                );
                longest = longest.max(lag);
            }
        }
        assert_eq!(longest, 1260);
    }
}
