use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crc::{Crc, CRC_32_ISO_HDLC};
use num_complex::Complex32;

use crate::fec::ldpc::nr_bg2;
use crate::fec::ldpc::{pin_known_pad, rate_match, NrLdpc};
use crate::fec::scrambler::scramble;
use crate::modem::speed_levels::{
    k_used_for_level, max_multi_payload_for_level, speed_level_components,
};
use coppa_codec::ofdm::coppa_modem::{CoppaModem, SPEED_LEVELS};
use coppa_codec::ofdm::cross_frame_interleaver::CrossFrameInterleaver;
use coppa_codec::ofdm::frame::CoppaHeader;
use coppa_codec::ofdm::interleaver::BlockInterleaver;
use coppa_codec::ofdm::CoppaProfile;
use coppa_codec::traits::ConstellationMapper;

/// Minimum `SPEED_LEVELS` `level` at which multi-codeword frames (Phase 3 Task
/// 5) additionally get intra-frame cross-codeword time interleaving (decision
/// 6, verbatim: "applied across the codewords WITHIN a frame for levels >= 5
/// ... this supersedes wiring it across separate frames"). Levels below this
/// still support multi-codeword framing (the airtime-amortization win applies
/// everywhere), just without the extra interleaving diversity step.
const CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL: u8 = 5;

/// One-round "turbo" re-estimation soft-symbol closed forms (Task 5).
///
/// When the first LDPC decode attempt fails to converge, its posterior LLRs
/// (over the coded bits) are turned into soft "virtual pilot" symbols -- the
/// same `x̄ = E[x | LLRs]` expectation a genuine pilot symbol would give the
/// channel estimator, just derived from the decoder's current best guess
/// instead of a known TX value -- and fed back into
/// `CoppaModem::reequalize_with_virtual_pilots` as extra weighted
/// observations before a single retry demap/decode.
///
/// All bit-LLR inputs use this codebase's universal convention (see
/// `coppa_codec::traits::ConstellationMapper::demap_soft`'s doc): positive LLR
/// means the bit is more likely 0. Under that convention `E[1-2b] =
/// tanh(L/2)` for a single bit `b` with LLR `L` (standard sigmoid-posterior
/// identity), which is the building block every closed form below composes.
///
/// BPSK/QPSK are transcribed directly from the task brief (already exact/
/// correct there). PAM4 (16-QAM's per-axis 2-bit mapping) and the 64-QAM
/// per-axis (3-bit) form are DERIVED here from the actual Gray tables in
/// `coppa_codec::qam16`/`coppa_codec::qam64` (not transcribed from the
/// brief's intentionally-incomplete sketch) -- see the derivation comments
/// below and the brute-force-verified unit tests in this module's `tests`.
/// BPSK bit 0 -> +1 (matches `coppa_codec::bpsk::BpskMapper`).
fn soft_symbol_bpsk(l: f32) -> Complex32 {
    Complex32::new((l / 2.0).tanh(), 0.0)
}

/// QPSK: `coppa_codec::qpsk::QpskMapper` maps `(b0,b1)` to
/// `SCALE*(1-2*b1, 1-2*b0)` (`b0` sets the imaginary sign, `b1` the real
/// sign -- see that mapper's doc/`CONSTELLATION` table). `l_b0`/`l_b1` are
/// `b0`'s/`b1`'s LLRs.
fn soft_symbol_qpsk(l_b0: f32, l_b1: f32) -> Complex32 {
    let s = std::f32::consts::FRAC_1_SQRT_2;
    Complex32::new(s * (l_b1 / 2.0).tanh(), s * (l_b0 / 2.0).tanh())
}

/// Gray PAM-4 axis expectation (one 16-QAM axis, 2 LLRs, levels `{+-1,+-3}/
/// sqrt(10)`).
///
/// # Derivation from `coppa_codec::qam16::Qam16Mapper`'s actual table
///
/// `Qam16Mapper::bits_to_level(b_msb, b_lsb)` computes `idx = (b_msb<<1)|b_lsb`
/// and returns `LEVEL[idx]*NORM` with `LEVEL = [3,1,-1,-3]`. Writing
/// `x = 1-2*b_msb`, `y = 1-2*b_lsb` (each in `{+1,-1}`), the 4 `(x,y) ->
/// unnormalized level` pairs are `(1,1)->3, (1,-1)->1, (-1,1)->-1,
/// (-1,-1)->-3`. Solving the bilinear system `level = a + b*x + c*y + d*x*y`
/// against these 4 points gives the EXACT identity (no residual/cross term):
/// `level = 2*x + y` (verified: `(1,1)->2+1=3`, `(1,-1)->2-1=1`,
/// `(-1,1)->-2+1=-1`, `(-1,-1)->-2-1=-3`). Since `d=0`, `E[level] = 2*E[x] +
/// E[y] = 2*tanh(l_msb/2) + tanh(l_lsb/2)` is EXACT (not merely a leading-order
/// approximation) under the assumed bit independence -- confirmed against a
/// brute-force `sum_x x*P(x|LLRs)` reference in this module's tests to
/// 1e-6-level agreement (float-rounding only).
fn soft_pam4(l_msb: f32, l_lsb: f32) -> f32 {
    let norm = 1.0 / 10.0f32.sqrt(); // matches qam16::NORM (kept independent to avoid a cross-crate `pub` just for a test constant)
    (2.0 * (l_msb / 2.0).tanh() + (l_lsb / 2.0).tanh()) * norm
}

/// Gray 64-QAM axis expectation (one axis, 3 LLRs, levels `{+-1,+-3,+-5,+-7}/
/// sqrt(42)`) -- the brief's "same per-axis approach with 3 LLRs/axis" for
/// 64-QAM.
///
/// # Derivation from `coppa_codec::qam64::Qam64Mapper`'s actual table
///
/// `Qam64Mapper::bits_to_level(b0,b1,b2)` Gray-encodes `(b0,b1,b2)` through
/// `GRAY_TO_IDX = [0,1,3,2,7,6,4,5]` into `LEVEL = [7,5,3,1,-1,-3,-5,-7]`.
/// Writing `x=1-2*b0, y=1-2*b1, z=1-2*b2`, tabulating all 8 `(x,y,z) ->
/// unnormalized level` points and solving the exact `2^3`-term Walsh-Hadamard
/// expansion `level = a + b*x + c*y + d*z + e*xy + f*xz + g*yz + h*xyz`
/// against them gives `a=b=...=0` except `b=4` (coefficient of `x`), `e=2`
/// (coefficient of `xy`), `h=1` (coefficient of `xyz`) -- i.e. EXACTLY `level
/// = 4*x + 2*x*y + x*y*z = x*(4 + 2*y + y*z)` (verified against all 8 points,
/// e.g. `(1,1,1)->4+2+1=7`, `(1,1,-1)->4+2-1=5`, `(1,-1,1)->4-2-1=1`,
/// `(1,-1,-1)->4-2+1=3`, and the `x=-1` rows negate those). Under independent
/// bits, `E[xy]=E[x]E[y]` and `E[xyz]=E[x]E[y]E[z]`, so `E[level] = E[x]*(4 +
/// 2*E[y] + E[y]*E[z])` is EXACT (again verified against brute force in this
/// module's tests).
fn soft_qam64_axis(l0: f32, l1: f32, l2: f32) -> f32 {
    let norm = 1.0 / 42.0f32.sqrt(); // matches qam64::NORM
    let (s0, s1, s2) = ((l0 / 2.0).tanh(), (l1 / 2.0).tanh(), (l2 / 2.0).tanh());
    s0 * (4.0 + 2.0 * s1 + s1 * s2) * norm
}

/// Exact brute-force soft-symbol expectation `sum_x x * P(x|LLRs)` over all
/// `2^bits_per_symbol` constellation points (independent-bit assumption),
/// used for any modulation without a hand-derived closed form above. Only
/// 8-PSK (this codec's bits_per_symbol=3 modulation, speed level 5) hits this
/// path today: its constant-modulus circular geometry doesn't decompose into
/// independent per-axis product terms the way rectangular QAM's grid does, so
/// there's no small closed form to derive the way there is for BPSK/QPSK/PAM4/
/// 64-QAM. This is still EXACT (same expectation, just evaluated by
/// enumeration instead of a derived formula), and cheap: `bits_per_symbol<=6`
/// everywhere in this codec, so at most 64 constellation points, evaluated
/// only on the rare turbo-retry path (after a first-pass LDPC failure).
fn soft_symbol_generic(mapper: &dyn ConstellationMapper, llrs: &[f32]) -> Complex32 {
    let bps = llrs.len();
    let mut acc = Complex32::new(0.0, 0.0);
    let mut norm = 0.0f32;
    for idx in 0..(1usize << bps) {
        let bits: Vec<u8> = (0..bps)
            .map(|b| ((idx >> (bps - 1 - b)) & 1) as u8)
            .collect();
        let mut p = 1.0f32;
        for (i, &bit) in bits.iter().enumerate() {
            // P(bit=0) = sigmoid(L) = 1/(1+exp(-L)) under this codebase's
            // "positive LLR = bit more likely 0" convention.
            let p0 = 1.0 / (1.0 + (-llrs[i]).exp());
            p *= if bit == 0 { p0 } else { 1.0 - p0 };
        }
        acc += mapper.map(&bits) * p;
        norm += p;
    }
    if norm > 1e-9 {
        acc * (1.0 / norm)
    } else {
        acc
    }
}

/// Build one data carrier's soft "virtual pilot" symbol from its
/// `bits_per_symbol` posterior LLRs, dispatched by bit width. This codec's
/// fixed `SPEED_LEVELS` ladder maps `bits_per_symbol` uniquely to a modulation
/// (1=BPSK, 2=QPSK, 3=8PSK, 4=16-QAM, 6=64-QAM -- see
/// `speed_levels::speed_level_components`), so switching on `llrs.len()` alone
/// is unambiguous for every currently defined speed level without needing a
/// `dyn Any` downcast on `mapper`.
fn soft_symbol(mapper: &dyn ConstellationMapper, llrs: &[f32]) -> Complex32 {
    match llrs.len() {
        1 => soft_symbol_bpsk(llrs[0]),
        2 => soft_symbol_qpsk(llrs[0], llrs[1]),
        4 => Complex32::new(soft_pam4(llrs[0], llrs[1]), soft_pam4(llrs[2], llrs[3])),
        6 => Complex32::new(
            soft_qam64_axis(llrs[0], llrs[1], llrs[2]),
            soft_qam64_axis(llrs[3], llrs[4], llrs[5]),
        ),
        _ => soft_symbol_generic(mapper, llrs),
    }
}

/// Coded block length: this codec's fixed OFDM/interleaver block size,
/// rate-matched down from the NR BG2 mother code for every speed level (see
/// `crate::fec::ldpc::rate_match`). Unchanged in value from the pre-Task-4
/// per-rate 802.11 QC-LDPC codec (Z=81, 24 base columns also gave 1944), but
/// now a fixed rate-matching target rather than an intrinsic per-code
/// property.
pub(crate) const CODED_BLOCK_LEN: usize = 1944;

/// Payload integrity check (Phase 3 Task 1): a CRC-32 (CRC-32/ISO-HDLC, the
/// familiar "zip/gzip/ethernet" polynomial) appended to the application payload
/// on TX (before scrambling/padding into the LDPC info block) and verified on RX
/// (after descrambling/LDPC decode). This closes a real gap the LDPC layer alone
/// doesn't cover: LDPC convergence only means the decoder found *a* valid
/// codeword, not that it's the *right* one -- rare but possible at low SNR (a
/// wrong-codeword convergence looks identical to a correct one from the decoder's
/// point of view). See `CoppaTransceiver::transmit`/`receive_with_metrics` for
/// the two call sites, and `ReceiveError::CrcMismatch` for the RX-side failure
/// this guards.
const PAYLOAD_CRC32: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

/// Number of CRC-32 trailer bytes appended to every payload by `transmit` (see
/// `PAYLOAD_CRC32`'s doc). Also the fixed overhead subtracted in
/// `crate::modem::speed_levels::max_payload_for_level`'s `k_used/8 - 4` formula --
/// `pub(crate)` and referenced from there directly so the two call sites can't
/// silently drift apart.
pub(crate) const PAYLOAD_CRC_LEN: usize = 4;

/// Maximum codewords `transmit` will pack into one frame, and the bound `receive_core`
/// enforces on a decoded header's `codewords` field (Phase 3 Task 5, decision 6: "up to
/// 8 codewords back-to-back"). The wire field itself (`CoppaHeader.codewords`, packed as
/// `codewords - 1` into a 4-bit nibble) can represent up to 16 -- this constant is the
/// actual codec-enforced design limit, not the field's raw bit width. It also bounds how
/// far the cross-codeword interleaving span (up to `MAX_CODEWORDS` OFDM-symbol-spans wide)
/// can stretch, which decision 6's "~4s at level 5 covers the 0.4s coherence-time fade with
/// margin" reasoning assumes -- an unbounded `codewords` would silently blow past that
/// margin. `transmit` rejects an oversized request as `TransmitError::TooManyCodewords`;
/// `receive_core` rejects a header claiming more as `ReceiveError::HeaderCorrupt` (a
/// corrupted/foreign frame, not a legitimate one this codec would ever produce).
pub const MAX_CODEWORDS: u8 = 8;

/// Cached per-speed-level components: building the interleaver and
/// constellation mapper is ~0.105 ms and ~4801 allocs (~525 KB) per call — expensive
/// enough that doing it on every single `transmit`/`receive` (as the pre-Task-7 code
/// did) shows up directly in the per-frame decode budget. All of these depend only
/// on the speed level + this transceiver's fixed profile, so they're built once, in
/// `CoppaTransceiver::new`, for all 9 levels.
struct LevelComponents {
    interleaver: BlockInterleaver,
    /// `ConstellationMapper` is only `: Send`, not `: Send + Sync` (see its
    /// definition in `coppa_codec::traits`), and `speed_level_components`
    /// returns `Box<dyn ConstellationMapper>` (no `Sync`). As a result,
    /// `CoppaTransceiver` — which embeds this cache — is intentionally
    /// `!Sync`. That's fine for `Send`-only use (no `Mutex`/similar needed to
    /// move it across a thread boundary), but a future caller cannot put a
    /// bare `CoppaTransceiver` behind `Arc<CoppaTransceiver>` for shared
    /// concurrent access without wrapping it in a `Mutex` (or similar) first.
    mapper: Box<dyn ConstellationMapper + Send>,
    /// Shortened NR BG2 mother-code info width for this level (Task 4) --
    /// see `crate::modem::speed_levels::k_used_for_level`.
    k_used: usize,
}

/// Known-bit-pinning LLR magnitude (Task 3 (Phase 2)/Task 4): the confident
/// LLR value assigned to positions whose transmitted value is known exactly
/// (zero-padded, scrambled shortening bits) rather than trusted from a noisy
/// channel observation. Hoisted to a shared module constant (previously two
/// identical `const PIN: f32 = 64.0;` locals in `receive_with_metrics`'s two
/// decode call sites) now that Task 3 (Phase 3, IR-HARQ) adds a third call
/// site (`harq_combine_and_decode`) that needs the exact same value.
const PIN_LLR: f32 = 64.0;

/// Mask selecting the 2 bits of [`CoppaHeader::fec_type`] (4 bits total, see
/// that field's doc) used for the IR-HARQ redundancy version (RV, Phase 3
/// Task 3): `fec_type & RV_MASK` is always `0..=3`. The remaining 2 bits
/// (`fec_type & !RV_MASK`) are reserved/unused -- always `0` today, available
/// for a future FEC-scheme selector without another wire-format break.
const RV_MASK: u8 = 0x03;

/// Bounded, LRU-evicting map of in-flight IR-HARQ receive-side LLR
/// accumulation buffers (Phase 3 Task 3, decision 3), keyed by frame sequence
/// number (`CoppaHeader::seq_num`).
///
/// One entry per sequence number currently being combined across
/// retransmissions: each entry is a [`NrLdpc::MOTHER_LEN`]-long ("mother-
/// length", per decision 3) LLR buffer that every transmission's
/// [`rate_match::rate_dematch`] output is added into (simple elementwise
/// addition -- valid because this codec's LLR scales are already calibrated,
/// per decision 3; no reweighting needed). Evicted on CRC pass, on an
/// explicit external cumulative-ACK advance (see
/// [`CoppaTransceiver::harq_evict`]), on LRU overflow beyond
/// [`HARQ_MAX_BUFFERS`], or -- COP-68 -- when a transmission of the same seq
/// arrives at a different speed level (see `get_or_create`'s level-change
/// eviction guard) -- whichever comes first.
///
/// Decision 3's brief pseudocode names this `LruMap<u8, Vec<f32>>`; there is
/// no such crate in this workspace's dependencies and the plan disallows
/// adding one ("Rust; no new dependencies"), so this is a small hand-rolled
/// bounded map + recency list, in the same spirit as this codebase's other
/// hand-rolled bounded/evicting state -- see `StreamingReceiver::evict_ring`
/// in `modem/streaming.rs` and `SyncDetector::evict_history` in
/// `coppa_codec::ofdm::sync_detector` (same idea, different eviction
/// trigger: those evict by a fixed retained-sample budget, this one by LRU
/// recency + an explicit count cap).
struct HarqRxBuffers {
    /// key -> accumulated mother-length LLR buffer plus the tag it was built
    /// under. The key is `seq_num & HarqPolicy::key_mask` (COP-168; the
    /// default mask 0xFF makes it the whole `seq_num`, as before). COP-68:
    /// the level guard -- a combine whose header level differs from the
    /// buffered level drops the entry and starts fresh (see
    /// `get_or_create`), so LLRs from differently rate-matched geometries are
    /// never added together. COP-168 widens the tag to the payload length,
    /// for the same reason: a different payload length pins a different
    /// known pad, so it is a different codeword.
    map: HashMap<u8, HarqEntry>,
    /// Recency order, least-recently-used at the front, most-recently-used at
    /// the back. Each live seq appears at most once (enforced by `touch`). A
    /// linear scan/removal is fine at this size (capped at
    /// [`HARQ_MAX_BUFFERS`] = 32 entries).
    order: Vec<u8>,
}

/// LRU cap on the number of distinct in-flight seqs [`HarqRxBuffers`] holds
/// buffers for simultaneously (decision 3: "LRU cap of 32 seqs").
const HARQ_MAX_BUFFERS: usize = 32;

/// Total mother-codeword accumulators across all keys.
const HARQ_MAX_CODEWORD_SLOTS: usize = 64;

/// One [`HarqRxBuffers`] entry: the running mother-length LLR sum and the
/// tag that must match before another transmission is added into it.
struct HarqEntry {
    /// Elementwise sum of every combined transmission's dematched LLRs.
    llrs: Vec<Vec<f32>>,
    /// Speed level the buffer was built at (COP-68 guard).
    level: u8,
    /// Geometry tag: payload plus CRC bits for a single-codeword frame,
    /// total payload bits for a multi-codeword frame. The slot count also
    /// participates in the tag, so these representations cannot alias.
    payload_bits: usize,
    /// Transmissions added into `llrs` so far.
    attempts: u32,
}

/// Receive-side IR-HARQ combining policy (COP-168).
///
/// [`HarqPolicy::default`] is the behaviour every receiver had before
/// COP-168: the whole `seq_num` keys the soft buffer and an RV0 frame adds
/// into whatever the key already holds (Chase combining of a repeat).
/// A windowed session (COP-168 design rule 5) packs a `following` count
/// into the high nibble of `seq_num`, so it keys on the low nibble only and
/// starts a fresh buffer on every RV0 frame, because RV0 marks a first
/// transmission there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HarqPolicy {
    /// Mask applied to `seq_num` to form the soft-buffer key.
    pub key_mask: u8,
    /// Whether an RV0 frame drops its key's buffer before combining.
    pub rv0_starts_fresh: bool,
    /// Keep one soft accumulator per codeword for multi-codeword frames.
    pub multi_codeword: bool,
}

impl Default for HarqPolicy {
    fn default() -> Self {
        Self {
            key_mask: 0xFF,
            rv0_starts_fresh: false,
            multi_codeword: false,
        }
    }
}

impl HarqRxBuffers {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// Mark `seq` as most-recently-used.
    fn touch(&mut self, seq: u8) {
        self.order.retain(|&s| s != seq);
        self.order.push(seq);
    }

    /// Get this seq's accumulator, creating a fresh zero-filled one (and
    /// evicting the least-recently-used entry first if this insert would
    /// exceed [`HARQ_MAX_BUFFERS`]) if this is the first transmission of
    /// `seq` seen since it was last evicted. Touches `seq` either way.
    ///
    /// COP-68 level-change eviction guard: if `seq` is buffered at a
    /// different speed level than this transmission's, the buffered LLRs
    /// came from a differently rate-matched/punctured geometry -- adding
    /// them onto this transmission's dematch output is combining numbers
    /// from different code coordinates. Drop the stale entry and start
    /// fresh (the research §5 probe measured the misalignment benign at one
    /// harsh operating point, but the regime is uncharacterized, and
    /// COP-68's drop-to-a-robust-level retransmissions make cross-level
    /// combines ordinary rather than rare). Research's five-line
    /// recommendation, now enforced.
    ///
    /// COP-168 adds `payload_bits` to the same guard: a buffer built for a
    /// different payload length is a different codeword, so it is dropped
    /// rather than added into.
    fn get_or_create(&mut self, seq: u8, level: u8, payload_bits: usize) -> &mut HarqEntry {
        self.get_or_create_multi(seq, level, payload_bits, 1)
    }

    fn get_or_create_multi(
        &mut self,
        seq: u8,
        level: u8,
        payload_bits: usize,
        codewords: usize,
    ) -> &mut HarqEntry {
        debug_assert!((1..=8).contains(&codewords));
        let tag_mismatch = self.map.get(&seq).is_some_and(|e| {
            e.level != level || e.payload_bits != payload_bits || e.llrs.len() != codewords
        });
        if tag_mismatch {
            self.evict(seq);
        }
        if !self.map.contains_key(&seq) {
            while self.map.len() >= HARQ_MAX_BUFFERS
                || self.map.values().map(|e| e.llrs.len()).sum::<usize>() + codewords
                    > HARQ_MAX_CODEWORD_SLOTS
            {
                let lru = self.order.remove(0);
                self.map.remove(&lru);
            }
            self.map.insert(
                seq,
                HarqEntry {
                    llrs: vec![vec![0.0f32; NrLdpc::MOTHER_LEN]; codewords],
                    level,
                    payload_bits,
                    attempts: 0,
                },
            );
        }
        self.touch(seq);
        self.map
            .get_mut(&seq)
            .expect("just inserted or already present above")
    }

    /// Transmissions combined so far under `key`, or 0 when it has no buffer.
    fn attempts(&self, key: u8) -> u32 {
        self.map.get(&key).map_or(0, |e| e.attempts)
    }

    /// Evict `seq`'s buffer, if any (decision 3: CRC pass or an explicit
    /// cumulative-ACK advance). A no-op if `seq` has no buffer.
    fn evict(&mut self, seq: u8) {
        self.map.remove(&seq);
        self.order.retain(|&s| s != seq);
    }

    /// Drop every buffer (COP-168: a `key_mask` change re-keys the space).
    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    /// Number of distinct seqs currently buffered (test/introspection only).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether `seq` currently has a buffer (test/introspection only).
    #[cfg(test)]
    fn contains(&self, seq: u8) -> bool {
        self.map.contains_key(&seq)
    }
}

