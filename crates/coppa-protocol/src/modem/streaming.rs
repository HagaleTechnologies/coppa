//! Streaming frame receiver: feed audio in arbitrary-sized chunks, get back zero or
//! more fully-decoded frames.
//!
//! Replaces the batch-only `CoppaTransceiver::receive` (which needs its caller to
//! already know where a whole frame lives in a buffer) with a state machine that
//! owns a ring of raw samples plus a [`SyncDetector`], and only pays for a full
//! LDPC/interleave/demap pass once per completed (or provably-failed) candidate —
//! not once per pushed chunk. That "once per candidate, not once per chunk" framing
//! is a statement about amortized throughput across a session, not about the
//! latency of any one [`StreamingReceiver::push_samples`] call: the specific call
//! that completes a candidate pays that full demod/FEC cost synchronously before
//! returning (see that method's doc).
//!
//! State machine (locked since Phase 1 Task 7): `Searching` (represented here as `pending: None`) feeds every pushed
//! sample to the `SyncDetector` and queues whatever candidates it confirms.
//! `Accumulating { start, need }` (represented as `pending: Some(Pending { .. })`)
//! buffers samples from a candidate's `frame_start` until `need` are available, in
//! two stages:
//!
//! 1. First `need = rx_group_delay + (3 + header_syms) * symbol_len` — just enough
//!    for the preamble, probe/fine-sync symbol, and the protected header, PLUS the
//!    RX bandpass filter's own group delay (see `StreamingReceiver::header_peek`'s
//!    doc for why that's needed). Once buffered, the header ALONE is demodulated
//!    (`CoppaTransceiver::demodulate_header`) to learn the frame's speed level. A
//!    header decode failure discards the candidate and
//!    resumes searching AT `start + symbol_len` (not after the whole buffered
//!    header window) — the `SyncDetector`'s own state is untouched by this and
//!    keeps running on every sample pushed regardless, so a second frame's preamble
//!    may already be queued by the time the first candidate is abandoned.
//! 2. Once the header's speed level is known, `need` is extended to cover the full
//!    frame (payload symbol count from `SPEED_LEVELS`, scaled by the header's
//!    `codewords` count — COP-69: the streaming path previously omitted that
//!    multiplier and so could not decode a multi-codeword frame at all). Once
//!    buffered, the full `CoppaTransceiver::receive_with_metrics` runs on exactly
//!    that slice, is emitted as a [`DecodedFrame`], and the receiver returns to
//!    `Searching`.
use std::collections::VecDeque;
use std::time::Duration;

use coppa_codec::ofdm::coppa_modem::SPEED_LEVELS;
use coppa_codec::ofdm::frame::CoppaHeader;
use coppa_codec::ofdm::header_fec;
use coppa_codec::ofdm::sync_detector::{SyncCandidate, SyncDetector, TIMING_BACKOFF};
use coppa_codec::ofdm::CoppaProfile;

use crate::modem::transceiver::{
    CoppaTransceiver, HarqPolicy, ReceiveError, SyncHint, MAX_CODEWORDS,
};

/// LDPC coded block length (Z=81, 24 base columns) — constant for all code rates;
/// mirrors `CoppaModem::demodulate_frame`'s own `CODED_BLOCK_LEN`.
const CODED_BLOCK_LEN: usize = 1944;

/// Tap count of the RX bandpass filter `CoppaTransceiver`/`CoppaModem` use for HF
/// profiles (`phy_mode == 0`) — mirrors the constant baked into both of those
/// (`coppa_dsp::fir::design_bandpass(601, ..)`). Needed here only to compute that
/// filter's group delay; see [`StreamingReceiver::header_peek`]'s doc.
/// `crate::modem::airtime::header_lead_in_s` reads it too (COP-407), so a
/// caller's header lead-in cannot drift from this receiver's own requirement.
pub(crate) const RX_BPF_TAPS: usize = 601;

/// Total OFDM symbols one frame occupies on air: 3 preamble symbols, the
/// protected header, and a payload region of `codewords` back-to-back
/// 1944-coded-bit LDPC blocks at this speed level's constellation size, packed
/// `data_carriers`-at-a-time into OFDM symbols.
///
/// COP-69: `codewords` comes from the decoded header (`header.codewords`,
/// 1..=[`MAX_CODEWORDS`]). This is the same multiplier the batch demod
/// (`CoppaModem::demodulate_frame_impl`) applies; the streaming path must agree
/// with it or it under-buffers — and then mis-slices — every multi-codeword
/// frame. Phase 5 prep: a short-ACK frame class will extend this helper with a
/// frame-class parameter instead of always assuming a full codeword-block
/// payload region.
fn frame_symbol_count(
    header_syms: usize,
    bits_per_symbol: usize,
    data_carriers: usize,
    codewords: usize,
) -> usize {
    let coded_symbols = CODED_BLOCK_LEN.div_ceil(bits_per_symbol) * codewords.max(1);
    let payload_syms = coded_symbols.div_ceil(data_carriers);
    3 + header_syms + payload_syms
}

/// One frame fully decoded by [`StreamingReceiver::push_samples`].
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// Protected header decoded ahead of the payload (speed level, frame
    /// type, codeword count and the other per-frame fields).
    pub header: CoppaHeader,
    /// Payload bytes after LDPC decoding and the CRC check.
    pub payload: Vec<u8>,
    /// `10*log10(1 / mean(per-carrier noise variance))`, from
    /// `CoppaTransceiver::receive_with_metrics`.
    pub snr_db: f32,
    /// Per-frame recommended speed level (`coppa_ml::recommend_speed_level`), from
    /// `CoppaTransceiver::receive_with_metrics`'s 4th element -- fed back to the
    /// remote sender on an outgoing ACK (`TransportPdu::new_ack_with_rate`), which
    /// applies it via `coppa_ml::RateLoop`.
    pub recommended_level: u8,
    /// Two-stage Moose CFO estimate (Hz) captured when this frame's candidate was
    /// first confirmed by the `SyncDetector` (see `sync_detector` module docs).
    pub cfo_hz: f32,
    /// Absolute sample index (in the coordinate system of every sample ever pushed
    /// to this receiver) of the frame's preamble start.
    pub frame_start: u64,
    /// This frame's measured multipath delay spread (ms), from
    /// `CoppaTransceiver::receive_with_metrics`'s 5th element (originally
    /// `DelayDomainEstimator::delay_spread_ms`, Task 6b). Feeds `coppa_ml::CpGate`'s
    /// daemon wiring.
    pub delay_spread_ms: f32,
}

/// One OFDM frame currently being received, reported by
/// [`StreamingReceiver::in_progress`] (COP-389): a sync-confirmed candidate
/// whose protected header has decoded, whose payload samples are still
/// arriving. Callers that must not key a transmission over an in-progress
/// reception (the daemon's SPEC §23 R1 peer-data hold) use it to hold until
/// the frame finishes arriving, where sizing the hold from the last decoded
/// frame would assume the peer's next frame is never longer than the last
/// one — which `multi_frame_ack` sessions do not guarantee.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InProgressFrame {
    /// Absolute sample index of the frame's preamble start, in the same
    /// coordinate as [`DecodedFrame::frame_start`]. A later report with the
    /// same `start` is the same frame still arriving; a different one is a
    /// new frame.
    pub start: u64,
    /// Time left before this frame's last sample has been pushed: the
    /// candidate's remaining sample requirement over the profile's sample
    /// rate. Shrinks as audio advances; a frame still arriving at the caller
    /// holds it for at most this long.
    pub remaining: Duration,
}

/// Why a frame whose protected header decoded still failed its full decode
/// (COP-278). One [`FailedFrame`] carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameFailureKind {
    /// The header peek succeeded but the full decode found no preamble in the
    /// frame's slice (`ReceiveError::SyncFailed`).
    SyncFailed,
    /// The full decode's own header was unusable (`ReceiveError::HeaderCorrupt`).
    HeaderCorrupt,
    /// At least one payload codeword's LDPC decode did not converge
    /// (`ReceiveError::LdpcNotConverged`).
    LdpcNotConverged,
    /// LDPC converged but the payload CRC did not match
    /// (`ReceiveError::CrcMismatch`).
    CrcMismatch,
}

impl FrameFailureKind {
    /// Stable snake_case name for logs: `"sync_failed"`, `"header_corrupt"`,
    /// `"ldpc_not_converged"` or `"crc_mismatch"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SyncFailed => "sync_failed",
            Self::HeaderCorrupt => "header_corrupt",
            Self::LdpcNotConverged => "ldpc_not_converged",
            Self::CrcMismatch => "crc_mismatch",
        }
    }

    fn from_receive_error(e: &ReceiveError) -> Self {
        match e {
            ReceiveError::SyncFailed => Self::SyncFailed,
            ReceiveError::HeaderCorrupt => Self::HeaderCorrupt,
            ReceiveError::LdpcNotConverged { .. } => Self::LdpcNotConverged,
            ReceiveError::CrcMismatch => Self::CrcMismatch,
        }
    }
}

/// One frame whose protected header decoded (the streaming header peek) and
/// whose full decode then failed (COP-278). Drained by
/// [`StreamingReceiver::take_failed_frames`]. Candidates whose header never
/// decoded are not reported, since every noise burst would be.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FailedFrame {
    /// The protected header the streaming peek decoded for this candidate.
    pub header: CoppaHeader,
    /// Absolute sample index of the frame's preamble start, in the same
    /// coordinate as [`DecodedFrame::frame_start`] (every sample pushed to
    /// this receiver; see [`StreamingReceiver::samples_pushed`]).
    pub frame_start: u64,
    /// Why the full decode failed.
    pub kind: FrameFailureKind,
    /// CFO estimate (Hz) captured when the candidate was confirmed, as in
    /// [`DecodedFrame::cfo_hz`].
    pub cfo_hz: f32,
    /// Pre-FEC S/N estimate (dB), `10*log10(1 / mean(noise_vars))` from the
    /// payload equalizer before LDPC; `None` only for
    /// [`FrameFailureKind::SyncFailed`], where no frame was demodulated.
    pub snr_db: Option<f32>,
}

/// Cap on [`StreamingReceiver::take_failed_frames`]' backlog (COP-278): the
/// oldest entry is dropped once this many are waiting.
pub const MAX_FAILED_FRAMES: usize = 64;

/// An in-progress candidate being accumulated toward a full frame.
struct Pending {
    /// Absolute sample index of this candidate's preamble start.
    start: u64,
    /// Total samples needed (from `start`) before the next processing step can run.
    /// Starts at the header-only requirement; extended once the header is known.
    need: usize,
    /// CFO estimate captured when this candidate was confirmed.
    cfo_hz: f32,
    /// Set once the header-only peek has succeeded.
    header: Option<CoppaHeader>,
}