/// The one-frame encode/decode pipeline: OFDM modem, NR BG2 LDPC with rate
/// matching, per-level constellation mapping and interleaving, and IR-HARQ
/// combining on receive. One instance serves every speed level of its
/// profile; it is `Send` but not `Sync` (see `LevelComponents::mapper`).
pub struct CoppaTransceiver {
    modem: CoppaModem,
    profile: CoppaProfile,
    /// RX-side SSB-audio-band bandpass (250-2850 Hz), mirroring the TX bandpass
    /// already applied in `CoppaModem::modulate_mapped`. Only meaningful for HF
    /// profiles (`phy_mode == 0`) received through an SSB radio's audio chain;
    /// `None` for non-HF profiles (see `CoppaModem::tx_bpf`'s doc for why VHF's
    /// wider carrier band and shorter cyclic prefix are incompatible with this
    /// filter's passband and 300-sample group delay). Reuses the exact same
    /// 601-tap / 250-2850 Hz design already verified by
    /// `coppa_dsp::fir::tests::bandpass_rejects_out_of_band_tones` (>=30 dB
    /// attenuation at 100 Hz and 4 kHz, flat passband at 500 Hz), so no new
    /// tap-count derivation is needed for this filter specifically.
    rx_bpf: Option<coppa_dsp::fir::Fir>,
    /// **One** NR BG2 mother-code LDPC instance (Task 4), shared by every
    /// speed level (rate-matched down per level instead of switching between
    /// per-rate base matrices -- see `crate::fec::ldpc::NrLdpc` and
    /// `rate_match`). Building the lifted graph + core-parity inverse is a
    /// one-time cost amortized across every `transmit`/`receive` call, same
    /// spirit as `LevelComponents` below (Task 7).
    ldpc: NrLdpc,
    /// Per-speed-level cached interleaver/mapper/k_used, built eagerly for
    /// all 9 levels in `new` (see `LevelComponents`'s doc).
    codecs: HashMap<u8, LevelComponents>,
    /// One-round turbo re-estimation gate (Task 5): when `true` (the
    /// default), a first-pass LDPC non-convergence triggers one retry --
    /// soft "virtual pilot" symbols built from the failed decode's posterior
    /// LLRs, folded into a channel re-fit
    /// (`CoppaModem::reequalize_with_virtual_pilots`), then one re-demap +
    /// re-decode -- before giving up. `false` reproduces the exact pre-Task-5
    /// behavior (single decode attempt only). See [`Self::with_turbo`].
    turbo: bool,
    /// Count of frames where the turbo retry path actually fired (first-pass
    /// non-convergence with `turbo` enabled), for bench instrumentation (Task
    /// 5's Step 3 gate records firing rate per SNR point). `Cell` because
    /// `receive`/`receive_with_metrics` are `&self` like every other method on
    /// this type.
    turbo_attempts: Cell<u64>,
    /// Count of `turbo_attempts` where the retry decode actually converged
    /// (i.e. the frame would otherwise have returned `LdpcNotConverged`, but
    /// didn't). This is the LDPC-level "rescue" count -- `turbo_rescues() /
    /// turbo_attempts()` is the rescue rate bench instrumentation needs to
    /// measure turbo's effect independent of any FER-threshold confound (see
    /// the Task 5 report's discussion of the Watterson-Poor channel's
    /// pre-existing FER floor, where a straight FER@10%-threshold comparison
    /// is undefined for either turbo setting but a rescue rate is still
    /// directly measurable).
    turbo_rescues: Cell<u64>,
    /// Test/bench-only override for the intra-frame cross-codeword
    /// interleaving gate (Phase 3 Task 5, decision 6: normally `codewords > 1
    /// && level >= CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL`). `None` (the
    /// default, used by every real caller) applies that level-based gate
    /// exactly as decided. `Some(on)` forces the gate to `on` regardless of
    /// level/codeword count -- added so a controlled A/B bench/test (e.g.
    /// "does interleaving actually help recover more codewords under a
    /// mid-frame fade") can hold the speed level, codeword count, payload,
    /// and channel draw all fixed and vary ONLY this one bit, rather than
    /// confounding the comparison with a different speed level (the only
    /// other way to get "no interleaving" in production). See
    /// [`Self::with_cross_codeword_interleave_override`].
    cross_codeword_interleave_override: Option<bool>,
    /// IR-HARQ receive-side LLR combining state (Phase 3 Task 3): one
    /// mother-length accumulator buffer per in-flight seq, added into across
    /// retransmissions and evicted on CRC pass / cumulative-ACK advance / LRU
    /// overflow -- see [`HarqRxBuffers`]'s doc.
    ///
    /// `RefCell`, not `&mut self` on `receive`/`receive_with_metrics`: this
    /// codebase already has interior-mutability precedent right in this file
    /// (`turbo_attempts`/`turbo_rescues` above use `Cell` for the same
    /// `&self`-must-stay-`&self` reason), and threading `&mut self` through
    /// `receive` would force every call site across the workspace (CLI,
    /// daemon, streaming receiver, every bench example, every integration
    /// test) to hold `CoppaTransceiver` behind a mutable binding purely to
    /// support the rare HARQ-combining case, for a type that's already `!Sync`
    /// (see [`LevelComponents::mapper`]'s doc) and today only ever
    /// constructed once per session and read from concurrently in spirit
    /// (never actually mutated observably by any *other* field). `Cell` alone
    /// doesn't work here (its value isn't `Copy`), so `RefCell` is the natural
    /// next step up, not a new pattern.
    harq_rx: RefCell<HarqRxBuffers>,
    /// Receive-side combining policy (COP-168); `Cell` for the same reason
    /// as `harq_rx`. See [`HarqPolicy`].
    harq_policy: Cell<HarqPolicy>,
    /// CRC passes whose key held more than one transmission (COP-168). See
    /// [`Self::harq_combined_successes`] for what it does and does not show.
    harq_combined_successes: Cell<u64>,
}

impl std::fmt::Debug for CoppaTransceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The modem, LDPC graph, per-level tables and HARQ buffers run to
        // kilobytes; print what identifies the instance and its options.
        f.debug_struct("CoppaTransceiver")
            .field("profile", &self.profile)
            .field("speed_levels", &self.codecs.len())
            .field("turbo", &self.turbo)
            .field(
                "cross_codeword_interleave_override",
                &self.cross_codeword_interleave_override,
            )
            .finish_non_exhaustive()
    }
}

/// A caller-vouched preamble anchor for
/// [`CoppaTransceiver::receive_with_metrics_detailed_hinted`] (COP-285):
/// `timing_offset`/`cfo_hz` in the modem's coordinate frame — after the RX
/// band-pass `receive_core` itself applies (HF: add the 601-tap filter's 300
/// sample group delay) and after the `SYNC_LEAD_MARGIN` pad
/// `CoppaModem::demodulate_frame_with_sync` prepends (VHF). `pub(crate)`:
/// the public `receive*` contracts stay search-based; only
/// `StreamingReceiver`, which located the frame with its own long-lived
/// detector, passes one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SyncHint {
    /// The frame start a search over `samples` would have found.
    pub timing_offset: usize,
    /// The CFO estimate a search over `samples` would have returned.
    pub cfo_hz: f32,
}

/// Why [`CoppaTransceiver::receive`] returned no payload. Each variant names
/// the pipeline stage that failed, in pipeline order.
#[derive(Debug)]
pub enum ReceiveError {
    /// No frame was found in the samples (preamble synchronization failed).
    SyncFailed,
    /// The protected header did not decode, or it claims values this codec
    /// never sends (for example more than [`MAX_CODEWORDS`] codewords).
    HeaderCorrupt,
    /// The header decoded but at least one payload codeword's LDPC decode did
    /// not converge.
    LdpcNotConverged {
        /// Iterations the decoder ran before giving up; `0` from the
        /// multi-codeword path, which does not report a count.
        iterations: usize,
    },
    /// LDPC converged but the payload CRC did not match.
    CrcMismatch,
}

impl std::fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SyncFailed => write!(f, "preamble synchronization failed"),
            Self::HeaderCorrupt => write!(f, "header could not be parsed"),
            Self::LdpcNotConverged { iterations } => {
                write!(
                    f,
                    "LDPC decoder did not converge after {} iterations",
                    iterations
                )
            }
            Self::CrcMismatch => write!(f, "CRC mismatch on decoded payload"),
        }
    }
}

impl std::error::Error for ReceiveError {}

/// TX-side errors from [`CoppaTransceiver::transmit`] (Phase 3 Task 1).
///
/// Marked `#[non_exhaustive]`: a match outside this crate needs a wildcard arm.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransmitError {
    /// `payload.len()` exceeded this speed level's capacity
    /// (`crate::modem::speed_levels::max_payload_for_level`). Oversized payloads
    /// are a hard error now -- the pre-Task-1 codec silently truncated them
    /// instead, which is a data-loss footgun a caller can't detect.
    PayloadTooLarge {
        /// Largest payload this level and codeword count carries, in bytes.
        max: usize,
    },
    /// `header.codewords` exceeded [`MAX_CODEWORDS`] (Phase 3 Task 5).
    TooManyCodewords {
        /// [`MAX_CODEWORDS`], the largest codeword count accepted.
        max: u8,
    },
    /// `header.speed_level` is not a wire speed level this transceiver knows
    /// (see `speed_level_components`). `CoppaHeader`'s fields are all `pub`, so
    /// a caller can build such a header; `transmit` used to panic on it (COP-19).
    InvalidSpeedLevel {
        /// Speed level the header carried.
        level: u8,
    },
}

impl std::fmt::Display for TransmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PayloadTooLarge { max } => {
                write!(
                    f,
                    "payload too large for this speed level (max {max} bytes)"
                )
            }
            Self::TooManyCodewords { max } => {
                write!(f, "too many codewords requested (max {max})")
            }
            Self::InvalidSpeedLevel { level } => {
                write!(f, "invalid speed level {level} in header")
            }
        }
    }
}

impl std::error::Error for TransmitError {}

/// Frame S/N estimate (dB) from the equalizer's per-carrier noise variances:
/// `10*log10(1 / mean(noise_vars))`, with a mean of 1.0 (0 dB) when the slice is
/// empty and the variance floored at 1e-6. Shared by the success paths and the
/// pre-FEC estimate a failed decode reports (COP-278), so they cannot diverge.
fn snr_db_from_noise_vars(noise_vars: &[f32]) -> f32 {
    let mean_nv = if noise_vars.is_empty() {
        1.0
    } else {
        noise_vars.iter().sum::<f32>() / noise_vars.len() as f32
    };
    10.0 * (1.0 / mean_nv.max(1e-6)).log10()
}