/// Streaming frame receiver: owns a `SyncDetector` + ring of raw samples plus a
/// `CoppaTransceiver` for the full demod/FEC pass. See module docs for the state
/// machine.
pub struct StreamingReceiver {
    symbol_len: usize,
    /// This profile's data (non-pilot) carriers per OFDM symbol — the same value
    /// `CoppaModem::data_carriers_per_symbol` computes internally (see
    /// `CoppaProfile::data_carriers`'s doc for why the two coincide).
    data_carriers: usize,
    /// Header region length in OFDM symbols (protected-header coded bits divided by
    /// this profile's data carriers per symbol) — constant for a given profile,
    /// independent of speed level.
    header_syms: usize,
    /// Upper bound on any single frame's sample length for this profile (worst
    /// case across all 9 speed levels at up to [`MAX_CODEWORDS`] codewords);
    /// used to keep the ring bounded while searching.
    max_frame_samples: usize,
    /// Group delay (samples) of the RX bandpass filter `CoppaTransceiver` applies
    /// internally for HF profiles; `0` for VHF (no RX bandpass at all). See
    /// [`Self::header_peek`]'s doc for why this receiver needs to know it.
    rx_group_delay: usize,
    sync: SyncDetector,
    transceiver: CoppaTransceiver,
    /// Raw (unfiltered) samples, retained from `ring_base` (absolute index of
    /// `ring[0]`) onward, in real-world sample-index coordinates — the same
    /// coordinate system `total_pushed`, candidate `frame_start`s, `resume_from`,
    /// and `Pending::start` all use.
    ///
    /// This receiver does NOT run a full-rate continuous filter over the incoming
    /// stream: an earlier version of this code did (to keep `SyncDetector` and
    /// the ring in a consistent "filtered" domain matching
    /// `CoppaTransceiver::receive`'s own internal detection), but measured
    /// directly (see the Task 7 report), a continuous 601-tap HF RX-bandpass
    /// filter over 10 s of audio cost ~13x more than a bare `SyncDetector` pass.
    /// Instead:
    /// - The ring keeps raw samples, and `SyncDetector` is fed raw samples. The
    ///   detector is built with `SyncDetector::new_prefiltered`, which runs its
    ///   own 121-tap band-pass decimated by 4 ahead of the plateau search and
    ///   keeps the confirm and timing steps at the full rate on raw samples
    ///   (COP-126, `docs/adr/011-cop126-decimated-sync-prefilter.md`). That
    ///   recovers the detection margin the unfiltered detector gave up, at a
    ///   lower cost than the unfiltered detector (BENCHMARKS.md, "COP-126").
    /// - The one-shot (block) `Fir` filtering `CoppaTransceiver::demodulate_header`/
    ///   `receive_with_metrics` already do internally is applied only to each
    ///   candidate's own small slice, not the whole stream — the same total
    ///   filtering work as before, just paid once per real candidate instead of
    ///   once per incoming sample.
    ring: VecDeque<f32>,
    ring_base: u64,
    /// Total samples ever pushed (absolute coordinate origin).
    total_pushed: u64,
    /// Candidates confirmed by `sync` but not yet consumed by the state machine.
    candidates: VecDeque<SyncCandidate>,
    /// Searching never considers a candidate whose `frame_start` is before this —
    /// advanced past a candidate's data once it's been resolved (successfully or
    /// not), and by exactly `symbol_len` (not the whole buffered window) on a
    /// header decode failure, per the locked state machine. On a header-decode
    /// failure specifically, the `symbol_len` skip is clamped by
    /// [`Self::advance_resume_from_past`] so it never passes an already-queued
    /// later candidate — see that method's doc for why.
    resume_from: u64,
    pending: Option<Pending>,
    /// COP-68: candidates whose protected header decoded but whose payload
    /// failed FEC (`ReceiveError::LdpcNotConverged`/`CrcMismatch` -- the
    /// post-header kinds). From level 3 up under Watterson fading this
    /// "header decodes / payload fails" regime is real and SNR-independent,
    /// and it is the peer-evidence signal the daemon's session fade-hold
    /// keys on; pre-header failures (`SyncFailed`/`HeaderCorrupt`) never
    /// touch it. Monotone since construction; an engine rebuild (profile/
    /// level change) replaces this receiver and restarts the count, which is
    /// fine for the daemon's before/after-delta read.
    header_only_decodes: u32,
    /// COP-168: protected headers of the post-header failures counted in
    /// `header_only_decodes`, oldest first, at most [`MAX_FAILED_HEADERS`]
    /// (the oldest is dropped when full). A windowed session reads them to
    /// learn which in-flight frames it heard but could not decode. Drained by
    /// [`StreamingReceiver::take_failed_headers`].
    failed_headers: VecDeque<CoppaHeader>,
    /// COP-278: every candidate whose header peek decoded and whose full
    /// decode failed, of any [`FrameFailureKind`], oldest first, at most
    /// [`MAX_FAILED_FRAMES`]. Independent of the COP-68 counter and the
    /// COP-168 header queue above, which keep their post-header-only rules.
    /// Drained by [`StreamingReceiver::take_failed_frames`].
    failed_frames: VecDeque<FailedFrame>,
    /// COP-285 test switch (debug builds only): force the full-search decode
    /// by ignoring the pending candidate's trusted anchor, so a test can
    /// compare the reuse path's decode rate against the search path's on the
    /// same audio (`streamed_candidate_reuse_matches_full_search`).
    #[cfg(debug_assertions)]
    disable_candidate_reuse: bool,
}

/// Cap on [`StreamingReceiver::take_failed_headers`]' backlog (COP-168):
/// twice the largest session window, so one burst plus its retransmission
/// fits between two reads.
pub const MAX_FAILED_HEADERS: usize = 16;

impl std::fmt::Debug for StreamingReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The ring holds up to a frame of raw audio; print the geometry and
        // how much is buffered, not the samples.
        f.debug_struct("StreamingReceiver")
            .field("symbol_len", &self.symbol_len)
            .field("data_carriers", &self.data_carriers)
            .field("max_frame_samples", &self.max_frame_samples)
            .field("buffered_samples", &self.ring.len())
            .field("total_pushed", &self.total_pushed)
            .finish_non_exhaustive()
    }
}

impl StreamingReceiver {
    /// Discard soft information for one packet when its outer block completes.
    pub fn harq_evict(&mut self, seq: u8) {
        self.transceiver.harq_evict(seq);
    }

    #[cfg(test)]
    fn harq_buffer_count(&self) -> usize {
        self.transceiver.harq_buffer_count()
    }

    /// Set the receive-side IR-HARQ combining policy (COP-168). See
    /// [`HarqPolicy`].
    pub fn set_harq_policy(&mut self, policy: HarqPolicy) {
        self.transceiver.set_harq_policy(policy);
    }

    /// The current receive-side IR-HARQ combining policy (COP-168).
    pub fn harq_policy(&self) -> HarqPolicy {
        self.transceiver.harq_policy()
    }

    /// Frames that passed CRC while their soft-buffer key held more than one
    /// transmission (COP-168). See
    /// [`CoppaTransceiver::harq_combined_successes`] for what it does and does
    /// not show.
    pub fn harq_combined_successes(&self) -> u64 {
        self.transceiver.harq_combined_successes()
    }

    /// Drain the protected headers of frames whose header decoded but whose
    /// payload failed FEC or CRC since the last call, oldest first
    /// (COP-168). Holds at most [`MAX_FAILED_HEADERS`]; a second call with
    /// no new failure returns an empty `Vec`. Not to be confused with
    /// [`Self::take_failed_frames`] (COP-278), a separate queue that also
    /// carries the offset, failure kind and S/N, and also reports
    /// `SyncFailed`/`HeaderCorrupt` full-decode failures; draining one does
    /// not drain the other.
    pub fn take_failed_headers(&mut self) -> Vec<CoppaHeader> {
        self.failed_headers.drain(..).collect()
    }

    /// Drain the frames whose protected header decoded but whose full decode
    /// failed since the last call, oldest first (COP-278). Every
    /// [`FrameFailureKind`] is reported; candidates whose header never decoded
    /// are not. Holds at most [`MAX_FAILED_FRAMES`] (the oldest is dropped);
    /// a second call with no new failure returns an empty `Vec`. Separate
    /// from [`Self::take_failed_headers`] and [`Self::header_only_decodes`].
    pub fn take_failed_frames(&mut self) -> Vec<FailedFrame> {
        self.failed_frames.drain(..).collect()
    }

    /// Samples pushed to this receiver since it was built (COP-278): the end
    /// of the coordinate [`DecodedFrame::frame_start`] and
    /// [`FailedFrame::frame_start`] use. A caller that knows its own stream
    /// position after a push maps a frame onto that stream as
    /// `stream_pos - (samples_pushed() - frame_start)`, which needs no
    /// tracking across receiver rebuilds.
    pub fn samples_pushed(&self) -> u64 {
        self.total_pushed
    }

    /// The OFDM frame currently being received, if any (COP-389): a
    /// sync-confirmed candidate whose protected header has decoded, so its
    /// full sample requirement is known and final. `None` while searching,
    /// while a candidate is still headerless (its requirement may still grow
    /// when the header decodes, so it is not yet reportable as a bound), and
    /// once the frame has completed or failed. See [`InProgressFrame`] for
    /// what a caller may rely on.
    pub fn in_progress(&self) -> Option<InProgressFrame> {
        let pending = self.pending.as_ref()?;
        pending.header.as_ref()?;
        let remaining_samples =
            (pending.start + pending.need as u64).saturating_sub(self.total_pushed);
        let sample_rate = self.transceiver.profile().sample_rate as f64;
        Some(InProgressFrame {
            start: pending.start,
            remaining: Duration::from_secs_f64(remaining_samples as f64 / sample_rate.max(1.0)),
        })
    }

    /// Queue one failed frame, dropping the oldest at [`MAX_FAILED_FRAMES`].
    fn record_failed_frame(&mut self, frame: FailedFrame) {
        if self.failed_frames.len() >= MAX_FAILED_FRAMES {
            self.failed_frames.pop_front();
        }
        self.failed_frames.push_back(frame);
    }

    /// Create a receiver for `profile` whose sync detector and transceiver
    /// expect protocol `version` (the header nibble that keys the preamble
    /// PN). The ring starts empty.
    pub fn new(profile: CoppaProfile, version: u8) -> Self {
        let symbol_len = profile.fft_size + profile.cp_samples;
        let data_carriers = profile.data_carriers;
        let header_syms = header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(data_carriers);
        let max_frame_samples = Self::max_frame_samples(&profile);
        // phy_mode 0 = HF/SSB; mirrors the same gate `CoppaTransceiver`/`CoppaModem`
        // use for their own RX/TX bandpass filters (`RX_BPF_TAPS`'s doc).
        let rx_group_delay = if profile.phy_mode == 0 {
            (RX_BPF_TAPS - 1) / 2
        } else {
            0
        };
        // The detector runs its own decimated band-pass ahead of the plateau
        // search (COP-126, ADR-011), because this receiver feeds it raw audio.
        let sync = SyncDetector::new_prefiltered(profile.clone(), version);
        let transceiver = CoppaTransceiver::new(profile, version);

        // Cross-crate invariant: `data_carriers` (used here for frame-length
        // bookkeeping) must equal what `CoppaModem` computes internally as
        // `pilots.num_data()` (exposed via `CoppaTransceiver::data_carriers_per_symbol`).
        // Nothing enforces this at the type level — a future profile change that
        // breaks the coincidence would silently mis-size the ring/accumulation
        // buffers instead of failing loudly, so check it here.
        debug_assert_eq!(
            data_carriers,
            transceiver.data_carriers_per_symbol(),
            "StreamingReceiver's profile.data_carriers must match CoppaModem's \
             internally-computed data carriers per symbol"
        );

        Self {
            symbol_len,
            data_carriers,
            header_syms,
            max_frame_samples,
            rx_group_delay,
            sync,
            transceiver,
            ring: VecDeque::new(),
            ring_base: 0,
            total_pushed: 0,
            candidates: VecDeque::new(),
            resume_from: 0,
            pending: None,
            header_only_decodes: 0,
            failed_headers: VecDeque::new(),
            failed_frames: VecDeque::new(),
            #[cfg(debug_assertions)]
            disable_candidate_reuse: false,
        }
    }

    /// COP-68: how many candidates since construction decoded a protected
    /// header but failed the payload FEC (the post-header `ReceiveError`
    /// kinds) -- the "never drop while a header decodes" evidence signal.
    /// See the field's doc for the rebuild-resets-the-count caveat. For the
    /// frames themselves see [`Self::take_failed_headers`] (headers only,
    /// same post-header rule) and [`Self::take_failed_frames`] (COP-278:
    /// offset, kind and S/N, every failure kind after a header peek).
    pub fn header_only_decodes(&self) -> u32 {
        self.header_only_decodes
    }

    /// Ring capacity: 2 × max frame length, computed from the profile + SPEED_LEVELS.
    ///
    /// Every frame is exactly `3 + header_syms + payload_syms(level, codewords)`
    /// OFDM symbols — `payload_len` only controls how many bytes are extracted
    /// from the resulting fixed-size (1944-coded-bit) LDPC blocks afterward, not
    /// how many symbols are transmitted (see `CoppaModem::demodulate_frame`'s
    /// doc). COP-69: `payload_syms` scales with the header's codeword count, so
    /// the worst case is the most robust speed level (BPSK) at
    /// [`MAX_CODEWORDS`] codewords — for `hf_standard` that is 361 symbols × 1260
    /// samples = 454,860 samples per frame, so the ring target is ~909,720
    /// samples ≈ 3.6 MB at 4 bytes/sample. That is a deliberate size decision,
    /// not an accident: it is what lets the daemon's real receive path hold a
    /// whole 8-codeword frame plus searching history (the pre-COP-69 bound was
    /// the single-codeword 65,520, under 1/3rd of one such frame).
    ///
    /// `payload_syms(level)` is OFDM symbols, not constellation (bit-group) symbols:
    /// 1944 coded bits pack into `1944.div_ceil(bits_per_symbol)` constellation
    /// symbols, which then further pack `data_carriers`-at-a-time into OFDM symbols
    /// — both divisions matter (an earlier version of this code dropped the second
    /// one and grossly overestimated every frame's length).
    pub fn max_frame_samples(profile: &CoppaProfile) -> usize {
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_syms = header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(profile.data_carriers);
        // `frame_symbol_count` is monotone in `codewords` for every level, so
        // evaluating at MAX_CODEWORDS yields each level's worst case; the max
        // over levels is then the profile's true bound.
        let max_syms = SPEED_LEVELS
            .iter()
            .map(|sl| {
                frame_symbol_count(
                    header_syms,
                    sl.bits_per_symbol as usize,
                    profile.data_carriers,
                    MAX_CODEWORDS as usize,
                )
            })
            .max()
            .unwrap_or(0);
        max_syms * symbol_len
    }

    /// Current number of raw samples retained in the ring (test/diagnostic hook).
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// True when the ring holds no samples (see [`Self::len`]).
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Feed audio; returns zero or more completed frames.
    ///
    /// O(chunk) amortized *throughput*: the per-sample cost of buffering + sync
    /// detection is O(1), and the one O(frame length) demod/FEC pass per candidate
    /// is amortized over all the pushes that buffered it — so averaged over a
    /// session, the cost per sample pushed stays small.
    ///
    /// This is NOT a bound on *worst-case per-call latency*. Whichever call happens
    /// to supply the last sample a pending candidate needs pays the full
    /// `receive_with_metrics` demod/FEC cost synchronously, inline, before
    /// returning — measured at ~26-33ms for the slower/most robust speed levels on
    /// this profile. COP-69: a multi-codeword frame's completing call pays every
    /// codeword's LDPC pass, so the worst case grows toward ~8x that for an
    /// 8-codeword frame at the slowest level (amortized per-sample cost is
    /// unchanged — same total FEC work, just concentrated in one call). A caller
    /// on a latency-sensitive loop should expect a full frame's decode time.
    /// coppad runs this work on a worker task and drains its input ring meanwhile.
    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<DecodedFrame> {
        let mut out = Vec::new();
        if samples.is_empty() {
            return out;
        }

        self.ring.extend(samples.iter().copied());
        self.total_pushed += samples.len() as u64;

        let new_candidates = self.sync.push(samples);
        self.candidates.extend(new_candidates);

        loop {
            if self.pending.is_none() {
                while matches!(self.candidates.front(), Some(c) if c.frame_start < self.resume_from)
                {
                    self.candidates.pop_front();
                }
                match self.candidates.pop_front() {
                    Some(c) => {
                        // `header_peek` reads up to `rx_group_delay + 3*symbol_len
                        // + header_syms*symbol_len` into this slice (the RX
                        // filter's group delay shifts its read window later by
                        // that much — see `header_peek`'s doc), so `need` must
                        // include that slack or the read falls off the end of a
                        // slice sized to the "nominal" (no-delay) header region.
                        let need = self.rx_group_delay + (3 + self.header_syms) * self.symbol_len;
                        self.pending = Some(Pending {
                            start: c.frame_start,
                            need,
                            cfo_hz: c.cfo_hz,
                            header: None,
                        });
                    }
                    None => break,
                }
            }

            let (start, need, cfo_hz, header_known) = {
                let p = self.pending.as_ref().expect("checked above");
                (p.start, p.need, p.cfo_hz, p.header.is_some())
            };

            if self.total_pushed.saturating_sub(start) < need as u64 {
                break; // need more samples before the next step can run
            }

            if start < self.ring_base {
                // Shouldn't happen given `evict_ring`'s policy, but never index before
                // the ring's retained history.
                self.advance_resume_from_past(start);
                self.pending = None;
                continue;
            }

            if !header_known {
                match self.header_peek(start, cfo_hz) {
                    Some(header) => {
                        match SPEED_LEVELS.iter().find(|s| s.level == header.speed_level) {
                            Some(sl) => {
                                // COP-69: the payload region scales with the
                                // header's codeword count (up to MAX_CODEWORDS),
                                // matching what the TX side and the batch demod
                                // both assume. Before this multiplier, a
                                // multi-codeword frame was "completed" after its
                                // first codeword's worth of samples and every
                                // such frame failed decode.
                                let full_need = frame_symbol_count(
                                    self.header_syms,
                                    sl.bits_per_symbol as usize,
                                    self.data_carriers,
                                    header.codewords.max(1) as usize,
                                ) * self.symbol_len;
                                let p = self.pending.as_mut().expect("checked above");
                                p.need = full_need;
                                p.header = Some(header);
                                // loop again: may already have enough for full_need
                            }
                            None => {
                                self.advance_resume_from_past(start);
                                self.pending = None;
                            }
                        }
                    }
                    None => {
                        // Header decode failure: discard this candidate and resume
                        // search right after just the first symbol, not the whole
                        // buffered header window.
                        self.advance_resume_from_past(start);
                        self.pending = None;
                    }
                }
            } else {
                let start_rel = (start - self.ring_base) as usize;
                let slice: Vec<f32> = self
                    .ring
                    .iter()
                    .skip(start_rel)
                    .take(need)
                    .copied()
                    .collect();
                // COP-285: the frame was already synchronised once, by this
                // receiver's own detector, when the candidate was queued
                // (`Pending { start, cfo_hz }`). Decode its payload from that
                // anchor (`SyncHint`) instead of running a second full
                // preamble search over the same audio — which is what
                // `receive_with_metrics`'s fresh internal `SyncDetector`
                // would otherwise do. The trusted anchor is what that search
                // would itself find on this slice: the RX band-pass's group
                // delay (300, HF) in `receive_core`'s filtered coordinate
                // frame, and `SYNC_LEAD_MARGIN` (120, VHF) in the padded
                // frame `demodulate_frame_with_sync` builds — the slice
                // starts at the candidate's `frame_start`, which the
                // detector placed `TIMING_BACKOFF` before the preamble peak,
                // and the pad re-adds exactly that margin. (VHF measured
                // directly: the second search on the padded slice returns
                // 120, not `header_peek`'s 90 — that constant anchors a
                // whole `TIMING_BACKOFF` early, which plain-BPSK headers
                // absorb and high-order QAM payloads do not.) Measured on
                // noisy frames, the search this replaces lands within 1-2
                // samples and 0.2 Hz of that anchor (BENCHMARKS.md,
                // "COP-285"), which the equalizer absorbs; the before/after
                // decode-rate test `streamed_candidate_reuse_matches_full_search`
                // guards the link budget cost of that substitution.
                //
                // Two guards fall back to the full search (hint `None`): a
                // `frame_start` below `TIMING_BACKOFF` (the detector's
                // `saturating_sub` may have saturated, and `frame_start`
                // alone cannot say — see `SYNC_LEAD_MARGIN`'s doc), and a
                // slice too short for the trusted anchor's probe/header
                // region (the `data_start >= samples.len()` condition
                // `demodulate_frame_with_sync` would early-return on).
                let is_vhf = self.rx_group_delay == 0;
                let anchor = if is_vhf {
                    coppa_codec::ofdm::coppa_modem::SYNC_LEAD_MARGIN
                } else {
                    self.rx_group_delay
                };
                let pad = if is_vhf {
                    coppa_codec::ofdm::coppa_modem::SYNC_LEAD_MARGIN
                } else {
                    0
                };
                let anchor_has_room = anchor + 3 * self.symbol_len < slice.len() + pad;
                let can_reuse = start >= TIMING_BACKOFF && anchor_has_room;
                #[cfg(debug_assertions)]
                let can_reuse = can_reuse && !self.disable_candidate_reuse;
                let hint = can_reuse.then_some(SyncHint {
                    timing_offset: anchor,
                    cfo_hz,
                });
                // The `None` fallback is exactly the pre-COP-285 path: a
                // fresh full search inside `receive_with_metrics_detailed`.
                let decoded = match hint.as_ref() {
                    Some(hint) => self
                        .transceiver
                        .receive_with_metrics_detailed_hinted(&slice, Some(hint)),
                    None => self.transceiver.receive_with_metrics_detailed(&slice),
                };
                match decoded {
                    Ok((header, payload, snr_db, recommended_level, delay_spread_ms)) => {
                        out.push(DecodedFrame {
                            header,
                            payload,
                            snr_db,
                            recommended_level,
                            cfo_hz,
                            frame_start: start,
                            delay_spread_ms,
                        });
                    }
                    Err((e, snr_db)) => {
                        // COP-278: report every full-decode failure after a
                        // successful header peek, with its offset, kind and
                        // pre-FEC S/N. Separate from the COP-68/COP-168
                        // bookkeeping below, whose rules are unchanged.
                        if let Some(h) = self.pending.as_ref().and_then(|p| p.header.clone()) {
                            self.record_failed_frame(FailedFrame {
                                header: h,
                                frame_start: start,
                                kind: FrameFailureKind::from_receive_error(&e),
                                cfo_hz,
                                snr_db,
                            });
                        }
                        // Full frame demod/FEC failed; drop it and keep
                        // searching. COP-68: a POST-header failure (the
                        // header decoded, the payload did not) still proves
                        // someone is on frequency with a decodable preamble
                        // and header -- count it so the daemon can treat it
                        // as peer evidence. Pre-header failures
                        // (SyncFailed/HeaderCorrupt) prove nothing and are
                        // not counted.
                        if matches!(
                            e,
                            ReceiveError::LdpcNotConverged { .. } | ReceiveError::CrcMismatch
                        ) {
                            self.header_only_decodes += 1;
                            // COP-168: keep the header the peek decoded, so
                            // a windowed session can tell which frame failed.
                            if let Some(h) = self.pending.as_ref().and_then(|p| p.header.clone()) {
                                if self.failed_headers.len() >= MAX_FAILED_HEADERS {
                                    self.failed_headers.pop_front();
                                }
                                self.failed_headers.push_back(h);
                            }
                        }
                    }
                }
                // Sync anchors vary slightly with the preceding packet's tail.
                // Keep one symbol of overlap so a back-to-back preamble whose
                // anchor is earlier than this frame's does not get discarded.
                // This cannot revisit this frame's own preamble/header.
                self.resume_from = start + need.saturating_sub(self.symbol_len) as u64;
                self.pending = None;
            }
        }

        self.evict_ring();
        out
    }