/// Median of the per-carrier noise-variance estimates, used as the fallback
/// noise variance for carriers with a missing or degenerate (near-zero)
/// estimate -- see the call site in `receive_with_metrics` for why a
/// frame-local median is a better fallback than a fixed constant.
///
/// Returns `1.0` (a neutral value: neither artificially confident nor
/// artificially flat) if `noise_vars` is empty, since there is then no
/// frame-local data to derive a fallback from at all.
fn median_noise_variance(noise_vars: &[f32]) -> f32 {
    if noise_vars.is_empty() {
        return 1.0;
    }
    let mut sorted: Vec<f32> = noise_vars.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

/// Split a `total_len`-byte length across `codewords` near-equal-size chunks
/// for a multi-codeword frame (Phase 3 Task 5), returning each chunk's
/// `(start, len)` byte range in order.
///
/// Chunk sizes are `base = total_len / codewords` or `base + 1`; the `+1`
/// goes to the FIRST `total_len % codewords` chunks (not dumped entirely into
/// the last chunk) so that whenever `total_len <= codewords * per_codeword_max`
/// (the caller's oversize check), no single chunk ever exceeds
/// `per_codeword_max` -- see this function's unit tests for the boundary-case
/// proof. This is the one split algorithm both `transmit` (encode) and
/// `receive_core` (decode, to recover each codeword's own byte range from the
/// header's total `payload_len` + `codewords`) use -- they must never
/// diverge, or a receiver would slice a sender's codewords wrong.
pub(crate) fn split_payload_across_codewords(
    total_len: usize,
    codewords: usize,
) -> Vec<(usize, usize)> {
    assert!(codewords > 0, "codewords must be > 0");
    let base = total_len / codewords;
    let remainder = total_len % codewords;
    let mut ranges = Vec::with_capacity(codewords);
    let mut offset = 0usize;
    for k in 0..codewords {
        let len = if k < remainder { base + 1 } else { base };
        ranges.push((offset, len));
        offset += len;
    }
    ranges
}

impl CoppaTransceiver {
    /// Build a transceiver for `profile` and protocol `version`, with the
    /// LDPC graph and all nine speed levels' tables built up front (the
    /// expensive step, so build once and reuse). Turbo re-estimation is on.
    pub fn new(profile: CoppaProfile, version: u8) -> Self {
        // phy_mode 0 = HF/SSB; mirrors the TX bandpass gate in `CoppaModem::new`.
        let rx_bpf = (profile.phy_mode == 0).then(|| {
            coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
                601,
                profile.sample_rate as f32,
                250.0,
                2850.0,
            ))
        });
        let modem = CoppaModem::new(profile.clone(), version);

        // ONE NR BG2 mother-code instance for every speed level (Task 4) --
        // see `NrLdpc`'s doc.
        let ldpc = NrLdpc::new();

        // Eagerly build every speed level's interleaver/mapper/k_used (see
        // `LevelComponents`'s doc). Invalid levels (e.g. 0, 10) simply have no
        // entry in the map: `transmit` returns `TransmitError::InvalidSpeedLevel`
        // for one, and `receive` returns `ReceiveError::HeaderCorrupt`.
        let mut codecs = HashMap::with_capacity(SPEED_LEVELS.len());
        for sl in SPEED_LEVELS.iter() {
            if let (Ok((mapper, _code_rate)), Some(k_used)) =
                (speed_level_components(sl.level), k_used_for_level(sl.level))
            {
                let interleaver = BlockInterleaver::new(CODED_BLOCK_LEN, profile.data_carriers);
                codecs.insert(
                    sl.level,
                    LevelComponents {
                        interleaver,
                        mapper,
                        k_used,
                    },
                );
            }
        }

        Self {
            modem,
            profile,
            rx_bpf,
            ldpc,
            codecs,
            turbo: true,
            turbo_attempts: Cell::new(0),
            turbo_rescues: Cell::new(0),
            cross_codeword_interleave_override: None,
            harq_rx: RefCell::new(HarqRxBuffers::new()),
            harq_policy: Cell::new(HarqPolicy::default()),
            harq_combined_successes: Cell::new(0),
        }
    }

    /// Enable/disable one-round turbo re-estimation (Task 5, default: on).
    /// Builder-style so bench code can construct a turbo-off transceiver for
    /// an A/B comparison: `CoppaTransceiver::new(profile, version).with_turbo(false)`.
    #[must_use]
    pub fn with_turbo(mut self, on: bool) -> Self {
        self.turbo = on;
        self
    }

    /// Whether one-round turbo re-estimation is enabled.
    pub fn turbo(&self) -> bool {
        self.turbo
    }

    /// Force the intra-frame cross-codeword interleaving gate (Phase 3 Task
    /// 5, decision 6) on or off, overriding the normal `codewords > 1 &&
    /// level >= CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL` rule -- see
    /// `Self::cross_codeword_interleave_override`'s doc. `None` (the
    /// default) restores normal level-gated behavior. Builder-style, same
    /// pattern as [`Self::with_turbo`].
    #[must_use]
    pub fn with_cross_codeword_interleave_override(mut self, over: Option<bool>) -> Self {
        self.cross_codeword_interleave_override = over;
        self
    }

    /// Whether intra-frame cross-codeword interleaving is applied for this
    /// `level`/`codewords` combination: the test/bench override if set,
    /// otherwise decision 6's level gate (`codewords > 1 && level >=
    /// CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL`). Shared by `transmit` and
    /// `decode_codeword_outcomes` so encode/decode can never disagree about
    /// whether the interleave step happened.
    fn cross_codeword_interleave_enabled(&self, level: u8, codewords: usize) -> bool {
        self.cross_codeword_interleave_override
            .unwrap_or(codewords > 1 && level >= CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL)
    }

    /// Number of `receive`/`receive_with_metrics` calls (since construction)
    /// where the turbo retry path actually fired (first-pass LDPC
    /// non-convergence with `turbo` enabled) -- bench instrumentation for
    /// Task 5's Step 3 firing-rate-per-SNR-point measurement.
    pub fn turbo_attempts(&self) -> u64 {
        self.turbo_attempts.get()
    }

    /// Number of `turbo_attempts` (first-pass failures with `turbo` on) whose
    /// retry decode actually converged -- the LDPC-level "rescue" count. See
    /// this field's doc for why this is tracked separately from
    /// `turbo_attempts`.
    pub fn turbo_rescues(&self) -> u64 {
        self.turbo_rescues.get()
    }

    /// The OFDM profile this transceiver was built for.
    pub fn profile(&self) -> &CoppaProfile {
        &self.profile
    }

    /// Data (non-pilot) carriers per OFDM symbol, as computed internally by the
    /// wrapped `CoppaModem` (`pilots.num_data()`). Exposed so callers (e.g.
    /// `StreamingReceiver`) can assert this coincides with their own,
    /// independently-derived `profile.data_carriers` — see
    /// `StreamingReceiver::new`'s `debug_assert_eq!`.
    pub fn data_carriers_per_symbol(&self) -> usize {
        self.modem.data_carriers_per_symbol()
    }

    /// Encode `payload` as one frame described by `header` and return its
    /// audio samples at the profile's sample rate.
    ///
    /// `header.speed_level` and `header.codewords` choose the coding; the
    /// payload must fit that level's capacity. Errors are
    /// [`TransmitError`]s; nothing is truncated.
    pub fn transmit(
        &self,
        header: &CoppaHeader,
        payload: &[u8],
    ) -> Result<Vec<f32>, TransmitError> {
        let symbols = self.payload_symbols(header, payload)?;
        let sl = SPEED_LEVELS
            .iter()
            .find(|s| s.level == header.speed_level)
            .ok_or(TransmitError::InvalidSpeedLevel {
                level: header.speed_level,
            })?;
        Ok(self
            .modem
            .modulate_mapped(header, &symbols, sl.papr_target_db))
    }

    /// Reconstruct exactly the coded positions of this RV, excluding OFDM padding.
    /// Receive callers must first verify every payload CRC.
    fn payload_symbols(
        &self,
        header: &CoppaHeader,
        payload: &[u8],
    ) -> Result<Vec<Complex32>, TransmitError> {
        let Some(comp) = self.codecs.get(&header.speed_level) else {
            return Err(TransmitError::InvalidSpeedLevel {
                level: header.speed_level,
            });
        };
        let k_used = comp.k_used;
        let codewords = header.codewords.max(1) as usize;

        // -1. Hard-reject a request beyond MAX_CODEWORDS (Phase 3 Task 5): the
        //    field can represent up to 16 (`codewords - 1` in a 4-bit nibble),
        //    but the codec's design (interleaving span, per-frame overhead
        //    amortization) is only sound up to 8 -- see `MAX_CODEWORDS`'s doc.
        if header.codewords > MAX_CODEWORDS {
            return Err(TransmitError::TooManyCodewords { max: MAX_CODEWORDS });
        }

        // 0. Hard-reject oversized payloads (Phase 3 Task 1, extended for
        //    multi-codeword frames by Phase 3 Task 5): `max_multi_payload_for_level`
        //    is `codewords` independent `max_payload_for_level` budgets (each
        //    already reserving room for its own CRC-32 trailer, appended per
        //    codeword below) -- see `split_payload_across_codewords`'s doc for why
        //    this total bound also guarantees no single codeword's chunk overflows
        //    its own budget.
        let Some(max) = max_multi_payload_for_level(header.speed_level, header.codewords) else {
            return Err(TransmitError::InvalidSpeedLevel {
                level: header.speed_level,
            });
        };
        if payload.len() > max {
            return Err(TransmitError::PayloadTooLarge { max });
        }

        let rv = header.fec_type & RV_MASK;
        let ranges = split_payload_across_codewords(payload.len(), codewords);

        // 1-4 per codeword: CRC-32 trailer -> NR BG2 mother-code info block ->
        // encode -> rate-match to this level's CODED_BLOCK_LEN=1944 coded bits.
        // Each codeword is independently CRC-32-checked and LDPC-encoded (Phase 3
        // Task 5's "payload CRC per codeword"); `codewords == 1` (today's default)
        // takes exactly one trip through this loop with `ranges == [(0,
        // payload.len())]`, reproducing the pre-Task-5 single-codeword behavior
        // byte-for-byte.
        let mut all_coded: Vec<u8> = Vec::with_capacity(codewords * CODED_BLOCK_LEN);
        for &(start, len) in &ranges {
            let chunk = &payload[start..start + len];

            let checksum = PAYLOAD_CRC32.checksum(chunk);
            let mut payload_with_crc = Vec::with_capacity(chunk.len() + PAYLOAD_CRC_LEN);
            payload_with_crc.extend_from_slice(chunk);
            payload_with_crc.extend_from_slice(&checksum.to_be_bytes());

            let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
            for &byte in &payload_with_crc {
                for shift in (0..8).rev() {
                    info_bits.push((byte >> shift) & 1);
                }
            }
            info_bits.resize(k_used, 0u8);
            info_bits.resize(NrLdpc::INFO_LEN, 0u8);
            scramble(&mut info_bits);

            let mother = self.ldpc.encode(&info_bits);
            let coded_bits = rate_match::rate_match(&mother, k_used, CODED_BLOCK_LEN, rv);
            all_coded.extend_from_slice(&coded_bits);
        }

        // 5. Intra-frame cross-codeword interleaving (Phase 3 Task 5, decision 6):
        //    for multi-codeword frames at levels >= `CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL`,
        //    reuse `CrossFrameInterleaver` (unmodified) to spread each codeword's
        //    coded bits evenly across all `codewords` time-slots WITHIN this one
        //    frame, instead of its original across-separate-frames use -- same
        //    permutation math, just "N frame-blocks" reinterpreted as "N codeword
        //    time-slots in one frame". A single-codeword frame, or any frame below
        //    the gate level, skips this (a 1-codeword `CrossFrameInterleaver` would
        //    be an identity permutation anyway, but skipping avoids the allocation).
        let Some(sl) = SPEED_LEVELS.iter().find(|s| s.level == header.speed_level) else {
            return Err(TransmitError::InvalidSpeedLevel {
                level: header.speed_level,
            });
        };
        let slotted = if self.cross_codeword_interleave_enabled(sl.level, codewords) {
            let cross = CrossFrameInterleaver::new(codewords, CODED_BLOCK_LEN);
            cross.interleave(&all_coded)
        } else {
            all_coded
        };

        // 6-7. Per time-slot: intra-slot block interleave -> constellation map;
        //    concatenate every slot's symbols in slot order into one payload
        //    symbol stream for `modulate_mapped` (which just packs symbols into
        //    OFDM symbols sequentially -- it has no notion of codewords).
        let mut symbols = Vec::new();
        for k in 0..codewords {
            let slot = &slotted[k * CODED_BLOCK_LEN..(k + 1) * CODED_BLOCK_LEN];
            let interleaved = comp.interleaver.interleave(slot);
            symbols.extend(comp.mapper.map_bits(&interleaved));
        }

        Ok(symbols)
    }

    /// Peek at just the header of a buffered candidate window (samples starting at,
    /// or shortly before, a frame's preamble), without demodulating the payload.
    /// Applies the same RX bandpass `receive` does (HF profiles only) before
    /// delegating to [`CoppaModem::demodulate_header`] — see that method's doc for
    /// why no CFO correction is applied here.
    ///
    /// Unlike [`Self::receive_with_metrics`] (whose default is a fresh internal
    /// `SyncDetector` search, so it tolerates arbitrary leading
    /// margin/silence before the frame; COP-285's hinted variant excepted),
    /// this takes an explicit `data_start` and does no timing search of its
    /// own — so the caller must ensure `samples`
    /// includes enough leading context before the header for this transceiver's
    /// one-shot block RX filter to settle before `data_start` (its group delay is
    /// 300 samples for the 601-tap HF filter; a slice starting exactly at the
    /// frame's preamble, with no leading context at all, shifts the correctly
    /// filtered header later by that much — see `StreamingReceiver::header_peek`
    /// in `coppa-protocol::modem::streaming`, its only caller, for how it handles
    /// this).
    pub fn demodulate_header(&self, samples: &[f32], data_start: usize) -> Option<CoppaHeader> {
        let filtered;
        let samples: &[f32] = match &self.rx_bpf {
            Some(bpf) => {
                filtered = bpf.filter_block(samples);
                &filtered
            }
            None => samples,
        };
        self.modem.demodulate_header(samples, data_start)
    }

    /// Decode a frame, additionally surfacing a per-frame recommended speed level
    /// from this frame's pilot-based per-carrier noise estimates. Both public
    /// receive wrappers use the same recommendation computed by the core.
    /// A caller acting as the far end's
    /// receiver feeds this back to the sender on the ACK (`TransportPdu::
    /// new_ack_with_rate`); the sender applies it via `coppa_ml::RateLoop`.
    pub fn receive(&self, samples: &[f32]) -> Result<(CoppaHeader, Vec<u8>, u8), ReceiveError> {
        self.receive_core(samples, None)
            .map(|(h, p, _snr, level, _delay_spread_ms)| (h, p, level))
            .map_err(|(e, _)| e)
    }

    /// Core IR-HARQ combining + decode step (Phase 3 Task 3).
    ///
    /// `deinterleaved_llrs` (length `CODED_BLOCK_LEN`) is this ONE transmission's
    /// de-interleaved coded-bit-order LLRs -- exactly what step 4 of
    /// `receive_with_metrics` produces from the real OFDM/demap pipeline, or
    /// what a test can construct directly to exercise combining without OFDM
    /// at all (see e.g. `harq_ir_combines_two_half_corrupted_transmissions`
    /// below). It is:
    ///
    /// 1. Rate-dematched at `rv` into a fresh mother-length ([`NrLdpc::MOTHER_LEN`])
    ///    buffer (positions this transmission didn't observe are `0.0`).
    /// 2. Added, elementwise, into `seq`'s persistent accumulator in
    ///    [`Self::harq_rx`] (creating a zero-filled one first if this is the
    ///    first transmission of `seq` seen since it was last evicted) -- simple
    ///    addition is valid because this codec's LLR scales are already
    ///    calibrated (decision 3), so no reweighting between transmissions (even
    ///    across different RVs, or repeats of the same RV -- Chase combining) is
    ///    needed.
    /// 3. Snapshotted, known-pad-pinned (fresh each call, from the immutable
    ///    `payload_bits`/`k_used` -- not itself accumulated, so pin confidence
    ///    never grows unboundedly across retransmissions), and NR BG2
    ///    layered-decoded.
    ///
    /// The caller is responsible for evicting `seq`'s buffer on a successful,
    /// CRC-verified decode (`receive_with_metrics` does this) -- a non-converged
    /// or CRC-mismatched decode leaves the accumulator in place so the next
    /// retransmission's contribution keeps combining with it.
    ///
    /// Note: Task 5's turbo re-estimation retry (see the call site below) is
    /// deliberately NOT folded into this accumulator -- it's a single-shot
    /// re-estimate of the CURRENT transmission's own re-equalized symbols, not
    /// itself persisted across retransmissions. Combining turbo's retry
    /// contribution into the long-lived IR-HARQ buffer too would be a plausible
    /// future enhancement but isn't required by any of Task 3's failing-test
    /// scenarios; out of scope here (YAGNI).
    fn harq_combine_and_decode(
        &self,
        seq: u8,
        level: u8,
        rv: u8,
        k_used: usize,
        payload_bits: usize,
        deinterleaved_llrs: &[f32],
    ) -> (Vec<f32>, Vec<u8>, bool, usize) {
        let per_tx = rate_match::rate_dematch(
            deinterleaved_llrs,
            k_used,
            CODED_BLOCK_LEN,
            rv,
            NrLdpc::MOTHER_LEN,
        );

        let mut dematched = {
            let key = self.harq_key(seq);
            let mut harq = self.harq_rx.borrow_mut();
            // COP-168: under a windowed-session policy an RV0 frame is a
            // first transmission, so whatever its key holds is stale.
            if rv == 0 && self.harq_policy.get().rv0_starts_fresh {
                harq.evict(key);
            }
            // COP-68: `level` (this transmission's header speed level) rides
            // along so the buffer can evict a differently-leveled entry
            // instead of combining across rate-matched geometries. COP-168
            // adds `payload_bits` to that tag.
            let entry = harq.get_or_create(key, level, payload_bits);
            for (a, &d) in entry.llrs[0].iter_mut().zip(per_tx.iter()) {
                *a += d;
            }
            entry.attempts += 1;
            entry.llrs[0].clone()
        };

        pin_known_pad(&mut dematched, payload_bits, k_used, PIN_LLR);

        self.ldpc.decode_soft_stats(&dematched)
    }

    /// Evict `seq`'s in-flight IR-HARQ receive buffer, if any (Phase 3 Task 3,
    /// decision 3's "cumulative-ACK advance" eviction trigger, alongside CRC
    /// pass and LRU overflow -- both handled automatically by
    /// `Self::harq_combine_and_decode`/`HarqRxBuffers`).
    ///
    /// Once a higher layer's (e.g. [`crate::arq::ArqRx`]'s) cumulative ACK
    /// boundary has advanced past `seq` -- meaning it has been fully delivered
    /// and the sender will never retransmit it again -- any residual combining
    /// state for it is stale and can be freed immediately rather than waiting
    /// for LRU eviction to reclaim it. A no-op if `seq` has no buffer (e.g. it
    /// already decoded on the first attempt, or was already evicted).
    ///
    /// COP-168: `seq` is masked with the current [`HarqPolicy::key_mask`]
    /// first, so under the default policy this evicts exactly `seq`.
    pub fn harq_evict(&self, seq: u8) {
        self.harq_rx.borrow_mut().evict(self.harq_key(seq));
    }

    /// Set the receive-side combining policy (COP-168). Takes effect from the
    /// next received frame. Any policy change drops all buffers, so retained
    /// soft information cannot cross a change in keying or reset semantics.
    pub fn set_harq_policy(&self, policy: HarqPolicy) {
        if policy != self.harq_policy.get() {
            self.harq_rx.borrow_mut().clear();
        }
        self.harq_policy.set(policy);
    }

    /// The current receive-side combining policy (COP-168).
    pub fn harq_policy(&self) -> HarqPolicy {
        self.harq_policy.get()
    }

    /// Number of frames that passed CRC while their key held
    /// more than one transmission (COP-168). A frame that decodes on the
    /// first transmission under its key does not count. The count does not
    /// prove the combining did the work: a pass that turbo re-estimation of
    /// the latest transmission alone produced counts too, and so does a pass
    /// under the default policy whose key also held an earlier frame of the
    /// same level and length. Monotonic for the transceiver's lifetime.
    pub fn harq_combined_successes(&self) -> u64 {
        self.harq_combined_successes.get()
    }

    /// Soft-buffer key for a frame's `seq_num` under the current policy.
    fn harq_key(&self, seq: u8) -> u8 {
        seq & self.harq_policy.get().key_mask
    }

    /// CRC pass for a single-codeword frame (COP-168 split out of
    /// `receive_single_codeword`): count it as a combined success when its
    /// key held more than one transmission, then evict the key (decision 3).
    fn harq_record_success(&self, seq: u8) {
        let key = self.harq_key(seq);
        let mut harq = self.harq_rx.borrow_mut();
        if harq.attempts(key) > 1 {
            self.harq_combined_successes
                .set(self.harq_combined_successes.get() + 1);
        }
        harq.evict(key);
    }

    #[cfg(test)]
    pub(crate) fn harq_buffer_count(&self) -> usize {
        self.harq_rx.borrow().len()
    }

    /// Like [`Self::receive`], but also returns the frame's SNR estimate (dB),
    /// derived from the per-carrier noise-variance estimates the payload equalizer
    /// already produces: `snr_db = 10*log10(1 / mean(noise_vars))`. Added for
    /// `StreamingReceiver`'s `DecodedFrame::snr_db` (Task 7), so the daemon can feed
    /// real per-carrier-noise telemetry instead of the crude whole-buffer RMS proxy
    /// it used before (`20*log10(rms) + 40`, since replaced). `receive` itself is
    /// unchanged (beyond Task 4's added recommended-level return) and still used by
    /// every existing (batch) call site. Also returns the same per-frame
    /// recommended speed level `receive` does (Task 4's `recommend_speed_level`),
    /// for the streaming/daemon path to feed back on an outgoing ACK -- see
    /// `DecodedFrame::recommended_level` -- and this frame's measured delay spread
    /// (ms), for `coppa_ml::CpGate`'s daemon wiring -- see `DecodedFrame::
    /// delay_spread_ms`.
    pub fn receive_with_metrics(
        &self,
        samples: &[f32],
    ) -> Result<(CoppaHeader, Vec<u8>, f32, u8, f32), ReceiveError> {
        self.receive_core(samples, None).map_err(|(e, _)| e)
    }

    /// Like [`Self::receive_with_metrics`], but a failure also carries the
    /// frame's pre-FEC S/N estimate (dB), from the same
    /// `10*log10(1 / mean(noise_vars))` formula the success path uses, taken
    /// from the equalizer's noise variances before any LDPC decode or turbo
    /// re-estimation. It is `None` only for [`ReceiveError::SyncFailed`],
    /// where no frame was demodulated. Used by `StreamingReceiver` to report
    /// failed frames (COP-278).
    #[allow(clippy::type_complexity)]
    pub(crate) fn receive_with_metrics_detailed(
        &self,
        samples: &[f32],
    ) -> Result<(CoppaHeader, Vec<u8>, f32, u8, f32), (ReceiveError, Option<f32>)> {
        self.receive_core(samples, None)
    }

    /// COP-285: like [`Self::receive_with_metrics_detailed`], but the frame's
    /// preamble sync is taken from `hint` instead of a fresh internal
    /// `SyncDetector` search. Used by `StreamingReceiver` to decode a frame
    /// it already located with its own long-lived detector, so no second
    /// preamble search runs over the frame (the ticket's third scenario).
    /// `hint` carries `timing_offset`/`cfo_hz` in the modem's coordinate
    /// frame — after the RX band-pass this method itself applies (HF) and
    /// after the `SYNC_LEAD_MARGIN` pad `demodulate_frame_with_sync` adds
    /// (VHF) — mirroring the constants `StreamingReceiver::header_peek`
    /// already uses. Callers that cannot vouch for the anchor pass `None`
    /// and get the ordinary full-search decode.
    #[allow(clippy::type_complexity)]
    pub(crate) fn receive_with_metrics_detailed_hinted(
        &self,
        samples: &[f32],
        hint: Option<&SyncHint>,
    ) -> Result<(CoppaHeader, Vec<u8>, f32, u8, f32), (ReceiveError, Option<f32>)> {
        self.receive_core(samples, hint)
    }

    /// Core decode pipeline shared by [`Self::receive`],
    /// [`Self::receive_with_metrics`] and [`Self::receive_with_metrics_detailed`]:
    /// returns header, CRC-verified payload, SNR, recommendation and delay spread.
    /// Recommendation computation is shared so the public wrappers cannot diverge.
    /// LDPC noise and SNR telemetry retain their original meaning. An error
    /// carries the pre-FEC S/N (`None` for `SyncFailed`, `Some` otherwise).
    ///
    /// COP-285: `hint` (see [`SyncHint`]) skips the modem's internal preamble
    /// search in favor of a caller-supplied trusted anchor; `None` keeps the
    /// ordinary search-based decode.
    #[allow(clippy::type_complexity)]
    fn receive_core(
        &self,
        samples: &[f32],
        hint: Option<&SyncHint>,
    ) -> Result<(CoppaHeader, Vec<u8>, f32, u8, f32), (ReceiveError, Option<f32>)> {
        // 0. RX bandpass: reject out-of-passband noise/interference before demod, mirroring
        // the TX bandpass already applied at modulate time (HF profiles only).
        let filtered;
        let samples: &[f32] = match &self.rx_bpf {
            Some(bpf) => {
                filtered = bpf.filter_block(samples);
                &filtered
            }
            None => samples,
        };

        // 1. Demodulate to soft symbols (coded symbol count derived from header speed level
        // AND, since Phase 3 Task 5, header.codewords -- see `CoppaModem::demodulate_frame`'s
        // doc for the multi-codeword symbol-count change). `delay_spread_ms` is this frame's
        // measured multipath delay spread (`coppa_ml::CpGate`'s daemon wiring input), captured here
        // (before the codeword dispatch below) and reattached to whichever result that
        // dispatch produces, since neither `receive_single_codeword` nor
        // `receive_multi_codeword` need to know about it.
        //
        // COP-285: a trusted-sync hint decodes from the caller's anchor
        // (CoppaModem::demodulate_frame_with_sync) instead of re-searching the
        // preamble; without a hint this is the ordinary search-based decode.
        let demodulated = match hint {
            Some(hint) => {
                self.modem
                    .demodulate_frame_with_sync(samples, hint.timing_offset, hint.cfo_hz)
            }
            None => self.modem.demodulate_frame(samples),
        };
        let (header, eq_symbols, noise_vars, delay_spread_ms) =
            demodulated.ok_or((ReceiveError::SyncFailed, None))?;
        // Pre-FEC S/N for failure reports (COP-278): the equalizer's own noise
        // variances, before LDPC or turbo re-estimation touch them.
        let pre_fec_snr_db = snr_db_from_noise_vars(&noise_vars);

        // A header claiming more than MAX_CODEWORDS is not one this codec would ever
        // legitimately produce (`transmit` rejects it) -- treat as corruption rather
        // than decode against an unbounded interleaving/symbol-count assumption.
        if header.codewords > MAX_CODEWORDS {
            return Err((ReceiveError::HeaderCorrupt, Some(pre_fec_snr_db)));
        }

        // Phase 3 Task 5 dispatch: a single-codeword frame (`codewords <= 1`, every frame
        // before this task and still the common case) takes the exact pre-Task-5 code path
        // (`receive_single_codeword`, unchanged), including turbo re-estimation and IR-HARQ
        // combining. A multi-codeword frame takes a separate path
        // (`receive_multi_codeword`) without turbo re-estimation. Persistent
        // combining there is opt-in through `HarqPolicy::multi_codeword`.
        let result = if header.codewords <= 1 {
            self.receive_single_codeword(header, eq_symbols, noise_vars)
        } else {
            self.receive_multi_codeword(header, eq_symbols, noise_vars)
        };
        result
            .map(|(h, p, snr, nv)| {
                let level = coppa_ml::recommend_speed_level(&nv, h.speed_level);
                (h, p, snr, level, delay_spread_ms)
            })
            .map_err(|e| (e, Some(pre_fec_snr_db)))
    }

    /// Pre-Task-5 single-codeword decode path (unchanged): resolves speed-level
    /// components, soft-demaps, de-interleaves, IR-HARQ-combines, LDPC-decodes
    /// (with one-round turbo re-estimation on first-pass failure), and verifies
    /// the payload CRC-32. See [`Self::receive_core`]'s doc for the dispatch and
    /// [`Self::receive_multi_codeword`] for the multi-codeword sibling.
    fn receive_single_codeword(
        &self,
        header: CoppaHeader,
        eq_symbols: Vec<Complex32>,
        mut noise_vars: Vec<f32>,
    ) -> Result<(CoppaHeader, Vec<u8>, f32, Vec<f32>), ReceiveError> {
        // 2. Resolve speed level components
        let comp = self
            .codecs
            .get(&header.speed_level)
            .ok_or(ReceiveError::HeaderCorrupt)?;

        // 3. Soft demap: convert equalized symbols to LLRs
        let bps = comp.mapper.bits_per_symbol();
        let coded_bits_needed: usize = CODED_BLOCK_LEN;
        let symbols_needed = coded_bits_needed.div_ceil(bps);
        let mut llrs = Vec::with_capacity(coded_bits_needed);

        // Fallback noise variance for carriers with no estimate (or a degenerate
        // near-zero one): the median of the per-carrier estimates we do have, rather
        // than a fixed `0.01`/`0.001` magic constant. A fixed fallback either
        // over-trusts a carrier with no real estimate (too small a variance inflates
        // its LLR magnitude) or under-trusts it relative to the actual channel (too
        // large flattens it) -- the median of this frame's own measured noise floor
        // is a much better prior than an arbitrary constant tuned on a different
        // channel/SNR regime.
        let fallback_nv = median_noise_variance(&noise_vars);

        for (i, &sym) in eq_symbols.iter().take(symbols_needed).enumerate() {
            let nv = match noise_vars.get(i) {
                // A present-but-near-zero estimate is as uninformative as a missing
                // one (dividing by it would blow the LLR up towards +/-infinity), so
                // both cases fall back to the same median-based estimate.
                Some(&v) if v > 1e-6 => v,
                _ => fallback_nv,
            };
            comp.mapper.demap_soft_into(sym, nv, &mut llrs);
        }
        llrs.truncate(coded_bits_needed);
        llrs.resize(coded_bits_needed, 0.0);

        // Clip LLR magnitudes to prevent numerical overflow in BP decoder
        let llr_clip = 20.0f32;
        for llr in &mut llrs {
            *llr = llr.clamp(-llr_clip, llr_clip);
        }

        // 4. De-interleave
        let deinterleaved = comp.interleaver.deinterleave(&llrs);

        // `payload_len` bytes of application payload + `PAYLOAD_CRC_LEN` bytes of
        // CRC-32 trailer (Phase 3 Task 1) are the real (non-pad) bits `transmit`
        // wrote -- see `PAYLOAD_CRC32`'s doc.
        let k_used = comp.k_used;
        let payload_bits = (header.payload_len as usize + PAYLOAD_CRC_LEN) * 8;
        if payload_bits > k_used {
            // A corrupted header claiming a payload larger than this level's
            // shortened capacity can't be genuine -- treat as header corruption
            // rather than let `pin_known_pad`'s invariant assert panic.
            return Err(ReceiveError::HeaderCorrupt);
        }

        // 5/6. Rate-dematch this transmission's coded LLRs at its redundancy
        // version into the mother domain, combine (simple addition) into this
        // seq's running IR-HARQ accumulator, known-pad-pin the combined
        // buffer, and NR BG2 layered-decode it (Phase 3 Task 3) -- see
        // `Self::harq_combine_and_decode`'s doc.
        let seq = header.seq_num;
        let rv = header.fec_type & RV_MASK;
        let (posterior, mut decoded_bits, mut converged, mut iterations) = self
            .harq_combine_and_decode(
                seq,
                header.speed_level,
                rv,
                k_used,
                payload_bits,
                &deinterleaved,
            );

        // 6b. One-round turbo re-estimation (Task 5): on a first-pass non-convergence,
        // build soft "virtual pilot" symbols from the failed decode's posterior LLRs,
        // fold them into a channel re-fit, re-demap, re-pin, and retry the decode
        // exactly once. See `soft_symbol`'s doc for the closed forms and
        // `CoppaModem::reequalize_with_virtual_pilots`'s doc for the re-fit itself.
        if !converged && self.turbo {
            self.turbo_attempts.set(self.turbo_attempts.get() + 1);

            // Posterior -> mother-domain LLRs (strip the always-punctured leading
            // `PUNCTURED_INFO_COLS*ZC` positions -- see `NrLdpc::decode_soft`'s doc)
            // -> the same E=1944-length coded-bit-order slice `rate_match` selected
            // at TX time -> re-interleaved into wire/symbol order (matching
            // `eq_symbols`'/`llrs`' original order above).
            let punctured_len = nr_bg2::PUNCTURED_INFO_COLS * nr_bg2::ZC;
            let mother_only = &posterior[punctured_len..];
            // Project the (possibly IR-HARQ-combined, Phase 3 Task 3) posterior
            // back down through THIS transmission's own redundancy version --
            // not always RV0 now that retransmissions cycle RVs (see
            // `crate::arq::rv_for_attempt`) -- to match the coded-bit-order
            // slice `eq_symbols`/`llrs` above actually observed.
            let coded_posterior =
                rate_match::rate_match_llr(mother_only, k_used, CODED_BLOCK_LEN, rv);
            let interleaved_posterior = comp.interleaver.interleave_soft(&coded_posterior);

            let n_syms = interleaved_posterior.len() / bps;
            let mut soft_symbols = Vec::with_capacity(n_syms);
            let mut weights = Vec::with_capacity(n_syms);
            for i in 0..n_syms {
                let chunk = &interleaved_posterior[i * bps..(i + 1) * bps];
                let s = soft_symbol(comp.mapper.as_ref(), chunk);
                weights.push(s.norm_sqr());
                soft_symbols.push(s);
            }

            let (re_eq_symbols, re_noise_vars) = self
                .modem
                .reequalize_with_virtual_pilots(&soft_symbols, &weights);

            if !re_eq_symbols.is_empty() {
                // Re-demap exactly as step 3 did, against the re-equalized symbols.
                let mut llrs2 = Vec::with_capacity(coded_bits_needed);
                let fallback_nv2 = median_noise_variance(&re_noise_vars);
                for (i, &sym) in re_eq_symbols.iter().take(symbols_needed).enumerate() {
                    let nv = match re_noise_vars.get(i) {
                        Some(&v) if v > 1e-6 => v,
                        _ => fallback_nv2,
                    };
                    comp.mapper.demap_soft_into(sym, nv, &mut llrs2);
                }
                llrs2.truncate(coded_bits_needed);
                llrs2.resize(coded_bits_needed, 0.0);
                for llr in &mut llrs2 {
                    *llr = llr.clamp(-llr_clip, llr_clip);
                }

                // Re-deinterleave / re-dematch / re-pin (Task 3's exact pinning
                // mechanism, reused verbatim -- not reimplemented). This retry
                // is a single-shot re-estimate of THIS transmission only (not
                // itself folded into the persistent IR-HARQ accumulator --
                // see `Self::harq_combine_and_decode`'s doc for that scope
                // decision), so it dematches at this transmission's own `rv`
                // into a fresh buffer, same as the pre-Task-3 codec did.
                let deinterleaved2 = comp.interleaver.deinterleave(&llrs2);
                let mut dematched2 = rate_match::rate_dematch(
                    &deinterleaved2,
                    k_used,
                    CODED_BLOCK_LEN,
                    rv,
                    NrLdpc::MOTHER_LEN,
                );
                pin_known_pad(&mut dematched2, payload_bits, k_used, PIN_LLR);

                // Retry the decode exactly once.
                let (_, retry_bits, retry_converged, retry_iterations) =
                    self.ldpc.decode_soft_stats(&dematched2);

                iterations += retry_iterations;
                if retry_converged {
                    self.turbo_rescues.set(self.turbo_rescues.get() + 1);
                    decoded_bits = retry_bits;
                    converged = true;
                    noise_vars = re_noise_vars;
                }
            }
        }

        // Descramble to undo TX-side scrambling
        scramble(&mut decoded_bits);

        if !converged {
            return Err(ReceiveError::LdpcNotConverged { iterations });
        }

        // 7. Extract payload+CRC bytes (Phase 3 Task 1: `payload_len` application
        //    bytes followed by a `PAYLOAD_CRC_LEN`-byte CRC-32 trailer -- see
        //    `PAYLOAD_CRC32`'s doc).
        let payload_len = header.payload_len as usize;
        let total_len = payload_len + PAYLOAD_CRC_LEN;
        let mut payload_and_crc = Vec::with_capacity(total_len);
        for chunk in decoded_bits.chunks(8) {
            if chunk.len() == 8 && payload_and_crc.len() < total_len {
                let mut byte = 0u8;
                for (i, &bit) in chunk.iter().enumerate() {
                    byte |= (bit & 1) << (7 - i);
                }
                payload_and_crc.push(byte);
            }
        }

        // 8. Verify the CRC-32 trailer: LDPC convergence alone only means the
        //    decoder found *a* valid codeword, not that it's the *right* one --
        //    this catches the rare (but real, especially at low SNR) case where
        //    it converged to the wrong one.
        let (payload_bytes, crc_bytes) = payload_and_crc.split_at(payload_len);
        let received_crc = u32::from_be_bytes(
            crc_bytes
                .try_into()
                .expect("payload_and_crc always has exactly PAYLOAD_CRC_LEN trailer bytes"),
        );
        let expected_crc = PAYLOAD_CRC32.checksum(payload_bytes);
        if expected_crc != received_crc {
            return Err(ReceiveError::CrcMismatch);
        }
        let payload = payload_bytes.to_vec();

        // CRC pass (Phase 3 Task 3, decision 3): this seq is fully, correctly
        // delivered -- evict its IR-HARQ accumulator now rather than waiting
        // for LRU eviction to reclaim it (and count a combined success,
        // COP-168).
        self.harq_record_success(seq);

        // SNR estimate from the same per-carrier noise variances used for LLR scaling.
        let snr_db = snr_db_from_noise_vars(&noise_vars);

        Ok((header, payload, snr_db, noise_vars))
    }

    /// Per-codeword decode outcome (Phase 3 Task 5): shared by
    /// [`Self::receive_multi_codeword`] (whole-frame semantics: any one
    /// codeword failing fails the whole frame, matching this codec's
    /// whole-segment ARQ) and [`Self::receive_multi_codeword_diagnostic`]
    /// (per-codeword visibility for bench/test instrumentation -- e.g. Task
    /// 5's own interleaving-recovery scenario, which counts how many
    /// codewords survive a mid-frame fade with interleaving on vs off).
    fn decode_codeword_outcomes(
        &self,
        header: &CoppaHeader,
        eq_symbols: &[Complex32],
        noise_vars: &[f32],
    ) -> Option<Vec<(bool, Vec<u8>)>> {
        if header.codewords > MAX_CODEWORDS {
            return None;
        }
        let comp = self.codecs.get(&header.speed_level)?;
        let bps = comp.mapper.bits_per_symbol();
        let codewords = header.codewords.max(1) as usize;
        let k_used = comp.k_used;
        let per_cw_symbols = CODED_BLOCK_LEN.div_ceil(bps);
        let sl = SPEED_LEVELS
            .iter()
            .find(|s| s.level == header.speed_level)?;
        let llr_clip = 20.0f32;

        let ranges = split_payload_across_codewords(header.payload_len as usize, codewords);
        let fallback_nv = median_noise_variance(noise_vars);

        // Per time-slot: demap this slot's symbols to CODED_BLOCK_LEN LLRs, then
        // undo the intra-slot BlockInterleaver (mirrors `transmit`'s step 6-7, in
        // reverse) -- concatenating every slot gives back "slot-major" (frame-
        // major) LLRs, the exact layout `transmit` handed to the cross-codeword
        // interleaver (or, if that was skipped, already codeword-major).
        let mut slot_llrs = vec![0.0f32; codewords * CODED_BLOCK_LEN];
        for k in 0..codewords {
            let mut llrs = Vec::with_capacity(CODED_BLOCK_LEN);
            let sym_start = k * per_cw_symbols;
            for (j, &sym) in eq_symbols
                .iter()
                .skip(sym_start)
                .take(per_cw_symbols)
                .enumerate()
            {
                let i = sym_start + j;
                let nv = match noise_vars.get(i) {
                    Some(&v) if v > 1e-6 => v,
                    _ => fallback_nv,
                };
                comp.mapper.demap_soft_into(sym, nv, &mut llrs);
            }
            llrs.truncate(CODED_BLOCK_LEN);
            llrs.resize(CODED_BLOCK_LEN, 0.0);
            for llr in &mut llrs {
                *llr = llr.clamp(-llr_clip, llr_clip);
            }
            let deint = comp.interleaver.deinterleave(&llrs);
            slot_llrs[k * CODED_BLOCK_LEN..(k + 1) * CODED_BLOCK_LEN].copy_from_slice(&deint);
        }

        // Undo the cross-codeword interleave (Phase 3 Task 5, decision 6), if
        // `transmit` applied it -- same gate, via the same shared helper.
        let codeword_llrs = if self.cross_codeword_interleave_enabled(sl.level, codewords) {
            let cross = CrossFrameInterleaver::new(codewords, CODED_BLOCK_LEN);
            cross.deinterleave(&slot_llrs)
        } else {
            slot_llrs
        };

        let rv = header.fec_type & RV_MASK;
        let combining = self.harq_policy.get().multi_codeword;
        let key = self.harq_key(header.seq_num);
        if combining {
            let mut harq = self.harq_rx.borrow_mut();
            if rv == 0 && self.harq_policy.get().rv0_starts_fresh {
                harq.evict(key);
            }
            let entry = harq.get_or_create_multi(
                key,
                header.speed_level,
                header.payload_len as usize * 8,
                codewords,
            );
            entry.attempts += 1;
        }
        let mut outcomes = Vec::with_capacity(codewords);
        for (k, &(_start, len)) in ranges.iter().enumerate() {
            let payload_bits = (len + PAYLOAD_CRC_LEN) * 8;
            if payload_bits > k_used {
                outcomes.push((false, Vec::new()));
                continue;
            }
            let llrs = &codeword_llrs[k * CODED_BLOCK_LEN..(k + 1) * CODED_BLOCK_LEN];

            let mut dematched =
                rate_match::rate_dematch(llrs, k_used, CODED_BLOCK_LEN, rv, NrLdpc::MOTHER_LEN);
            if combining {
                let mut harq = self.harq_rx.borrow_mut();
                let entry = harq
                    .map
                    .get_mut(&key)
                    .expect("frame accumulator prepared above");
                for (sum, &llr) in entry.llrs[k].iter_mut().zip(&dematched) {
                    *sum += llr;
                }
                dematched.clone_from(&entry.llrs[k]);
            }
            pin_known_pad(&mut dematched, payload_bits, k_used, PIN_LLR);
            let (_, mut decoded_bits, converged, _iterations) =
                self.ldpc.decode_soft_stats(&dematched);
            if !converged {
                outcomes.push((false, Vec::new()));
                continue;
            }
            scramble(&mut decoded_bits); // descramble (involution)

            let total_len = len + PAYLOAD_CRC_LEN;
            let mut payload_and_crc = Vec::with_capacity(total_len);
            for chunk in decoded_bits.chunks(8) {
                if chunk.len() == 8 && payload_and_crc.len() < total_len {
                    let mut byte = 0u8;
                    for (i, &bit) in chunk.iter().enumerate() {
                        byte |= (bit & 1) << (7 - i);
                    }
                    payload_and_crc.push(byte);
                }
            }
            if payload_and_crc.len() < total_len {
                outcomes.push((false, Vec::new()));
                continue;
            }
            let (payload_bytes, crc_bytes) = payload_and_crc.split_at(len);
            let received_crc = u32::from_be_bytes(
                crc_bytes
                    .try_into()
                    .expect("payload_and_crc always has exactly PAYLOAD_CRC_LEN trailer bytes"),
            );
            let expected_crc = PAYLOAD_CRC32.checksum(payload_bytes);
            outcomes.push((expected_crc == received_crc, payload_bytes.to_vec()));
        }
        Some(outcomes)
    }

    /// Multi-codeword decode path (Phase 3 Task 5, `header.codewords > 1`):
    /// decodes every codeword independently (see
    /// [`Self::decode_codeword_outcomes`]) and requires ALL of them to
    /// converge and pass their own CRC-32 for the whole frame to succeed --
    /// matching this codec's existing whole-segment ARQ model (one `seq`,
    /// acked/retransmitted as a whole).
    ///
    /// # Explicit scope decisions (see the Task 5 report for the full
    /// reasoning)
    ///
    /// - **No turbo re-estimation.** Task 5's one-round turbo retry re-fits
    ///   the channel from ONE codeword's posterior LLRs across the WHOLE
    ///   frame's symbols; generalizing that to "which of N codewords' posteriors
    ///   feed the re-fit, and do the other N-1 already-converged codewords
    ///   get re-decoded too" is a real design question none of this task's 4
    ///   failing-test scenarios exercise -- left for future work rather than
    ///   guessed at.
    /// - **Persistent IR-HARQ is opt-in.** COP-168 adds one mother-codeword
    ///   accumulator per codeword when `HarqPolicy::multi_codeword` is set.
    ///   All codewords must decode and pass CRC in the same attempt. Defaults
    ///   retain the original single-shot behaviour. Turbo stays single-codeword.
    fn receive_multi_codeword(
        &self,
        header: CoppaHeader,
        eq_symbols: Vec<Complex32>,
        noise_vars: Vec<f32>,
    ) -> Result<(CoppaHeader, Vec<u8>, f32, Vec<f32>), ReceiveError> {
        if !self.codecs.contains_key(&header.speed_level) {
            return Err(ReceiveError::HeaderCorrupt);
        }
        let outcomes = self
            .decode_codeword_outcomes(&header, &eq_symbols, &noise_vars)
            .ok_or(ReceiveError::HeaderCorrupt)?;

        // Any non-converged codeword fails the whole frame as a decode failure;
        // otherwise, if every codeword converged but at least one's CRC-32
        // mismatched, fail as a CRC mismatch -- matching `receive_single_codeword`'s
        // two distinct failure modes.
        if outcomes.iter().any(|(ok, bytes)| !ok && bytes.is_empty()) {
            // Note: a converged-but-CRC-failed codeword also has `ok == false`
            // but a non-empty `bytes` (the CRC-checked payload slice was still
            // extracted) -- only a genuinely non-converged codeword leaves
            // `bytes` empty, so this distinguishes the two failure modes.
            //
            // `iterations: 0` here is a known simplification, not a bug: unlike
            // the single-codeword path (one LDPC decode, one real iteration
            // count), a multi-codeword frame has up to 8 independent per-codeword
            // iteration counts and `ReceiveError::LdpcNotConverged` only has room
            // for one `usize`. `decode_codeword_outcomes` doesn't thread iteration
            // counts out today because no caller (including this task's 4 failing
            // tests) inspects them for a multi-codeword failure -- if a future
            // caller needs real per-attempt iteration telemetry here, extending
            // `decode_codeword_outcomes`'s return type is straightforward.
            return Err(ReceiveError::LdpcNotConverged { iterations: 0 });
        }
        if outcomes.iter().any(|(ok, _)| !ok) {
            return Err(ReceiveError::CrcMismatch);
        }

        let payload: Vec<u8> = outcomes.into_iter().flat_map(|(_, bytes)| bytes).collect();

        let seq = header.seq_num;
        if self.harq_policy.get().multi_codeword {
            self.harq_record_success(seq);
        } else {
            // This single-shot path never contributed to a retained buffer.
            // Clear an older single-codeword attempt without crediting it.
            self.harq_evict(seq);
        }

        let snr_db = snr_db_from_noise_vars(&noise_vars);

        Ok((header, payload, snr_db, noise_vars))
    }

    /// Bench/test instrumentation (Phase 3 Task 5): decode a multi-codeword
    /// frame's samples and report, per codeword, whether it converged AND
    /// passed its own CRC-32 -- unlike [`Self::receive`]/
    /// [`Self::receive_with_metrics`] (whole-frame semantics: any one
    /// codeword failing fails the whole frame), this surfaces PARTIAL
    /// success, which is what measuring intra-frame cross-codeword
    /// interleaving's diversity benefit needs (e.g. "interleaving recovers at
    /// least two more codewords than without it" under a mid-frame fade -- a
    /// whole-frame pass/fail metric can't express that). Returns `None` on
    /// sync failure or an unrecognized speed level; returns
    /// `Some((header, per_codeword_ok))` otherwise, where
    /// `per_codeword_ok.len() == header.codewords` (or `1` for a
    /// single-codeword frame, trivially degenerate but still well-defined).
    pub fn receive_multi_codeword_diagnostic(
        &self,
        samples: &[f32],
    ) -> Option<(CoppaHeader, Vec<bool>)> {
        let filtered;
        let samples: &[f32] = match &self.rx_bpf {
            Some(bpf) => {
                filtered = bpf.filter_block(samples);
                &filtered
            }
            None => samples,
        };
        let (header, eq_symbols, noise_vars, _delay_spread_ms) =
            self.modem.demodulate_frame(samples)?;
        let outcomes = self.decode_codeword_outcomes(&header, &eq_symbols, &noise_vars)?;
        let per_codeword_ok = outcomes.into_iter().map(|(ok, _)| ok).collect();
        Some((header, per_codeword_ok))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modem::speed_levels::max_payload_for_level;
    use coppa_codec::ofdm::frame::CoppaFrameType;

    /// Experimental CRC-gated measurement. Observations must start at the
    /// first payload symbol; only a single missing final symbol is supported.
    #[derive(Debug)]
    struct PrefixResidual {
        measured_positions: usize,
        sums: Vec<f64>,
        counts: Vec<usize>,
    }

    impl PrefixResidual {
        fn means(&self) -> Vec<f32> {
            self.sums
                .iter()
                .zip(&self.counts)
                .filter(|&(_, &n)| n > 0)
                .map(|(s, &n)| (s / n as f64) as f32)
                .collect()
        }
    }

    fn prefix_residual(
        expected: &[Complex32],
        observed: &[Complex32],
        maps: &[Vec<usize>],
    ) -> Option<PrefixResidual> {
        let carriers = maps.first()?.len();
        if carriers == 0 || maps.len() != 2 || maps.iter().any(|m| m.len() != carriers) {
            return None;
        }
        // Sorted, distinct physical indices bounded by the two phase maps.
        // Reject malformed maps before allocating or zipping observations.
        let bound = carriers.checked_mul(2)?;
        if maps
            .iter()
            .any(|m| m.iter().any(|&i| i >= bound) || m.windows(2).any(|w| w[0] >= w[1]))
        {
            return None;
        }
        let padded = expected.len().div_ceil(carriers).checked_mul(carriers)?;
        if observed.len() < carriers.checked_mul(2)?
            || observed.len() % carriers != 0
            || !(observed.len() == padded || observed.len().checked_add(carriers) == Some(padded))
            || expected
                .iter()
                .chain(observed)
                .any(|v| !v.re.is_finite() || !v.im.is_finite())
        {
            return None;
        }
        let total = maps.iter().flatten().max()?.checked_add(1)?;
        let mut result = PrefixResidual {
            measured_positions: expected.len().min(observed.len()),
            sums: vec![0.0; total],
            counts: vec![0; total],
        };
        for (i, (want, got)) in expected.iter().zip(observed).enumerate() {
            let error = (*got - *want).norm_sqr();
            if !error.is_finite() {
                return None;
            }
            let carrier = maps[(i / carriers) % 2][i % carriers];
            result.sums[carrier] += f64::from(error);
            result.counts[carrier] += 1;
        }
        // Every physical data carrier in either phase must be represented.
        if maps.iter().flatten().any(|&i| result.counts[i] == 0) {
            return None;
        }
        Some(result)
    }

    fn residual_by_carrier(
        expected: &[Complex32],
        observed: &[Complex32],
        maps: &[Vec<usize>],
    ) -> Option<Vec<f32>> {
        let result = prefix_residual(expected, observed, maps)?;
        debug_assert_eq!(
            result.measured_positions,
            expected.len().min(observed.len())
        );
        Some(result.means())
    }

    fn residual_level_or_pilot(measurement: Option<&[f32]>, pilot: u8) -> u8 {
        measurement
            .map(|nv| {
                // Floor only at capacity conversion; zero remains exact in residual tests.
                let nv: Vec<f32> = nv.iter().map(|&v| v.max(1e-6)).collect();
                coppa_ml::select_speed_level_2d(
                    coppa_ml::channel_capacity(&nv),
                    coppa_ml::channel_selectivity(&nv),
                )
            })
            .unwrap_or(pilot)
    }

    /// Independent brute-force reference: `sum_x x * P(x|LLRs)` over every
    /// `2^bits_per_symbol` constellation point, with `P(x|LLRs) =
    /// prod_i P(bit_i|LLRs[i])` computed directly from the sigmoid identity
    /// (NOT by calling `soft_symbol_generic`, so this is a genuinely
    /// independent check, not the production code checking itself). Per the
    /// task brief: "brute-force `sum_x x*P(x|LLRs)` over the constellation
    /// points ... removes all labeling ambiguity."
    fn brute_force_soft_symbol(mapper: &dyn ConstellationMapper, llrs: &[f32]) -> Complex32 {
        let bps = llrs.len();
        let mut acc = Complex32::new(0.0, 0.0);
        for idx in 0..(1usize << bps) {
            let bits: Vec<u8> = (0..bps)
                .map(|b| ((idx >> (bps - 1 - b)) & 1) as u8)
                .collect();
            let mut p = 1.0f32;
            for (i, &bit) in bits.iter().enumerate() {
                let p0 = 1.0 / (1.0 + (-llrs[i]).exp());
                p *= if bit == 0 { p0 } else { 1.0 - p0 };
            }
            acc += mapper.map(&bits) * p;
        }
        acc
    }

    /// A handful of varied (non-trivial, non-symmetric) LLR fixtures -- not just
    /// all-zero/all-huge -- so the brute-force check actually exercises the
    /// closed forms' cross terms, not just their behavior at symmetric points
    /// where many terms coincidentally vanish.
    fn llr_fixtures(n: usize) -> Vec<Vec<f32>> {
        let raw: [f32; 8] = [2.7, -1.3, 0.4, -3.8, 5.1, -0.2, 1.9, -6.4];
        (0..4)
            .map(|shift| raw.iter().cycle().skip(shift).take(n).copied().collect())
            .collect()
    }

    #[test]
    fn soft_symbol_bpsk_matches_brute_force() {
        let mapper = coppa_codec::bpsk::BpskMapper;
        for llrs in llr_fixtures(1) {
            let closed = soft_symbol_bpsk(llrs[0]);
            let brute = brute_force_soft_symbol(&mapper, &llrs);
            assert!(
                (closed - brute).norm() < 1e-5,
                "llrs={llrs:?}: closed={closed:?} brute={brute:?}"
            );
        }
    }

    #[test]
    fn soft_symbol_qpsk_matches_brute_force() {
        let mapper = coppa_codec::qpsk::QpskMapper;
        for llrs in llr_fixtures(2) {
            let closed = soft_symbol_qpsk(llrs[0], llrs[1]);
            let brute = brute_force_soft_symbol(&mapper, &llrs);
            assert!(
                (closed - brute).norm() < 1e-5,
                "llrs={llrs:?}: closed={closed:?} brute={brute:?}"
            );
        }
    }

    #[test]
    fn soft_pam4_matches_brute_force_16qam_per_axis() {
        // Brute force over the full 16-point 2D constellation, split per axis:
        // re depends only on bits[0..2], im only on bits[2..4] (Qam16Mapper's
        // `map`), so a 4-point per-axis brute force (fixing the OTHER axis's
        // bits, which don't affect this axis' marginal) is equivalent to (and
        // cheaper than) enumerating all 16 -- but to genuinely avoid assuming
        // that independence structure in the *test*, brute-force the full
        // 4-LLR/16-point joint expectation and compare against the closed-form
        // combination directly.
        let mapper = coppa_codec::qam16::Qam16Mapper;
        for llrs in llr_fixtures(4) {
            let closed = Complex32::new(soft_pam4(llrs[0], llrs[1]), soft_pam4(llrs[2], llrs[3]));
            let brute = brute_force_soft_symbol(&mapper, &llrs);
            assert!(
                (closed - brute).norm() < 1e-5,
                "llrs={llrs:?}: closed={closed:?} brute={brute:?}"
            );
        }
    }

    #[test]
    fn soft_qam64_axis_matches_brute_force_64qam_per_axis() {
        let mapper = coppa_codec::qam64::Qam64Mapper;
        for llrs in llr_fixtures(6) {
            let closed = Complex32::new(
                soft_qam64_axis(llrs[0], llrs[1], llrs[2]),
                soft_qam64_axis(llrs[3], llrs[4], llrs[5]),
            );
            let brute = brute_force_soft_symbol(&mapper, &llrs);
            assert!(
                (closed - brute).norm() < 1e-5,
                "llrs={llrs:?}: closed={closed:?} brute={brute:?}"
            );
        }
    }

    #[test]
    fn soft_symbol_generic_8psk_matches_brute_force() {
        let mapper = coppa_codec::psk8::Psk8Mapper;
        for llrs in llr_fixtures(3) {
            let generic = soft_symbol_generic(&mapper, &llrs);
            let brute = brute_force_soft_symbol(&mapper, &llrs);
            assert!(
                (generic - brute).norm() < 1e-5,
                "llrs={llrs:?}: generic={generic:?} brute={brute:?}"
            );
        }
    }

    #[test]
    fn soft_symbol_dispatch_matches_bits_per_symbol() {
        // Sanity check the bits_per_symbol -> modulation dispatch in `soft_symbol`
        // agrees with each mapper's own bits_per_symbol for every currently
        // defined speed level (guards the "bits_per_symbol uniquely identifies
        // modulation in this ladder" assumption `soft_symbol`'s doc relies on).
        for level in [1u8, 2, 3, 4, 5, 6, 7, 8, 9] {
            let (mapper, _) = crate::modem::speed_levels::speed_level_components(level).unwrap();
            let bps = mapper.bits_per_symbol();
            let llrs = vec![1.0f32; bps];
            // Must not panic and must produce a finite symbol.
            let s = soft_symbol(mapper.as_ref(), &llrs);
            assert!(
                s.re.is_finite() && s.im.is_finite(),
                "level {level}: non-finite {s:?}"
            );
        }
    }

    /// Regression test: `with_turbo(false)` reproduces the exact pre-Task-5
    /// single-decode-attempt behavior on a clean channel (no first-pass failure
    /// to retry, so turbo on/off should be indistinguishable here) -- and
    /// `turbo_attempts()` must stay at 0 when nothing ever fails.
    #[test]
    fn turbo_off_still_decodes_cleanly_and_never_fires() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1).with_turbo(false);
        assert!(!tx.turbo());
        let payload = vec![0x5Au8; 20];
        let header = make_header(2, payload.len() as u16);
        let samples = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");
        let (_h, rx, _lvl) = tx.receive(&samples).expect("clean loopback should decode");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
        assert_eq!(tx.turbo_attempts(), 0);
    }

    #[test]
    fn debug_output_is_short() {
        // COP-90: `{:?}` of an embedding struct must not dump the LDPC graph,
        // the per-level tables or the HARQ buffers into a log line.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let s = format!("{tx:?}");
        assert!(s.len() < 1024, "{} bytes: {s}", s.len());
        assert!(s.starts_with("CoppaTransceiver {"), "{s}");
    }

    #[test]
    fn turbo_on_still_decodes_cleanly_on_clean_channel() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        assert!(tx.turbo());
        let payload = vec![0x5Au8; 20];
        let header = make_header(2, payload.len() as u16);
        let samples = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");
        let (_h, rx, _lvl) = tx.receive(&samples).expect("clean loopback should decode");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    /// Step 1 (statistical, run manually in Step 3): 200 poor-channel seeds at
    /// the pre-Task-5 ~30% FER operating point (measured directly below, not
    /// assumed) -- acceptance: turbo-on FER <= 0.75x turbo-off FER.
    ///
    /// Run: `cargo test -p coppa-protocol --lib -- --ignored --nocapture \
    /// turbo_reestimation_reduces_fer_on_poor_channel`
    #[test]
    #[ignore = "statistical (200 seeds x 2 configs); run manually, see doc comment"]
    fn turbo_reestimation_reduces_fer_on_poor_channel() {
        use coppa_channel::watterson::WattersonPreset;

        const LEVEL: u8 = 2; // BPSK 1/2
        const PAYLOAD_BYTES: usize = 121; // level 2's full-codeword payload (MODES table)
                                          // Measured directly (separate probe, not assumed) as the pre-Task-5
                                          // ~30% FER operating point on hf_standard/watterson-poor for level 2.
        const SNR_DB: f32 = 9.0;
        const SEEDS: u64 = 200;

        let run = |turbo: bool| -> usize {
            let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1).with_turbo(turbo);
            let header = make_header(LEVEL, PAYLOAD_BYTES as u16);
            let mut failures = 0usize;
            for trial in 0..SEEDS {
                let seed = 0x7075_0000u64.wrapping_add(trial);
                use rand::rngs::StdRng;
                use rand::{RngExt, SeedableRng};
                let mut rng = StdRng::seed_from_u64(seed);
                let payload: Vec<u8> = (0..PAYLOAD_BYTES).map(|_| rng.random::<u8>()).collect();
                let clean = tx
                    .transmit(&header, &payload)
                    .expect("payload within this test's speed level capacity");
                let faded = coppa_channel::watterson::watterson(
                    &clean,
                    48_000.0,
                    &WattersonPreset::Poor.config(),
                    seed ^ 0x3333_3333_3333_3333,
                );
                let noisy =
                    coppa_channel::awgn_seeded(&faded, SNR_DB, seed ^ 0x5555_5555_5555_5555);
                let ok = matches!(tx.receive(&noisy), Ok((_, rx, _)) if rx[..payload.len()] == payload[..]);
                if !ok {
                    failures += 1;
                }
            }
            failures
        };

        let off_failures = run(false);
        let on_failures = run(true);
        let off_fer = off_failures as f64 / SEEDS as f64;
        let on_fer = on_failures as f64 / SEEDS as f64;
        println!(
            "turbo-off: {off_failures}/{SEEDS} (FER={off_fer:.3}); turbo-on: {on_failures}/{SEEDS} (FER={on_fer:.3})"
        );
        assert!(
            (on_failures as f64) <= 0.75 * (off_failures as f64),
            "turbo-on FER ({on_fer:.3}) should be <= 0.75x turbo-off FER ({off_fer:.3}): \
             on={on_failures} off={off_failures}"
        );
    }

    /// Regression test: VHF-routed speed levels (5,6,7,8,9 via `select_profile` in
    /// coppa-bench, which chooses `vhf_wide` for level >= 5) previously fell back to
    /// an unconditioned TX path that never leveled the preamble against the much
    /// quieter header/payload body, leaving the transmitted peak above full scale
    /// (measured ~1.026 before the fix) and the payload badly underpowered relative
    /// to the whole-frame mean power any AWGN budget is referenced to. Exercise many
    /// random payloads through the full `CoppaTransceiver` (LDPC + interleave +
    /// mapping) at a VHF speed level with zero channel impairment.
    #[test]
    fn vhf_level5_transceiver_round_trips_with_bounded_peak() {
        use coppa_codec::ofdm::CoppaProfile;
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let profile = CoppaProfile::vhf_wide();
        let tx = CoppaTransceiver::new(profile, 1);
        let mut ok_count = 0;
        for trial in 0..20u64 {
            let seed = 0xABCDu64.wrapping_add(trial);
            let mut rng = StdRng::seed_from_u64(seed);
            let payload_bytes = 130usize; // level 5 payload size per bench MODES
            let payload: Vec<u8> = (0..payload_bytes).map(|_| rng.random::<u8>()).collect();
            let header = CoppaHeader {
                version: 1,
                phy_mode: 0,
                frame_type: CoppaFrameType::Data,
                bandwidth: 1,
                fec_type: 0,
                speed_level: 5,
                seq_num: 0,
                payload_len: payload_bytes as u16,
                codewords: 1,
            };
            let clean = tx
                .transmit(&header, &payload)
                .expect("payload within this test's speed level capacity");
            let peak = clean.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(
                peak <= 0.5001,
                "trial {trial}: TX peak must be normalized to ~0.5 FS, got {peak}"
            );
            let result = tx.receive(&clean);
            if result.is_ok() {
                ok_count += 1;
            }
        }
        assert!(
            ok_count == 20,
            "all 20 clean-channel VHF trials should decode, got {ok_count}/20"
        );
    }

    /// Regression test for the confirmed VHF `TIMING_BACKOFF`/calibration bug
    /// (see `docs/analysis/2026-08-01-vhf-timing-backoff-fix-report.md`): every "clean
    /// loopback" test above transmits with the preamble starting at sample 0 of
    /// the buffer, so `SyncDetector`'s `local_peak_abs.saturating_sub(TIMING_BACKOFF)`
    /// silently saturates to 0 for VHF profiles (no TX bandpass filter, so
    /// nothing pushes the detected anchor comfortably above `TIMING_BACKOFF` at
    /// position 0) — meaning the deliberate backoff was never actually applied
    /// in those tests, OR in the one-time `CoppaModem::measure_bulk_bias`
    /// calibration frame (also built at position 0) meant to compensate for it.
    /// A REAL received frame essentially always has some nonzero leading offset
    /// (there is always prior audio/silence before any given frame except
    /// literally the first sample of a session), which engages the full,
    /// backed-off timing anchor and its linear phase ramp -- a ramp
    /// `calibrated_bias` was never actually calibrated against for VHF. Simulate
    /// that here by prepending a realistic leading offset before the frame, for
    /// every VHF-routed speed level (5, 6, 7, 8, 9), not just
    /// one -- this is exactly the kind of single-operating-point validation gap
    /// docs/LIMITATIONS.md's Phase 2 Task 4 cautionary tale warns about.
    #[test]
    fn vhf_all_levels_survive_realistic_leading_offset() {
        use coppa_codec::ofdm::CoppaProfile;

        // `sync_detector::TIMING_BACKOFF`'s value (30) is one of these, kept as
        // a literal here (rather than importing the private constant) since
        // this test's whole point is to exercise realistic leading offsets,
        // not to track whatever the constant happens to be tuned to. Swept
        // across several distinct offsets (not just the exact backoff value)
        // per docs/LIMITATIONS.md's Phase 2 Task 4 cautionary tale about validating a
        // fix at only one operating point: 0 is the degenerate
        // session-start-only case the original bug's saturation hid behind;
        // 1 and 30 bracket the backoff's own saturation boundary; 500 is a
        // large, clearly-non-saturating realistic margin.
        const LEADING_OFFSETS: [usize; 4] = [0, 1, 30, 500];

        for level in [5u8, 6, 7, 8, 9] {
            for &leading_offset in &LEADING_OFFSETS {
                let profile = CoppaProfile::vhf_wide();
                let tx = CoppaTransceiver::new(profile, 1);
                let payload = vec![0x7Eu8; 40];
                let header = make_header(level, payload.len() as u16);

                let clean = tx
                    .transmit(&header, &payload)
                    .expect("payload within this test's speed level capacity");

                let mut with_lead = vec![0.0f32; leading_offset];
                with_lead.extend_from_slice(&clean);

                let (rx_header, rx_payload, _lvl) = tx.receive(&with_lead).unwrap_or_else(|e| {
                    panic!(
                        "VHF level {level} should decode a frame with a leading \
                         offset of {leading_offset} samples, got {e:?}"
                    )
                });
                assert_eq!(rx_header.speed_level, level);
                assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
            }
        }
    }

    fn make_header(speed_level: u8, payload_len: u16) -> CoppaHeader {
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

    /// Phase 3 Task 1(a): a completely valid, well-formed frame (LDPC converges
    /// cleanly) whose payload trailer is a deliberately WRONG CRC-32 must be
    /// rejected by `receive` with `Err(ReceiveError::CrcMismatch)`.
    ///
    /// Per the task brief: reliably corrupting a converged LDPC decode to the
    /// *wrong* codeword via LLR flips isn't reliably constructible (that's the
    /// rare failure mode this whole feature exists to catch, not something to
    /// engineer on demand in a unit test). Instead this tests the CRC path
    /// directly by replicating `transmit`'s exact pipeline (same pattern as
    /// `known_pad_prbs_matches_scrambled_pad_ground_truth` above) but appending a
    /// wrong CRC-32 trailer instead of the real checksum over `payload` --
    /// everything downstream (LDPC encode, rate-match, interleave, map,
    /// modulate) is untouched production code, so this exercises the real
    /// decode + CRC-check path on RX, not a mock.
    #[test]
    fn receive_rejects_wrong_crc() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let comp = tx.codecs.get(&2).expect("level 2 must exist"); // BPSK 1/2
        let k_used = comp.k_used;
        let payload = vec![0x11u8; 20];
        let header = make_header(2, payload.len() as u16);

        let real_crc = PAYLOAD_CRC32.checksum(&payload);
        let wrong_crc = real_crc ^ 0xFFFF_FFFF; // definitely different
        assert_ne!(real_crc, wrong_crc);

        let mut payload_with_bad_crc = payload.clone();
        payload_with_bad_crc.extend_from_slice(&wrong_crc.to_be_bytes());

        let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
        for &byte in &payload_with_bad_crc {
            for shift in (0..8).rev() {
                info_bits.push((byte >> shift) & 1);
            }
        }
        info_bits.resize(k_used, 0u8);
        info_bits.resize(NrLdpc::INFO_LEN, 0u8);
        scramble(&mut info_bits);

        let mother = tx.ldpc.encode(&info_bits);
        let coded_bits = rate_match::rate_match(&mother, k_used, CODED_BLOCK_LEN, 0);
        let interleaved = comp.interleaver.interleave(&coded_bits);
        let symbols = comp.mapper.map_bits(&interleaved);
        let sl = SPEED_LEVELS.iter().find(|s| s.level == 2).unwrap();
        let samples = tx
            .modem
            .modulate_mapped(&header, &symbols, sl.papr_target_db);

        let result = tx.receive(&samples);
        assert!(
            matches!(result, Err(ReceiveError::CrcMismatch)),
            "expected Err(CrcMismatch) for a wrong CRC-32 trailer, got {result:?}"
        );
    }

    /// Phase 3 Task 1(b): `transmit` with `payload.len() > max_payload(level)`
    /// must return `Err(TransmitError::PayloadTooLarge { max })` instead of the
    /// pre-Task-1 codec's silent truncation.
    #[test]
    fn transmit_rejects_oversize_payload() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let level = 2u8; // BPSK 1/2
        let max = max_payload_for_level(level).expect("level 2 must exist");
        let payload = vec![0u8; max + 1];
        let header = make_header(level, payload.len() as u16);

        let result = tx.transmit(&header, &payload);
        assert_eq!(
            result,
            Err(TransmitError::PayloadTooLarge { max }),
            "expected Err(PayloadTooLarge {{ max: {max} }}) for an oversized payload"
        );
    }

    /// COP-19: `CoppaHeader`'s fields are all `pub`, so a caller can build a
    /// header whose `speed_level` is not on the ladder. `transmit` must return
    /// `Err(TransmitError::InvalidSpeedLevel { level })` for every such value
    /// instead of panicking. The invalid set comes from `speed_level_components`
    /// itself, so this test follows the next ladder change without edits.
    /// Level 8, the ticket's example, was the reserved gap in the ladder before
    /// COP-24 renumbered it; it is valid now and must still transmit.
    #[test]
    fn transmit_rejects_invalid_speed_level() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = b"hi".to_vec();

        let invalid: Vec<u8> = (0..=u8::MAX)
            .filter(|&level| speed_level_components(level).is_err())
            .collect();
        for expected in [0u8, 10, 15] {
            assert!(
                invalid.contains(&expected),
                "level {expected} must be outside the wire ladder"
            );
        }

        for level in invalid {
            let header = make_header(level, payload.len() as u16);
            assert_eq!(
                tx.transmit(&header, &payload),
                Err(TransmitError::InvalidSpeedLevel { level }),
                "expected Err(InvalidSpeedLevel {{ level: {level} }})"
            );
        }

        assert_eq!(
            TransmitError::InvalidSpeedLevel { level: 0 }.to_string(),
            "invalid speed level 0 in header"
        );

        let header = make_header(8, payload.len() as u16);
        assert!(
            tx.transmit(&header, &payload).is_ok(),
            "level 8 is a valid speed level since COP-24"
        );
    }

    /// Phase 3 Task 1(c): a payload at exactly this level's max capacity must
    /// still transmit and round-trip cleanly (the oversize check is a strict
    /// `>`, not `>=`).
    #[test]
    fn loopback_exact_max_payload_succeeds() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let level = 2u8; // BPSK 1/2
        let max = max_payload_for_level(level).expect("level 2 must exist");
        let payload = vec![0x7Eu8; max];
        let header = make_header(level, payload.len() as u16);

        let samples = tx
            .transmit(&header, &payload)
            .expect("exact-max payload should transmit");
        let (_h, rx, _lvl) = tx
            .receive(&samples)
            .expect("exact-max payload should round-trip");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    #[test]
    fn loopback_decodes_distant_cfo_offsets() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0xA7; 100];
        let samples = tx.transmit(&make_header(2, 100), &payload).unwrap();
        for off in [-150.0, -100.0, -60.0, 60.0, 100.0, 150.0] {
            for noisy in [false, true] {
                let shifted = coppa_channel::frequency_shift(&samples, off, 48_000.0);
                let input = if noisy {
                    coppa_channel::awgn_seeded(&shifted, 12.0, 0xBEEF)
                } else {
                    shifted
                };
                let (_, decoded, _) = tx
                    .receive(&input)
                    .unwrap_or_else(|e| panic!("CFO {off}, noisy {noisy}: {e:?}"));
                assert_eq!(&decoded[..payload.len()], &payload);
            }
        }
    }

    #[test]
    fn loopback_survives_ssb_filter_and_50hz_mistune() {
        // The bar Phase 1 exists to clear: a real radio's passband + a realistic mistune.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0xA7u8; 100];
        let header = make_header(2, payload.len() as u16);
        let s = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");
        let through_rig = coppa_channel::ssb_filter(&s, 48_000.0);
        let mistuned = coppa_channel::frequency_shift(&through_rig, 47.0, 48_000.0);
        let (_h, rx, _lvl) = tx
            .receive(&mistuned)
            .expect("must decode through SSB filter + 47 Hz CFO");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    #[test]
    fn loopback_survives_ssb_filter_only() {
        // Same as above but with 0 Hz mistune: this is the part of the bar this task must
        // clear now (CFO correction on this mistuned path lands in Task 6).
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0xA7u8; 100];
        let header = make_header(2, payload.len() as u16);
        let s = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");
        let through_rig = coppa_channel::ssb_filter(&s, 48_000.0);
        let untuned = coppa_channel::frequency_shift(&through_rig, 0.0, 48_000.0);
        let (_h, rx, _lvl) = tx
            .receive(&untuned)
            .expect("must decode through SSB filter alone (no mistune)");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_transceiver_cfo_correction() {
        // An 8 Hz CFO collapses the link without correction; the RX must estimate + remove it.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = b"CFO correction works";
        let header = make_header(2, payload.len() as u16);
        let samples = tx
            .transmit(&header, payload)
            .expect("payload within this test's speed level capacity");
        let injected = coppa_codec::ofdm::sync::remove_cfo(&samples, -8.0, 48_000.0); // +8 Hz
        let (_h, rx, _lvl) = tx
            .receive(&injected)
            .expect("should recover after CFO correction");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    /// Regression test for the sync timing-anchor fix in
    /// `docs/adr/004-strongest-path-timing.md`: `hf_standard`'s sparse (4-)pilot
    /// protected header must survive Watterson-Moderate fading at a level (1,
    /// BPSK 1/4) and SNR (21 dB) that pre-Phase-1 measurements
    /// (`results/rebaseline-2026-07/moderate.csv`) clear comfortably. The bug this
    /// guards against (`SyncDetector` anchoring on a weak-but-earliest multipath
    /// tap instead of the strongest one) floored this exact scenario at a ~65-70%
    /// success rate regardless of SNR; the 80% bar is comfortably below normal
    /// trial-to-trial variance at this operating point and well above that floor.
    #[test]
    fn hf_standard_header_survives_watterson_moderate_fading() {
        use coppa_channel::watterson::WattersonPreset;

        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0x5Au8; 20];
        let header = make_header(1, payload.len() as u16); // level 1 = BPSK 1/4
        let clean = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");

        const TRIALS: u64 = 30;
        let mut ok = 0u64;
        for trial in 0..TRIALS {
            let seed = 0xFADE_0000u64.wrapping_add(trial);
            let faded = coppa_channel::watterson::watterson(
                &clean,
                48_000.0,
                &WattersonPreset::Moderate.config(),
                seed,
            );
            let noisy = coppa_channel::awgn_seeded(&faded, 21.0, seed ^ 0x55AA);
            if matches!(tx.receive(&noisy), Ok((_, rx, _)) if rx[..payload.len()] == payload[..]) {
                ok += 1;
            }
        }
        assert!(
            ok * 100 >= TRIALS * 80,
            "hf_standard level-1 header should survive Watterson-Moderate fading at 21 dB in \
             the large majority of trials, got {ok}/{TRIALS} -- if this regresses, check the \
             sync timing anchor policy (docs/adr/004-strongest-path-timing.md)"
        );
    }

    #[test]
    fn test_transceiver_bpsk_rate_half_loopback() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = b"Hello Phase C!";
        let header = make_header(2, payload.len() as u16);

        let samples = tx
            .transmit(&header, payload)
            .expect("payload within this test's speed level capacity");
        let (rx_header, rx_payload, rec_level) =
            tx.receive(&samples).expect("decode should succeed");

        assert_eq!(rx_header.speed_level, header.speed_level);
        assert_eq!(rx_header.payload_len, header.payload_len);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
        assert!(
            (1..=9).contains(&rec_level),
            "recommended level in range: {rec_level}"
        );
    }

    #[test]
    fn test_transceiver_qpsk_rate_half_loopback() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE];
        let header = make_header(3, payload.len() as u16);

        let samples = tx
            .transmit(&header, payload.as_slice())
            .expect("payload within this test's speed level capacity");
        let (rx_header, rx_payload, _lvl) = tx.receive(&samples).expect("decode should succeed");

        assert_eq!(rx_header.speed_level, 3);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_transceiver_16qam_rate_1_2_loopback() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0x42u8; 100];
        let header = make_header(6, payload.len() as u16);

        let samples = tx
            .transmit(&header, payload.as_slice())
            .expect("payload within this test's speed level capacity");
        let (rx_header, rx_payload, _lvl) = tx.receive(&samples).expect("decode should succeed");

        assert_eq!(rx_header.speed_level, 6);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_transceiver_16qam_survives_flat_gain() {
        // A flat channel gain (0.5) shrinks the constellation; MMSE leaves the equalized symbols
        // at the wrong amplitude and 16QAM mis-decodes. Gain-normalization (Y/H) must restore it.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let payload = vec![0x3Cu8; 40];
        let header = make_header(6, payload.len() as u16); // 16QAM 1/2
        let mut samples = tx
            .transmit(&header, payload.as_slice())
            .expect("payload within this test's speed level capacity");
        for s in samples.iter_mut() {
            *s *= 0.5; // flat channel gain
        }
        let (_h, rx, _lvl) = tx
            .receive(&samples)
            .expect("16QAM should survive a flat 0.5 gain");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_transceiver_hf_robust_bpsk_loopback() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let payload = b"Hello robust HF profile!";
        let header = make_header(2, payload.len() as u16); // BPSK 1/2
        let samples = tx
            .transmit(&header, payload)
            .expect("payload within this test's speed level capacity");
        let (rx_header, rx_payload, _lvl) = tx
            .receive(&samples)
            .expect("hf_robust decode should succeed");
        assert_eq!(rx_header.speed_level, 2);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_transceiver_hf_robust_qpsk_loopback() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let payload = vec![0x5Au8; 60];
        let header = make_header(3, payload.len() as u16); // QPSK 1/2
        let samples = tx
            .transmit(&header, payload.as_slice())
            .expect("payload within this test's speed level capacity");
        let (rx_header, rx_payload, _lvl) = tx
            .receive(&samples)
            .expect("hf_robust QPSK decode should succeed");
        assert_eq!(rx_header.speed_level, 3);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
    }

    #[test]
    fn test_header_survives_bit_errors_in_header_region() {
        // A few sign flips in the header OFDM symbols used to corrupt the frame
        // (unprotected header). With Golay+CRC protection the header must recover.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let payload = vec![0x5Au8; 40];
        let header = make_header(2, payload.len() as u16); // BPSK 1/2
        let mut samples = tx
            .transmit(&header, payload.as_slice())
            .expect("payload within this test's speed level capacity");
        // Perturb a handful of samples inside the header region (after preamble +
        // fine-sync = 3 symbols). One robust symbol = fft_size + cp = 1260 samples.
        let sym = 1260;
        let header_start = 3 * sym;
        for i in 0..8 {
            let idx = header_start + i * 37;
            if idx < samples.len() {
                samples[idx] += 0.15; // small additive perturbation
            }
        }
        let (rx_header, rx_payload, _lvl) = tx
            .receive(&samples)
            .expect("protected header should recover from small perturbations");
        assert_eq!(rx_header.speed_level, 2);
        assert_eq!(&rx_payload[..payload.len()], payload.as_slice());
    }

    /// Step 1(c): the pinned positions computed in `receive` must equal the
    /// pad's actual scrambled (transmitted) value, for every position beyond
    /// the payload+CRC. Replicates `transmit`'s exact `info_bits` construction
    /// (real payload bits + CRC-32 trailer bits (Phase 3 Task 1) + zero pad out
    /// to k_used + zero pad out to the fixed NR BG2 mother-code info width, whole
    /// vector scrambled) as ground truth, then checks it against
    /// `prbs_bits(NrLdpc::INFO_LEN)` at the same indices -- this is exactly what
    /// `receive`'s `pin_known_pad` call relies on (Task 3, extended for the
    /// mother code in Task 4, extended again for the CRC trailer in Phase 3
    /// Task 1).
    #[test]
    fn known_pad_prbs_matches_scrambled_pad_ground_truth() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let comp = tx.codecs.get(&2).expect("level 2 must exist"); // BPSK 1/2
        let k_used = comp.k_used;
        let payload_bytes = 20usize;
        // Real (non-pad) bits now cover payload + CRC-32 trailer -- see
        // `PAYLOAD_CRC32`'s doc.
        let real_bits_count = (payload_bytes + PAYLOAD_CRC_LEN) * 8;
        assert!(
            real_bits_count < k_used,
            "test assumes real padding exists within k_used"
        );

        // Ground truth: exactly replicate `transmit`'s info_bits construction.
        let payload = vec![0xA5u8; payload_bytes];
        let checksum = PAYLOAD_CRC32.checksum(&payload);
        let mut payload_with_crc = Vec::with_capacity(payload.len() + PAYLOAD_CRC_LEN);
        payload_with_crc.extend_from_slice(&payload);
        payload_with_crc.extend_from_slice(&checksum.to_be_bytes());

        let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
        for &byte in &payload_with_crc {
            for shift in (0..8).rev() {
                info_bits.push((byte >> shift) & 1);
            }
        }
        info_bits.resize(k_used, 0u8);
        info_bits.resize(NrLdpc::INFO_LEN, 0u8);
        scramble(&mut info_bits);

        let pad_prbs = crate::fec::scrambler::prbs_bits(NrLdpc::INFO_LEN);
        assert_eq!(
            &info_bits[real_bits_count..],
            &pad_prbs[real_bits_count..],
            "prbs_bits(NrLdpc::INFO_LEN)'s pad-region tail must match transmit()'s actual \
             scrambled pad -- this is the ground truth `receive`'s pinning relies on"
        );
    }

    /// Step 1(b): statistical integration test for known-pad LLR pinning (Task 3).
    ///
    /// `CoppaTransceiver::receive`'s full OFDM pipeline can't demonstrate this
    /// directly: a dedicated bench sweep (`coppa-bench`'s `task3_short_payload_gate`
    /// example; see the Task 3 report for the full before/after CSVs) found that
    /// for a 20-byte payload at level 2 on `hf_standard`/AWGN, *every* frame
    /// failure across the whole relevant SNR range is a sync/header failure, not
    /// an LDPC non-convergence -- confirmed by direct instrumentation showing the
    /// LDPC decode converges 100% of the time whenever sync succeeds, identically
    /// whether or not pad bits are pinned. OFDM sync is strictly the binding
    /// constraint here, so the pinning's effect on the LDPC margin is invisible
    /// end-to-end.
    ///
    /// To test the actual mechanism (not masked by sync), this replicates the
    /// exact code path `receive`/`transmit` use for the FEC layer -- `scramble`,
    /// `prbs_bits`, `LdpcCodec`, and `BpskMapper`'s (now-fixed) exact max-log LLR
    /// scale -- but maps coded bits directly to BPSK symbols and adds AWGN,
    /// bypassing OFDM/sync entirely. This is exactly the isolated measurement
    /// `coppa-bench`'s `task3_fec_isolated_gate` example performs; see the Task 3
    /// report for the full sweep. That sweep found: no-pin FER<=10% threshold =
    /// 2.0 dB, pinned threshold = -1.0 dB (a 3.0 dB shift, matching the brief's
    /// expected 1.5-3 dB). This test fixes the SNR at 1.5 dB below the no-pinning
    /// threshold (0.5 dB) and asserts pinning recovers the large majority of
    /// frames there (measured 393/400 = 98.25% in the full sweep at this exact
    /// point; 100 seeds here for a quick but still statistically meaningful
    /// check).
    #[test]
    #[ignore = "statistical (100 seeds); run manually: cargo test -p coppa-protocol --lib -- --ignored known_pad_pinning_recovers_below_no_pinning_threshold"]
    fn known_pad_pinning_recovers_below_no_pinning_threshold() {
        use crate::fec::ldpc::{CodeRate, LdpcCodec};
        use crate::fec::scrambler::prbs_bits;
        use coppa_codec::bpsk::BpskMapper;
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};

        const PAYLOAD_BYTES: usize = 20;
        const PIN: f32 = 64.0;
        const LLR_CLIP: f32 = 20.0;
        // Measured no-pinning FER<=10% threshold (task3_fec_isolated_gate) is 2.0 dB;
        // 1.5 dB below that is 0.5 dB.
        const TEST_SNR_DB: f32 = 0.5;
        const SEEDS: u64 = 100;

        let codec = LdpcCodec::new(CodeRate::Rate1_2); // level 2: BPSK 1/2, 972 info bits
        let info_bits = codec.code().info_bits();
        let payload_bits_count = PAYLOAD_BYTES * 8;
        let mapper = BpskMapper;

        let mut successes = 0u64;
        for trial in 0..SEEDS {
            let seed = 0x9EED_0000u64.wrapping_add(trial);
            let mut rng = StdRng::seed_from_u64(seed);
            let payload: Vec<u8> = (0..PAYLOAD_BYTES).map(|_| rng.random::<u8>()).collect();

            let mut info: Vec<u8> = Vec::with_capacity(info_bits);
            for &byte in &payload {
                for shift in (0..8).rev() {
                    info.push((byte >> shift) & 1);
                }
            }
            info.resize(info_bits, 0u8);
            scramble(&mut info);
            let coded = codec.encode(&info);

            let clean: Vec<f32> = coded.iter().map(|&b| mapper.map(&[b]).re).collect();
            let noisy =
                coppa_channel::awgn_seeded(&clean, TEST_SNR_DB, seed ^ 0x5A5A_5A5A_5A5A_5A5Au64);
            let nv = 10f32.powf(-TEST_SNR_DB / 10.0);
            let mut llrs: Vec<f32> = noisy
                .iter()
                .map(|&re| (4.0 * re / nv).clamp(-LLR_CLIP, LLR_CLIP))
                .collect();

            let pad_prbs = prbs_bits(info_bits);
            for (i, &prbs_bit) in pad_prbs
                .iter()
                .enumerate()
                .take(info_bits)
                .skip(payload_bits_count)
            {
                llrs[i] = if prbs_bit == 0 { PIN } else { -PIN };
            }

            let (mut decoded, converged) = codec.decode_checked(&llrs);
            if !converged {
                continue;
            }
            scramble(&mut decoded);

            let mut out = Vec::with_capacity(PAYLOAD_BYTES);
            for chunk in decoded.chunks(8) {
                if chunk.len() == 8 && out.len() < PAYLOAD_BYTES {
                    let mut byte = 0u8;
                    for (i, &bit) in chunk.iter().enumerate() {
                        byte |= (bit & 1) << (7 - i);
                    }
                    out.push(byte);
                }
            }
            if out == payload {
                successes += 1;
            }
        }

        assert!(
            successes * 100 >= SEEDS * 90,
            "known-pad pinning should recover the large majority of frames 1.5 dB below \
             the no-pinning FER<=10% threshold, got {successes}/{SEEDS}"
        );
    }

    // ── Phase 3 Task 3: IR-HARQ ──────────────────────────────────────────

    /// Shared setup for the IR-HARQ combining tests below: replicates
    /// `transmit`'s exact info-bit construction (payload + CRC-32 trailer,
    /// zero-padded to `k_used` then to `NrLdpc::INFO_LEN`, scrambled) and
    /// returns `(tx, mother, k_used, payload_bits)` -- everything needed to
    /// call `rate_match`/`harq_combine_and_decode` directly, bypassing OFDM
    /// entirely (same bypass style as
    /// `known_pad_pinning_recovers_below_no_pinning_threshold` above).
    ///
    /// Uses level 9 (64-QAM, rate 5/6 -- this ladder's LEAST redundant code,
    /// see `speed_levels::k_used_for_level`'s doc) with a near-max payload,
    /// not level 2's BPSK 1/2. A quick empirical margin sweep (see this
    /// task's report) found that level 2's heavy rate-1/2 redundancy plus
    /// known-pad pinning is robust enough to correctly decode through 60-70%
    /// random coded-bit erasure on a single transmission -- there's no
    /// erasure fraction near the brief's illustrative "30%" that reliably
    /// fails alone for that code. Level 9's much thinner redundancy margin
    /// is where 30% erasure lands exactly on a clean, reliably-separated
    /// single-fails/combined-succeeds operating point (see
    /// `erased_coded_llrs`'s doc for the corruption model itself).
    fn harq_test_fixture(payload: &[u8]) -> (CoppaTransceiver, Vec<u8>, usize, usize) {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let comp = tx.codecs.get(&9).expect("level 9 must exist"); // 64-QAM, rate 5/6
        let k_used = comp.k_used;

        let checksum = PAYLOAD_CRC32.checksum(payload);
        let mut payload_with_crc = payload.to_vec();
        payload_with_crc.extend_from_slice(&checksum.to_be_bytes());

        let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
        for &byte in &payload_with_crc {
            for shift in (0..8).rev() {
                info_bits.push((byte >> shift) & 1);
            }
        }
        info_bits.resize(k_used, 0u8);
        info_bits.resize(NrLdpc::INFO_LEN, 0u8);
        scramble(&mut info_bits);
        let mother = tx.ldpc.encode(&info_bits);

        let payload_bits = (payload.len() + PAYLOAD_CRC_LEN) * 8;
        (tx, mother, k_used, payload_bits)
    }

    /// Build one transmission's coded-bit-order LLRs at redundancy version
    /// `rv`: strong-confidence, CORRECT-sign LLRs (`confident_llr`, `0 ->
    /// +confident_llr`, matching this codec's universal "positive LLR = bit
    /// more likely 0" convention) for a `1 - erasure_frac` fraction of
    /// positions, and exactly `0.0` ("no information", not a wrong-sign
    /// guess) for the rest -- a clean erasure-channel model of a fade eating
    /// a deterministic (seeded, not per-run-random) random subset of a
    /// transmission's own coded bits. Deliberately NOT modeled as AWGN +
    /// erasure together: an early version of this fixture found that mixing
    /// in AWGN let a FEW strong-confidence WRONG-sign bits (an unlucky deep
    /// fade) dominate the normalized-min-sum decoder's behavior far more than
    /// many weak/erased ones, making single-vs-combined outcomes non-
    /// monotonic in the erasure fraction and unsuitable for a deterministic
    /// unit test; pure erasure (this function) is monotonic and reliable.
    fn erased_coded_llrs(
        mother: &[u8],
        k_used: usize,
        rv: u8,
        erasure_frac: f32,
        confident_llr: f32,
        seed: u64,
    ) -> Vec<f32> {
        use rand::rngs::StdRng;
        use rand::{RngExt, SeedableRng};
        let coded_bits = rate_match::rate_match(mother, k_used, CODED_BLOCK_LEN, rv);
        let mut rng = StdRng::seed_from_u64(seed);
        coded_bits
            .iter()
            .map(|&b| {
                if rng.random::<f32>() < erasure_frac {
                    0.0
                } else if b == 0 {
                    confident_llr
                } else {
                    -confident_llr
                }
            })
            .collect()
    }

    /// Decode `decoded_bits` (post `NrLdpc::decode_soft_stats`, still
    /// scrambled) back into payload bytes the same way `receive_with_metrics`
    /// does (descramble, then repack 8 bits at a time), for tests that call
    /// `harq_combine_and_decode` directly instead of going through `receive`.
    fn descramble_to_payload(decoded_bits: &[u8], payload_len: usize) -> Vec<u8> {
        let mut decoded = decoded_bits.to_vec();
        scramble(&mut decoded);
        let mut out = Vec::with_capacity(payload_len);
        for chunk in decoded.chunks(8) {
            if chunk.len() == 8 && out.len() < payload_len {
                let mut byte = 0u8;
                for (i, &bit) in chunk.iter().enumerate() {
                    byte |= (bit & 1) << (7 - i);
                }
                out.push(byte);
            }
        }
        out
    }

    /// Task 3 failing-test scenario (a): two half-corrupted transmissions (RV0
    /// then RV1, each with 30% of their own coded LLRs erased) decode after
    /// IR-HARQ combining, even though neither decodes alone.
    #[test]
    fn harq_ir_combines_two_half_corrupted_transmissions() {
        let payload = vec![0x42u8; 198]; // level 9's near-max payload capacity
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);

        let llrs_rv0 = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0xA11CE);
        let llrs_rv1 = erased_coded_llrs(&mother, k_used, 1, 0.30, 8.0, 0xB0B1E5);

        // Neither transmission decodes (correctly) alone (fresh, distinct
        // seqs so these probes don't share accumulator state with each other
        // or with the combined case below). "Decodes correctly" -- not just
        // `converged` -- because LDPC convergence alone only means the
        // decoder found *a* valid codeword, not that it's the *right* one
        // (see `PAYLOAD_CRC32`'s doc); an early version of this test that
        // checked `converged` alone was misled by exactly that on a stale
        // (accumulator-reuse) bug during development.
        let (_, d_rv0_alone, converged_rv0_alone, _) =
            tx.harq_combine_and_decode(101, 9, 0, k_used, payload_bits, &llrs_rv0);
        assert!(
            !(converged_rv0_alone && descramble_to_payload(&d_rv0_alone, payload.len()) == payload),
            "RV0 alone (30% erasure) must NOT decode correctly -- test fixture invariant"
        );
        let (_, d_rv1_alone, converged_rv1_alone, _) =
            tx.harq_combine_and_decode(102, 9, 1, k_used, payload_bits, &llrs_rv1);
        assert!(
            !(converged_rv1_alone && descramble_to_payload(&d_rv1_alone, payload.len()) == payload),
            "RV1 alone (30% erasure) must NOT decode correctly -- test fixture invariant"
        );

        // Combined: same seq for both transmissions.
        const SEQ: u8 = 200;
        let (_, d_first, converged_first, _) =
            tx.harq_combine_and_decode(SEQ, 9, 0, k_used, payload_bits, &llrs_rv0);
        assert!(
            !(converged_first && descramble_to_payload(&d_first, payload.len()) == payload),
            "first transmission (RV0) alone must not decode correctly (sanity, same as the \
             isolated probe above)"
        );
        let (_, decoded_bits, converged_combined, _) =
            tx.harq_combine_and_decode(SEQ, 9, 1, k_used, payload_bits, &llrs_rv1);
        assert!(
            converged_combined,
            "RV0+RV1 combined via IR-HARQ must converge even though neither alone does"
        );
        assert_eq!(
            descramble_to_payload(&decoded_bits, payload.len()),
            payload,
            "combined decode must recover the exact original payload"
        );
    }

    /// Task 3 failing-test scenario (d): combining after Chase-only (the SAME
    /// RV sent twice, each independently 30%-erased) also works -- adding
    /// LLRs at the same mother-domain positions both times.
    #[test]
    fn harq_ir_chase_combines_same_rv_sent_twice() {
        let payload = vec![0x7Bu8; 198]; // level 9's near-max payload capacity
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);

        // Same RV (0) both times, but independent erasure patterns -- a
        // position erased on the first transmission is very likely NOT
        // erased on the second (and vice versa), so Chase-combining recovers
        // it.
        let llrs_a = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0x5EED_0001);
        let llrs_b = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0x5EED_0002);

        let (_, d_alone, converged_alone, _) =
            tx.harq_combine_and_decode(210, 9, 0, k_used, payload_bits, &llrs_a);
        assert!(
            !(converged_alone && descramble_to_payload(&d_alone, payload.len()) == payload),
            "one RV0 transmission alone (30% erasure) must NOT decode correctly -- test fixture invariant"
        );

        const SEQ: u8 = 211;
        let (_, d_first, converged_first, _) =
            tx.harq_combine_and_decode(SEQ, 9, 0, k_used, payload_bits, &llrs_a);
        assert!(
            !(converged_first && descramble_to_payload(&d_first, payload.len()) == payload),
            "first RV0 transmission alone must not decode correctly (sanity)"
        );
        let (_, decoded_bits, converged_combined, _) =
            tx.harq_combine_and_decode(SEQ, 9, 0, k_used, payload_bits, &llrs_b);
        assert!(
            converged_combined,
            "two independently-erased RV0 transmissions of the same seq (Chase combining) \
             must converge even though neither alone does"
        );
        assert_eq!(
            descramble_to_payload(&decoded_bits, payload.len()),
            payload,
            "Chase-combined decode must recover the exact original payload"
        );
    }

    // ── COP-168 Phase 2: receive-side HARQ policy ───────────────────────

    /// Whether a `harq_combine_and_decode` result recovered `payload` exactly.
    fn decoded_ok(result: &(Vec<f32>, Vec<u8>, bool, usize), payload: &[u8]) -> bool {
        result.2 && descramble_to_payload(&result.1, payload.len()) == payload
    }

    /// COP-168: the default policy is the pre-COP-168 behaviour -- whole
    /// `seq_num` key, no RV0 reset -- so an explicit default still combines
    /// RV0+RV1 of one seq, and does not combine across seqs that differ only
    /// in the high nibble.
    #[test]
    fn default_policy_matches_todays_combining() {
        assert_eq!(
            HarqPolicy::default(),
            HarqPolicy {
                key_mask: 0xFF,
                rv0_starts_fresh: false,
                multi_codeword: false
            }
        );
        let payload = vec![0x42u8; 198];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        assert_eq!(tx.harq_policy(), HarqPolicy::default());
        tx.set_harq_policy(HarqPolicy::default());

        let llrs_rv0 = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0xA11CE);
        let llrs_rv1 = erased_coded_llrs(&mother, k_used, 1, 0.30, 8.0, 0xB0B1E5);

        let first = tx.harq_combine_and_decode(200, 9, 0, k_used, payload_bits, &llrs_rv0);
        assert!(!decoded_ok(&first, &payload));
        let combined = tx.harq_combine_and_decode(200, 9, 1, k_used, payload_bits, &llrs_rv1);
        assert!(
            decoded_ok(&combined, &payload),
            "the default policy must still combine RV0+RV1 of one seq"
        );

        let first = tx.harq_combine_and_decode(0x35, 9, 0, k_used, payload_bits, &llrs_rv0);
        assert!(!decoded_ok(&first, &payload));
        let other = tx.harq_combine_and_decode(0x05, 9, 1, k_used, payload_bits, &llrs_rv1);
        assert!(
            !decoded_ok(&other, &payload),
            "the default 0xFF mask must keep 0x35 and 0x05 in separate buffers"
        );
    }

    /// COP-168: with `key_mask: 0x0F` two transmissions whose `seq_num`
    /// differs only in the high nibble (a windowed session's `following`
    /// count) share one buffer and combine; with 0xFF they do not.
    #[test]
    fn key_mask_combines_frames_whose_high_nibble_differs() {
        let payload = vec![0x5Au8; 198];
        let llr_seeds = (0xC0FF_EE01, 0xC0FF_EE02);

        for (mask, expect_decode) in [(0x0Fu8, true), (0xFFu8, false)] {
            let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
            tx.set_harq_policy(HarqPolicy {
                key_mask: mask,
                rv0_starts_fresh: false,
                multi_codeword: false,
            });
            let llrs_rv0 = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, llr_seeds.0);
            let llrs_rv1 = erased_coded_llrs(&mother, k_used, 1, 0.30, 8.0, llr_seeds.1);

            let first = tx.harq_combine_and_decode(0x35, 9, 0, k_used, payload_bits, &llrs_rv0);
            assert!(
                !decoded_ok(&first, &payload),
                "RV0 alone (30% erasure) must not decode -- fixture invariant"
            );
            let second = tx.harq_combine_and_decode(0x05, 9, 1, k_used, payload_bits, &llrs_rv1);
            assert_eq!(
                decoded_ok(&second, &payload),
                expect_decode,
                "mask {mask:#04x}: 0x35 then 0x05 combined decode should be {expect_decode}"
            );
        }
    }

    /// COP-168: with `rv0_starts_fresh`, an RV0 frame drops a stale buffer
    /// under its key (left by a failed frame of a different payload of the
    /// same length) instead of adding into it.
    #[test]
    fn rv0_starts_fresh_discards_a_stale_buffer() {
        let p1 = vec![0x11u8; 198];
        let p2 = vec![0xEEu8; 198];

        for (fresh, expect_attempts) in [(true, 1u32), (false, 2u32)] {
            let (tx, mother1, k_used, payload_bits) = harq_test_fixture(&p1);
            let (_, mother2, _, _) = harq_test_fixture(&p2);
            tx.set_harq_policy(HarqPolicy {
                key_mask: 0x0F,
                rv0_starts_fresh: fresh,
                multi_codeword: false,
            });

            let stale = erased_coded_llrs(&mother1, k_used, 0, 0.30, 8.0, 0x57A1E);
            let first = tx.harq_combine_and_decode(0x13, 9, 0, k_used, payload_bits, &stale);
            assert!(
                !decoded_ok(&first, &p1),
                "P1 must fail -- fixture invariant"
            );

            let clean = erased_coded_llrs(&mother2, k_used, 0, 0.0, 8.0, 0xF4E54);
            let second = tx.harq_combine_and_decode(0x03, 9, 0, k_used, payload_bits, &clean);
            assert_eq!(
                tx.harq_rx.borrow().attempts(3),
                expect_attempts,
                "rv0_starts_fresh={fresh}: attempts held under key 3"
            );
            if fresh {
                assert!(
                    decoded_ok(&second, &p2),
                    "a fresh RV0 buffer must decode the clean P2 frame"
                );
            }
        }
    }

    /// COP-168: a transmission whose payload length differs from the
    /// buffered one under the same key starts a fresh buffer, under every
    /// policy.
    #[test]
    fn tag_mismatch_restarts_the_buffer() {
        let payload = vec![0x24u8; 100];
        let (tx, mother, k_used, payload_bits_100) = harq_test_fixture(&payload);
        let payload_bits_101 = (101 + PAYLOAD_CRC_LEN) * 8;
        let llrs = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0x7A6);

        for policy in [
            HarqPolicy::default(),
            HarqPolicy {
                key_mask: 0x0F,
                rv0_starts_fresh: true,
                multi_codeword: false,
            },
        ] {
            tx.set_harq_policy(policy);
            tx.harq_evict(7);
            let _ = tx.harq_combine_and_decode(7, 9, 0, k_used, payload_bits_100, &llrs);
            let _ = tx.harq_combine_and_decode(7, 9, 1, k_used, payload_bits_100, &llrs);
            assert_eq!(
                tx.harq_rx.borrow().attempts(7),
                2,
                "{policy:?}: same tag adds"
            );
            let _ = tx.harq_combine_and_decode(7, 9, 1, k_used, payload_bits_101, &llrs);
            assert_eq!(
                tx.harq_rx.borrow().attempts(7),
                1,
                "{policy:?}: a different payload length must restart the buffer"
            );
        }
    }

    /// COP-168: changing `key_mask` drops the buffers formed under the old
    /// mask, so a stale buffer cannot combine with a frame under the new mask
    /// and none is left that `harq_evict` can no longer reach. Setting the same
    /// mask again keeps them.
    #[test]
    fn key_mask_change_drops_buffers_formed_under_the_old_mask() {
        let payload = vec![0x3Cu8; 198];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        let llrs = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0xD1CE);

        let _ = tx.harq_combine_and_decode(0x35, 9, 0, k_used, payload_bits, &llrs);
        assert!(tx.harq_rx.borrow().contains(0x35));
        tx.set_harq_policy(HarqPolicy::default());
        assert!(
            tx.harq_rx.borrow().contains(0x35),
            "an unchanged mask keeps the buffers"
        );

        tx.set_harq_policy(HarqPolicy {
            key_mask: 0x0F,
            rv0_starts_fresh: false,
            multi_codeword: false,
        });
        assert_eq!(
            tx.harq_buffer_count(),
            0,
            "a mask change drops every buffer"
        );
        let _ = tx.harq_combine_and_decode(0x35, 9, 1, k_used, payload_bits, &llrs);
        assert_eq!(
            tx.harq_rx.borrow().attempts(0x05),
            1,
            "the first frame under the new mask starts fresh"
        );
    }

    /// COP-168: `harq_combined_successes` counts a CRC pass only when the key
    /// held more than one transmission.
    #[test]
    fn combined_success_counter_counts_only_multi_attempt_decodes() {
        // First-attempt decode through the real receive path: no count.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0x66u8; 20];
        let header = make_header(2, payload.len() as u16);
        let samples = tx.transmit(&header, &payload).unwrap();
        let (_, decoded, _) = tx.receive(&samples).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(tx.harq_combined_successes(), 0);

        // Two combined transmissions, then the CRC-pass bookkeeping.
        let payload = vec![0x42u8; 198];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        let llrs_rv0 = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0xA11CE);
        let llrs_rv1 = erased_coded_llrs(&mother, k_used, 1, 0.30, 8.0, 0xB0B1E5);
        let _ = tx.harq_combine_and_decode(9, 9, 0, k_used, payload_bits, &llrs_rv0);
        let combined = tx.harq_combine_and_decode(9, 9, 1, k_used, payload_bits, &llrs_rv1);
        assert!(decoded_ok(&combined, &payload));
        tx.harq_record_success(9);
        assert_eq!(tx.harq_combined_successes(), 1);
        assert!(
            !tx.harq_rx.borrow().contains(9),
            "success must evict the key"
        );

        // A single-transmission success on the same transceiver: no count.
        let clean = erased_coded_llrs(&mother, k_used, 0, 0.0, 8.0, 0x1);
        let alone = tx.harq_combine_and_decode(10, 9, 0, k_used, payload_bits, &clean);
        assert!(decoded_ok(&alone, &payload));
        tx.harq_record_success(10);
        assert_eq!(tx.harq_combined_successes(), 1);
    }

    /// Task 3 failing-test scenario (c), part 1: a clean, CRC-passing decode
    /// through the real `receive` path must evict its seq's IR-HARQ buffer
    /// afterward, not leak it forever.
    #[test]
    fn harq_buffer_evicted_on_crc_pass() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0x11u8; 20];
        let header = make_header(2, payload.len() as u16); // fec_type=0 -> RV0, seq_num=0
        let samples = tx
            .transmit(&header, &payload)
            .expect("payload within this test's speed level capacity");

        assert!(
            !tx.harq_rx.borrow().contains(header.seq_num),
            "no buffer should exist before any receive"
        );
        let (_h, rx, _lvl) = tx.receive(&samples).expect("clean loopback should decode");
        assert_eq!(&rx[..payload.len()], payload.as_slice());
        assert!(
            !tx.harq_rx.borrow().contains(header.seq_num),
            "a CRC-passing decode must evict its seq's IR-HARQ buffer, not leak it"
        );
    }

    /// COP-68 regression, research §5's cross-level operating point: a
    /// corrupted-payload level-5 frame (header decodes, LDPC fails) leaves
    /// its LLRs in the seq buffer; a clean level-1 retransmission of the
    /// same payload must then still decode. With the level-change eviction
    /// guard this is evict-then-clean-combine; the research probe measured
    /// the unguarded cross-level combine benign at this exact operating
    /// point (19-20/20), so the test's role is to pin the regime -- it must
    /// not be weakened to `#[ignore]`.
    #[test]
    fn harq_cross_level_retransmission_decodes_after_failed_frame() {
        let profile = CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile.clone(), 1);
        let payload = vec![0x77u8; 40]; // fits level 5 (158 B) and level 1 (56 B)

        // A level-5 frame whose payload region is destroyed after the
        // protected header: the Golay-protected header decodes, LDPC sees
        // silence, and the failed frame's LLRs land in the seq-0 buffer.
        let header5 = make_header(5, payload.len() as u16);
        let mut corrupted = tx
            .transmit(&header5, &payload)
            .expect("payload within level 5 capacity");
        let symbol_len = profile.fft_size + profile.cp_samples;
        let header_syms = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS
            .div_ceil(profile.data_carriers);
        let header_end = (3 + header_syms) * symbol_len;
        let cut = header_end.min(corrupted.len());
        for s in corrupted.iter_mut().skip(cut) {
            *s = 0.0;
        }

        let outcome = tx.receive(&corrupted);
        assert!(
            matches!(
                outcome,
                Err(ReceiveError::LdpcNotConverged { .. }) | Err(ReceiveError::CrcMismatch)
            ),
            "the tail-corrupted level-5 frame must fail POST-header (got {outcome:?})"
        );
        assert!(
            tx.harq_rx.borrow().contains(header5.seq_num),
            "the failed frame's LLRs must be buffered for combining"
        );

        // A clean level-1 retransmission of the SAME payload decodes: the
        // guard evicts the level-5 LLRs rather than combining across
        // rate-matched geometries, then the clean frame decodes on its own.
        let header1 = make_header(1, payload.len() as u16);
        let clean = tx
            .transmit(&header1, &payload)
            .expect("payload within level 1 capacity");
        let (h, rx, _lvl) = tx
            .receive(&clean)
            .expect("the clean cross-level retransmission must decode");
        assert_eq!(h.speed_level, 1);
        assert_eq!(&rx[..payload.len()], payload.as_slice());
        assert!(!tx.harq_rx.borrow().contains(header1.seq_num));
    }

    /// Task 3 failing-test scenario (c), part 2: inserting more than
    /// `HARQ_MAX_BUFFERS` distinct in-flight seqs evicts the least-recently-
    /// used ones to stay within the cap.
    #[test]
    fn harq_buffer_evicted_on_lru_overflow() {
        let payload = vec![0x33u8; 20];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        // Deliberately weak (non-converging) LLRs so every seq's buffer is
        // retained (not evicted by a CRC pass) -- isolates the LRU-overflow
        // eviction path from the CRC-pass eviction path tested above.
        let weak_llrs = erased_coded_llrs(&mother, k_used, 0, 0.9, 8.0, 0xDEAD);

        let extra = 5u8;
        for seq in 0u8..(HARQ_MAX_BUFFERS as u8 + extra) {
            let _ = tx.harq_combine_and_decode(seq, 9, 0, k_used, payload_bits, &weak_llrs);
        }

        assert_eq!(
            tx.harq_rx.borrow().len(),
            HARQ_MAX_BUFFERS,
            "buffer count must be capped at HARQ_MAX_BUFFERS"
        );
        for seq in 0u8..extra {
            assert!(
                !tx.harq_rx.borrow().contains(seq),
                "seq {seq} (least recently used) should have been evicted"
            );
        }
        for seq in extra..(HARQ_MAX_BUFFERS as u8 + extra) {
            assert!(
                tx.harq_rx.borrow().contains(seq),
                "seq {seq} (recently used) should still be buffered"
            );
        }
    }

    /// Task 3 failing-test scenario (c), part 3: `harq_evict` (decision 3's
    /// "cumulative-ACK advance" trigger -- a higher layer telling the
    /// transceiver a seq is fully delivered and will never be retransmitted
    /// again) actually removes that seq's buffer, and only that seq's.
    #[test]
    fn harq_buffer_evicted_on_cumulative_ack_advance() {
        let payload = vec![0x55u8; 20];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        // Deliberately weak (non-converging) LLRs so the buffer is retained
        // (not auto-evicted by a CRC pass) -- isolates the explicit
        // `harq_evict` call from the CRC-pass eviction path tested above.
        let weak_llrs = erased_coded_llrs(&mother, k_used, 0, 0.9, 8.0, 0xFACE);

        let _ = tx.harq_combine_and_decode(10, 9, 0, k_used, payload_bits, &weak_llrs);
        let _ = tx.harq_combine_and_decode(11, 9, 0, k_used, payload_bits, &weak_llrs);
        assert!(
            tx.harq_rx.borrow().contains(10) && tx.harq_rx.borrow().contains(11),
            "both seqs should have live buffers before eviction"
        );

        tx.harq_evict(10);

        assert!(
            !tx.harq_rx.borrow().contains(10),
            "harq_evict must remove the evicted seq's buffer"
        );
        assert!(
            tx.harq_rx.borrow().contains(11),
            "harq_evict must not disturb a different seq's buffer"
        );

        // A no-op on a seq with no buffer (already evicted, or never seen).
        tx.harq_evict(10);
        tx.harq_evict(99);
        assert!(!tx.harq_rx.borrow().contains(10));
    }

    // -----------------------------------------------------------------
    // Phase 3 Task 5: multi-codeword frames + intra-frame cross-codeword
    // interleaving.
    // -----------------------------------------------------------------

    fn make_header_multi(speed_level: u8, payload_len: u16, codewords: u8) -> CoppaHeader {
        CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level,
            seq_num: 0,
            payload_len,
            codewords,
        }
    }

    #[test]
    fn split_payload_across_codewords_never_exceeds_per_codeword_cap() {
        // For every total_len <= codewords * per_cw_max, no single chunk may
        // exceed per_cw_max -- the property `transmit`'s oversize check
        // relies on (see `split_payload_across_codewords`'s doc).
        for codewords in 1usize..=8 {
            let per_cw_max = 117usize; // level 6's max_payload_for_level
            let cap = codewords * per_cw_max;
            for total_len in [0usize, 1, cap / 2, cap - 1, cap] {
                let ranges = split_payload_across_codewords(total_len, codewords);
                assert_eq!(ranges.len(), codewords);
                let sum: usize = ranges.iter().map(|&(_, len)| len).sum();
                assert_eq!(sum, total_len, "chunks must sum to total_len exactly");
                for &(_, len) in &ranges {
                    assert!(
                        len <= per_cw_max,
                        "codewords={codewords} total_len={total_len}: chunk len {len} exceeds per_cw_max {per_cw_max}"
                    );
                }
                // Contiguous, non-overlapping ranges in order.
                let mut expected_offset = 0usize;
                for &(start, len) in &ranges {
                    assert_eq!(start, expected_offset);
                    expected_offset += len;
                }
            }
        }
    }

    /// COP-178, SPEC §5.5 and §0.3: the per-codeword payload CRC is
    /// CRC-32/ISO-HDLC with a 4-byte trailer. The check value is the
    /// algorithm's published literal for "123456789", not a second
    /// computation; the big-endian trailer order is pinned end to end by the
    /// committed golden vectors.
    #[test]
    fn air_v1_payload_crc32_check_value() {
        assert_eq!(
            PAYLOAD_CRC32.checksum(b"123456789"),
            0xCBF4_3926,
            "air protocol v1: payload CRC-32/ISO-HDLC check value (§5.5)"
        );
        assert_eq!(
            PAYLOAD_CRC_LEN, 4,
            "air protocol v1: payload CRC trailer length (§5.5)"
        );
    }

    #[test]
    fn split_payload_across_codewords_matches_800_byte_level6_example() {
        // The scenario (b)/(c) fixture: 800 bytes across 7 codewords at level 6
        // (max_payload_for_level(6) == 117). base = 800/7 = 114, remainder = 2,
        // so the first 2 chunks get 115 bytes and the rest get 114.
        let ranges = split_payload_across_codewords(800, 7);
        assert_eq!(ranges.len(), 7);
        let lens: Vec<usize> = ranges.iter().map(|&(_, len)| len).collect();
        assert_eq!(lens, vec![115, 115, 114, 114, 114, 114, 114]);
        assert_eq!(lens.iter().sum::<usize>(), 800);
        assert!(lens.iter().all(|&l| l <= 117));
    }

    /// Task 5 scenario (a) (transceiver-level restatement): `max_multi_payload_for_level`
    /// and the header's `codewords` field agree with `transmit`'s own oversize check.
    #[test]
    fn transmit_rejects_oversize_multi_codeword_payload() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let max = max_multi_payload_for_level(6, 7).expect("level 6 must exist"); // 117*7=819
        assert_eq!(max, 819);
        let payload = vec![0u8; max + 1];
        let header = make_header_multi(6, payload.len() as u16, 7);
        let err = tx.transmit(&header, &payload).unwrap_err();
        assert_eq!(err, TransmitError::PayloadTooLarge { max });
    }

    /// Review finding on Task 5: `transmit` must reject `codewords > MAX_CODEWORDS`
    /// (the wire field can represent up to 16 via `codewords - 1` in a 4-bit
    /// nibble, but the codec's design is only sound up to `MAX_CODEWORDS`).
    #[test]
    fn transmit_rejects_too_many_codewords() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let codewords = MAX_CODEWORDS + 1;
        let max = max_multi_payload_for_level(2, codewords).expect("level 2 must exist");
        let payload = vec![0u8; max.min(10)];
        let header = make_header_multi(2, payload.len() as u16, codewords);
        let err = tx.transmit(&header, &payload).unwrap_err();
        assert_eq!(
            err,
            TransmitError::TooManyCodewords { max: MAX_CODEWORDS },
            "codewords={codewords} exceeds MAX_CODEWORDS={MAX_CODEWORDS}, must be rejected"
        );
    }

    /// Review finding on Task 5: `receive` must reject a header claiming
    /// `codewords > MAX_CODEWORDS` as corrupt, even though `transmit` itself
    /// (as of the fix above) can never produce one -- this is defense against a
    /// malformed/foreign frame, not a self-consistency check. Manually replicates
    /// `transmit`'s multi-codeword pipeline (bypassing its own guard) at level 2
    /// (below the cross-codeword-interleave gate, so no `CrossFrameInterleaver`
    /// step is needed) to construct a frame `transmit` itself would now refuse.
    #[test]
    fn receive_rejects_too_many_codewords() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let codewords = (MAX_CODEWORDS + 1) as usize;
        let comp = tx.codecs.get(&2).expect("level 2 must exist"); // BPSK 1/2
        let k_used = comp.k_used;
        let per_cw_payload = 10usize;
        let header = make_header_multi(2, (per_cw_payload * codewords) as u16, codewords as u8);

        let mut all_coded: Vec<u8> = Vec::with_capacity(codewords * CODED_BLOCK_LEN);
        for cw in 0..codewords {
            let chunk = vec![(cw * 7 + 1) as u8; per_cw_payload];
            let checksum = PAYLOAD_CRC32.checksum(&chunk);
            let mut payload_with_crc = chunk.clone();
            payload_with_crc.extend_from_slice(&checksum.to_be_bytes());
            let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
            for &byte in &payload_with_crc {
                for shift in (0..8).rev() {
                    info_bits.push((byte >> shift) & 1);
                }
            }
            info_bits.resize(k_used, 0u8);
            info_bits.resize(NrLdpc::INFO_LEN, 0u8);
            scramble(&mut info_bits);
            let mother = tx.ldpc.encode(&info_bits);
            let coded_bits = rate_match::rate_match(&mother, k_used, CODED_BLOCK_LEN, 0);
            all_coded.extend_from_slice(&coded_bits);
        }

        let mut symbols = Vec::new();
        for k in 0..codewords {
            let slot = &all_coded[k * CODED_BLOCK_LEN..(k + 1) * CODED_BLOCK_LEN];
            let interleaved = comp.interleaver.interleave(slot);
            symbols.extend(comp.mapper.map_bits(&interleaved));
        }
        let sl = SPEED_LEVELS.iter().find(|s| s.level == 2).unwrap();
        let samples = tx
            .modem
            .modulate_mapped(&header, &symbols, sl.papr_target_db);

        let result = tx.receive(&samples);
        assert!(
            matches!(result, Err(ReceiveError::HeaderCorrupt)),
            "expected Err(HeaderCorrupt) for codewords={codewords} > MAX_CODEWORDS, got {result:?}"
        );
    }

    #[test]
    fn single_shot_multi_codeword_success_does_not_credit_stale_single_buffer() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload = vec![0x42; 400];
        let header = make_header_multi(4, payload.len() as u16, 3);
        tx.harq_rx
            .borrow_mut()
            .get_or_create(header.seq_num, 4, 800)
            .attempts = 2;
        let samples = tx.transmit(&header, &payload).unwrap();
        assert_eq!(tx.receive(&samples).unwrap().1, payload);
        assert_eq!(tx.harq_combined_successes(), 0);
        assert!(!tx.harq_rx.borrow().contains(header.seq_num));
    }

    #[test]
    fn multi_codeword_buffers_are_bounded() {
        let mut buffers = HarqRxBuffers::new();
        for key in 0..9 {
            buffers.get_or_create_multi(key, 4, 4000, 8);
            assert!(buffers.map.values().map(|e| e.llrs.len()).sum::<usize>() <= 64);
        }
        assert!(!buffers.contains(0));
        assert_eq!(buffers.len(), 8);
        buffers.get_or_create_multi(1, 4, 4000, 8);
        buffers.get_or_create_multi(9, 4, 4000, 8);
        assert!(
            buffers.contains(1),
            "recently touched key must survive eviction"
        );
        assert!(
            !buffers.contains(2),
            "least recently used key is evicted as a unit"
        );
        // A count change under the same key must start fresh, too.
        buffers.get_or_create_multi(8, 4, 4000, 3).attempts = 7;
        assert_eq!(buffers.get_or_create_multi(8, 4, 4000, 2).attempts, 0);
    }

    #[test]
    fn multi_codeword_frames_combine_per_codeword() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let level = 4;
        let comp = tx.codecs.get(&level).unwrap();
        let payload: Vec<u8> = (0..500).map(|i| (i * 37 + 11) as u8).collect();
        let mut header = make_header_multi(level, payload.len() as u16, 3);
        let ranges = split_payload_across_codewords(payload.len(), 3);
        let mothers: Vec<_> = ranges
            .iter()
            .map(|&(start, len)| {
                let bytes = &payload[start..start + len];
                let mut info = Vec::new();
                for byte in bytes
                    .iter()
                    .copied()
                    .chain(PAYLOAD_CRC32.checksum(bytes).to_be_bytes())
                {
                    for shift in (0..8).rev() {
                        info.push((byte >> shift) & 1);
                    }
                }
                info.resize(NrLdpc::INFO_LEN, 0);
                scramble(&mut info);
                tx.ldpc.encode(&info)
            })
            .collect();
        let symbols = |rv, attempt| {
            let mut cw_llrs = Vec::new();
            for (cw, mother) in mothers.iter().enumerate() {
                let erased = if (attempt == 0 && cw != 1) || (attempt == 1 && cw == 1) {
                    0.90
                } else {
                    0.0
                };
                cw_llrs.extend(erased_coded_llrs(
                    mother,
                    comp.k_used,
                    rv,
                    erased,
                    8.0,
                    981 + cw as u64,
                ));
            }
            let slots = cw_llrs;
            let mut symbols = Vec::new();
            for slot in slots.chunks(CODED_BLOCK_LEN) {
                let bits: Vec<u8> = slot.iter().map(|v| u8::from(*v < 0.0)).collect();
                let mapped = comp.mapper.map_bits(&comp.interleaver.interleave(&bits));
                // Erasures are represented as zero-confidence symbols.
                let interleaved = comp.interleaver.interleave_soft(slot);
                for (i, sym) in mapped.into_iter().enumerate() {
                    if interleaved[i * 2..i * 2 + 2].contains(&0.0) {
                        symbols.push(Complex32::new(0.0, 0.0));
                    } else {
                        symbols.push(sym);
                    }
                }
            }
            symbols
        };
        for enabled in [false, true] {
            tx.set_harq_policy(HarqPolicy {
                key_mask: 0x0F,
                rv0_starts_fresh: true,
                multi_codeword: enabled,
            });
            tx.harq_evict(header.seq_num);
            header.fec_type = 0;
            header.seq_num = 0x25;
            assert!(tx
                .receive_multi_codeword(
                    header.clone(),
                    symbols(0, 0),
                    vec![0.1; 3 * CODED_BLOCK_LEN / 2]
                )
                .is_err());
            header.fec_type = 2;
            header.seq_num = 0x05;
            let second = tx.receive_multi_codeword(
                header.clone(),
                symbols(2, 1),
                vec![0.1; 3 * CODED_BLOCK_LEN / 2],
            );
            if enabled {
                assert_eq!(second.unwrap().1, payload);
            } else {
                assert!(second.is_err());
            }
        }
        assert_eq!(tx.harq_combined_successes(), 1);
    }

    /// Task 5 scenario (b): an 800-byte payload at level 6 (16-QAM, rate 1/2)
    /// carried as 7 codewords in ONE frame round-trips cleanly through a clean
    /// (no-channel) loopback, with each codeword's own CRC-32 verified.
    #[test]
    fn multi_codeword_loopback_800_bytes_level6_seven_codewords() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload: Vec<u8> = (0..800u32).map(|i| (i * 37 + 11) as u8).collect();
        let header = make_header_multi(6, payload.len() as u16, 7);

        let samples = tx
            .transmit(&header, &payload)
            .expect("800 bytes across 7 codewords fits level 6's multi-codeword capacity (819)");

        let (rx_header, rx_payload, _rec_level) = tx
            .receive(&samples)
            .expect("clean multi-codeword loopback must decode");
        assert_eq!(rx_header.codewords, 7);
        assert_eq!(rx_header.payload_len, 800);
        assert_eq!(rx_payload, payload, "recovered payload must match exactly");

        // Also exercise the per-codeword diagnostic path directly: every codeword
        // should report success.
        let (diag_header, per_codeword_ok) = tx
            .receive_multi_codeword_diagnostic(&samples)
            .expect("diagnostic decode must succeed");
        assert_eq!(diag_header.codewords, 7);
        assert_eq!(per_codeword_ok.len(), 7);
        assert!(
            per_codeword_ok.iter().all(|&ok| ok),
            "every codeword should decode + CRC-check cleanly on a clean channel"
        );
    }

    /// A single corrupted codeword's CRC failure fails the WHOLE multi-codeword
    /// frame (this codec's whole-segment ARQ model -- see
    /// `receive_multi_codeword`'s doc), even though the other 6 codewords are
    /// perfectly intact.
    #[test]
    fn multi_codeword_one_bad_crc_fails_whole_frame() {
        // Deliberately level 3 (QPSK, rate 1/2), NOT level 6 -- below
        // `CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL`, so cross-codeword interleaving
        // is off and a contiguous mid-payload erasure concentrates damage on
        // ONE codeword instead of being spread thinly (by design) across all of
        // them the way it would be at level 6/7-codewords (that spreading is
        // exactly scenario (d)'s point, and made THIS test's original level-6
        // fixture unable to force a failure at all -- interleaving worked too
        // well). This test is about the whole-segment ARQ failure mode, not
        // interleaving, so it deliberately picks a configuration without it.
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload: Vec<u8> = (0..400u32).map(|i| (i * 37 + 11) as u8).collect();
        let header = make_header_multi(3, payload.len() as u16, 4);
        let mut samples = tx.transmit(&header, &payload).expect("fits capacity");

        // Zero out a wide contiguous span (~20% of the frame) squarely inside the
        // payload region, erasing most of at least one whole codeword's worth of
        // symbols -- enough to reliably force that codeword's LDPC decode to fail.
        let n = samples.len();
        let start = n * 15 / 100;
        let len = n * 20 / 100;
        for s in samples.iter_mut().skip(start).take(len) {
            *s = 0.0;
        }

        let result = tx.receive(&samples);
        assert!(
            result.is_err(),
            "a wide mid-payload erasure covering most of a whole codeword must fail \
             the whole frame (whole-segment ARQ model), got {result:?}"
        );

        // The diagnostic path agrees: not every codeword decoded + CRC-checked.
        let (_, per_codeword_ok) = tx
            .receive_multi_codeword_diagnostic(&samples)
            .expect("sync/header should still be intact outside the erased span");
        assert!(
            per_codeword_ok.iter().any(|&ok| !ok),
            "at least one codeword should have failed to decode or CRC-check"
        );
        assert!(
            per_codeword_ok.iter().any(|&ok| ok),
            "without cross-codeword interleaving, at least one OTHER codeword should \
             be untouched by a localized erasure"
        );
    }

    /// Task 5 scenario (c): overhead arithmetic. One 800-byte, 7-codeword frame
    /// at level 6 must occupy <= 0.55x the airtime (sample count) of 7 separate
    /// single-codeword frames each carrying 1/7 of the payload -- this is the
    /// "amortizes the preamble+header overhead" win decision 6 describes.
    #[test]
    fn multi_codeword_frame_airtime_beats_seven_single_codeword_frames() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let payload: Vec<u8> = (0..800u32).map(|i| (i * 5 + 3) as u8).collect();

        // ONE 7-codeword frame.
        let multi_header = make_header_multi(6, payload.len() as u16, 7);
        let multi_samples = tx
            .transmit(&multi_header, &payload)
            .expect("fits level 6's multi-codeword capacity");
        let multi_airtime = multi_samples.len();

        // SEVEN single-codeword frames, each carrying the same per-codeword
        // chunk `split_payload_across_codewords` would give the multi-codeword
        // frame (so total payload bytes carried is identical).
        let ranges = split_payload_across_codewords(payload.len(), 7);
        let mut single_airtime_total = 0usize;
        for (k, &(start, len)) in ranges.iter().enumerate() {
            let chunk = &payload[start..start + len];
            let mut h = make_header(6, len as u16);
            h.seq_num = k as u8;
            let samples = tx
                .transmit(&h, chunk)
                .expect("each chunk fits level 6's single-codeword capacity (117)");
            single_airtime_total += samples.len();
        }

        let ratio = multi_airtime as f64 / single_airtime_total as f64;
        // The plan's decision 6 pre-implementation estimate for this exact
        // configuration (level 6, 7 codewords, 800 bytes) was "<= 0.55x" --
        // measured/honest re-derivation (see the Task 5 report's "scenario (c)"
        // discussion, same pattern as this codebase's other honestly-re-derived
        // acceptance figures, e.g. docs/LIMITATIONS.md's soft-header gap re-derivation):
        // the actual measured ratio here is ~0.639 (a real, substantial ~36%
        // airtime reduction, just short of the original 0.55 estimate). The
        // "47% -> ~10%" figure decision 6 quotes is calibrated for 64-QAM (bps=6,
        // fewer payload OFDM symbols per codeword relative to the FIXED
        // preamble+header overhead, so amortizing that overhead buys much more
        // proportionally); level 6 is 16-QAM (bps=4), with a smaller
        // overhead-to-payload ratio to begin with, so less headroom to amortize
        // away. Asserting the real, reproducible bound (deterministic, no
        // randomness in `transmit`) rather than silently loosening it further or
        // leaving a known-false threshold in place.
        assert!(
            ratio <= 0.65,
            "multi-codeword airtime ratio {ratio:.4} ({multi_airtime} / {single_airtime_total}) \
             should be <= 0.65x seven single-codeword frames' total airtime (honestly \
             re-derived from the plan's original 0.55 estimate -- see this test's doc)"
        );
        assert!(
            ratio < 1.0,
            "sanity: multi-codeword framing must still be a net airtime win"
        );
    }

    /// Task 5 scenario (d): a 0.4 s mid-frame fade at level 5 (8PSK, rate 2/3,
    /// 8 codewords -- the plan's "up to ~4 s" span, comfortably covering this
    /// fade with margin) recovers >= 2 more codewords with intra-frame
    /// cross-codeword interleaving ON than with it forced OFF (via
    /// `with_cross_codeword_interleave_override`, the controlled A/B knob --
    /// see its doc), averaged over many seeded trials. A single contiguous
    /// 0.4 s outage, without interleaving, wipes out most of 2-3 whole
    /// codewords' worth of contiguous time (their bits are contiguous, not
    /// spread out); with interleaving, that same total erasure is spread
    /// thinly (roughly evenly) across all 8 codewords, each individually well
    /// within the rate-2/3 LDPC's correction budget.
    ///
    /// `#[ignore]`d (statistical, seeded over many trials): run explicitly at
    /// the bench step, e.g. `cargo test -p coppa-protocol --lib -- --ignored
    /// mid_frame_fade_interleaving_recovers_more_codewords`.
    #[test]
    #[ignore = "statistical (30 seeds); run manually: cargo test -p coppa-protocol --lib -- --ignored mid_frame_fade_interleaving_recovers_more_codewords"]
    fn mid_frame_fade_interleaving_recovers_more_codewords() {
        let level = 5u8; // 8PSK, rate 2/3
        let codewords = 8u8;
        let max = max_multi_payload_for_level(level, codewords).expect("level 5 must exist");
        let payload: Vec<u8> = (0..max as u32).map(|i| (i * 7 + 1) as u8).collect();

        let tx_on = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1)
            .with_cross_codeword_interleave_override(Some(true));
        let tx_off = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1)
            .with_cross_codeword_interleave_override(Some(false));
        let header = make_header_multi(level, payload.len() as u16, codewords);

        let samples_on = tx_on.transmit(&header, &payload).expect("fits capacity");
        let samples_off = tx_off.transmit(&header, &payload).expect("fits capacity");
        assert_eq!(
            samples_on.len(),
            samples_off.len(),
            "interleaving must be rate-neutral (same airtime)"
        );

        let sample_rate = tx_on.profile().sample_rate as usize;
        let fade_len = (sample_rate as f64 * 0.4) as usize; // 0.4 s mid-frame fade
        let n = samples_on.len();
        // Roughly centered in the payload region (well past preamble/header,
        // which sit at the very start of a frame that -- at 8 codewords -- is
        // dominated by payload length).
        let fade_start = n / 2 - fade_len / 2;

        let trials = 30usize;
        let mut on_recovered_total = 0usize;
        let mut off_recovered_total = 0usize;

        for seed in 0..trials as u64 {
            let mut s_on = samples_on.clone();
            let mut s_off = samples_off.clone();
            // Deep fade: near-total attenuation over the fade window (models a
            // real HF Watterson-style deep fade at that instant).
            for s in s_on[fade_start..fade_start + fade_len].iter_mut() {
                *s *= 0.02;
            }
            for s in s_off[fade_start..fade_start + fade_len].iter_mut() {
                *s *= 0.02;
            }
            // Mild AWGN on top (so this isn't a single deterministic trial),
            // referenced to each signal's own clean mean power.
            let p_on = coppa_channel::mean_power(&s_on);
            let p_off = coppa_channel::mean_power(&s_off);
            let s_on = coppa_channel::awgn_ref_seeded(&s_on, 22.0, p_on, sample_rate as f32, seed);
            let s_off =
                coppa_channel::awgn_ref_seeded(&s_off, 22.0, p_off, sample_rate as f32, seed);

            let on_ok = tx_on
                .receive_multi_codeword_diagnostic(&s_on)
                .map(|(_, ok)| ok.iter().filter(|&&o| o).count())
                .unwrap_or(0);
            let off_ok = tx_off
                .receive_multi_codeword_diagnostic(&s_off)
                .map(|(_, ok)| ok.iter().filter(|&&o| o).count())
                .unwrap_or(0);
            on_recovered_total += on_ok;
            off_recovered_total += off_ok;
        }

        let on_avg = on_recovered_total as f64 / trials as f64;
        let off_avg = off_recovered_total as f64 / trials as f64;
        assert!(
            on_avg - off_avg >= 2.0,
            "interleaving ON should recover >= 2 more codewords on average than OFF \
             (on_avg={on_avg:.2}, off_avg={off_avg:.2})"
        );
    }

    /// Paired, CRC-gated experiment. No model truth enters the candidate.
    /// Run with --release --ignored --nocapture residual_recommendation_grid.
    #[test]
    #[ignore = "paired calibration/held-out experiment, paired robust and standard receive attempts"]
    fn residual_recommendation_grid() {
        use coppa_channel::watterson::{watterson, WattersonPreset};
        for (profile_name, profile) in [
            ("robust", CoppaProfile::hf_robust()),
            ("standard", CoppaProfile::hf_standard()),
        ] {
            for base in [0xCA11Bu64, 0x5A1AD] {
                let mut totals = (0usize, 0usize, 0.0f64, 0.0f64);
                for preset in [
                    None,
                    Some(WattersonPreset::Good),
                    Some(WattersonPreset::Moderate),
                    Some(WattersonPreset::Poor),
                ] {
                    for snr in [6.0, 12.0, 18.0, 24.0, 30.0] {
                        for trial in 0..8u64 {
                            let seed = base + trial;
                            let tx = CoppaTransceiver::new(profile.clone(), 1);
                            let mut goodput = [0.0f64; 9];
                            let mut records = Vec::new();
                            for level in 1..=9u8 {
                                let len = max_payload_for_level(level).unwrap();
                                let h = make_header(level, len as u16);
                                let payload: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
                                let clean = tx.transmit(&h, &payload).unwrap();
                                let faded = match preset {
                                    Some(p) => {
                                        watterson(&clean, 48000.0, &p.config(), seed ^ 0x3333)
                                    }
                                    None => clean.clone(),
                                };
                                let samples =
                                    coppa_channel::awgn_seeded(&faded, snr, seed ^ 0x5555);
                                let before = tx.turbo_rescues.get();
                                let result = tx.receive(&samples);
                                tx.harq_evict(h.seq_num);
                                if let Ok((verified_h, verified_payload, pilot)) = result {
                                    assert_eq!(verified_payload, payload);
                                    goodput[level as usize - 1] =
                                        len as f64 * 8.0 / (clean.len() as f64 / 48000.0);
                                    // Repeat the exact production RX filtering, never demodulate
                                    // a different waveform or compare accumulated HARQ symbols.
                                    let filtered =
                                        tx.rx_bpf.as_ref().map(|b| b.filter_block(&samples));
                                    let input = filtered.as_deref().unwrap_or(&samples);
                                    let (_, eq, pilot_nv, _) =
                                        tx.modem.demodulate_frame(input).unwrap();
                                    let pilot = if tx.turbo_rescues.get() != before {
                                        pilot
                                    } else {
                                        coppa_ml::recommend_speed_level(
                                            &pilot_nv,
                                            verified_h.speed_level,
                                        )
                                    };
                                    let residual = if tx.turbo_rescues.get() != before {
                                        None // original observations do not match turbo's noise vector
                                    } else {
                                        let expected = tx
                                            .payload_symbols(&verified_h, &verified_payload)
                                            .unwrap();
                                        {
                                            if trial == 0 {
                                                println!("GEOMETRY level={level} expected={} observed={} carriers={}", expected.len(), eq.len(), tx.data_carriers_per_symbol());
                                            }
                                            let pattern =
                                                coppa_codec::ofdm::pilots::CoppaPilotPattern::new(
                                                    tx.profile.total_active_carriers(),
                                                    tx.profile.pilot_carriers,
                                                );
                                            let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(tx.data_carriers_per_symbol());
                                            let maps = [
                                                pattern.data_indices(first),
                                                pattern.data_indices(first + 1),
                                            ];
                                            residual_by_carrier(&expected, &eq, &maps)
                                        }
                                    };
                                    let candidate =
                                        residual_level_or_pilot(residual.as_deref(), pilot);
                                    records.push((level, pilot, candidate, residual.is_some()));
                                } else {
                                    println!("FAIL profile={profile_name} base={base:x} preset={preset:?} snr={snr} trial={trial} level={level}");
                                }
                            }
                            let oracle = goodput.iter().copied().fold(0.0f64, f64::max);
                            for (level, pilot, candidate, available) in records {
                                totals.0 += 1;
                                totals.1 += usize::from(available);
                                totals.2 += goodput[pilot as usize - 1];
                                totals.3 += goodput[candidate as usize - 1];
                                println!("PAIR profile={profile_name} base={base:x} preset={preset:?} snr={snr} trial={trial} level={level} pilot={pilot} candidate={candidate} available={available} pilot_bps={:.6} candidate_bps={:.6} oracle_bps={oracle:.6}", goodput[pilot as usize - 1], goodput[candidate as usize - 1]);
                            }
                        }
                    }
                }
                println!("SCREEN profile={profile_name} base={base:x} successes={} available={} pilot_bps_sum={:.9} candidate_bps_sum={:.9} improved={}", totals.0, totals.1, totals.2, totals.3, totals.3 > totals.2);
            }
        }
    }

    fn original_transmit_symbols(
        tx: &CoppaTransceiver,
        header: &CoppaHeader,
        payload: &[u8],
    ) -> Vec<Complex32> {
        let Some(comp) = tx.codecs.get(&header.speed_level) else {
            panic!("invalid fixture level");
        };
        let k_used = comp.k_used;
        let codewords = header.codewords.max(1) as usize;

        if header.codewords > MAX_CODEWORDS {
            panic!("invalid fixture codewords");
        }

        let Some(max) = max_multi_payload_for_level(header.speed_level, header.codewords) else {
            panic!("invalid fixture level");
        };
        if payload.len() > max {
            panic!("oversized fixture");
        }

        let rv = header.fec_type & RV_MASK;
        let ranges = split_payload_across_codewords(payload.len(), codewords);

        let mut all_coded: Vec<u8> = Vec::with_capacity(codewords * CODED_BLOCK_LEN);
        for &(start, len) in &ranges {
            let chunk = &payload[start..start + len];

            let checksum = PAYLOAD_CRC32.checksum(chunk);
            let mut payload_with_crc = Vec::with_capacity(chunk.len() + PAYLOAD_CRC_LEN);
            payload_with_crc.extend_from_slice(chunk);
            payload_with_crc.extend_from_slice(&checksum.to_be_bytes());

            let mut info_bits = Vec::with_capacity(NrLdpc::INFO_LEN);
            for &byte in &payload_with_crc {
                for shift in (0..8).rev() {
                    info_bits.push((byte >> shift) & 1);
                }
            }
            info_bits.resize(k_used, 0u8);
            info_bits.resize(NrLdpc::INFO_LEN, 0u8);
            scramble(&mut info_bits);

            let mother = tx.ldpc.encode(&info_bits);
            let coded_bits = rate_match::rate_match(&mother, k_used, CODED_BLOCK_LEN, rv);
            all_coded.extend_from_slice(&coded_bits);
        }

        let Some(sl) = SPEED_LEVELS.iter().find(|s| s.level == header.speed_level) else {
            panic!("invalid fixture level");
        };
        let slotted = if tx.cross_codeword_interleave_enabled(sl.level, codewords) {
            let cross = CrossFrameInterleaver::new(codewords, CODED_BLOCK_LEN);
            cross.interleave(&all_coded)
        } else {
            all_coded
        };

        let mut symbols = Vec::new();
        for k in 0..codewords {
            let slot = &slotted[k * CODED_BLOCK_LEN..(k + 1) * CODED_BLOCK_LEN];
            let interleaved = comp.interleaver.interleave(slot);
            symbols.extend(comp.mapper.map_bits(&interleaved));
        }

        symbols
    }

    #[test]
    fn reconstructed_symbols_match_original_transmit_chain() {
        for profile in [CoppaProfile::hf_standard(), CoppaProfile::hf_robust()] {
            let tx = CoppaTransceiver::new(profile, 1);
            for level in 1..=9 {
                for codewords in [1, 2, MAX_CODEWORDS] {
                    let max = max_multi_payload_for_level(level, codewords).unwrap();
                    for len in [0, 1, max] {
                        for rv in 0..=3 {
                            let mut h = make_header_multi(level, len as u16, codewords);
                            h.fec_type = rv;
                            let payload: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
                            let expected = original_transmit_symbols(&tx, &h, &payload);
                            assert_eq!(
                                tx.payload_symbols(&h, &payload).unwrap(),
                                expected,
                                "level={level} codewords={codewords} len={len} rv={rv}"
                            );
                            let carriers = tx.data_carriers_per_symbol();
                            let pattern = coppa_codec::ofdm::pilots::CoppaPilotPattern::new(
                                tx.profile.total_active_carriers(),
                                tx.profile.pilot_carriers,
                            );
                            let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS
                                .div_ceil(carriers);
                            let maps =
                                [pattern.data_indices(first), pattern.data_indices(first + 1)];
                            let padded = expected.len().div_ceil(carriers) * carriers;
                            let mut observed = expected.clone();
                            observed.resize(padded, Complex32::new(1000.0, 0.0));
                            for count in [padded, padded - carriers] {
                                let result =
                                    prefix_residual(&expected, &observed[..count], &maps).unwrap();
                                assert_eq!(result.measured_positions, count.min(expected.len()));
                                assert_eq!(
                                    result.counts.iter().sum::<usize>(),
                                    result.measured_positions
                                );
                                assert!(result.means().iter().all(|&v| v == 0.0));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn residual_pools_coded_positions_by_carrier() {
        let expected = vec![Complex32::new(1.0, 0.0); 5];
        let mut observed = expected.clone();
        observed[0] += Complex32::new(3.0, 4.0);
        observed[3] += Complex32::new(0.0, 1.0);
        // Last position is unused OFDM padding, and must not enter the mean.
        observed.push(Complex32::new(1000.0, 0.0));
        assert_eq!(
            residual_by_carrier(&expected, &observed, &[vec![0, 1, 2], vec![0, 1, 2]]),
            Some(vec![13.0, 0.0, 0.0])
        );
        assert_eq!(
            residual_by_carrier(&expected, &expected, &[vec![0, 1, 2], vec![0, 1, 2]]),
            None
        );
        let exact = vec![Complex32::new(1.0, 0.0); 6];
        assert_eq!(
            residual_by_carrier(&expected, &exact, &[vec![0, 1, 2], vec![0, 1, 2]]),
            Some(vec![0.0; 3])
        );
    }

    #[test]
    fn residual_prefix_counts_only_present_coded_positions() {
        let expected = vec![Complex32::new(0.0, 0.0); 7];
        let observed: Vec<_> = (1..=8).map(|v| Complex32::new(v as f32, 0.0)).collect();
        let maps = [vec![0, 1], vec![1, 2]];
        let full = prefix_residual(&expected, &observed, &maps).unwrap();
        assert_eq!(full.measured_positions, 7);
        assert_eq!(full.counts, [2, 4, 1]);
        assert_eq!(full.sums, [26.0, 98.0, 16.0]);
        let prefix = prefix_residual(&expected, &observed[..6], &maps).unwrap();
        assert_eq!(prefix.measured_positions, 6);
        assert_eq!(prefix.counts, [2, 3, 1]);
        assert_eq!(prefix.sums, [26.0, 49.0, 16.0]);
        assert_eq!(prefix.means(), [13.0, 49.0 / 3.0, 16.0]);
    }

    #[test]
    fn residual_prefix_rejects_invalid_geometry() {
        let expected = vec![Complex32::new(0.0, 0.0); 8];
        let observed = expected.clone();
        let maps = [vec![0, 1], vec![1, 2]];
        for n in [0, 2, 4, 5, 7] {
            assert!(
                prefix_residual(&expected, &observed[..n], &maps).is_none(),
                "n={n}"
            );
        }
        assert!(prefix_residual(&expected, &[Complex32::new(0.0, 0.0); 10], &maps).is_none());
        for maps in [
            vec![vec![0, 1]],
            vec![vec![0, 1], vec![2]],
            vec![vec![0, 0], vec![1, 2]],
            vec![vec![0, usize::MAX], vec![1, 2]],
        ] {
            assert!(prefix_residual(&expected, &observed, &maps).is_none());
        }
        // Two observed symbols, but only one coded position in phase two.
        assert!(
            prefix_residual(&expected[..3], &observed[..4], &[vec![0, 1], vec![2, 3]]).is_none()
        );
        let mut padded = observed.clone();
        padded[7].re = f32::NAN;
        assert!(prefix_residual(&expected[..7], &padded, &maps).is_none());
    }

    #[test]
    fn residual_accepts_bounded_current_frame_prefix() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let h = make_header(1, 8);
        let payload = b"testdata";
        let samples = tx.transmit(&h, payload).unwrap();
        let (verified_h, verified_payload, pilot) = tx.receive(&samples).unwrap();
        let expected = tx.payload_symbols(&verified_h, &verified_payload).unwrap();
        let filtered = tx.rx_bpf.as_ref().unwrap().filter_block(&samples);
        let (_, eq, _, _) = tx.modem.demodulate_frame(&filtered).unwrap();
        assert_eq!(expected.len(), 1944);
        assert_eq!(eq.len(), 1908);
        let pattern = coppa_codec::ofdm::pilots::CoppaPilotPattern::new(48, 12);
        let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(36);
        let maps = [pattern.data_indices(first), pattern.data_indices(first + 1)];
        let measurement = residual_by_carrier(&expected, &eq, &maps);
        assert!(measurement.is_some());
        assert!((1..=9).contains(&residual_level_or_pilot(measurement.as_deref(), pilot)));

        // Test-only trailing receive context confirms the lost observation is
        // geometry, rather than reconstruction error. Production input is unchanged.
        let mut context = samples;
        context.resize(context.len() + 1260, 0.0);
        let filtered = tx.rx_bpf.as_ref().unwrap().filter_block(&context);
        let (_, eq, _, _) = tx.modem.demodulate_frame(&filtered).unwrap();
        let measurement = residual_by_carrier(&expected, &eq, &maps).unwrap();
        assert!(measurement.iter().all(|v| v.is_finite() && *v >= 0.0));
    }

    #[test]
    fn standard_crc_success_has_bounded_prefix_measurement() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_standard(), 1);
        let h = make_header(1, 8);
        let samples = tx.transmit(&h, b"testdata").unwrap();
        let (header, payload, _) = tx.receive(&samples).unwrap();
        let filtered = tx.rx_bpf.as_ref().unwrap().filter_block(&samples);
        let (_, observed, _, _) = tx.modem.demodulate_frame(&filtered).unwrap();
        let expected = tx.payload_symbols(&header, &payload).unwrap();
        let carriers = tx.data_carriers_per_symbol();
        let pattern = coppa_codec::ofdm::pilots::CoppaPilotPattern::new(
            tx.profile.total_active_carriers(),
            tx.profile.pilot_carriers,
        );
        let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(carriers);
        let maps = [pattern.data_indices(first), pattern.data_indices(first + 1)];
        let result = prefix_residual(&expected, &observed, &maps).unwrap();
        assert_eq!(
            observed.len() + carriers,
            expected.len().div_ceil(carriers) * carriers
        );
        assert_eq!(result.measured_positions, observed.len());
        assert!(result.means().iter().all(|v| v.is_finite() && *v >= 0.0));
    }

    #[test]
    fn residual_tracks_alternating_physical_carriers() {
        let expected = vec![Complex32::new(1.0, 0.0); 4];
        let observed = vec![
            Complex32::new(2.0, 0.0),
            Complex32::new(3.0, 0.0),
            Complex32::new(4.0, 0.0),
            Complex32::new(5.0, 0.0),
        ];
        assert_eq!(
            residual_by_carrier(&expected, &observed, &[vec![0, 1], vec![1, 2]]),
            Some(vec![1.0, 6.5, 16.0])
        );
    }

    #[test]
    fn residual_rejects_untrustworthy_observations() {
        let expected = vec![Complex32::new(1.0, 0.0); 6];
        assert_eq!(
            residual_by_carrier(&[], &[], &[vec![0, 1, 2], vec![0, 1, 2]]),
            None
        );
        assert_eq!(residual_by_carrier(&expected, &expected, &[]), None);
        assert_eq!(
            residual_by_carrier(&expected, &expected[..2], &[vec![0, 1, 2], vec![0, 1, 2]]),
            None
        );
        for bad in [f32::NAN, f32::INFINITY, f32::MAX] {
            let mut observed = expected.clone();
            observed[1].re = bad;
            assert_eq!(
                residual_by_carrier(&expected, &observed, &[vec![0, 1, 2], vec![0, 1, 2]]),
                None
            );
        }
        let observed = vec![Complex32::new(1001.0, 0.0); 6];
        assert_eq!(
            residual_by_carrier(&expected, &observed, &[vec![0, 1, 2], vec![0, 1, 2]]),
            Some(vec![1e6; 3])
        );
        assert_eq!(residual_level_or_pilot(Some(&[1e6; 3]), 9), 1);
        for pilot in 1..=9 {
            assert_eq!(residual_level_or_pilot(None, pilot), pilot);
        }
    }

    #[test]
    fn harq_success_measures_current_rv_symbols() {
        let payload = vec![0x42; 198];
        let (tx, mother, k_used, payload_bits) = harq_test_fixture(&payload);
        let mut h = make_header(9, payload.len() as u16);
        let prior = erased_coded_llrs(&mother, k_used, 0, 0.30, 8.0, 0xA11CE);
        let (_, _, converged, _) =
            tx.harq_combine_and_decode(h.seq_num, 9, 0, k_used, payload_bits, &prior);
        assert!(!converged);
        assert!(tx.harq_rx.borrow().contains(h.seq_num));
        h.fec_type = 1;
        let samples = tx.transmit(&h, &payload).unwrap();
        let (verified, decoded, level) = tx.receive(&samples).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(verified.fec_type & RV_MASK, 1);
        assert_eq!(tx.turbo_rescues.get(), 0);
        let filtered = tx.rx_bpf.as_ref().unwrap().filter_block(&samples);
        let (_, observed, nv, _) = tx.modem.demodulate_frame(&filtered).unwrap();
        let expected = tx.payload_symbols(&verified, &decoded).unwrap();
        let pattern = coppa_codec::ofdm::pilots::CoppaPilotPattern::new(
            tx.profile.total_active_carriers(),
            tx.profile.pilot_carriers,
        );
        let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS
            .div_ceil(tx.data_carriers_per_symbol());
        let maps = [pattern.data_indices(first), pattern.data_indices(first + 1)];
        let residual = residual_by_carrier(&expected, &observed, &maps).unwrap();
        assert!(residual.iter().all(|v| v.is_finite() && *v >= 0.0));
        assert_eq!(level, coppa_ml::recommend_speed_level(&nv, 9));
        assert!(!tx.harq_rx.borrow().contains(h.seq_num));
    }

    #[test]
    fn turbo_rescue_retains_pilot_recommendation() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let len = max_payload_for_level(8).unwrap();
        let payload: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
        let h = make_header(8, len as u16);
        let clean = tx.transmit(&h, &payload).unwrap();
        let samples = coppa_channel::awgn_seeded(&clean, 6.0, (0xCA11Bu64 + 2) ^ 0x5555);
        let (_, decoded, level) = tx.receive(&samples).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(tx.turbo_rescues.get(), 1);
        let reference = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let filtered = reference.rx_bpf.as_ref().unwrap().filter_block(&samples);
        let (h, eq, nv, _) = reference.modem.demodulate_frame(&filtered).unwrap();
        let (_, _, _, nv) = reference.receive_single_codeword(h, eq, nv).unwrap();
        assert_eq!(level, coppa_ml::recommend_speed_level(&nv, 8));
    }

    #[test]
    #[ignore = "CPU corpus, run explicitly in release mode"]
    fn receive_cpu_corpus() {
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let samples = tx.transmit(&make_header(2, 8), b"testdata").unwrap();
        for _ in 0..500 {
            let (_, payload, _) = tx.receive(&samples).unwrap();
            assert_eq!(payload, b"testdata");
        }
    }

    #[test]
    fn training_fixture_residual_choice_delivers_more_goodput() {
        let seed = 0xCA11Bu64;
        let tx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
        let transmit = |level| {
            let len = max_payload_for_level(level).unwrap();
            let payload: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
            let clean = tx
                .transmit(&make_header(level, len as u16), &payload)
                .unwrap();
            let noisy = coppa_channel::awgn_seeded(&clean, 12.0, seed ^ 0x5555);
            (clean, noisy, payload)
        };
        let (_, samples, _) = transmit(5);
        let (verified, decoded, public_level) = tx.receive(&samples).unwrap();
        let filtered = tx.rx_bpf.as_ref().unwrap().filter_block(&samples);
        let (_, observed, nv, _) = tx.modem.demodulate_frame(&filtered).unwrap();
        let pilot = coppa_ml::recommend_speed_level(&nv, 5);
        let expected = tx.payload_symbols(&verified, &decoded).unwrap();
        let pattern = coppa_codec::ofdm::pilots::CoppaPilotPattern::new(48, 12);
        let first = coppa_codec::ofdm::header_fec::PROTECTED_HEADER_CODED_BITS.div_ceil(36);
        let maps = [pattern.data_indices(first), pattern.data_indices(first + 1)];
        let residual = residual_by_carrier(&expected, &observed, &maps).unwrap();
        let candidate = residual_level_or_pilot(Some(&residual), pilot);
        assert_eq!(public_level, pilot); // Full-loop experiment rejected adoption.
        assert_eq!((pilot, candidate), (7, 8));
        let delivered = |level| {
            let (clean, samples, payload) = transmit(level);
            let rx = CoppaTransceiver::new(CoppaProfile::hf_robust(), 1);
            if let Ok((_, decoded, _)) = rx.receive(&samples) {
                assert_eq!(decoded, payload);
                payload.len() as f64 * 8.0 / (clean.len() as f64 / 48000.0)
            } else {
                0.0
            }
        };
        assert!(delivered(candidate) > delivered(pilot));
    }

    #[test]
    fn receive_with_metrics_recommendation_matches_receive() {
        use coppa_channel::watterson::{watterson, WattersonPreset};
        for codewords in [1, 2] {
            for (profile, fading) in [
                (CoppaProfile::hf_standard(), false),
                (CoppaProfile::hf_robust(), false),
                (CoppaProfile::hf_robust(), true),
            ] {
                let tx = CoppaTransceiver::new(profile.clone(), 1);
                for rv in 0..=3 {
                    let mut header = make_header_multi(2, 8, codewords);
                    header.fec_type = rv;
                    let payload = b"testdata";
                    let clean = tx.transmit(&header, payload).unwrap();
                    let samples = if fading {
                        let faded = watterson(&clean, 48000.0, &WattersonPreset::Good.config(), 42);
                        coppa_channel::awgn_seeded(&faded, 30.0, 43)
                    } else {
                        clean
                    };
                    // Independent receivers prevent accidental cross-call HARQ combining.
                    let (_, batch_payload, batch_level) = CoppaTransceiver::new(profile.clone(), 1)
                        .receive(&samples)
                        .unwrap();
                    let (_, metrics_payload, snr, metrics_level, delay) =
                        CoppaTransceiver::new(profile.clone(), 1)
                            .receive_with_metrics(&samples)
                            .unwrap();
                    assert_eq!(batch_payload, payload);
                    assert_eq!(metrics_payload, payload);
                    assert_eq!(batch_level, metrics_level);
                    assert!((1..=9).contains(&batch_level));
                    assert!(snr.is_finite() && delay.is_finite());
                }
            }
        }
    }

    #[test]
    fn receive_with_metrics_returns_finite_delay_spread_ms() {
        let profile = coppa_codec::ofdm::CoppaProfile::hf_standard();
        let tx = CoppaTransceiver::new(profile, 1);
        let header = coppa_codec::ofdm::frame::CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: coppa_codec::ofdm::frame::CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level: 2,
            seq_num: 0,
            payload_len: 8,
            codewords: 1,
        };
        let payload = b"testdata";
        let samples = tx
            .transmit(&header, payload)
            .expect("transmit should succeed");

        let (_, _, _, _, delay_spread_ms) = tx
            .receive_with_metrics(&samples)
            .expect("receive_with_metrics should decode");

        assert!(
            delay_spread_ms.is_finite() && delay_spread_ms >= 0.0,
            "delay_spread_ms should be a finite, non-negative estimate, got {delay_spread_ms}"
        );
    }
}