    /// Advance `resume_from` to `start + symbol_len`, but never past an
    /// already-queued later candidate.
    ///
    /// This is the recovery step after a header-decode failure at `start`: the
    /// state machine deliberately resumes search right after just the failed
    /// candidate's first symbol, not the whole buffered header window (see the
    /// call sites' comments). But `self.candidates` can already contain a
    /// genuine, not-yet-tried candidate whose `frame_start` is very close to
    /// `start` — a spurious candidate near the tail of one frame and the real
    /// start of the next can land within a few samples of each other,
    /// depending on inter-frame gap length and content. An unclamped skip can
    /// overshoot that real candidate's `frame_start`, and the very next loop
    /// iteration's staleness filter (`candidates.front() < resume_from`) would
    /// then discard it — silently losing a real frame (the confirmed root
    /// cause of a previously-reported spurious-second-decode bug affecting
    /// VHF speed levels 5 and 7 at specific inter-frame gap lengths). Clamping
    /// the skip to stop at, not past, the next queued candidate closes that
    /// gap without weakening the skip for the common case where no such
    /// candidate is waiting.
    fn advance_resume_from_past(&mut self, start: u64) {
        let proposed = start + self.symbol_len as u64;
        self.resume_from = match self.candidates.front() {
            Some(c) if c.frame_start > start => proposed.min(c.frame_start),
            _ => proposed,
        };
    }

    /// Demodulate just the header of the candidate starting at `start`.
    ///
    /// Unlike the full-frame `receive_with_metrics` path, [`CoppaTransceiver::
    /// demodulate_header`] takes an explicit `data_start` rather than finding its
    /// own timing via a fresh `SyncDetector::detect_all` — so unlike that path,
    /// this DOES need `data_start` to be exactly right. `start` itself is already
    /// correctly located in the RAW domain (that's what `SyncDetector` — also fed
    /// raw samples — determined, and its own tests confirm this works directly on
    /// unfiltered signals: `detector_prefers_strongest_path_at_realistic_hf_delay`
    /// and `detector_falls_back_to_first_path_beyond_half_cp` (in
    /// `coppa-codec/src/ofdm/sync_detector.rs`) both compute their expected
    /// position from `tx_bpf_group_delay` alone, no RX filter involved).
    /// But `demodulate_header` (like `receive`) runs its OWN one-shot RX-bandpass
    /// filter over whatever slice it's given, which — being a linear-phase FIR —
    /// delays the correctly-filtered content within ITS OWN output by exactly its
    /// group delay (300 samples for the 601-tap HF filter; 0 for VHF, no RX
    /// filter). So relative to a slice starting exactly at `start` (no extra
    /// leading margin needed or wanted — an earlier version of this code added an
    /// arbitrary large margin here, which overshot `data_start` by nearly 2
    /// symbols and broke every header decode; see the Task 7 report for the
    /// measured before/after), the header begins not at `3 * symbol_len` but at
    /// `rx_group_delay + 3 * symbol_len`.
    /// `cfo_hz` is the sync candidate's own two-stage Moose CFO estimate
    /// (`Pending::cfo_hz`, carried through from `SyncCandidate::cfo_hz`) —
    /// see below for why this slice needs its own CFO correction, separate
    /// from the full-frame path's.
    ///
    /// Review finding: this used to demodulate the raw (CFO-uncorrected)
    /// slice directly. `CoppaModem::demodulate_frame_impl` (the batch/
    /// full-search path `receive_with_metrics` below ultimately reaches)
    /// removes the candidate's estimated CFO from the whole buffer BEFORE
    /// calling `demodulate_header` -- residual CFO de-rotates every
    /// subcarrier and can break the header's hard-decision BPSK demod
    /// outright. Without the same correction here, `header_peek` silently
    /// discarded every candidate with a non-negligible CFO -- not just an
    /// intentionally-injected one (e.g. the golden vectors' `ssbcfo` channel,
    /// 15 Hz) but also a merely noise-induced nonzero sync CFO estimate at
    /// moderate SNR (e.g. the `awgn12` golden vectors, no injected CFO at
    /// all) -- even though the full-frame path (reached only if this peek
    /// succeeds) re-derives its own timing/CFO independently on the extended
    /// slice and would have handled it fine. Confirmed via
    /// `crates/coppa-cli/tests/rx_golden.rs`: those vectors decoded via the
    /// batch `CoppaTransceiver::receive` API (no `header_peek` in that path)
    /// but produced zero frames via `StreamingReceiver::push_samples` before
    /// this fix, despite `push_samples` being handed the exact same samples.
    /// `remove_cfo`'s correction is local to whatever slice it's given (a
    /// pure per-sample de-rotation from that slice's own index 0, not tied
    /// to absolute time) -- the same 0.5 Hz noise-floor gate
    /// `demodulate_frame_impl` uses avoids a needless pass when the estimate
    /// is negligible.
    ///
    /// # `SYNC_LEAD_MARGIN`/`HEADER_PEEK_ANCHOR_MARGIN` padding (confirmed VHF
    /// `TIMING_BACKOFF` bug fix, see
    /// `docs/analysis/2026-08-01-vhf-timing-backoff-fix-report.md`)
    ///
    /// For a profile with no TX bandpass filter (VHF, i.e. `self.rx_group_delay
    /// == 0` -- see that field's doc) ONLY: `demodulate_header` ->
    /// `demodulate_header_llrs` -> `probe_calibration` reads
    /// `CoppaModem::calibrated_bias`, which (post-fix, VHF only) is measured
    /// assuming at least `coppa_codec::ofdm::coppa_modem::SYNC_LEAD_MARGIN`
    /// samples of leading margin before the true preamble -- see
    /// `measure_bulk_bias`'s doc. `demodulate_frame_impl` (the full-frame path)
    /// guarantees that itself by padding its own incoming buffer (same VHF-only
    /// gate) before running a FRESH sync detection pass, which self-corrects the
    /// anchor regardless of how much margin was already there. This peek
    /// deliberately has no such fresh detection step (`start` already comes from
    /// the caller's own persistent, session-wide `SyncDetector`, and re-running
    /// full detection here would defeat the point of a cheap "peek" -- see this
    /// method's doc above), so for VHF it must instead reconstruct the SAME
    /// anchor `demodulate_frame_impl` would have found, using
    /// `HEADER_PEEK_ANCHOR_MARGIN` (`SYNC_LEAD_MARGIN - TIMING_BACKOFF`, see its
    /// doc for the full derivation and the confirmed-safe-in-practice caveat
    /// about `start` itself possibly already being partially backed off).
    /// Skipping this desyncs this peek's header decode from `calibrated_bias`'s
    /// real reference frame for VHF -- confirmed the hard way: an earlier
    /// version of this fix used `SYNC_LEAD_MARGIN` directly (no `-
    /// TIMING_BACKOFF` term) here, which passed every test in
    /// `coppa-codec`/`coppa-protocol` but broke every VHF golden vector in
    /// `crates/coppa-cli/tests/rx_golden.rs`. This is NOT the same historical
    /// mistake this doc's earlier paragraph warns about (adding an arbitrary
    /// margin here once broke header decode) -- that margin was never reflected
    /// into `data_start`; this one is, by construction, always exactly
    /// `HEADER_PEEK_ANCHOR_MARGIN`.
    ///
    /// HF profiles (`rx_group_delay > 0`) apply NEITHER padding here, matching
    /// `measure_bulk_bias`/`demodulate_frame_impl`'s own VHF-only gating on the
    /// codec side: their own RX bandpass filter's group delay already keeps
    /// everything comfortably clear of `TIMING_BACKOFF`'s saturation with zero
    /// padding, and applying it anyway was measured to cause a real regression
    /// (a marginal Watterson-Poor golden vector) -- see
    /// `CoppaModem::demodulate_frame_impl`'s "0." step doc for the specifics.
    fn header_peek(&self, start: u64, cfo_hz: f32) -> Option<CoppaHeader> {
        use coppa_codec::ofdm::coppa_modem::{HEADER_PEEK_ANCHOR_MARGIN, SYNC_LEAD_MARGIN};

        let need = self.pending.as_ref()?.need;
        let start_rel = (start - self.ring_base) as usize;
        let is_vhf = self.rx_group_delay == 0;
        let lead_pad = if is_vhf { SYNC_LEAD_MARGIN } else { 0 };
        let mut slice: Vec<f32> = Vec::with_capacity(lead_pad + need);
        slice.resize(lead_pad, 0.0);
        slice.extend(self.ring.iter().skip(start_rel).take(need).copied());

        let corrected;
        let slice: &[f32] = if cfo_hz.abs() > 0.5 {
            let sample_rate = self.transceiver.profile().sample_rate as f32;
            corrected = coppa_codec::ofdm::sync::remove_cfo(&slice, cfo_hz, sample_rate);
            &corrected
        } else {
            &slice
        };

        let anchor_margin = if is_vhf { HEADER_PEEK_ANCHOR_MARGIN } else { 0 };
        let data_start = anchor_margin + self.rx_group_delay + 3 * self.symbol_len;
        self.transceiver.demodulate_header(slice, data_start)
    }

    /// Evict ring samples no longer needed: from `pending.start` while accumulating,
    /// or, while searching, bounded by `max_frame_samples` of trailing history so an
    /// indefinitely noise-only stream doesn't grow the ring without bound (a
    /// candidate the `SyncDetector` confirms lags `total_pushed` by far less than a
    /// full frame length, so this bound never evicts data a real candidate needs).
    fn evict_ring(&mut self) {
        let keep_from = match &self.pending {
            Some(p) => p.start,
            None => self.resume_from.max(
                self.total_pushed
                    .saturating_sub(self.max_frame_samples as u64),
            ),
        };
        while self.ring_base < keep_from && !self.ring.is_empty() {
            self.ring.pop_front();
            self.ring_base += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modem::speed_levels::max_multi_payload_for_level;
    use coppa_codec::ofdm::frame::CoppaFrameType;

    fn header(speed_level: u8, payload_len: u16) -> CoppaHeader {
        CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level,
            seq_num: 0,
            payload_len,
            codewords: 1,
        }
    }

    fn make_frame(tx: &CoppaTransceiver, speed_level: u8, payload: &[u8]) -> Vec<f32> {
        let h = header(speed_level, payload.len() as u16);
        tx.transmit(&h, payload)
            .expect("payload within this test's speed level capacity")
    }

    /// COP-69 Phase 1 multi-codeword rig: a full-budget frame at
    /// (`speed_level`, `codewords`), same shape the batch-path multi-codeword
    /// tests in `transceiver.rs` build.
    fn make_multi_frame(
        tx: &CoppaTransceiver,
        speed_level: u8,
        payload: &[u8],
        codewords: u8,
    ) -> Vec<f32> {
        let mut h = header(speed_level, payload.len() as u16);
        h.codewords = codewords;
        tx.transmit(&h, payload)
            .expect("payload within this test's multi-codeword capacity")
    }

    /// A full-budget payload for (`speed_level`, `codewords`) with non-trivial
    /// content (not all-zero, not repeating single bytes).
    fn multi_payload(level: u8, codewords: u8) -> Vec<u8> {
        let max = max_multi_payload_for_level(level, codewords).expect("level on the ladder");
        (0..max).map(|i| (i % 251) as u8).collect()
    }

    /// Feed chunk sizes cycling through this list, regardless of how evenly they
    /// divide the total length.
    fn push_in_chunks(
        rx: &mut StreamingReceiver,
        samples: &[f32],
        chunk_sizes: &[usize],
    ) -> Vec<DecodedFrame> {
        let mut out = Vec::new();
        let mut i = 0;
        let mut chunk_idx = 0;
        while i < samples.len() {
            let want = chunk_sizes[chunk_idx % chunk_sizes.len()];
            chunk_idx += 1;
            let end = (i + want).min(samples.len());
            out.extend(rx.push_samples(&samples[i..end]));
            i = end;
        }
        out
    }

    #[test]
    fn streaming_harq_evict_clears_only_the_requested_key() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let mut rx = StreamingReceiver::new(profile.clone(), 1);
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_syms = header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(profile.data_carriers);
        for seq in [0x10, 0x11] {
            let mut h = header(5, 40);
            h.seq_num = seq;
            let mut frame = tx.transmit(&h, &[0x77; 40]).unwrap();
            frame[(3 + header_syms) * symbol_len..].fill(0.0);
            // Insert through the same receiver-owned transceiver used by streaming.
            assert!(rx.transceiver.receive(&frame).is_err());
        }
        assert_eq!(rx.harq_buffer_count(), 2);
        rx.harq_evict(0x10);
        assert_eq!(rx.harq_buffer_count(), 1);
        rx.harq_evict(0x10);
        assert_eq!(rx.harq_buffer_count(), 1);
        rx.harq_evict(0x11);
        assert_eq!(rx.harq_buffer_count(), 0);
    }

    #[test]
    fn streaming_decodes_frames_fed_in_odd_chunks() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload1 = b"Hello streaming frame one!".to_vec();
        let payload2 = b"And a second frame follows.".to_vec();
        let frame1 = make_frame(&tx, 2, &payload1);
        let frame2 = make_frame(&tx, 2, &payload2);

        let symbol_len_lead = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        // Leading silence: the SyncDetector's Schmidl-Cox metric needs a clean
        // baseline in its bootstrap window (2*symbol_len) before the preamble
        // arrives, or the very first window (straddling silence+preamble) can
        // mis-time the plateau — see `sync_detector` module's own tests, which
        // all lead with >= 4*symbol_len of silence/gap before the first frame.
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len_lead));
        let frame1_start = stream.len() as u64;
        stream.extend_from_slice(&frame1);
        // 5000 samples of noise between the two frames.
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(11);
        stream.extend((0..5000).map(|_| rng.random_range(-0.01f32..0.01f32)));
        let frame2_start = stream.len() as u64;
        stream.extend_from_slice(&frame2);
        // Trailing noise so the second frame's tail isn't the very end of input.
        stream.extend((0..2000).map(|_| rng.random_range(-0.01f32..0.01f32)));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &stream, &[1, 7, 64, 480, 4096]);

        assert_eq!(
            decoded.len(),
            2,
            "expected exactly two decoded frames, got {}",
            decoded.len()
        );
        assert_eq!(decoded[0].payload[..payload1.len()], payload1[..]);
        assert_eq!(decoded[1].payload[..payload2.len()], payload2[..]);

        // frame_start should be close to the true preamble position (within one
        // symbol length: the candidate's own timing backoff/first-path refinement
        // introduces a small, already-tested offset — see `sync_detector` tests).
        let symbol_len =
            CoppaProfile::hf_standard().fft_size + CoppaProfile::hf_standard().cp_samples;
        assert!(
            (decoded[0].frame_start as i64 - frame1_start as i64).unsigned_abs()
                < symbol_len as u64,
            "frame1_start {} should be near {frame1_start}",
            decoded[0].frame_start
        );
        assert!(
            (decoded[1].frame_start as i64 - frame2_start as i64).unsigned_abs()
                < symbol_len as u64,
            "frame2_start {} should be near {frame2_start}",
            decoded[1].frame_start
        );
    }

    /// Regression test for the `header_peek` CFO fix (Phase 4 Task 4 review
    /// finding, see `header_peek`'s doc): a frame with a real injected CFO
    /// must still decode via the streaming path, not just the batch
    /// `CoppaTransceiver::receive` API. Before the fix, `header_peek` never
    /// applied the sync candidate's own CFO estimate before demodulating the
    /// header, so ANY candidate with a non-negligible CFO was silently
    /// discarded (header decode "failure") even though the full-frame path
    /// (reached only if the header peek succeeds) re-derives its own
    /// timing/CFO independently and would have decoded it fine.
    #[test]
    fn streaming_decodes_distant_cfo_offsets() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = vec![0xA7; 100];
        let frame = make_frame(&tx, 2, &payload);
        for off in [-150.0, 150.0] {
            let shifted = coppa_channel::frequency_shift(&frame, off, 48_000.0);
            let noisy = coppa_channel::awgn_seeded(&shifted, 12.0, 0xBEEF);
            let mut stream = vec![0.0; 4 * (profile.fft_size + profile.cp_samples)];
            stream.extend(noisy);
            stream.extend(vec![0.0; 4 * (profile.fft_size + profile.cp_samples)]);
            let mut rx = StreamingReceiver::new(profile.clone(), 1);
            let decoded = rx.push_samples(&stream);
            assert_eq!(decoded.len(), 1, "CFO {off}: no decoded frame");
            assert_eq!(&decoded[0].payload[..payload.len()], &payload);
        }
    }

    /// COP-295 AC4: one streaming receiver that has already been fed 2^30
    /// samples (6.2 h of 48 kHz audio) decodes frames at large carrier
    /// offsets as a fresh one does. Before COP-295 the sync confirm computed
    /// its derotation phase in `f32` from the absolute sample index, so by
    /// this uptime it lost the +150 Hz and -150 Hz frames. Real pushes, no
    /// counter hook.
    #[test]
    #[ignore = "pushes 2^30 samples (6.2 h of 48 kHz audio), about 30 s: cargo test -p coppa-protocol --lib long_running_receiver -- --ignored"]
    fn long_running_receiver_decodes_distant_offsets_after_2_pow_30_samples() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let mut rx = StreamingReceiver::new(profile.clone(), 1);

        let silence = vec![0.0f32; 48_000];
        let mut pushed = 0u64;
        while pushed < 1u64 << 30 {
            let n = ((1u64 << 30) - pushed).min(silence.len() as u64) as usize;
            let decoded = rx.push_samples(&silence[..n]);
            assert!(
                decoded.is_empty(),
                "frame decoded from silence at {pushed}: {decoded:?}"
            );
            pushed += n as u64;
        }

        let gap = 4 * (profile.fft_size + profile.cp_samples);
        let offsets: [(u8, f32); 3] = [(0, 150.0), (1, -150.0), (2, 30.0)];
        let mut stream = Vec::new();
        for (k, off) in offsets {
            stream.extend(std::iter::repeat_n(0.0f32, gap));
            let frame = make_frame(&tx, 2, &[0xA0 + k; 100]);
            let shifted = coppa_channel::frequency_shift(&frame, off, 48_000.0);
            stream.extend(coppa_channel::awgn_seeded(&shifted, 20.0, 0xBEEF));
        }
        stream.extend(std::iter::repeat_n(0.0f32, gap));

        let mut decoded = Vec::new();
        for chunk in stream.chunks(4800) {
            decoded.extend(rx.push_samples(chunk));
        }
        let counts: Vec<(f32, usize)> = offsets
            .iter()
            .map(|&(k, off)| {
                let payload = [0xA0 + k; 100];
                let n = decoded
                    .iter()
                    .filter(|f| f.payload.len() >= payload.len() && f.payload[..100] == payload)
                    .count();
                (off, n)
            })
            .collect();
        assert!(
            counts.iter().all(|&(_, n)| n == 1),
            "decodes per offset after 2^30 samples (want 1 each): {counts:?}; {} frames decoded",
            decoded.len()
        );
    }

    #[test]
    fn streaming_decodes_a_frame_with_injected_cfo() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = b"CFO-affected streaming frame".to_vec();
        let frame = make_frame(&tx, 2, &payload);

        // Inject +15 Hz (matches testdata/golden/*_ssbcfo.wav's injected offset)
        // by removing -15 Hz, the same trick `sync.rs`'s own
        // `estimate_cfo_recovers_injected_offset` test uses.
        let cfo_frame =
            coppa_codec::ofdm::sync::remove_cfo(&frame, -15.0, profile.sample_rate as f32);

        let symbol_len_lead = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len_lead));
        stream.extend_from_slice(&cfo_frame);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len_lead));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = rx.push_samples(&stream);

        assert_eq!(
            decoded.len(),
            1,
            "expected exactly one decoded frame despite the injected +15 Hz CFO"
        );
        assert_eq!(decoded[0].payload[..payload.len()], payload[..]);
    }

    #[test]
    fn streaming_memory_is_bounded() {
        let profile = CoppaProfile::hf_standard();
        let max_frame = StreamingReceiver::max_frame_samples(&profile);
        let mut rx = StreamingReceiver::new(profile.clone(), 1);

        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(99);

        let sr = profile.sample_rate as usize;
        let total = 60 * sr; // 60 s of pure noise
        let chunk = 4096usize;
        let mut pushed = 0usize;
        while pushed < total {
            let n = chunk.min(total - pushed);
            let samples: Vec<f32> = (0..n)
                .map(|_| rng.random_range(-0.05f32..0.05f32))
                .collect();
            let frames = rx.push_samples(&samples);
            assert!(
                frames.is_empty(),
                "pure noise must not produce any decoded frames"
            );
            assert!(
                rx.len() <= 2 * max_frame,
                "ring len {} exceeded 2*max_frame_samples ({})",
                rx.len(),
                2 * max_frame
            );
            pushed += n;
        }
    }

    /// COP-68: the header-only decode counter moves only for post-header
    /// failures. A frame whose sample region after the protected header is
    /// destroyed (header is Golay-protected and intact, LDPC sees silence)
    /// increments it by exactly 1; a clean frame and pure noise (sync
    /// failures) leave it unchanged.
    #[test]
    fn header_only_decodes_counts_post_header_failures_only() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = b"tail-corrupted frame payload".to_vec();
        let mut corrupted = make_frame(&tx, 2, &payload);

        // Destroy everything after the protected header region: the preamble
        // and header stay decodable, the payload LDPC sees silence. This is
        // the deterministic on-air shape of the level>=3 Watterson regime
        // the daemon's fade-hold keys on (research §4).
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_syms = header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(profile.data_carriers);
        let header_end = (3 + header_syms) * symbol_len;
        let cut = header_end.min(corrupted.len());
        for s in corrupted.iter_mut().skip(cut) {
            *s = 0.0;
        }

        let mut stream = Vec::new();
        // Leading silence — see the comment in `streaming_decodes_frames_fed_in_odd_chunks`.
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream.extend_from_slice(&corrupted);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile.clone(), 1);
        let before = rx.header_only_decodes();
        let decoded = rx.push_samples(&stream);
        assert!(decoded.is_empty(), "the corrupted frame must not decode");
        assert_eq!(
            rx.header_only_decodes(),
            before + 1,
            "a header-decodes/payload-fails candidate must count exactly once"
        );

        // A clean frame of the same payload decodes and does not bump it.
        let clean = make_frame(&tx, 2, &payload);
        let mut stream2 = Vec::new();
        stream2.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream2.extend_from_slice(&clean);
        stream2.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        let frames = rx.push_samples(&stream2);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload[..payload.len()], payload[..]);
        assert_eq!(
            rx.header_only_decodes(),
            before + 1,
            "a fully decoded frame must not count as header-only"
        );

        // Pure noise (sync failures, maybe header decode failures) never
        // touches the counter: neither kind is post-header evidence.
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(11);
        let noise: Vec<f32> = (0..profile.sample_rate as usize)
            .map(|_| rng.random_range(-0.05f32..0.05f32))
            .collect();
        let frames = rx.push_samples(&noise);
        assert!(frames.is_empty());
        assert_eq!(
            rx.header_only_decodes(),
            before + 1,
            "pre-header failures must not count as evidence"
        );
    }

    /// COP-168: a frame whose header decodes and whose payload fails is
    /// reported once by `take_failed_headers`, with its `seq_num`, level and
    /// codeword count; the backlog is capped at `MAX_FAILED_HEADERS`.
    #[test]
    fn failed_payload_headers_are_reported_once() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_syms = header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(profile.data_carriers);
        let header_end = (3 + header_syms) * symbol_len;

        let payload = b"failed-header report".to_vec();
        let mut header = header(2, payload.len() as u16);
        header.fec_type = 1;
        header.seq_num = 0x2B;
        let mut corrupted = tx.transmit(&header, &payload).unwrap();
        let cut = header_end.min(corrupted.len());
        for s in corrupted.iter_mut().skip(cut) {
            *s = 0.0;
        }
        let mut stream = vec![0.0f32; 4 * symbol_len];
        stream.extend_from_slice(&corrupted);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile.clone(), 1);
        assert!(rx.take_failed_headers().is_empty());
        assert!(rx.push_samples(&stream).is_empty());
        let failed = rx.take_failed_headers();
        assert_eq!(failed.len(), 1, "one failed frame, one header");
        assert_eq!(failed[0].seq_num, 0x2B);
        assert_eq!(failed[0].speed_level, 2);
        assert_eq!(failed[0].codewords, 1);
        assert_eq!(failed[0].fec_type & 0x03, 1);
        assert!(
            rx.take_failed_headers().is_empty(),
            "drained by the first call"
        );

        // The backlog never exceeds MAX_FAILED_HEADERS; the newest survive.
        for i in 0..(MAX_FAILED_HEADERS + 2) {
            rx.failed_headers.push_back(CoppaHeader {
                seq_num: i as u8,
                ..header.clone()
            });
            if rx.failed_headers.len() > MAX_FAILED_HEADERS {
                rx.failed_headers.pop_front();
            }
        }
        assert!(rx.push_samples(&stream).is_empty());
        let failed = rx.take_failed_headers();
        assert_eq!(failed.len(), MAX_FAILED_HEADERS);
        assert_eq!(failed.last().map(|h| h.seq_num), Some(0x2B));
    }

    /// COP-278 fixture: a level-1, 39-byte HF-standard frame behind 4,800
    /// zero samples, optionally with its last 70 percent zeroed (the header
    /// survives, the payload does not), then 13,000 zeros.
    fn failed_frame_fixture(damaged: bool) -> Vec<f32> {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile, 1);
        let payload: Vec<u8> = (0..39u8)
            .map(|i| i.wrapping_mul(7).wrapping_add(3))
            .collect();
        let mut frame = make_frame(&tx, 1, &payload);
        if damaged {
            let keep = frame.len() * 3 / 10;
            frame[keep..].fill(0.0);
        }
        let mut stream = vec![0.0f32; 4_800];
        stream.extend_from_slice(&frame);
        stream.extend(std::iter::repeat_n(0.0f32, 13_000));
        stream
    }

    /// COP-278 (AC3, AC16): a frame whose header decodes and whose payload
    /// fails is reported once, at the offset an undamaged copy decodes at,
    /// with a post-header kind, a finite pre-FEC S/N and its header.
    #[test]
    fn failed_frames_report_offset_kind_and_snr() {
        let profile = CoppaProfile::hf_standard();

        let mut reference = StreamingReceiver::new(profile.clone(), 1);
        let clean = push_in_chunks(&mut reference, &failed_frame_fixture(false), &[960]);
        assert_eq!(clean.len(), 1, "the undamaged frame decodes");
        let expected_start = clean[0].frame_start;

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &failed_frame_fixture(true), &[960]);
        assert!(decoded.is_empty(), "the damaged frame must not decode");
        let failed = rx.take_failed_frames();
        assert_eq!(failed.len(), 1, "one failed frame: {failed:?}");
        let f = &failed[0];
        assert_eq!(f.frame_start, expected_start);
        assert!(
            matches!(
                f.kind,
                FrameFailureKind::LdpcNotConverged | FrameFailureKind::CrcMismatch
            ),
            "post-header kind, got {:?}",
            f.kind
        );
        assert!(
            f.snr_db.is_some_and(f32::is_finite),
            "finite pre-FEC S/N, got {:?}",
            f.snr_db
        );
        assert_eq!(f.header.speed_level, 1);
        assert_eq!(f.header.payload_len, 39);
        assert!(f.cfo_hz.is_finite());
        assert!(
            rx.take_failed_frames().is_empty(),
            "drained by the first call"
        );
    }

    /// COP-278 (AC16): a frame that decodes leaves nothing in the
    /// failed-frame queue.
    #[test]
    fn a_decoded_frame_leaves_no_failed_frame() {
        let mut rx = StreamingReceiver::new(CoppaProfile::hf_standard(), 1);
        let frames = push_in_chunks(&mut rx, &failed_frame_fixture(false), &[960]);
        assert_eq!(frames.len(), 1);
        assert!(rx.take_failed_frames().is_empty());
    }

    /// COP-278 (AC16): the queue keeps the newest `MAX_FAILED_FRAMES`
    /// entries, oldest first.
    #[test]
    fn failed_frames_keep_the_newest_max_failed_frames() {
        let mut rx = StreamingReceiver::new(CoppaProfile::hf_standard(), 1);
        let total = MAX_FAILED_FRAMES + 2;
        for i in 0..total {
            rx.record_failed_frame(FailedFrame {
                header: header(1, 39),
                frame_start: i as u64,
                kind: FrameFailureKind::CrcMismatch,
                cfo_hz: 0.0,
                snr_db: Some(3.0),
            });
        }
        let failed = rx.take_failed_frames();
        assert_eq!(failed.len(), MAX_FAILED_FRAMES);
        let starts: Vec<u64> = failed.iter().map(|f| f.frame_start).collect();
        let expected: Vec<u64> = (2..total as u64).collect();
        assert_eq!(starts, expected, "the newest survive, oldest first");
    }

    /// COP-278 (AC16): `samples_pushed` counts every pushed sample,
    /// including an empty push as zero.
    #[test]
    fn samples_pushed_counts_every_pushed_sample() {
        let mut rx = StreamingReceiver::new(CoppaProfile::hf_standard(), 1);
        assert_eq!(rx.samples_pushed(), 0);
        for n in [960usize, 1, 4_096, 0] {
            rx.push_samples(&vec![0.0f32; n]);
        }
        assert_eq!(rx.samples_pushed(), 5_057);
    }

    /// COP-278: the stable log names of every failure kind.
    #[test]
    fn frame_failure_kind_names_are_stable() {
        assert_eq!(FrameFailureKind::SyncFailed.as_str(), "sync_failed");
        assert_eq!(FrameFailureKind::HeaderCorrupt.as_str(), "header_corrupt");
        assert_eq!(
            FrameFailureKind::LdpcNotConverged.as_str(),
            "ldpc_not_converged"
        );
        assert_eq!(FrameFailureKind::CrcMismatch.as_str(), "crc_mismatch");
    }

    #[test]
    fn header_failure_resumes_search_promptly() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload2 = b"Second frame after a corrupt header.".to_vec();
        let mut frame1 = make_frame(&tx, 2, b"first frame, header will be trashed");
        let frame2 = make_frame(&tx, 2, &payload2);

        // Badly corrupt frame1's header region (well beyond Golay(24,12)'s 3-error
        // correction budget per word) so `demodulate_header` reliably fails.
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_start = 3 * symbol_len;
        for i in 0..(6 * symbol_len).min(frame1.len().saturating_sub(header_start)) {
            frame1[header_start + i] = if i % 2 == 0 { 0.9 } else { -0.9 };
        }

        let mut stream = Vec::new();
        // Leading silence — see the comment in `streaming_decodes_frames_fed_in_odd_chunks`.
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream.extend_from_slice(&frame1);
        // 0.5 s gap before the second, clean frame.
        let gap = profile.sample_rate as usize / 2;
        stream.extend(std::iter::repeat_n(0.0f32, gap));
        stream.extend_from_slice(&frame2);
        stream.extend(std::iter::repeat_n(
            0.0f32,
            4 * (profile.fft_size + profile.cp_samples),
        ));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &stream, &[512]);

        assert_eq!(
            decoded.len(),
            1,
            "only the second (clean) frame should decode, got {} frames",
            decoded.len()
        );
        assert_eq!(decoded[0].payload[..payload2.len()], payload2[..]);
    }

    // ---- COP-69 Phase 1: the streaming path learns `header.codewords` ----
    //
    // Before the fix, `full_need` computed the payload region for exactly one
    // codeword, so an N-codeword frame was "completed" after 1/N of its samples
    // and every multi-codeword frame failed decode — while the batch
    // `CoppaTransceiver::receive` path decoded the same audio perfectly
    // (research probe `crates/coppa-engine/examples/cop69_probe.rs`, part C:
    // 0 of 1 decoded). The ring bound had the same blind spot: it maximized
    // over single-codeword frames only.

    /// An 8-codeword level-8 HF frame (the ticket's 64-QAM case: 8 x 158 = 1264
    /// B) decodes through the streaming path in a single `push_samples` call.
    ///
    /// `CoppaProfile::hf_standard()` is pinned explicitly: `EngineConfig::
    /// default()` is `LevelDerived` and resolves level 8 to `vhf_wide`, which
    /// cost the research phase one false reading.
    #[test]
    fn streaming_decodes_eight_codeword_frame_hf_level8() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = multi_payload(8, 8);
        let frame = make_multi_frame(&tx, 8, &payload, 8);

        let symbol_len = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        // 8+ symbols of leading silence (see the bootstrap note in
        // `streaming_decodes_frames_fed_in_odd_chunks`).
        stream.extend(std::iter::repeat_n(0.0f32, 8 * symbol_len));
        stream.extend_from_slice(&frame);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = rx.push_samples(&stream);

        assert_eq!(
            decoded.len(),
            1,
            "the 8-codeword frame must decode through the streaming path"
        );
        assert_eq!(decoded[0].header.codewords, 8);
        assert_eq!(decoded[0].payload[..payload.len()], payload[..]);
    }

    /// The same 8-codeword frame fed in 4800-sample pushes across many calls —
    /// the daemon's real feed pattern (`handle_audio_in`'s ring-sized reads).
    #[test]
    fn streaming_decodes_multi_codeword_fed_in_small_chunks() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = multi_payload(8, 8);
        let frame = make_multi_frame(&tx, 8, &payload, 8);

        let symbol_len = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream.extend_from_slice(&frame);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &stream, &[4800]);

        assert_eq!(
            decoded.len(),
            1,
            "the 8-codeword frame must decode when fed in 4800-sample chunks"
        );
        assert_eq!(decoded[0].header.codewords, 8);
        assert_eq!(decoded[0].payload[..payload.len()], payload[..]);
    }

    /// COP-389: `in_progress` reports a candidate whose header has decoded
    /// while its payload is still arriving, with the time left before the
    /// frame finishes, and nothing before the header decodes or after the
    /// frame completes. A caller holding its transmissions off the channel
    /// (the daemon's R1 peer-data hold) relies on exactly that.
    #[test]
    fn in_progress_reports_the_frame_still_arriving() {
        let profile = CoppaProfile::hf_standard();
        let sample_rate = profile.sample_rate as f64;
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = multi_payload(2, 4);
        let frame = make_multi_frame(&tx, 2, &payload, 4);

        let symbol_len = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        let frame_start = stream.len() as u64;
        stream.extend_from_slice(&frame);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile, 1);
        let chunk = 2_000;
        let mut decoded = Vec::new();
        let mut observations = Vec::new();
        for chunk_samples in stream.chunks(chunk) {
            decoded.extend(rx.push_samples(chunk_samples));
            let at = rx.samples_pushed();
            observations.push((at, rx.in_progress()));
        }

        assert_eq!(decoded.len(), 1, "the frame must still decode");
        assert_eq!(decoded[0].header.codewords, 4);
        assert!(
            observations
                .first()
                .is_some_and(|(_, in_progress)| in_progress.is_none()),
            "nothing is in progress before the preamble arrives"
        );
        assert!(
            observations
                .last()
                .is_some_and(|(_, in_progress)| in_progress.is_none()),
            "nothing is in progress after the frame completed"
        );
        let seen: Vec<(u64, InProgressFrame)> = observations
            .into_iter()
            .filter_map(|(at, p)| p.map(|p| (at, p)))
            .collect();
        assert!(!seen.is_empty(), "the frame was mid-reception at some push");
        for (at, in_progress) in &seen {
            assert!(
                (in_progress.start as i64 - frame_start as i64).unsigned_abs() < symbol_len as u64,
                "at {at}: start {:?} should be near {frame_start}",
                in_progress.start
            );
            // The remaining time covers exactly the samples not yet pushed.
            let not_pushed = (frame_start + frame.len() as u64).saturating_sub(*at);
            let expected = Duration::from_secs_f64(not_pushed as f64 / sample_rate);
            let drift = in_progress.remaining.abs_diff(expected);
            assert!(
                drift <= Duration::from_millis(500),
                "at {at}: remaining {:?} should track the {expected:?} of samples not yet pushed",
                in_progress.remaining
            );
        }
        // The requirement is final once the header has decoded, so the
        // remaining time only shrinks as audio advances.
        for pair in seen.windows(2) {
            assert!(
                pair[0].1.remaining >= pair[1].1.remaining,
                "remaining must not grow while the same frame arrives: {} ms then {} ms",
                pair[0].1.remaining.as_millis(),
                pair[1].1.remaining.as_millis()
            );
        }
        assert!(
            seen.iter()
                .any(|(_, p)| p.remaining > Duration::from_millis(500)),
            "a 4-codeword frame is in progress for a meaningfully long time"
        );
    }

    /// An 8-codeword frame followed by a 1-codeword frame: both decode, and
    /// the second frame's candidate survives the first frame's much longer
    /// accumulation (the staleness filter and `resume_from` advance must not
    /// eat it, and the first frame's `need` must not swallow it).
    #[test]
    fn streaming_multi_codeword_back_to_back_frames() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload8 = multi_payload(8, 8);
        let payload1 = b"single follows the big frame".to_vec();
        let frame8 = make_multi_frame(&tx, 8, &payload8, 8);
        let frame1 = make_frame(&tx, 8, &payload1);

        let symbol_len = profile.fft_size + profile.cp_samples;
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream.extend_from_slice(&frame8);
        // ~4 symbols of silence between the two frames.
        stream.extend(std::iter::repeat_n(0.0f32, 5000));
        stream.extend_from_slice(&frame1);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &stream, &[4800]);

        assert_eq!(
            decoded.len(),
            2,
            "both the 8-codeword and the 1-codeword frame must decode, got {}",
            decoded.len()
        );
        assert_eq!(decoded[0].header.codewords, 8);
        assert_eq!(decoded[1].header.codewords, 1);
        assert_eq!(decoded[0].payload[..payload8.len()], payload8[..]);
        assert_eq!(decoded[1].payload[..payload1.len()], payload1[..]);
    }

    /// The ring bound must cover the longest frame the ladder can now produce:
    /// an 8-codeword BPSK frame (361 symbols on `hf_standard`). Before COP-69
    /// the bound was the single-codeword maximum (65,520 samples) — under a
    /// third of that frame's 454,860 samples.
    #[test]
    fn max_frame_samples_covers_eight_codeword_bpsk() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = multi_payload(2, 8); // level 2 = BPSK, the longest frames
        let frame = make_multi_frame(&tx, 2, &payload, 8);

        let max = StreamingReceiver::max_frame_samples(&profile);
        assert!(
            max >= frame.len(),
            "max_frame_samples ({max}) must cover an 8-codeword BPSK frame ({})",
            frame.len()
        );
    }

    /// Trailing garbage after a long frame must neither evict nor corrupt the
    /// pending frame: the ring policy was written for <= 52-symbol frames, and
    /// a 66-symbol frame accumulates across many chunked pushes while noise
    /// (which may confirm spurious sync candidates) streams in behind it.
    #[test]
    fn streaming_multi_codeword_with_trailing_garbage() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = multi_payload(8, 8);
        let frame = make_multi_frame(&tx, 8, &payload, 8);

        let symbol_len = profile.fft_size + profile.cp_samples;
        let max_frame = StreamingReceiver::max_frame_samples(&profile);
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        stream.extend_from_slice(&frame);
        // A frame-length-and-a-half of trailing noise after the frame.
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(69);
        stream.extend(
            (0..frame.len() + frame.len() / 2).map(|_| rng.random_range(-0.05f32..0.05f32)),
        );

        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &stream, &[4800]);

        assert_eq!(
            decoded.len(),
            1,
            "exactly the multi-codeword frame must decode, got {}",
            decoded.len()
        );
        assert_eq!(decoded[0].header.codewords, 8);
        assert_eq!(decoded[0].payload[..payload.len()], payload[..]);
        assert!(
            rx.len() <= 2 * max_frame,
            "ring len {} exceeded 2*max_frame_samples ({})",
            rx.len(),
            2 * max_frame
        );
    }

    /// Silence, the frame and silence (4 symbols each side), plus full-band
    /// white noise at `snr_db` (3 kHz convention) with no RX filter, pushed
    /// in 4800-sample chunks. Returns whether the payload decoded.
    fn decodes_in_full_band_awgn(level: u8, snr_db: f32, seed: u64) -> bool {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload: Vec<u8> = (0..20u8).map(|i| i.wrapping_mul(37) ^ level).collect();
        let frame = make_frame(&tx, level, &payload);
        let sym = profile.fft_size + profile.cp_samples;
        let mut clean = vec![0.0f32; 4 * sym];
        clean.extend_from_slice(&frame);
        clean.extend(std::iter::repeat_n(0.0f32, 4 * sym));
        let noisy = coppa_channel::awgn_ref_seeded(
            &clean,
            snr_db,
            coppa_channel::mean_power(&frame),
            48_000.0,
            seed,
        );
        let mut rx = StreamingReceiver::new(profile, 1);
        let decoded = push_in_chunks(&mut rx, &noisy, &[4800]);
        decoded.len() == 1 && decoded[0].payload[..payload.len()] == payload[..]
    }

    /// COP-126: the streaming receiver feeds its sync detector raw audio. On
    /// main the unfiltered plateau search decoded 0/20 frames at 6 dB on
    /// full-band noise, where the batch API decoded 20/20.
    #[test]
    fn streaming_decodes_levels_1_and_2_in_full_band_awgn_at_6_db() {
        for level in [1u8, 2] {
            for seed in 0..3u64 {
                assert!(
                    decodes_in_full_band_awgn(level, 6.0, 0x00C0_FFEE + seed),
                    "level {level}, seed {seed}: no decode at 6 dB full-band AWGN"
                );
            }
        }
    }

    /// COP-126: the gap covered levels 1 to 7, so check a higher level too.
    #[test]
    fn streaming_decodes_level_4_in_full_band_awgn_at_6_db() {
        for seed in 0..3u64 {
            assert!(
                decodes_in_full_band_awgn(4, 6.0, 0x00C0_FFEE + seed),
                "level 4, seed {seed}: no decode at 6 dB full-band AWGN"
            );
        }
    }

    // ------------------------------------------------------------------
    // COP-285: a streamed frame is synchronised once (AC5), and trusting
    // the streaming candidate costs no decodes (AC6). All three use the
    // debug-only detect-call counter and candidate-reuse switch, so they
    // are debug-build tests.
    // ------------------------------------------------------------------

    /// The instrumented detect-call counter (`SyncDetector::debug`).
    #[cfg(debug_assertions)]
    fn detect_calls() -> u64 {
        coppa_codec::ofdm::sync_detector::debug::detect_calls()
    }

    /// AC5: decoding a frame the streaming receiver already located runs no
    /// second preamble search. One clean frame, pushed in 512-sample chunks,
    /// decodes exactly once while the `detect_all`/`detect_first` counter
    /// stays at zero.
    #[cfg(debug_assertions)]
    #[test]
    fn streamed_frame_decode_runs_no_second_search() {
        for (name, profile, level) in [
            ("hf_level_4", CoppaProfile::hf_standard(), 4u8),
            ("vhf_level_9", CoppaProfile::vhf_wide(), 9),
        ] {
            let tx = CoppaTransceiver::new(profile.clone(), 1);
            let payload: Vec<u8> = (0..40u8).map(|i| i.wrapping_mul(37)).collect();
            let frame = make_frame(&tx, level, &payload);
            let sym = profile.fft_size + profile.cp_samples;
            let mut stream = vec![0.0f32; 4 * sym];
            stream.extend_from_slice(&frame);
            stream.extend(std::iter::repeat_n(0.0f32, 4 * sym));

            let mut rx = StreamingReceiver::new(profile, 1);
            // `CoppaTransceiver::new` runs `measure_bulk_bias`'s one
            // `detect_all`; the measurement starts after it.
            coppa_codec::ofdm::sync_detector::debug::reset_detect_calls();
            let decoded = push_in_chunks(&mut rx, &stream, &[512]);
            assert_eq!(decoded.len(), 1, "{name}: exactly one frame must decode");
            assert_eq!(
                decoded[0].payload[..payload.len()],
                payload[..],
                "{name}: payload mismatch"
            );
            assert_eq!(
                detect_calls(),
                0,
                "{name}: decoding a frame the receiver already located must not run a \
                 second preamble search (detect calls: {})",
                detect_calls()
            );
        }
    }

    /// AC6: trusting the streaming candidate does not cost decodes. Each
    /// noisy stream decodes twice — once normally (candidate reuse) and once
    /// with reuse disabled (fresh full search) — and the reuse path must
    /// decode at least full-search minus one frame per operating point, over
    /// the points the research measured: levels 2 and 4 at 6, 8, 12 dB and
    /// level 8 at 16, 18, 24 dB, 40 seeds per point.
    #[cfg(debug_assertions)]
    #[test]
    fn streamed_candidate_reuse_matches_full_search() {
        let profile = CoppaProfile::hf_standard();
        let points: [(u8, f32); 9] = [
            (2, 6.0),
            (2, 8.0),
            (2, 12.0),
            (4, 6.0),
            (4, 8.0),
            (4, 12.0),
            (8, 16.0),
            (8, 18.0),
            (8, 24.0),
        ];
        for (level, snr_db) in points {
            let tx = CoppaTransceiver::new(profile.clone(), 1);
            let payload: Vec<u8> = (0..20u8).map(|i| i.wrapping_mul(37) ^ level).collect();
            let frame = make_frame(&tx, level, &payload);
            let frame_power = coppa_channel::mean_power(&frame);
            let sym = profile.fft_size + profile.cp_samples;
            let mut clean = vec![0.0f32; 4 * sym];
            clean.extend_from_slice(&frame);
            clean.extend(std::iter::repeat_n(0.0f32, 4 * sym));

            let mut reuse_decodes = 0usize;
            let mut search_decodes = 0usize;
            for seed in 0..40u64 {
                let noisy = coppa_channel::awgn_ref_seeded(
                    &clean,
                    snr_db,
                    frame_power,
                    48_000.0,
                    0x5EED_0000 + u64::from(level) * 100 + seed,
                );
                let mut rx_reuse = StreamingReceiver::new(profile.clone(), 1);
                let mut rx_search = StreamingReceiver::new(profile.clone(), 1);
                rx_search.disable_candidate_reuse = true;
                reuse_decodes += push_in_chunks(&mut rx_reuse, &noisy, &[4800]).len();
                search_decodes += push_in_chunks(&mut rx_search, &noisy, &[4800]).len();
            }
            assert!(
                reuse_decodes + 1 >= search_decodes,
                "level {level} at {snr_db} dB over 40 seeds: reuse path decoded \
                 {reuse_decodes}, full-search path decoded {search_decodes}"
            );
        }
    }

    /// AC6: clean frames decode to byte-identical payloads with candidate
    /// reuse and with the full search, at HF levels 2/4/8 and VHF level 9
    /// (the VHF row also validates the `HEADER_PEEK_ANCHOR_MARGIN` trusted
    /// anchor: a systematic offset would break or change the QAM payloads).
    #[cfg(debug_assertions)]
    #[test]
    fn streamed_clean_frames_decode_identically_with_reuse() {
        for (name, profile, level) in [
            ("hf_level_2", CoppaProfile::hf_standard(), 2u8),
            ("hf_level_4", CoppaProfile::hf_standard(), 4),
            ("hf_level_8", CoppaProfile::hf_standard(), 8),
            ("vhf_level_9", CoppaProfile::vhf_wide(), 9),
        ] {
            let tx = CoppaTransceiver::new(profile.clone(), 1);
            let payload: Vec<u8> = (0..60u8).map(|i| i.wrapping_mul(151) ^ level).collect();
            let frame = make_frame(&tx, level, &payload);
            let sym = profile.fft_size + profile.cp_samples;
            let mut stream = vec![0.0f32; 4 * sym];
            stream.extend_from_slice(&frame);
            stream.extend(std::iter::repeat_n(0.0f32, 4 * sym));

            let mut rx_reuse = StreamingReceiver::new(profile.clone(), 1);
            let with_reuse = push_in_chunks(&mut rx_reuse, &stream, &[4800]);
            let mut rx_search = StreamingReceiver::new(profile.clone(), 1);
            rx_search.disable_candidate_reuse = true;
            let with_search = push_in_chunks(&mut rx_search, &stream, &[4800]);

            assert_eq!(with_reuse.len(), 1, "{name}: reuse path decodes the frame");
            assert_eq!(
                with_search.len(),
                1,
                "{name}: search path decodes the frame"
            );
            assert_eq!(
                with_reuse[0].payload, with_search[0].payload,
                "{name}: payloads must be byte-identical between the reuse and \
                 full-search paths"
            );
            assert_eq!(with_reuse[0].payload[..payload.len()], payload[..]);
        }
    }

    /// COP-407: `airtime::header_lead_in_s` is this receiver's own header
    /// requirement, the `need` a headerless candidate starts with (the RX
    /// band-pass group delay plus the preamble, probe and header symbols),
    /// on every profile constructor. `in_progress` cannot report a frame
    /// sooner than this after the frame starts, so coppad's R1 floor reads it.
    #[test]
    fn cop407_header_lead_in_matches_the_receivers_header_requirement() {
        use crate::modem::airtime::header_lead_in_s;
        let profiles = [
            ("hf_standard", CoppaProfile::hf_standard()),
            ("hf_robust", CoppaProfile::hf_robust()),
            ("hf_narrow", CoppaProfile::hf_narrow()),
            ("hf_wide", CoppaProfile::hf_wide()),
            ("hf_standard_short_cp", CoppaProfile::hf_standard_short_cp()),
            ("vhf_narrow", CoppaProfile::vhf_narrow()),
            ("vhf_wide", CoppaProfile::vhf_wide()),
        ];
        for (name, profile) in profiles {
            let rx = StreamingReceiver::new(profile.clone(), 1);
            let need = rx.rx_group_delay + (3 + rx.header_syms) * rx.symbol_len;
            let expected = need as f64 / profile.sample_rate as f64;
            let lead_in = header_lead_in_s(&profile).expect("profile has data carriers");
            assert!(
                (lead_in - expected).abs() < 1e-12,
                "{name}: header_lead_in_s = {lead_in}, receiver needs {need} samples = {expected} s"
            );
        }
        let standard = header_lead_in_s(&CoppaProfile::hf_standard()).unwrap();
        assert!((standard - 0.19).abs() < 1e-12, "hf_standard: {standard}");
        let narrow = header_lead_in_s(&CoppaProfile::hf_narrow()).unwrap();
        assert!((narrow - 0.5575).abs() < 1e-12, "hf_narrow: {narrow}");
    }
}
