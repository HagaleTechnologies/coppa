//! Main Coppa engine: `CoppaCore` configures `CoppaTransceiver` and exposes
//! batch encode/decode and streaming receive, with optional compression and squelch.

use crate::EngineError;

use coppa_codec::ofdm::coppa_modem::{SPEED_LEVELS, TX_PEAK};
use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_protocol::compression::huffman::HuffmanCodec;
use coppa_protocol::compression::lz4::{lz4_compress, lz4_decompress};
use coppa_protocol::cp_negotiator::CpMode;
use coppa_protocol::modem::floor::{FloorFrame, FloorStream};
use coppa_protocol::modem::streaming::{FailedFrame, InProgressFrame, StreamingReceiver};
use coppa_protocol::modem::transceiver::{CoppaTransceiver, HarqPolicy, MAX_CODEWORDS};

use std::sync::Arc;

use crate::config::{EngineConfig, OfdmBand, HF_MAX_SPEED_LEVEL, HF_NARROW_MAX_SPEED_LEVEL};
use crate::profiles::Profile;

/// Marker byte prepended to frames to indicate compression.
/// On decode, if the first byte of the payload is this marker, the rest is
/// Huffman+LZ4 compressed. Otherwise the payload is raw.
/// On encode, a compressing engine sends the envelope only when it is
/// strictly shorter than the payload, or when the payload itself starts with
/// this marker (SPEC §15.5 sender rule, COP-274); otherwise it sends raw.
const COMPRESSION_MARKER: u8 = 0xFE;

/// Coppa wire-format version this engine transmits and decodes
/// (`docs/SPEC.md` §0.1). It keys the preamble and probe sequences and is
/// carried in `CoppaHeader::version`, so changing it is a wire-format break.
/// An alias of [`coppa_protocol::AIR_PROTOCOL_VERSION`] (COP-178).
pub const WIRE_FORMAT_VERSION: u8 = coppa_protocol::AIR_PROTOCOL_VERSION;

/// The host-API version (COP-178): the version of the command and event
/// contract coppad's VARA-style TCP port, WebSocket API and the C FFI give a
/// host application (`docs/HOST-API.md`).
///
/// Version 1 permits additive changes (new commands, new response fields,
/// new functions); an incompatible change to an existing command, field or
/// event increments it. It is independent of the crate semver, the
/// air-protocol version ([`WIRE_FORMAT_VERSION`]) and the C ABI version.
pub const HOST_API_VERSION: u32 = 1;

/// Low tone of the standard SSB two-tone TX-level calibration signal (Hz).
/// 700 Hz + 1900 Hz is standard amateur-radio TUNE/two-tone practice: both
/// fall well inside the waveform's ~300-2700 Hz SSB passband (see
/// `docs/LIMITATIONS.md`) and are far enough apart that ALC/scope readings aren't
/// confused by beat artifacts.
pub const TUNE_TONE_LOW_HZ: f32 = 700.0;
/// High tone of the standard SSB two-tone TX-level calibration signal (Hz).
pub const TUNE_TONE_HIGH_HZ: f32 = 1900.0;
/// Longest TX-level calibration tone [`CoppaCore::tune_tone`] generates, in
/// seconds. Longer (or infinite) requests are cut to this, so no caller can
/// make the engine allocate without bound (COP-83: VARA `TUNE 1e12` aborted
/// the daemon on a 192 EB allocation).
pub const MAX_TUNE_SECONDS: f32 = 120.0;
/// Lowest single-tone TUNE frequency a host interface accepts (Hz).
pub const TUNE_SINGLE_MIN_HZ: f32 = 300.0;
/// Highest single-tone TUNE frequency a host interface accepts (Hz).
pub const TUNE_SINGLE_MAX_HZ: f32 = 3000.0;

/// One decode result surfaced by [`CoppaCore::push_samples`] for a single frame
/// `StreamingReceiver` completed.
///
/// `payload` is raw bytes: the frame's payload after this engine's optional
/// Huffman+LZ4 decompression (if the compression marker byte is present), with
/// NO UTF-8 conversion. This deliberately differs from `decode`'s batch-path
/// contract (`decode` -> `decode_bytes` + `String::from_utf8`), which is a
/// separate, text-message-only API used only by `coppa-cli`. `push_samples` is
/// the daemon's and FFI's real streaming-decode path, and real session/ARQ
/// traffic (`MacPdu`/`TransportPdu`, especially once Huffman+LZ4-compressed) is
/// essentially never valid UTF-8 — forcing a UTF-8 conversion here silently
/// dropped every such frame (Phase 4 Task 3.5 fix: this field used to be
/// `message: Result<String>` and forced exactly that conversion). Callers that
/// want a text message (e.g. FFI's existing text-message contract) can still
/// attempt `String::from_utf8` themselves on the raw bytes.
#[derive(Debug)]
pub struct StreamFrame {
    /// The frame's payload bytes after optional decompression, or the typed
    /// failure that stopped this one frame (see the struct docs above).
    pub payload: Result<Vec<u8>, EngineError>,
    /// Real per-carrier-noise SNR estimate (dB) from `CoppaTransceiver::
    /// receive_with_metrics`, `10*log10(1/mean(noise_vars))` — NOT the crude
    /// whole-buffer RMS proxy `handle_audio_in` used to compute before Task 7.
    pub snr_db: f32,
    /// Carrier frequency offset (Hz) the sync detector estimated for this frame
    /// before demodulation.
    pub cfo_hz: f32,
    /// Sample index of the frame's preamble start, counted over the samples
    /// passed to [`CoppaCore::push_samples`] since the engine's streaming
    /// receiver was last built. Construction, `reconfigure`, `set_ofdm_band`,
    /// `set_cp_profile`, and a `set_speed_level` that rebuilds (see its doc) each
    /// build a fresh receiver and restart the count at 0. A `set_speed_level`
    /// keeps the receiver and its count only when it stays on the same OFDM
    /// profile and both engine halves are resident. A chunk that squelch drops
    /// never reaches the receiver, so its samples are not counted.
    pub frame_start: u64,
    /// Speed level (1-9) the transmitting station encoded this frame at, from the
    /// decoded protected header (`DecodedFrame::header.speed_level`). Added for
    /// Phase 3 Task 7 so daemon/host telemetry (WebSocket `status`'s `level` field)
    /// can report the link's real current speed level rather than a placeholder.
    pub speed_level: u8,
    /// This station's recommended speed level for its PEER's next transmission
    /// to it (`DecodedFrame::recommended_level`) — fed back on an outgoing ACK so
    /// `coppa_ml::RateLoop` on the peer's side can apply it.
    pub recommended_level: u8,
    /// This frame's measured multipath delay spread (ms), from
    /// `DecodedFrame::delay_spread_ms`. Feeds `coppa_ml::CpGate` in the daemon.
    pub delay_spread_ms: f32,
}

/// Core engine for Coppa digital communications.
///
/// CoppaCore configures a [`CoppaTransceiver`] and exposes batch encode/decode
/// and streaming receive APIs, with optional compression (Huffman + LZ4) and
/// squelch gating. All modulation, FEC, and
/// framing are handled by the transceiver.
///
/// # Example
///
/// Encode a text message to audio samples and decode it back (loopback):
///
/// ```
/// use coppa_engine::CoppaCore;
///
/// let core = CoppaCore::new();
/// let samples = core.encode("Hello Coppa")?;
/// assert!(!samples.is_empty());
///
/// let decoded = core.decode(&samples)?;
/// assert_eq!(decoded, "Hello Coppa");
/// # Ok::<(), coppa_engine::EngineError>(())
/// ```
pub struct CoppaCore {
    /// Movable OFDM transmit state (COP-258). `None` only while a worker
    /// holds the half for an off-loop encode; every synchronous encode and
    /// the batch decode then report [`EngineError::TransmitHalfUnavailable`].
    transmit: Option<TransmitHalf>,
    /// Generation stamp for [`Self::take_transmit`]/[`Self::put_transmit`]:
    /// bumped by every [`Self::reconfigure`], so a half returned after a
    /// rebuild is dropped instead of replacing the new one.
    transmit_generation: u64,
    /// The OFDM profile the transceiver was built for. Held on the core so
    /// profile metadata (debug output, occupied bandwidth, band queries)
    /// stays answerable while the transmit half is checked out.
    ofdm_profile: CoppaProfile,
    config: EngineConfig,
    /// Movable OFDM and floor receive state. Its streaming receiver owns a
    /// transceiver built for the same profile as the transmit path above.
    receive: Option<ReceiveHalf>,
    receive_generation: u64,
    /// COP-168: the configured IR-HARQ combining policy, held engine-side so
    /// it survives [`Self::reconfigure`] even while the receive half is taken
    /// out (COP-246). Every half this core installs is stamped from it.
    harq_policy: HarqPolicy,
    /// Separately detected low-rate floor receive path (air-protocol
    /// version 2, COP-190/ADR-014), constructed alongside the OFDM paths.
    /// Link feeds this detector alongside OFDM and selects the codec through
    /// negotiated floor policy. Direct callers may also use it explicitly.
    /// Shared with every [`TransmitHalf`] via `Arc` so the floor codec stays
    /// usable (and one instance) whether the half is resident or taken.
    floor: Arc<FloorFrame>,
}

/// Movable OFDM transmit state (COP-258): the transceiver plus the encoder
/// settings it was built with. The daemon runs encodes on a blocking worker
/// while its event loop drains audio input, exactly as COP-246 did for the
/// receive half. See [`CoppaCore::take_transmit`].
pub struct TransmitHalf {
    transceiver: CoppaTransceiver,
    speed_level: u8,
    compression_enabled: bool,
    on_vhf: bool,
    on_narrow: bool,
    floor: Arc<FloorFrame>,
    generation: u64,
}

impl std::fmt::Debug for TransmitHalf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransmitHalf")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl TransmitHalf {
    /// Encode a text message to audio samples.
    pub fn encode(&self, message: &str) -> Result<Vec<f32>, EngineError> {
        self.encode_bytes(message.as_bytes())
    }

    /// COP-69/258 twin of [`CoppaCore::encode_bytes`] on the taken half.
    pub fn encode_bytes(&self, data: &[u8]) -> Result<Vec<f32>, EngineError> {
        self.encode_bytes_at(data, self.speed_level, 1)
    }

    /// COP-69/258 twin of [`CoppaCore::encode_bytes_with_codewords`].
    pub fn encode_bytes_with_codewords(
        &self,
        data: &[u8],
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        CoppaCore::check_codewords(codewords)?;
        self.encode_bytes_at(data, self.speed_level, codewords)
    }

    /// COP-69/258 twin of [`CoppaCore::encode_uncompressed_with_codewords`].
    pub fn encode_uncompressed_with_codewords(
        &self,
        data: &[u8],
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        CoppaCore::check_codewords(codewords)?;
        self.transmit_data_packet(data, self.speed_level, codewords, 0, 0)
    }

    /// COP-69/258 twin of [`CoppaCore::encode_bytes_with_level_and_codewords`].
    pub fn encode_bytes_with_level_and_codewords(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        CoppaCore::check_codewords(codewords)?;
        self.check_level(level)?;
        self.encode_bytes_at(data, level, codewords)
    }

    /// COP-300 twin of
    /// [`CoppaCore::encode_uncompressed_with_level_and_codewords`].
    pub fn encode_uncompressed_with_level_and_codewords(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        CoppaCore::check_codewords(codewords)?;
        self.check_level(level)?;
        self.transmit_data_packet(data, level, codewords, 0, 0)
    }

    /// COP-168/258 twin of [`CoppaCore::encode_bytes_tagged`].
    pub fn encode_bytes_tagged(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
        phy_seq: u8,
        rv: u8,
    ) -> Result<Vec<f32>, EngineError> {
        CoppaCore::check_codewords(codewords)?;
        self.check_level(level)?;
        let payload = compress_payload(data, self.compression_enabled);
        self.transmit_data_packet(&payload, level, codewords, phy_seq, rv & 0x03)
    }

    /// COP-119/258 twin of [`CoppaCore::encode_packet_with_seq`].
    pub fn encode_packet_with_seq(
        &self,
        data: &[u8],
        level: u8,
        seq_num: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.check_level(level)?;
        self.transmit_data_packet(data, level, 1, seq_num, 0)
    }

    /// Phase 4/258 twin of [`CoppaCore::encode_bytes_at_level`] (the
    /// station-ID/beacon path).
    pub fn encode_bytes_at_level(&self, data: &[u8], level: u8) -> Result<Vec<f32>, EngineError> {
        self.check_level(level)?;
        if data.len() > u16::MAX as usize {
            return Err(EngineError::PayloadTooLarge {
                len: data.len(),
                max: u16::MAX as usize,
            });
        }

        let header = CoppaHeader {
            version: WIRE_FORMAT_VERSION,
            phy_mode: 0,
            frame_type: CoppaFrameType::Beacon,
            bandwidth: self.transceiver.profile().bandwidth_id,
            fec_type: 0,
            speed_level: level,
            seq_num: 0,
            payload_len: data.len() as u16,
            codewords: 1,
        };

        let samples = self.transceiver.transmit(&header, data)?;
        Ok(samples)
    }

    /// The shared floor codec (COP-190), as [`CoppaCore::floor`] exposes it.
    pub fn floor(&self) -> &FloorFrame {
        &self.floor
    }

    /// The shared body of the `encode_bytes` family: compress, build a
    /// `Data` header at `level`, transmit. See
    /// [`CoppaCore::encode_bytes_at`] for the pipeline contract.
    fn encode_bytes_at(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        let payload = compress_payload(data, self.compression_enabled);
        self.transmit_data_packet(&payload, level, codewords, 0, 0)
    }

    /// See [`CoppaCore::transmit_data_packet`].
    fn transmit_data_packet(
        &self,
        payload: &[u8],
        level: u8,
        codewords: u8,
        seq_num: u8,
        fec_type: u8,
    ) -> Result<Vec<f32>, EngineError> {
        let payload_len =
            u16::try_from(payload.len()).map_err(|_| EngineError::PayloadTooLarge {
                len: payload.len(),
                max: u16::MAX as usize,
            })?;
        let header = CoppaHeader {
            version: WIRE_FORMAT_VERSION,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: self.transceiver.profile().bandwidth_id,
            fec_type,
            speed_level: level,
            seq_num,
            payload_len,
            codewords,
        };
        Ok(self.transceiver.transmit(&header, payload)?)
    }

    /// See [`CoppaCore::check_level`]: level validation against the profile
    /// this half was built with (the half never rebuilds its profile).
    fn check_level(&self, level: u8) -> Result<(), EngineError> {
        CoppaCore::check_level_for(level, self.on_vhf, self.on_narrow)
    }
}

/// Movable streaming OFDM and floor receive state. The daemon runs both
/// decoders on a blocking worker while its event loop drains audio input.
pub struct ReceiveHalf {
    streaming: StreamingReceiver,
    floor_stream: FloorStream,
    squelch_threshold_db: f32,
    compression_enabled: bool,
    generation: u64,
}

impl std::fmt::Debug for ReceiveHalf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReceiveHalf")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl ReceiveHalf {
    /// Decode completed OFDM frames from an audio chunk.
    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<StreamFrame> {
        if squelched(samples, self.squelch_threshold_db) {
            return Vec::new();
        }
        self.streaming
            .push_samples(samples)
            .into_iter()
            .map(|f| StreamFrame {
                payload: decompress_if_needed(f.payload, self.compression_enabled),
                snr_db: f.snr_db,
                cfo_hz: f.cfo_hz,
                frame_start: f.frame_start,
                speed_level: f.header.speed_level,
                recommended_level: f.recommended_level,
                delay_spread_ms: f.delay_spread_ms,
            })
            .collect()
    }

    /// Decode completed floor PDUs from an audio chunk.
    pub fn push_floor_samples(&mut self, chunk: &[f32]) -> Vec<Vec<u8>> {
        self.floor_stream.push(chunk)
    }

    /// COP-278: pass-through of [`StreamingReceiver::take_failed_frames`],
    /// the frames whose header decoded and whose full decode failed since the
    /// last call, oldest first. Independent of
    /// [`CoppaCore::take_failed_headers`]' queue.
    pub fn take_failed_frames(&mut self) -> Vec<FailedFrame> {
        self.streaming.take_failed_frames()
    }

    /// COP-278: pass-through of [`StreamingReceiver::samples_pushed`], the
    /// samples fed to this half's streaming receiver since it was built: the
    /// end of the coordinate [`StreamFrame::frame_start`] and
    /// [`FailedFrame::frame_start`] use. A chunk the squelch rejects is not
    /// fed to the receiver and is not counted.
    pub fn samples_pushed(&self) -> u64 {
        self.streaming.samples_pushed()
    }

    /// COP-389: pass-through of [`StreamingReceiver::in_progress`] for the
    /// engine's [`CoppaCore::rx_in_progress`] query: the OFDM frame still
    /// arriving, with the time left before it completes.
    pub fn in_progress(&self) -> Option<InProgressFrame> {
        self.streaming.in_progress()
    }
}

/// The shared compression step of the `encode_bytes` family (COP-41):
/// with compression enabled, the Huffman+LZ4 envelope with the marker byte
/// prepended when it is strictly shorter than `data` or `data` starts with
/// the marker, otherwise `data` unchanged (SPEC §15.5 sender rule, COP-274).
/// Shared by the core's payload-length queries and by [`TransmitHalf`]
/// (COP-258), so the two can never measure and send different bytes.
fn compress_payload(data: &[u8], compression_enabled: bool) -> Vec<u8> {
    if compression_enabled {
        let huffman = HuffmanCodec::new();
        let huffman_bytes = huffman.encode(data);
        let lz4_bytes = lz4_compress(&huffman_bytes);
        // SPEC §15.5 sender rule (COP-274): send raw when the envelope is not
        // shorter, so incompressible data costs no more than its own size. A
        // payload starting with the marker must keep the envelope, or a
        // compressing receiver would misread its raw bytes as compressed.
        if data.first() != Some(&COMPRESSION_MARKER) && 1 + lz4_bytes.len() >= data.len() {
            return data.to_vec();
        }
        let mut out = Vec::with_capacity(1 + lz4_bytes.len());
        out.push(COMPRESSION_MARKER);
        out.extend_from_slice(&lz4_bytes);
        out
    } else {
        data.to_vec()
    }
}

fn squelched(samples: &[f32], threshold_db: f32) -> bool {
    if threshold_db == f32::NEG_INFINITY {
        return false;
    }
    let rms = if samples.is_empty() {
        0.0f32
    } else {
        (samples.iter().map(|&s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    };
    let rms_db = if rms > 1e-10 {
        20.0 * rms.log10()
    } else {
        -120.0
    };
    rms_db < threshold_db
}

fn decompress_if_needed(
    payload: Vec<u8>,
    compression_enabled: bool,
) -> Result<Vec<u8>, EngineError> {
    if compression_enabled && payload.first() == Some(&COMPRESSION_MARKER) {
        let huffman_bytes = lz4_decompress(&payload[1..])?;
        Ok(HuffmanCodec::new().decode(&huffman_bytes))
    } else {
        Ok(payload)
    }
}

impl std::fmt::Debug for CoppaCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The transceiver and streaming receiver own per-level code tables that
        // would print kilobytes; the config and OFDM geometry identify the engine.
        f.debug_struct("CoppaCore")
            .field("config", &self.config)
            .field("fft_size", &self.ofdm_profile.fft_size)
            .finish_non_exhaustive()
    }
}

impl CoppaCore {
    /// Create a new engine with default configuration (speed_level=1, hf_standard profile).
    pub fn new() -> Self {
        let config = EngineConfig::default();
        Self::build(config)
    }

    /// Create a new engine with the given configuration.
    pub fn with_config(config: EngineConfig) -> Self {
        Self::build(config)
    }

    /// Create a new engine from a named [`Profile`].
    ///
    /// The profile's `ofdm_profile` field ("hf" or "vhf") pins the engine's OFDM
    /// band via [`EngineConfig::from_profile`], so the band holds across every
    /// later `set_speed_level`/`set_cp_profile` rebuild instead of being
    /// re-derived from the speed level (COP-23).
    pub fn from_profile(profile: &Profile) -> Self {
        Self::build(EngineConfig::from_profile(profile))
    }

    /// Build the engine from a config, selecting the appropriate OFDM profile.
    fn build(config: EngineConfig) -> Self {
        let floor = Arc::new(FloorFrame::new());
        let (ofdm_profile, transmit, receive) =
            Self::build_halves(&config, &floor, FloorStream::default());
        Self {
            transmit: Some(transmit),
            transmit_generation: 0,
            ofdm_profile,
            config,
            receive: Some(receive),
            receive_generation: 0,
            harq_policy: HarqPolicy::default(),
            floor,
        }
    }

    /// Build the profile-dependent halves for `config` around an existing
    /// floor codec and floor detector (COP-287). Both halves carry
    /// generation 0; the caller stamps them. Split from [`Self::build`] so
    /// [`Self::reconfigure`] reuses the core's floor codec and moves the old
    /// floor detector in instead of building replacements it would drop.
    fn build_halves(
        config: &EngineConfig,
        floor: &Arc<FloorFrame>,
        floor_stream: FloorStream,
    ) -> (CoppaProfile, TransmitHalf, ReceiveHalf) {
        let ofdm_profile =
            Self::select_ofdm_profile(config.speed_level, config.cp_mode, config.ofdm_band);
        let transceiver = CoppaTransceiver::new(ofdm_profile.clone(), WIRE_FORMAT_VERSION);
        let streaming = StreamingReceiver::new(ofdm_profile.clone(), WIRE_FORMAT_VERSION);
        let receive = ReceiveHalf {
            streaming,
            floor_stream,
            squelch_threshold_db: config.squelch_threshold_db,
            compression_enabled: config.compression_enabled,
            generation: 0,
        };
        let transmit = TransmitHalf {
            transceiver,
            speed_level: config.speed_level,
            compression_enabled: config.compression_enabled,
            on_vhf: Self::resolves_to_vhf(config.speed_level, config.ofdm_band),
            on_narrow: config.ofdm_band == OfdmBand::HfNarrow,
            floor: Arc::clone(floor),
            generation: 0,
        };
        (ofdm_profile, transmit, receive)
    }

    /// The engine's separately detected low-rate floor codec
    /// (air-protocol version 2, COP-190). Encode and receive floor frames
    /// through it directly. Link selects it for negotiated floor sessions;
    /// coppad's event loop selects it for floor handshakes (COP-202).
    /// Stays available while a worker holds the transmit half (COP-258).
    #[must_use]
    pub fn floor(&self) -> &FloorFrame {
        &self.floor
    }

    /// Push floor-band audio into the engine's continuous floor detector
    /// and return CRC-validated floor PDUs once each (COP-190). This path
    /// is separate from [`Self::push_samples`]: an OFDM frame never
    /// delivers here and a floor frame never delivers there.
    pub fn push_floor_samples(&mut self, chunk: &[f32]) -> Vec<Vec<u8>> {
        self.receive
            .as_mut()
            .map_or_else(Vec::new, |rx| rx.push_floor_samples(chunk))
    }

    /// Whether `speed_level` on an engine bound to `band` resolves to the VHF
    /// profile. The one place the HF/VHF decision is made, shared by
    /// `select_ofdm_profile` and `on_vhf_profile` so the two cannot disagree.
    pub(crate) fn resolves_to_vhf(speed_level: u8, band: OfdmBand) -> bool {
        match band {
            OfdmBand::Vhf => true,
            OfdmBand::Hf | OfdmBand::HfNarrow => false,
            OfdmBand::LevelDerived => speed_level >= 5,
        }
    }

    pub(crate) fn level_allowed_on_band(level: u8, band: OfdmBand) -> bool {
        match band {
            OfdmBand::HfNarrow => level <= HF_NARROW_MAX_SPEED_LEVEL,
            _ => Self::resolves_to_vhf(level, band) || level <= HF_MAX_SPEED_LEVEL,
        }
    }

    /// Select the OFDM profile for a speed level, negotiated CP mode, and band.
    ///
    /// The band decides HF vs VHF (see `resolves_to_vhf`): an `OfdmBand::Hf`
    /// engine stays on HF at every level, an `OfdmBand::Vhf` engine stays on
    /// VHF at every level, and an `OfdmBand::LevelDerived` engine uses HF for
    /// levels 1-4 and VHF for 5+. On HF the profile is HF standard, long or
    /// short CP per `cp_mode`; on VHF it is VHF wide regardless of `cp_mode`
    /// (no VHF short-CP variant exists).
    pub(crate) fn select_ofdm_profile(
        speed_level: u8,
        cp_mode: CpMode,
        ofdm_band: OfdmBand,
    ) -> CoppaProfile {
        if ofdm_band == OfdmBand::HfNarrow {
            CoppaProfile::hf_narrow()
        } else if Self::resolves_to_vhf(speed_level, ofdm_band) {
            CoppaProfile::vhf_wide()
        } else {
            match cp_mode {
                CpMode::LongCp => CoppaProfile::hf_standard(),
                CpMode::ShortCp => CoppaProfile::hf_standard_short_cp(),
            }
        }
    }

    /// Whether the currently selected OFDM profile is the VHF one -- i.e. whether
    /// the negotiated HF CP mode (`cp_mode()`) is dormant rather than on air.
    ///
    /// Always `false` for an `OfdmBand::Hf` engine and always `true` for an
    /// `OfdmBand::Vhf` one, whatever the speed level; only an
    /// `OfdmBand::LevelDerived` engine (no band preference) crosses at level 5.
    pub fn on_vhf_profile(&self) -> bool {
        Self::resolves_to_vhf(self.config.speed_level, self.config.ofdm_band)
    }

    /// The OFDM profile selected for the current band and level.
    pub fn ofdm_profile(&self) -> &CoppaProfile {
        &self.ofdm_profile
    }

    /// Whether the current engine is bound to the narrow HF waveform.
    pub fn on_narrow_profile(&self) -> bool {
        self.config.ofdm_band == OfdmBand::HfNarrow
    }

    /// Bandwidth reported to a VARA-style host in the CONNECTED line.
    pub fn reported_bandwidth_hz(&self) -> u32 {
        if self.on_narrow_profile() {
            450
        } else {
            self.occupied_bandwidth_hz()
        }
    }

    /// Frequencies of the profile's default two-tone calibration signal.
    pub fn tune_two_tone_hz(&self) -> (f32, f32) {
        if self.on_narrow_profile() {
            (450.0, 700.0)
        } else {
            (TUNE_TONE_LOW_HZ, TUNE_TONE_HIGH_HZ)
        }
    }

    /// Frequency to offer for single-tone calibration in the dashboard.
    pub fn tune_single_tone_hz(&self) -> u32 {
        if self.on_narrow_profile() {
            575
        } else {
            1500
        }
    }

    /// Frequency used for the closing CW station identifier.
    pub fn cw_id_tone_hz(&self) -> f32 {
        if self.on_narrow_profile() {
            self.tune_single_tone_hz() as f32
        } else {
            crate::morse::CW_ID_TONE_HZ
        }
    }

    /// Occupied bandwidth of the OFDM profile in use, in Hz: active carriers
    /// times carrier spacing (2400 on the HF profiles, long or short CP; 5600
    /// on VHF wide). The VARA `CONNECTED` line reports it. Answered from the
    /// core-held profile, so it works with the transmit half taken out.
    pub fn occupied_bandwidth_hz(&self) -> u32 {
        Self::profile_occupied_hz(&self.ofdm_profile)
    }

    /// Spectrum interval [low, high), in Hz, covering the active carriers.
    /// The exclusive upper edge is one carrier spacing above the last carrier.
    pub fn occupied_band_edges_hz(&self) -> (f32, f32) {
        let profile = &self.ofdm_profile;
        let spacing = profile.carrier_spacing_hz();
        let first = profile.first_active_bin();
        (
            first as f32 * spacing,
            (first + profile.total_active_carriers()) as f32 * spacing,
        )
    }

    /// Occupied bandwidth, in Hz, of the profile `set_speed_level(level)` would
    /// select on this engine's band and CP mode, without rebuilding anything
    /// (COP-21). A caller that holds RF-frequency evidence asks this before
    /// committing to a level: 5600 for a level-derived engine at level 5+, 2400
    /// for any level on an HF-bound engine. `level` is not validated.
    ///
    /// It shares `select_ofdm_profile` with every rebuild, so the answer cannot
    /// disagree with what `set_speed_level` would build.
    pub fn occupied_bandwidth_hz_at(&self, level: u8) -> u32 {
        Self::profile_occupied_hz(&Self::select_ofdm_profile(
            level,
            self.config.cp_mode,
            self.config.ofdm_band,
        ))
    }

    /// Occupied bandwidth of `profile` in Hz: active carriers times carrier
    /// spacing, rounded to whole Hz. Shared by `occupied_bandwidth_hz`,
    /// `occupied_bandwidth_hz_at` and `crate::ladder`.
    pub(crate) fn profile_occupied_hz(profile: &CoppaProfile) -> u32 {
        (profile.total_active_carriers() as f32 * profile.carrier_spacing_hz()).round() as u32
    }

    /// The resident transmit half, or [`EngineError::TransmitHalfUnavailable`]
    /// while a worker holds it (COP-258).
    fn transmit_half(&self) -> Result<&TransmitHalf, EngineError> {
        self.transmit
            .as_ref()
            .ok_or(EngineError::TransmitHalfUnavailable)
    }

    /// Encode a text message to audio samples.
    pub fn encode(&self, message: &str) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?.encode(message)
    }

    /// The exact payload `encode_bytes` would hand the transceiver for
    /// `data`: with compression enabled, the Huffman+LZ4 envelope with the
    /// marker byte prepended when the SPEC §15.5 sender rule chooses it
    /// (COP-274), otherwise `data` unchanged (COP-41 refactor out of
    /// `encode_bytes`, which calls this — the two can never measure and send
    /// different bytes). Reads only the engine-held config, so it works with
    /// the transmit half taken out.
    fn compress_payload(&self, data: &[u8]) -> Vec<u8> {
        compress_payload(data, self.config.compression_enabled)
    }

    /// Exact length of the payload `encode_bytes` would hand the transceiver
    /// for `data` (post-compression, marker included) — without building a
    /// header or synthesizing samples. Callers use this to size writes that
    /// must fit a speed level's payload budget (COP-41): a chunk whose
    /// `encoded_payload_len` is at most `max_payload_for_level(level)` is
    /// exactly a chunk `encode_bytes` will accept at that level. It is never
    /// more than `data.len()` unless `data` starts with `0xFE`, which keeps
    /// the envelope (SPEC §15.5 sender rule, COP-274).
    pub fn encoded_payload_len(&self, data: &[u8]) -> usize {
        self.compress_payload(data).len()
    }

    /// Encode arbitrary binary data to audio samples.
    ///
    /// Pipeline:
    /// 1. Optionally compress (Huffman + LZ4) with a marker byte
    /// 2. Build CoppaHeader
    /// 3. Transmit via CoppaTransceiver
    ///
    /// COP-258: delegates to the resident transmit half and reports
    /// [`EngineError::TransmitHalfUnavailable`] while a worker holds it.
    pub fn encode_bytes(&self, data: &[u8]) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?.encode_bytes(data)
    }

    /// COP-69: [`Self::encode_bytes`]' exact pipeline (optional Huffman+LZ4
    /// compression with the marker byte, `CoppaFrameType::Data`, header
    /// stamped exactly like every other session frame) with the frame
    /// carrying `codewords` (1..=8) LDPC codewords instead of exactly one.
    ///
    /// The existing `encode_bytes` is unchanged and stays 1-codeword; this is
    /// the twin the daemon's session link picks its per-frame codeword count
    /// through. The compressed payload is split near-equally across the
    /// codewords by the transceiver (ranges recompute deterministically from
    /// `(payload_len, codewords)`, so nothing above this layer sizes the
    /// split).
    ///
    /// COP-19 surface: invalid codeword counts and payloads that exceed
    /// `max_multi_payload_for_level(level, codewords)` return `Err`, never
    /// panic. Level validation is the caller's (`encode_bytes` never checked
    /// it either — the transceiver rejects invalid levels).
    pub fn encode_bytes_with_codewords(
        &self,
        data: &[u8],
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_bytes_with_codewords(data, codewords)
    }

    /// Encode a Data frame without applying compression, using 1..=8 codewords.
    ///
    /// A compression-enabled receiver decompresses payloads starting with `0xFE`.
    /// Callers must frame their payload so its first byte cannot equal that marker.
    /// The daemon's Datagram MAC header starts with `0x19` and provides this framing.
    pub fn encode_uncompressed_with_codewords(
        &self,
        data: &[u8],
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_uncompressed_with_codewords(data, codewords)
    }

    /// COP-300: [`Self::encode_bytes_with_level_and_codewords`]' exact
    /// header (`CoppaFrameType::Data` at `level`, `codewords` codewords,
    /// `seq_num` 0, `fec_type` 0) without the §15.1 envelope, whatever this
    /// engine's compression config says.
    ///
    /// This is the send half of a session frame whose negotiated
    /// `compression` capability is clear (SPEC §15.5): the caller holds the
    /// negotiated bit and is its source of truth. A caller that sizes a
    /// frame with [`Self::encoded_payload_len_uncompressed`] must send it
    /// through this twin or [`Self::encode_uncompressed_with_codewords`], so
    /// measuring and sending cannot disagree. A session MAC frame starts with
    /// its version/type byte (`0x1n`), so a compression-enabled receiver
    /// never mistakes it for the `0xFE` envelope.
    pub fn encode_uncompressed_with_level_and_codewords(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_uncompressed_with_level_and_codewords(data, level, codewords)
    }

    /// COP-300: the payload length the uncompressed twins
    /// ([`Self::encode_uncompressed_with_codewords`],
    /// [`Self::encode_uncompressed_with_level_and_codewords`]) hand the
    /// transceiver for `data`: `data.len()`, because they never apply the
    /// envelope. The session sizes a frame with this when its negotiated
    /// `compression` capability is clear, and must then send it through one
    /// of those twins.
    pub fn encoded_payload_len_uncompressed(&self, data: &[u8]) -> usize {
        data.len()
    }

    /// COP-69: shared codeword-count validation for the codeword-aware
    /// encode twins (COP-19 surface: `Err`, never a panic).
    fn check_codewords(codewords: u8) -> Result<(), EngineError> {
        if codewords > MAX_CODEWORDS {
            return Err(EngineError::TooManyCodewords {
                requested: codewords,
                max: MAX_CODEWORDS,
            });
        }
        if codewords == 0 {
            return Err(EngineError::ZeroCodewords);
        }
        Ok(())
    }

    /// COP-69: the fade-hold re-encode twin of
    /// [`Self::encode_bytes_with_level`] for a session frame sent with
    /// `codewords` codewords: the same byte-identical frame bytes,
    /// re-encoded at the fallback level *at the same codeword count* --
    /// a multi-codeword segment's budget is
    /// `max_multi_payload_for_level(level, codewords)`, so judging it
    /// against the 1-codeword budget (the pre-COP-69 `fittest_level` rule)
    /// would reject it at every level.
    pub fn encode_bytes_with_level_and_codewords(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_bytes_with_level_and_codewords(data, level, codewords)
    }

    /// COP-69: [`Self::encoded_payload_len`]'s answer for a frame that will
    /// be encoded with `codewords` codewords — the number of payload bytes
    /// [`Self::encode_bytes_with_codewords`] will split across them. The
    /// compressed length itself is independent of the codeword count (one
    /// payload, split by the transceiver); what changes with `codewords` is
    /// the budget the length must fit, `max_multi_payload_for_level(level,
    /// codewords)`. Kept as a separate named twin so the session chunker's
    /// budget check reads symmetrically against that budget.
    pub fn encoded_payload_len_with_codewords(&self, data: &[u8], codewords: u8) -> usize {
        debug_assert!(
            (1..=MAX_CODEWORDS).contains(&codewords),
            "codewords out of the 1..=MAX_CODEWORDS frame range"
        );
        self.compress_payload(data).len()
    }

    /// COP-68: `encode_bytes`' exact pipeline (Huffman+LZ4 compression with
    /// the marker byte when enabled and the SPEC §15.5 sender rule chooses
    /// it, COP-274; `CoppaFrameType::Data`, `seq_num`/
    /// `fec_type` stamped exactly like every other session frame) at an
    /// explicit `level` (1-9), overriding `self.config.speed_level` for this
    /// one call.
    ///
    /// This is the session fade-hold's fallback encode: a retransmission
    /// whose frame bytes are byte-identical to the original (rebuilt from
    /// the segment data) but whose PHY level drops to the most robust level
    /// whose payload budget still fits the frame. It shares
    /// `Self::encode_bytes_at` with [`Self::encode_bytes`] so the two can
    /// never diverge -- unlike [`Self::encode_bytes_at_level`] (Beacon frame
    /// type, no compression, the station-ID/beacon path), which is left
    /// alone for its existing callers.
    ///
    /// Same profile rule as [`Self::encode_bytes_at_level`]: the OFDM
    /// profile is never rebuilt here, so `level` means "most robust
    /// modulation/FEC within the profile already in use", and level 9 is
    /// rejected while this engine is on an HF profile.
    pub fn encode_bytes_with_level(&self, data: &[u8], level: u8) -> Result<Vec<f32>, EngineError> {
        // COP-258: the checked-out error takes precedence over input
        // validation, so the promised `TransmitHalfUnavailable` cannot be
        // masked by an `InvalidSpeedLevel` while a worker holds the half.
        // With the half resident the validation order is unchanged.
        let half = self.transmit_half()?;
        self.check_level(level, self.on_vhf_profile())?;
        half.encode_bytes_at(data, level, 1)
    }

    /// COP-168: [`Self::encode_bytes_with_level_and_codewords`] with an
    /// explicit PHY `seq_num` and redundancy version, for a windowed session
    /// frame (COP-168 design rule 2: `phy_seq` packs the frames remaining in the
    /// keying and the HARQ key; a retransmission carries the next RV).
    ///
    /// The payload is compressed exactly as `encode_bytes_at` compresses it,
    /// so every attempt of one segment carries identical information bits
    /// and the receiver can combine them. Only `rv & 0x03` goes on the wire
    /// (the low two bits of `fec_type`); the high bits stay reserved.
    pub fn encode_bytes_tagged(
        &self,
        data: &[u8],
        level: u8,
        codewords: u8,
        phy_seq: u8,
        rv: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_bytes_tagged(data, level, codewords, phy_seq, rv)
    }

    /// COP-168: set the streaming receiver's IR-HARQ combining policy. It
    /// survives [`Self::reconfigure`] and every rebuild that goes through it,
    /// including a rebuild that runs while the receive half is taken out:
    /// the policy is held on the engine and stamped onto every half it
    /// installs, so a taken half returning later cannot revert it.
    pub fn set_harq_policy(&mut self, policy: HarqPolicy) {
        self.harq_policy = policy;
        if let Some(rx) = self.receive.as_mut() {
            rx.streaming.set_harq_policy(policy);
        }
    }

    /// COP-168: pass-through of [`StreamingReceiver::take_failed_headers`],
    /// the headers of frames whose header decoded and payload failed since
    /// the last call. A rebuild drops the backlog.
    pub fn take_failed_headers(&mut self) -> Vec<CoppaHeader> {
        self.receive
            .as_mut()
            .map_or_else(Vec::new, |rx| rx.streaming.take_failed_headers())
    }

    /// COP-278: pass-through of [`StreamingReceiver::take_failed_frames`],
    /// the frames whose header decoded and whose full decode failed since
    /// the last call, oldest first. Empty while the receive half is taken out
    /// (read [`ReceiveHalf::take_failed_frames`] then). A rebuild drops the
    /// backlog.
    pub fn take_failed_frames(&mut self) -> Vec<FailedFrame> {
        self.receive
            .as_mut()
            .map_or_else(Vec::new, |rx| rx.streaming.take_failed_frames())
    }

    /// COP-168: pass-through of
    /// [`StreamingReceiver::harq_combined_successes`], counted since this
    /// engine's streaming receiver was last built.
    pub fn harq_combined_successes(&self) -> u64 {
        self.receive
            .as_ref()
            .map_or(0, |rx| rx.streaming.harq_combined_successes())
    }

    /// Encode one uncompressed session packet with a distinct PHY HARQ key.
    /// Outer-code shards must retain their equal wire lengths, independent of
    /// the engine's compression setting. See SPEC §22.
    pub fn encode_packet_with_seq(
        &self,
        data: &[u8],
        level: u8,
        seq_num: u8,
    ) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?
            .encode_packet_with_seq(data, level, seq_num)
    }

    /// Drop the streaming receiver's stored soft information for a PHY key.
    pub fn harq_evict(&mut self, seq_num: u8) {
        if let Some(rx) = self.receive.as_mut() {
            rx.streaming.harq_evict(seq_num);
        }
    }

    /// Encode arbitrary binary data to audio samples at an explicit `level`
    /// (1-9), overriding `self.config.speed_level` for this one call.
    ///
    /// Reuses `self.transceiver` directly rather than constructing a second
    /// transceiver/engine instance: `CoppaTransceiver::new` eagerly builds
    /// per-speed-level modulation/FEC state (`LevelComponents`) for *every*
    /// speed level up front, keyed purely off `CoppaHeader::speed_level` --
    /// see `CoppaTransceiver::transmit`. The one thing that stays fixed is the
    /// OFDM PHY layer itself (FFT size/carrier layout/HF-bandpass, chosen by
    /// whichever `CoppaProfile` this engine was built with) -- forcing
    /// `level` here does NOT switch between the HF and VHF profiles. That's
    /// intentional: a level-1 frame sent over a *different* OFDM profile than
    /// the rest of this link's traffic would be a physically different
    /// waveform a fixed-profile `StreamingReceiver` (this engine's own, and
    /// any peer's) couldn't sync to -- level here means "most robust
    /// modulation/FEC within the profile already in use for this link", not
    /// "force HF profile regardless of link config".
    ///
    /// No compression is applied (unlike `encode_bytes`): callers needing a
    /// forced-level frame (station ID / beacon, Phase 4 Task 3) send small,
    /// simple payloads where compression overhead isn't worth the complexity.
    ///
    /// Because the profile is never rebuilt here, the HF ceiling is checked
    /// against the profile already in use: level 9 is rejected whenever this
    /// engine is on an HF profile, including a level-derived engine below level 5.
    pub fn encode_bytes_at_level(&self, data: &[u8], level: u8) -> Result<Vec<f32>, EngineError> {
        self.transmit_half()?.encode_bytes_at_level(data, level)
    }

    /// Generate a TX-level calibration ("TUNE") tone: an operator keys this and
    /// advances their radio's audio drive until ALC just registers, then backs
    /// off — standard amateur SSB practice (analogous to VARA's `TUNE`).
    ///
    /// Defaults to the equal-amplitude pair from [`Self::tune_two_tone_hz`].
    /// Pass `single_hz` for a
    /// single-tone variant (e.g. for power measurement with a wattmeter, where
    /// a two-tone signal's fluctuating envelope makes a peak reading ambiguous).
    ///
    /// Peak-normalized to the same [`TX_PEAK`] frames use, so the drive level
    /// an operator sets here transfers directly to real traffic.
    ///
    /// On HF_NARROW both ends of the buffer rise and fall over
    /// [`crate::morse::CW_EDGE_SECONDS`] (raised cosine, at most half the
    /// buffer), so a two-tone or 575 Hz burst of 20 ms or more keeps at
    /// least 99% of its power inside 325-825 Hz. Other profiles are
    /// hard-keyed.
    ///
    /// `seconds` is capped at [`MAX_TUNE_SECONDS`]; a NaN or negative
    /// duration gives an empty buffer.
    pub fn tune_tone(&self, seconds: f32, single_hz: Option<f32>) -> Vec<f32> {
        let sample_rate = self.config.sample_rate as f32;
        let seconds = if seconds.is_nan() {
            0.0
        } else {
            seconds.clamp(0.0, MAX_TUNE_SECONDS)
        };
        let n = (seconds * sample_rate).round().max(0.0) as usize;
        let two_pi = std::f32::consts::TAU;
        let (low_hz, high_hz) = self.tune_two_tone_hz();

        let mut samples: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / sample_rate;
                match single_hz {
                    Some(freq) => (two_pi * freq * t).sin(),
                    None => (two_pi * low_hz * t).sin() + (two_pi * high_hz * t).sin(),
                }
            })
            .collect();

        // COP-357: hard-keyed edges spread a short narrow burst past the
        // 325-825 Hz segment (a 50 ms two-tone kept 98.98% inside). Shape
        // both ends like the CW ID's key-down runs. Wide profiles keep
        // today's hard-keyed buffer.
        if self.on_narrow_profile() && n > 1 {
            let edge = ((crate::morse::CW_EDGE_SECONDS * sample_rate).round() as usize).min(n / 2);
            let last = n - 1;
            for (k, s) in samples.iter_mut().enumerate() {
                let from_edge = k.min(last - k);
                if from_edge < edge {
                    let x = std::f32::consts::PI * from_edge as f32 / edge as f32;
                    *s *= 0.5 * (1.0 - x.cos());
                }
            }
        }

        let peak = samples.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        if peak > 1e-12 {
            let gain = TX_PEAK / peak;
            for s in &mut samples {
                *s *= gain;
            }
        }
        samples
    }

    /// Decode audio samples back to a text message.
    pub fn decode(&self, samples: &[f32]) -> Result<String, EngineError> {
        let data = self.decode_bytes(samples)?;
        let message = String::from_utf8(data)?;
        Ok(message)
    }

    /// Decode audio samples back to raw bytes.
    ///
    /// Pipeline:
    /// 1. Squelch check (reject silence)
    /// 2. Receive via CoppaTransceiver
    /// 3. Optionally decompress (LZ4 + Huffman)
    ///
    /// COP-258: the batch decode shares the transmit half's transceiver, so
    /// it reports [`EngineError::TransmitHalfUnavailable`] while a worker
    /// holds the half. Streaming decode ([`Self::push_samples`]) is
    /// unaffected.
    pub fn decode_bytes(&self, samples: &[f32]) -> Result<Vec<u8>, EngineError> {
        // COP-258: the checked-out error takes precedence over the squelch
        // and empty-input checks, so the promised `TransmitHalfUnavailable`
        // cannot be masked by `NoSignalDetected`/`NoSamplesToDecode` while a
        // worker holds the half. With the half resident the validation order
        // is unchanged.
        let half = self.transmit_half()?;
        if self.is_squelched(samples) {
            return Err(EngineError::NoSignalDetected);
        }

        if samples.is_empty() {
            return Err(EngineError::NoSamplesToDecode);
        }

        let (_header, payload, _recommended_level) = half.transceiver.receive(samples)?;

        self.decompress_if_needed(payload)
    }

    /// Feed a chunk of audio samples through the streaming receiver, returning
    /// zero or more decode results for any frames that completed as a result of
    /// this chunk.
    ///
    /// This is the streaming counterpart of `decode`/`decode_bytes` (used by the
    /// daemon and FFI, which previously re-ran a batch `decode` over a
    /// hand-managed sliding window — see the Task 7 report for the migration and
    /// why squelch is evaluated per pushed chunk here, rather than per
    /// accumulated window as the batch path did): each incoming chunk is
    /// squelch-gated exactly like `decode_bytes` before it reaches the
    /// `StreamingReceiver`, and each frame the receiver completes has this
    /// engine's Huffman+LZ4 decompression applied to its payload (no UTF-8
    /// conversion — see `StreamFrame::payload`'s doc for why this differs from
    /// `decode`'s batch-path contract).
    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<StreamFrame> {
        self.receive
            .as_mut()
            .map_or_else(Vec::new, |rx| rx.push_samples(samples))
    }

    fn is_squelched(&self, samples: &[f32]) -> bool {
        squelched(samples, self.config.squelch_threshold_db)
    }

    fn decompress_if_needed(&self, payload: Vec<u8>) -> Result<Vec<u8>, EngineError> {
        decompress_if_needed(payload, self.config.compression_enabled)
    }

    /// Detect a likely compressed frame received with compression disabled.
    /// An exact compressor round trip is still ambiguous with deliberately
    /// constructed raw bytes; a future wire envelope would resolve that.
    pub fn appears_compressed_with_wrong_profile(&self, payload: &[u8]) -> bool {
        if self.config.compression_enabled || payload.first() != Some(&COMPRESSION_MARKER) {
            return false;
        }
        let Ok(huffman_bytes) = lz4_decompress(&payload[1..]) else {
            return false;
        };
        let huffman = HuffmanCodec::new();
        let original = huffman.decode(&huffman_bytes);
        let recompressed = {
            let mut bytes = vec![COMPRESSION_MARKER];
            bytes.extend(lz4_compress(&huffman.encode(&original)));
            bytes
        };
        recompressed == payload
    }

    /// COP-68: pass-through of [`StreamingReceiver::header_only_decodes`] --
    /// how many candidates decoded a protected header but failed payload FEC
    /// since this engine's streaming receiver was built. The daemon reads it
    /// as a before/after delta around each `push_samples` call to treat a
    /// header-only decode as peer evidence for the session fade-hold.
    pub fn header_only_decodes(&self) -> u32 {
        self.receive
            .as_ref()
            .map_or(0, |rx| rx.streaming.header_only_decodes())
    }

    /// Get a reference to the current configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Rebuild the engine with a new configuration.
    ///
    /// COP-168: the streaming receiver's [`HarqPolicy`] carries over to the
    /// rebuilt receiver; its soft buffers and counters do not. The carry is
    /// from the engine-held policy, so it also holds when the receive half
    /// is taken out while this runs. The floor detector keeps its history
    /// when the receive half is present.
    ///
    /// COP-258: installs a fresh transmit half stamped with a new
    /// generation, so a half a worker still holds is stale when returned
    /// (see [`Self::put_transmit`]). The shared floor codec carries over.
    ///
    /// COP-287: the new halves are built around the core's existing floor
    /// codec, and the resident receive half's floor detector moves into the
    /// new one (a fresh detector when the receive half is taken), so a
    /// rebuild constructs no floor codec or detector it would drop.
    pub fn reconfigure(&mut self, config: EngineConfig) {
        let policy = self.harq_policy;
        let floor_stream = self
            .receive
            .take()
            .map_or_else(FloorStream::default, |previous| previous.floor_stream);
        // COP-258: every half this core installs shares the core's one
        // reusable floor codec, so `floor()` and the resident half stay a
        // single instance across reconfigures, exactly as within one build.
        let (ofdm_profile, mut transmit, mut receive) =
            Self::build_halves(&config, &self.floor, floor_stream);
        self.transmit_generation = self.transmit_generation.wrapping_add(1);
        transmit.generation = self.transmit_generation;
        self.transmit = Some(transmit);
        self.ofdm_profile = ofdm_profile;
        self.config = config;
        self.receive_generation = self.receive_generation.wrapping_add(1);
        receive.generation = self.receive_generation;
        receive.streaming.set_harq_policy(policy);
        self.receive = Some(receive);
    }

    /// Move the transmit state to a worker while retaining the receive
    /// engine (COP-258, the transmit counterpart of
    /// [`Self::take_receive`]). Until [`Self::put_transmit`] restores it,
    /// the synchronous encode entry points and the batch decode report
    /// [`EngineError::TransmitHalfUnavailable`]; configuration queries,
    /// streaming receive and the floor codec stay available. A second take
    /// returns `None`. A reconfigure installs a new half and makes the
    /// taken one stale, so return it to the same core. `set_speed_level`
    /// also rebuilds while this half is out.
    pub fn take_transmit(&mut self) -> Option<TransmitHalf> {
        self.transmit.take()
    }

    /// Restore a half taken by [`Self::take_transmit`]. If reconfiguration
    /// installed a new half meanwhile, the stale return is dropped and the
    /// replacement stays; a return to an occupied slot is ignored the same
    /// way. The half keeps its own encoder settings (speed level,
    /// compression) from the build it was taken from.
    pub fn put_transmit(&mut self, half: TransmitHalf) {
        if half.generation == self.transmit_generation && self.transmit.is_none() {
            self.transmit = Some(half);
        }
    }

    /// Move the receive state to a worker while retaining the transmit engine.
    /// Until [`Self::put_receive`] restores it, the engine-side
    /// `push_samples`/`push_floor_samples` return nothing, receive counters
    /// read zero and `harq_evict` is a no-op; configuration calls such as
    /// [`Self::set_harq_policy`] keep recording engine-side and apply on
    /// restore. A reconfigure installs a new receive half and makes the
    /// taken one stale. `set_speed_level` also rebuilds while this half is
    /// out.
    pub fn take_receive(&mut self) -> Option<ReceiveHalf> {
        self.receive.take()
    }

    /// Restore a half taken by [`Self::take_receive`]. If reconfiguration
    /// installed a new half meanwhile, drop the stale one. The engine-held
    /// [`HarqPolicy`] is re-applied, so a policy set while the half was out
    /// takes effect on restore.
    pub fn put_receive(&mut self, mut half: ReceiveHalf) {
        if half.generation == self.receive_generation && self.receive.is_none() {
            half.streaming.set_harq_policy(self.harq_policy);
            self.receive = Some(half);
        }
    }

    /// COP-389: the OFDM frame currently being received, if any — a
    /// sync-confirmed candidate whose protected header has decoded, still
    /// accumulating (see [`StreamingReceiver::in_progress`]). Read between
    /// decode jobs: while a worker holds the receive half the engine has
    /// nothing to report. Callers use it to keep transmissions off the
    /// channel until a peer frame that is still arriving finishes (the
    /// daemon's SPEC §23 R1 peer-data hold).
    pub fn rx_in_progress(&self) -> Option<InProgressFrame> {
        self.receive.as_ref().and_then(|half| half.in_progress())
    }

    /// Change this engine's configured speed level in place (Phase 4 Task 6,
    /// added for FFI v2's `coppa_engine_set_speed_level`).
    ///
    /// COP-287: when the new level selects the same OFDM profile as the current
    /// one and both halves are resident, this only records the level. The
    /// transmit half encodes at it from the next frame. Nothing is rebuilt or
    /// allocated, and the streaming receiver keeps its buffered audio, its
    /// `frame_start` count and its HARQ buffers. The receive path does not depend
    /// on this station's level, because every frame carries its own level in its
    /// protected header. On an engine whose band is `OfdmBand::Hf` or
    /// `OfdmBand::Vhf`, every level change made with both halves resident takes
    /// this path.
    ///
    /// Otherwise it rebuilds the transceiver and streaming receiver exactly like
    /// `reconfigure`: when the level moves an `OfdmBand::LevelDerived` engine
    /// between the HF and VHF profiles (between levels 4 and 5), or when a worker
    /// holds either half (see `take_transmit` and `take_receive`). A rebuild
    /// discards samples buffered in the streaming receiver, restarts the
    /// `frame_start` count, and makes a taken half stale.
    ///
    /// The level does NOT change the OFDM band of an engine whose `ofdm_band` is
    /// `OfdmBand::Hf` or `OfdmBand::Vhf` -- which includes every engine built from
    /// a named [`Profile`] -- so an HF-configured engine stays HF-legal at every
    /// level (COP-23; before that, `select_ofdm_profile` re-derived the band from
    /// the level alone and an HF engine went on air as `vhf_wide` at level 5).
    /// Only an `OfdmBand::LevelDerived` engine (the `EngineConfig::default()`, no
    /// band preference) still crosses to VHF at level 5.
    ///
    /// Crossing into VHF does NOT touch `cp_mode`. It does not need to:
    /// `select_ofdm_profile` already ignores `cp_mode` entirely at VHF (see
    /// `test_select_ofdm_profile_ignores_cp_mode_in_vhf_range`), so a retained
    /// `ShortCp` cannot select a nonexistent VHF short-CP profile. `cp_mode` is the
    /// *negotiated HF CP mode*: in effect while the engine is on an HF profile,
    /// retained (dormant) while `on_vhf_profile()` -- so a `RateLoop` excursion
    /// into VHF and back cannot silently discard a mode the peer still believes is
    /// in force. Before COP-2 this reset
    /// was permanent, and dropping back below level 5 rebuilt onto `hf_standard`
    /// while the peer stayed on `hf_standard_short_cp`: a mutually-undecodable link
    /// with no give-up trigger armed anywhere (the negotiation had already
    /// succeeded) and no reachable recovery path.
    ///
    /// Returns an error, leaving this engine's current config untouched, if
    /// `level` is not a valid wire speed level (1-9) or is unavailable on this band -- see
    /// `coppa_protocol::modem::speed_level_components`, the single source of
    /// truth for valid levels that this deliberately defers to rather than
    /// duplicating.
    pub fn set_speed_level(&mut self, level: u8) -> Result<(), EngineError> {
        let on_vhf = Self::resolves_to_vhf(level, self.config.ofdm_band);
        self.check_level(level, on_vhf)?;
        // COP-287: nothing `build` makes depends on the level, only on the
        // profile. With the profile unchanged and both halves resident, record
        // the level on the config and the transmit half and keep everything.
        let profile = Self::select_ofdm_profile(level, self.config.cp_mode, self.config.ofdm_band);
        if profile == self.ofdm_profile && self.receive.is_some() {
            if let Some(tx) = self.transmit.as_mut() {
                tx.speed_level = level;
                tx.on_vhf = on_vhf;
                self.config.speed_level = level;
                return Ok(());
            }
        }
        let mut config = self.config.clone();
        config.speed_level = level;
        self.reconfigure(config);
        Ok(())
    }

    /// Rebind this engine's OFDM band in place (COP-21), keeping its speed level
    /// and negotiated CP mode.
    ///
    /// Like a cross-profile `set_speed_level`, this rebuilds the transceiver and
    /// streaming receiver (any samples buffered mid-frame in the streaming
    /// receiver are discarded). The engine itself stays frequency-blind: a caller that holds
    /// RF-frequency evidence (`coppad` does) decides when to call this, typically
    /// after `occupied_bandwidth_hz_at` shows a level would be wideband.
    ///
    /// Returns an error, leaving this engine's current config untouched, if the
    /// current speed level is not available on `band` (level 9 on HF): lower the
    /// level first.
    pub fn set_ofdm_band(&mut self, band: OfdmBand) -> Result<(), EngineError> {
        Self::check_level_for(
            self.config.speed_level,
            Self::resolves_to_vhf(self.config.speed_level, band),
            band == OfdmBand::HfNarrow,
        )?;
        let mut config = self.config.clone();
        config.ofdm_band = band;
        self.reconfigure(config);
        Ok(())
    }

    /// Validate `level` for a frame sent on the VHF profile (`on_vhf_profile`)
    /// or on an HF profile, which carries levels 1-8 only.
    pub(crate) fn check_level(&self, level: u8, on_vhf_profile: bool) -> Result<(), EngineError> {
        Self::check_level_for(level, on_vhf_profile, self.on_narrow_profile())
    }

    /// The profile-half of [`Self::check_level`], shared with
    /// [`TransmitHalf::check_level`] (COP-258).
    fn check_level_for(
        level: u8,
        on_vhf_profile: bool,
        on_narrow: bool,
    ) -> Result<(), EngineError> {
        coppa_protocol::modem::speed_level_components(level)
            .map_err(|_| EngineError::InvalidSpeedLevel { level })?;
        if on_narrow && level > HF_NARROW_MAX_SPEED_LEVEL {
            return Err(EngineError::SpeedLevelUnavailableOnNarrow { level });
        }
        if !on_vhf_profile && level > HF_MAX_SPEED_LEVEL {
            return Err(EngineError::SpeedLevelUnavailableOnHf { level });
        }
        Ok(())
    }

    /// Wire speed levels `set_speed_level` accepts on this engine's configured band.
    /// HF profiles carry levels 1-8; VHF and level-derived engines carry 1-9.
    /// `encode_bytes_at_level` also rejects 9 while a level-derived engine is
    /// still on HF (below level 5), because it never rebuilds the profile.
    pub fn available_speed_levels(&self) -> Vec<u8> {
        SPEED_LEVELS
            .iter()
            .filter(|speed| Self::level_allowed_on_band(speed.level, self.config.ofdm_band))
            .map(|speed| speed.level)
            .collect()
    }

    /// The speed level currently configured for outgoing `encode_bytes` calls.
    /// Added alongside `set_speed_level` (also FFI-v2-motivated) so callers —
    /// including tests — can verify a `set_speed_level` call actually took effect
    /// without reaching into private config state.
    pub fn speed_level(&self) -> u8 {
        self.config.speed_level
    }

    /// Change this engine's configured CP mode in place. Only affects HF
    /// profile selection (has no on-air effect while `on_vhf_profile()`) -- see
    /// `select_ofdm_profile`.
    /// Unlike `set_speed_level`, there's no invalid `CpMode` value to
    /// reject, so this is infallible.
    ///
    /// Like a cross-profile `set_speed_level`, this rebuilds the transceiver
    /// and streaming receiver on every call, including a call with the
    /// current mode (any samples buffered mid-frame in the streaming receiver
    /// are discarded).
    pub fn set_cp_profile(&mut self, mode: CpMode) {
        let mut config = self.config.clone();
        config.cp_mode = mode;
        self.reconfigure(config);
    }

    /// The CP mode currently configured for outgoing `encode_bytes` calls.
    ///
    /// While `on_vhf_profile()` is true this reports the *retained negotiated HF
    /// mode*, NOT the profile actually on air -- `select_ofdm_profile` builds
    /// `vhf_wide` there regardless (see `set_speed_level`'s doc for why the mode is
    /// retained rather than reset). That happens at `speed_level() >= 5` only for
    /// an `OfdmBand::LevelDerived` engine; an `OfdmBand::Hf` engine keeps this
    /// mode on air at every level (COP-23). A caller reading this to infer the live
    /// waveform must check `on_vhf_profile()` first; it answers "what CP mode did
    /// this station and its peer agree on", which is what COP-2's
    /// engine/negotiator invariant is about.
    pub fn cp_mode(&self) -> CpMode {
        self.config.cp_mode
    }
}

impl Default for CoppaCore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_receive_round_trip_carries_receiver_state() {
        let mut core = CoppaCore::new();
        let samples = with_lead_and_trail(&core.encode("moved receive state").unwrap());
        let midpoint = samples.len() / 2;
        let mut rx = core.take_receive().unwrap();
        assert!(rx.push_samples(&samples[..midpoint]).is_empty());
        core.put_receive(rx);
        let frames = core.push_samples(&samples[midpoint..]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.as_ref().unwrap(), b"moved receive state");
    }

    #[test]
    fn put_receive_drops_a_stale_half_after_reconfigure() {
        let mut core = CoppaCore::new();
        let old = core.take_receive().unwrap();
        core.set_speed_level(3).unwrap();
        core.put_receive(old);
        assert_eq!(core.speed_level(), 3);
        let samples = with_lead_and_trail(&core.encode("new profile").unwrap());
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.as_ref().unwrap(), b"new profile");
    }

    /// COP-389: the core surfaces the streaming receiver's in-progress frame
    /// while a peer frame is mid-reception, reads nothing while a worker
    /// holds the receive half, and nothing once the frame completed.
    #[test]
    fn rx_in_progress_tracks_a_frame_and_reads_nothing_while_taken_out() {
        use std::time::Duration;
        let mut core = CoppaCore::new();
        let samples = with_lead_and_trail(&core.encode("in progress report").unwrap());
        let midpoint = samples.len() / 2;
        let mut seen = Vec::new();
        for chunk in samples[..midpoint].chunks(960) {
            core.push_samples(chunk);
            if let Some(in_progress) = core.rx_in_progress() {
                seen.push(in_progress);
            }
        }
        assert!(
            !seen.is_empty(),
            "the frame was mid-reception at some chunk"
        );
        assert!(
            seen.iter().all(|p| p.remaining > Duration::ZERO),
            "a frame still arriving has time left"
        );
        assert!(
            seen.iter()
                .map(|p| p.start)
                .all(|start| start == seen[0].start),
            "the same candidate is reported until it completes"
        );
        let taken = core.take_receive().unwrap();
        assert!(
            core.rx_in_progress().is_none(),
            "nothing to report while a worker holds the half"
        );
        core.put_receive(taken);
        let frames = core.push_samples(&samples[midpoint..]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.as_ref().unwrap(), b"in progress report");
        assert!(
            core.rx_in_progress().is_none(),
            "nothing is in progress once the frame completed"
        );
    }

    /// COP-278 fixture: a level-1, 39-byte frame behind 4,800 zero samples
    /// with its last 70 percent zeroed (the header survives, the payload does
    /// not), then 13,000 zeros.
    fn damaged_frame_stream(core: &CoppaCore) -> Vec<f32> {
        let payload: Vec<u8> = (0..39u8)
            .map(|i| i.wrapping_mul(5).wrapping_add(1))
            .collect();
        let mut frame = core.encode_bytes_at_level(&payload, 1).unwrap();
        let keep = frame.len() * 3 / 10;
        frame[keep..].fill(0.0);
        let mut stream = vec![0.0f32; 4_800];
        stream.extend_from_slice(&frame);
        stream.extend(std::iter::repeat_n(0.0f32, 13_000));
        stream
    }

    /// COP-278 (AC16): a taken receive half reports its failed frames and
    /// its sample count; the core reads nothing while the half is out, and
    /// nothing after it returns, because the half was already drained.
    #[test]
    fn receive_half_hands_over_failed_frames_and_samples_pushed() {
        let mut core = CoppaCore::new();
        let stream = damaged_frame_stream(&core);
        let mut half = core.take_receive().unwrap();
        let mut frames = Vec::new();
        for chunk in stream.chunks(960) {
            frames.extend(half.push_samples(chunk));
        }
        assert!(frames.is_empty(), "the damaged frame must not decode");
        assert_eq!(half.samples_pushed(), stream.len() as u64);
        assert!(
            core.take_failed_frames().is_empty(),
            "empty while the half is taken out"
        );
        let failed = half.take_failed_frames();
        assert_eq!(failed.len(), 1, "one failed frame: {failed:?}");
        assert_eq!(failed[0].header.speed_level, 1);
        assert_eq!(failed[0].header.payload_len, 39);
        assert!(failed[0].snr_db.is_some_and(f32::is_finite));
        assert!(failed[0].frame_start < half.samples_pushed());
        core.put_receive(half);
        assert!(
            core.take_failed_frames().is_empty(),
            "already drained from the half"
        );

        // Resident again, the core reports a new failure itself.
        assert!(core.push_samples(&stream).is_empty());
        let failed = core.take_failed_frames();
        assert_eq!(failed.len(), 1);
        assert!(matches!(
            failed[0].kind,
            crate::FrameFailureKind::LdpcNotConverged | crate::FrameFailureKind::CrcMismatch
        ));
    }

    /// COP-278 (AC16, Decision 3): `stream_pos - (samples_pushed -
    /// frame_start)` places each frame on the caller's stream, exactly before
    /// a receiver rebuild and within 48 samples (1 ms) after one, against a
    /// reference core that decoded the whole stream without a rebuild.
    #[test]
    fn frame_offsets_map_onto_the_stream_across_a_rebuild() {
        const TOLERANCE: u64 = 48;
        let encoder = CoppaCore::new();
        // Deterministic low-level noise (xorshift32, about -60 dBFS).
        let mut state = 0x2545_F491u32;
        let mut noise = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as f32 / u32::MAX as f32 - 0.5) * 0.002
        };
        let levels = [2u8, 4, 1, 3];
        let mut stream: Vec<f32> = Vec::new();
        let mut frame_ends = Vec::new();
        for (i, &level) in levels.iter().enumerate() {
            stream.extend((0..20_000 + 1_000 * i).map(|_| noise()));
            let payload = format!("COP-278 frame {i} at level {level}");
            for s in encoder
                .encode_bytes_at_level(payload.as_bytes(), level)
                .unwrap()
            {
                stream.push(s + noise());
            }
            frame_ends.push(stream.len() as u64);
        }
        stream.extend((0..20_000).map(|_| noise()));
        // Rebuild in the gap between the second and third frame.
        let rebuild_at = frame_ends[1] + 10_000;

        // Reference: one receiver, no rebuild, the same chunking.
        let mut reference = CoppaCore::new();
        let mut expected = Vec::new();
        for chunk in stream.chunks(960) {
            expected.extend(reference.push_samples(chunk));
        }
        assert_eq!(expected.len(), 4, "the reference decodes all four frames");

        let mut core = CoppaCore::new();
        let mut stream_pos = 0u64;
        let mut rebuilt = false;
        let mut mapped: Vec<(Vec<u8>, u64)> = Vec::new();
        for chunk in stream.chunks(960) {
            if !rebuilt && stream_pos >= rebuild_at {
                // Both halves are resident here, so a level change inside
                // one profile would keep the receiver. Rebuild directly.
                core.reconfigure(core.config().clone());
                rebuilt = true;
            }
            let mut half = core.take_receive().unwrap();
            let frames = half.push_samples(chunk);
            stream_pos += chunk.len() as u64;
            for f in frames {
                let offset = stream_pos - (half.samples_pushed() - f.frame_start);
                mapped.push((f.payload.unwrap(), offset));
            }
            core.put_receive(half);
        }
        assert!(rebuilt);
        assert_eq!(mapped.len(), 4, "all four frames decode across the rebuild");
        for (i, (want, (payload, offset))) in expected.iter().zip(&mapped).enumerate() {
            assert_eq!(want.payload.as_ref().unwrap(), payload, "frame {i} order");
            let diff = offset.abs_diff(want.frame_start);
            if i < 2 {
                assert_eq!(diff, 0, "frame {i} before the rebuild maps exactly");
            } else {
                assert!(
                    diff <= TOLERANCE,
                    "frame {i} after the rebuild maps within {TOLERANCE} samples, off by {diff}"
                );
            }
        }
    }

    /// COP-258 (AC5): every moved synchronous entry point produces the same
    /// samples as the resident core at the same configuration, its errors
    /// match, and the half can be taken and returned repeatedly.
    #[test]
    fn transmit_half_matches_sync_encoding() {
        let mut core = CoppaCore::with_config(EngineConfig {
            speed_level: 2,
            ofdm_band: OfdmBand::Hf,
            compression_enabled: true,
            ..Default::default()
        });
        let short = b"session frame";
        let multi = datagram_test_payload();
        let outer_packet = b"outer shard frame padded to a real length";

        // The synchronous reference answers, recorded with the half resident.
        let sync_short = core.encode_bytes(short).unwrap();
        let sync_multi = core.encode_bytes_with_codewords(&multi[..80], 3).unwrap();
        let sync_uncompressed = core.encode_uncompressed_with_codewords(&multi, 5).unwrap();
        let sync_fallback = core
            .encode_bytes_with_level_and_codewords(b"fade-hold fallback frame", 1, 1)
            .unwrap();
        let sync_outer = core.encode_packet_with_seq(outer_packet, 2, 0x2B).unwrap();
        let sync_id = core.encode_bytes_at_level(b"station id beacon", 1).unwrap();
        let sync_floor = core.floor().encode(b"floor probe").unwrap();
        assert!(core
            .encode_bytes_with_level_and_codewords(&multi, 1, 1)
            .is_err());
        assert!(core.encode_packet_with_seq(b"x", 9, 1).is_err());

        // A second take while the half is out reports None.
        let half = core.take_transmit().expect("transmit half resident");
        assert!(core.take_transmit().is_none(), "double take");

        // Synchronous encode and batch decode report the checked-out error
        // while the half is out; the floor codec stays available.
        assert!(matches!(
            core.encode_bytes(short),
            Err(EngineError::TransmitHalfUnavailable)
        ));
        assert!(matches!(
            core.decode_bytes(&sync_short),
            Err(EngineError::TransmitHalfUnavailable)
        ));
        assert_eq!(
            core.floor().encode(b"floor probe").unwrap(),
            sync_floor,
            "the floor codec stays available with the half out"
        );
        let encoded_floor_from_half = half.floor().encode(b"floor probe").unwrap();
        assert_eq!(encoded_floor_from_half, sync_floor);

        // The moved half reproduces every entry point byte for byte.
        assert_eq!(half.encode_bytes(short).unwrap(), sync_short);
        assert_eq!(
            half.encode_bytes_with_codewords(&multi[..80], 3).unwrap(),
            sync_multi
        );
        assert_eq!(
            half.encode_uncompressed_with_codewords(&multi, 5).unwrap(),
            sync_uncompressed
        );
        assert_eq!(
            half.encode_bytes_with_level_and_codewords(b"fade-hold fallback frame", 1, 1)
                .unwrap(),
            sync_fallback
        );
        assert_eq!(
            half.encode_packet_with_seq(outer_packet, 2, 0x2B).unwrap(),
            sync_outer
        );
        assert_eq!(
            half.encode_bytes_at_level(b"station id beacon", 1).unwrap(),
            sync_id
        );
        assert!(half
            .encode_bytes_with_level_and_codewords(&multi, 1, 1)
            .is_err());
        assert!(half.encode_packet_with_seq(b"x", 9, 1).is_err());
        assert!(half.encode_bytes_with_codewords(b"x", 9).is_err());
        assert!(half.encode_bytes_with_codewords(b"x", 0).is_err());
        // A return after an encode error still restores the half.
        assert!(half
            .encode_uncompressed_with_codewords(&vec![0x19; 937], 8)
            .is_err());

        core.put_transmit(half);
        // The restored batch path decodes a frame the half encoded above.
        let encoded = core.encode_bytes(short).unwrap();
        assert_eq!(core.decode_bytes(&encoded).unwrap(), short);
        assert_eq!(core.speed_level(), 2);
    }

    /// COP-258 (AC5): a stale return after a reconfigure drops in favour of
    /// the replacement half, and the replacement encodes at the new speed.
    #[test]
    fn put_transmit_drops_a_stale_half_after_reconfigure() {
        let mut core = CoppaCore::new();
        let stale = core.take_transmit().unwrap();
        core.set_speed_level(3).unwrap();
        core.put_transmit(stale);
        assert!(core.transmit.is_some(), "the replacement half stays");
        assert_eq!(core.speed_level(), 3);
        let samples = core.encode_bytes(b"reconfigured encoder").unwrap();
        assert_eq!(
            core.decode_bytes(&samples).unwrap(),
            b"reconfigured encoder".as_slice()
        );
        // A returned half matching the live generation is accepted.
        let live = core.take_transmit().unwrap();
        core.put_transmit(live);
        assert!(core.transmit.is_some());
    }

    /// COP-258 validate: the checked-out error must take precedence over
    /// input validation, so `encode_bytes_with_level` cannot mask
    /// `TransmitHalfUnavailable` with `InvalidSpeedLevel` and
    /// `decode_bytes` cannot mask it with `NoSamplesToDecode` while a
    /// worker holds the half. With the half resident, the validation
    /// order is unchanged.
    #[test]
    fn checked_out_error_precedes_input_validation() {
        let mut core = CoppaCore::new();
        let half = core.take_transmit().unwrap();
        assert!(matches!(
            core.encode_bytes_with_level(b"x", 0),
            Err(EngineError::TransmitHalfUnavailable)
        ));
        assert!(matches!(
            core.decode_bytes(&[]),
            Err(EngineError::TransmitHalfUnavailable)
        ));
        core.put_transmit(half);
        // Resident: the input validation answers, exactly as before.
        assert!(matches!(
            core.encode_bytes_with_level(b"x", 0),
            Err(EngineError::InvalidSpeedLevel { level: 0 })
        ));
        assert!(matches!(
            core.decode_bytes(&[]),
            Err(EngineError::NoSamplesToDecode)
        ));
    }

    /// COP-258 validate: reconfigure must install its new half sharing the
    /// core's one reusable floor codec, so `floor()` and every resident half
    /// stay a single instance across rebuilds (the `build`-time sharing, and
    /// the "shared floor codec carries over" promise, hold after
    /// reconfigure too).
    #[test]
    fn reconfigure_keeps_one_shared_floor_codec() {
        let mut core = CoppaCore::new();
        let taken = core.take_transmit().unwrap();
        assert!(
            std::ptr::eq(core.floor(), taken.floor()),
            "build shares the floor codec between core and half"
        );
        core.set_speed_level(3).unwrap();
        let rebuilt = core.take_transmit().unwrap();
        assert!(
            std::ptr::eq(core.floor(), rebuilt.floor()),
            "reconfigure must keep one floor codec shared by core and half"
        );
        // The stale return is dropped; the rebuilt half is the encoder.
        core.put_transmit(rebuilt);
        core.put_transmit(taken);
        let encoder = core.take_transmit().unwrap();
        assert!(std::ptr::eq(core.floor(), encoder.floor()));
        core.put_transmit(encoder);
    }

    #[test]
    fn floor_frame_survives_speed_level_change() {
        use coppa_codec::floor::SAMPLE_RATE;

        let mut core = CoppaCore::new();
        let payload = b"floor probe";
        let frame = core.floor().encode(payload).unwrap();
        let midpoint = frame.len() / 2;
        let mut after_change = frame[midpoint..].to_vec();
        // The floor detector tries a decode once per second of input.
        after_change.resize(after_change.len() + SAMPLE_RATE, 0.0);

        assert!(core.push_floor_samples(&frame[..midpoint]).is_empty());
        core.set_speed_level(3).unwrap();
        assert_eq!(core.push_floor_samples(&after_change), [payload.to_vec()]);
    }

    /// COP-287 test configs: a pinned band, everything else default.
    fn hf(level: u8) -> EngineConfig {
        EngineConfig {
            speed_level: level,
            ofdm_band: OfdmBand::Hf,
            ..EngineConfig::default()
        }
    }

    fn vhf(level: u8) -> EngineConfig {
        EngineConfig {
            speed_level: level,
            ofdm_band: OfdmBand::Vhf,
            ..EngineConfig::default()
        }
    }

    /// The frame `core` encodes for `payload`, decoded by a fresh receiver on
    /// the same band.
    fn decoded_level(core: &CoppaCore, rx_config: EngineConfig, payload: &[u8]) -> u8 {
        let mut rx = CoppaCore::with_config(rx_config);
        let frames = rx.push_samples(&with_lead_and_trail(&core.encode_bytes(payload).unwrap()));
        assert_eq!(frames.len(), 1, "one frame decodes");
        assert_eq!(frames[0].payload.as_ref().unwrap(), payload);
        frames[0].speed_level
    }

    /// COP-287 (AC1): on a pinned band a level change with both halves
    /// resident builds nothing, and the next frame carries the new level.
    #[test]
    fn in_band_speed_level_change_keeps_both_halves() {
        let mut core = CoppaCore::with_config(hf(4));
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        let profile = core.ofdm_profile.clone();
        for level in [5u8, 8, 2] {
            core.set_speed_level(level).unwrap();
            assert_eq!(core.transmit_generation, tx_gen);
            assert_eq!(core.receive_generation, rx_gen);
            assert_eq!(core.ofdm_profile, profile);
            assert_eq!(core.transmit.as_ref().unwrap().generation, tx_gen);
            assert_eq!(core.receive.as_ref().unwrap().generation, rx_gen);
            assert_eq!(core.speed_level(), level);
            assert_eq!(core.transmit.as_ref().unwrap().speed_level, level);
            assert_eq!(decoded_level(&core, hf(1), b"in-band level change"), level);
        }

        let mut core = CoppaCore::with_config(vhf(9));
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        let profile = core.ofdm_profile.clone();
        core.set_speed_level(5).unwrap();
        assert_eq!(core.transmit_generation, tx_gen);
        assert_eq!(core.receive_generation, rx_gen);
        assert_eq!(core.ofdm_profile, profile);
        assert_eq!(core.speed_level(), 5);
        assert_eq!(core.transmit.as_ref().unwrap().speed_level, 5);
        assert_eq!(decoded_level(&core, vhf(1), b"vhf level change"), 5);
    }

    /// COP-287 (AC1): a level-derived engine changes in place while its
    /// level stays on one side of 5, and rebuilds when it crosses.
    #[test]
    fn level_derived_change_within_hf_keeps_both_halves() {
        let mut core = CoppaCore::new();
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_speed_level(3).unwrap();
        assert_eq!(
            (core.transmit_generation, core.receive_generation),
            (tx_gen, rx_gen)
        );
        assert_eq!(core.transmit.as_ref().unwrap().speed_level, 3);
        core.set_speed_level(6).unwrap();
        assert_ne!(core.transmit_generation, tx_gen, "HF to VHF rebuilds");
        assert_ne!(core.receive_generation, rx_gen, "HF to VHF rebuilds");
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_speed_level(8).unwrap();
        assert_eq!(
            (core.transmit_generation, core.receive_generation),
            (tx_gen, rx_gen)
        );
        assert_eq!(core.speed_level(), 8);
        assert_eq!(core.transmit.as_ref().unwrap().speed_level, 8);
    }

    /// COP-287 (AC5): a frame whose first half arrived before an in-place
    /// level change still decodes after it. Before COP-287 the change
    /// rebuilt the receiver and the frame was lost.
    #[test]
    fn in_band_speed_level_change_keeps_a_frame_mid_decode() {
        let tx = CoppaCore::with_config(hf(2));
        let mut stream = vec![0.0f32; 4800];
        stream.extend(tx.encode_bytes(b"mid-decode frame").unwrap());
        stream.extend(std::iter::repeat_n(0.0f32, 20_000));
        let mid = 4800 + (stream.len() - 24_800) / 2;

        let mut rx = CoppaCore::with_config(hf(4));
        let mut frames = Vec::new();
        for c in stream[..mid].chunks(960) {
            frames.extend(rx.push_samples(c));
        }
        assert!(frames.is_empty(), "the frame is not complete yet");
        rx.set_speed_level(6).unwrap();
        for c in stream[mid..].chunks(960) {
            frames.extend(rx.push_samples(c));
        }
        assert_eq!(frames.len(), 1, "the split frame decodes once");
        assert_eq!(frames[0].payload.as_ref().unwrap(), b"mid-decode frame");
        assert_eq!(frames[0].speed_level, 2);
    }

    /// COP-287 (AC6): with the transmit half out, a level change rebuilds;
    /// the stale half is dropped on return and the next frame carries the
    /// new level.
    #[test]
    fn speed_level_change_with_a_taken_transmit_half_rebuilds() {
        let mut core = CoppaCore::new();
        let tx_gen = core.transmit_generation;
        let stale = core.take_transmit().unwrap();
        core.set_speed_level(3).unwrap();
        assert_ne!(core.transmit_generation, tx_gen);
        assert_eq!(
            core.transmit.as_ref().unwrap().generation,
            core.transmit_generation,
            "a new half is installed"
        );
        core.put_transmit(stale);
        assert_eq!(
            core.transmit.as_ref().unwrap().generation,
            core.transmit_generation,
            "the stale return is dropped"
        );
        assert_eq!(
            decoded_level(&core, EngineConfig::default(), b"after a stale return"),
            3
        );
    }

    /// COP-287 (AC6): with the receive half out, a level change rebuilds and
    /// the stale receive half is dropped on return.
    #[test]
    fn speed_level_change_with_a_taken_receive_half_rebuilds() {
        let mut core = CoppaCore::new();
        let rx_gen = core.receive_generation;
        let stale = core.take_receive().unwrap();
        core.set_speed_level(3).unwrap();
        assert_ne!(core.receive_generation, rx_gen);
        assert_eq!(
            core.receive.as_ref().unwrap().generation,
            core.receive_generation,
            "a new receive half is installed"
        );
        core.put_receive(stale);
        assert_eq!(
            core.receive.as_ref().unwrap().generation,
            core.receive_generation,
            "the stale return is dropped"
        );
    }

    /// COP-287 (AC7): a level change that changes the profile still rebuilds
    /// onto it.
    #[test]
    fn cross_profile_speed_level_change_rebuilds() {
        let mut core = CoppaCore::new();
        core.set_speed_level(4).unwrap();
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_speed_level(5).unwrap();
        assert_eq!(core.occupied_bandwidth_hz(), 5600);
        assert!(core.on_vhf_profile());
        assert_ne!(core.transmit_generation, tx_gen);
        assert_ne!(core.receive_generation, rx_gen);
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_speed_level(4).unwrap();
        assert_eq!(core.occupied_bandwidth_hz(), 2400);
        assert!(!core.on_vhf_profile());
        assert_ne!(core.transmit_generation, tx_gen);
        assert_ne!(core.receive_generation, rx_gen);
    }

    /// COP-287 (AC7): `set_cp_profile` rebuilds on every call, including a
    /// call with the current mode (coppad's tests use that as a reset).
    #[test]
    fn set_cp_profile_always_rebuilds() {
        let mut core = CoppaCore::new();
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_cp_profile(core.cp_mode());
        assert_ne!(core.transmit_generation, tx_gen);
        assert_ne!(core.receive_generation, rx_gen);
        let (tx_gen, rx_gen) = (core.transmit_generation, core.receive_generation);
        core.set_cp_profile(CpMode::ShortCp);
        assert_ne!(core.transmit_generation, tx_gen);
        assert_ne!(core.receive_generation, rx_gen);
    }

    /// COP-287 (AC7): the floor detector keeps its history across a real
    /// rebuild, so the floor-stream move inside `reconfigure` stays covered
    /// when both halves are resident.
    #[test]
    fn floor_frame_survives_reconfigure() {
        use coppa_codec::floor::SAMPLE_RATE;

        let mut core = CoppaCore::new();
        let payload = b"floor probe";
        let frame = core.floor().encode(payload).unwrap();
        let midpoint = frame.len() / 2;
        let mut after_change = frame[midpoint..].to_vec();
        // The floor detector tries a decode once per second of input.
        after_change.resize(after_change.len() + SAMPLE_RATE, 0.0);

        assert!(core.push_floor_samples(&frame[..midpoint]).is_empty());
        let rx_gen = core.receive_generation;
        core.set_cp_profile(CpMode::ShortCp);
        assert_ne!(core.receive_generation, rx_gen, "the receiver rebuilt");
        assert_eq!(core.push_floor_samples(&after_change), [payload.to_vec()]);
    }

    #[test]
    fn engine_receive_calls_are_inert_while_the_half_is_taken() {
        let mut core = CoppaCore::new();
        let samples = with_lead_and_trail(&core.encode("restored").unwrap());
        let rx = core.take_receive().unwrap();
        assert!(core.push_samples(&samples).is_empty());
        assert!(core.push_floor_samples(&samples).is_empty());
        assert_eq!(core.header_only_decodes(), 0);
        core.harq_evict(1);
        core.put_receive(rx);
        assert_eq!(core.push_samples(&samples).len(), 1);
    }

    /// COP-246 review: the policy must survive a reconfigure that runs while
    /// the receive half is taken out for off-loop decoding, since the taken
    /// half is stale afterwards and cannot restore it.
    #[test]
    fn harq_policy_survives_reconfigure_while_the_half_is_taken() {
        let mut core = CoppaCore::new();
        let windowed = HarqPolicy {
            key_mask: 0x0F,
            rv0_starts_fresh: true,
            multi_codeword: true,
        };
        core.set_harq_policy(windowed);
        let stale = core.take_receive().unwrap();
        core.set_speed_level(3).unwrap();
        core.put_receive(stale);
        assert_eq!(
            core.receive.as_ref().unwrap().streaming.harq_policy(),
            windowed
        );
        let samples = with_lead_and_trail(&core.encode("policy kept").unwrap());
        assert_eq!(core.push_samples(&samples).len(), 1);
    }

    /// A policy set while the half is taken applies when the half comes back.
    #[test]
    fn harq_policy_set_while_the_half_is_taken_applies_on_put_receive() {
        let mut core = CoppaCore::new();
        let half = core.take_receive().unwrap();
        let windowed = HarqPolicy {
            key_mask: 0x0F,
            rv0_starts_fresh: true,
            multi_codeword: true,
        };
        core.set_harq_policy(windowed);
        core.put_receive(half);
        assert_eq!(
            core.receive.as_ref().unwrap().streaming.harq_policy(),
            windowed
        );
    }

    /// COP-168: the HARQ policy set on the engine survives every rebuild,
    /// since a windowed session must not silently fall back to the default
    /// keying when the speed level changes mid-session.
    #[test]
    fn harq_policy_survives_reconfigure() {
        let mut core = CoppaCore::new();
        assert_eq!(
            core.receive.as_ref().unwrap().streaming.harq_policy(),
            HarqPolicy::default()
        );
        let windowed = HarqPolicy {
            key_mask: 0x0F,
            rv0_starts_fresh: true,
            multi_codeword: true,
        };
        core.set_harq_policy(windowed);
        core.set_speed_level(3).unwrap();
        assert_eq!(
            core.receive.as_ref().unwrap().streaming.harq_policy(),
            windowed
        );
        core.reconfigure(core.config().clone());
        assert_eq!(
            core.receive.as_ref().unwrap().streaming.harq_policy(),
            windowed
        );
        assert_eq!(core.harq_combined_successes(), 0);
        assert!(core.take_failed_headers().is_empty());
    }

    fn datagram_test_payload() -> Vec<u8> {
        let mut state = 0x1380_abcd_u32;
        let mut payload: Vec<u8> = (0..514)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        payload[0] = 0x19;
        payload
    }

    #[test]
    fn uncompressed_multi_codeword_encode_round_trips_on_a_compressing_engine() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        let payload = datagram_test_payload();
        let audio = core
            .encode_uncompressed_with_codewords(&payload, 5)
            .unwrap();
        assert_eq!(core.decode_bytes(&audio).unwrap(), payload);
    }

    #[test]
    fn uncompressed_encode_and_the_compressed_path_agree_on_incompressible_bytes() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        let payload = datagram_test_payload();
        // COP-274: the incompressible Datagram payload no longer grows on the
        // compressing path; the sender rule sends it raw.
        assert_eq!(core.encoded_payload_len(&payload), payload.len());
        assert!(core.encode_uncompressed_with_codewords(&payload, 5).is_ok());
    }

    #[test]
    fn uncompressed_encode_rejects_bad_codeword_counts() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        assert!(matches!(
            core.encode_uncompressed_with_codewords(b"x", 0),
            Err(EngineError::ZeroCodewords)
        ));
        assert!(matches!(
            core.encode_uncompressed_with_codewords(b"x", 9),
            Err(EngineError::TooManyCodewords {
                requested: 9,
                max: 8
            })
        ));
    }

    #[test]
    fn uncompressed_encode_rejects_a_payload_over_the_budget() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        assert!(core
            .encode_uncompressed_with_codewords(&vec![0x19; 937], 8)
            .is_err());
    }

    #[test]
    fn debug_output_is_short_and_names_the_config() {
        let core = CoppaCore::new();
        let s = format!("{core:?}");
        assert!(s.len() < 1024, "{} bytes: {s}", s.len());
        assert!(s.contains("speed_level: 1"), "{s}");
    }

    #[test]
    fn compression_probe_requires_exact_compressor_output_not_just_marker() {
        let plain = CoppaCore::new();
        let compressed = CoppaCore::with_config(EngineConfig {
            compression_enabled: true,
            ..Default::default()
        });
        // COP-274: long enough that the envelope is shorter than the text,
        // so the sender rule keeps it.
        let payload = compressed.compress_payload(b"CQ CQ CQ DE W5AU W5AU W5AU K");
        assert_eq!(
            payload[0], COMPRESSION_MARKER,
            "precondition: the envelope is shorter"
        );
        assert!(plain.appears_compressed_with_wrong_profile(&payload));
        assert!(!compressed.appears_compressed_with_wrong_profile(&payload));
        for bytes in [
            vec![0xfe],
            vec![0xfe, 1, 2, 3, 4, 5],
            vec![0xfe, 0, 0, 0, 0, 0],
            vec![0xfe, 0xff, 0xff, 0xff, 0xff],
        ] {
            assert!(
                !plain.appears_compressed_with_wrong_profile(&bytes),
                "{bytes:?}"
            );
        }
        // The actual L1_awgn12 golden payload starts with the marker byte.
        let golden_hex = "fe6780024ccce40d8954f8265b2991487e4d4ddcb869b6ad36e768b345326da44baf351a463bd401589f5dc5a88f9238580190af6d873868";
        let golden: Vec<u8> = golden_hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        assert!(!plain.appears_compressed_with_wrong_profile(&golden));
        let mut corrupted = payload;
        corrupted.push(0);
        assert!(!plain.appears_compressed_with_wrong_profile(&corrupted));
    }

    /// COP-274: seeded xorshift bytes. Seed 0x00c0_ffee_0274_0001 starts 0x53,
    /// seed 3 starts 0xc1, so neither starts with the marker.
    fn cop274_random(seed: u64, len: usize) -> Vec<u8> {
        let mut s = seed;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 24) as u8
            })
            .collect()
    }

    /// What every sender before COP-274 emitted: always the envelope.
    fn cop274_envelope(data: &[u8]) -> Vec<u8> {
        let mut out = vec![COMPRESSION_MARKER];
        out.extend(lz4_compress(&HuffmanCodec::new().encode(data)));
        out
    }

    #[test]
    fn cop274_incompressible_payload_goes_out_raw() {
        let data = cop274_random(0x00c0_ffee_0274_0001, 4096);
        assert_ne!(data[0], COMPRESSION_MARKER);
        let wire = compress_payload(&data, true);
        assert_eq!(wire, data);
        assert_eq!(decompress_if_needed(wire, true).unwrap(), data);
    }

    #[test]
    fn cop274_marker_first_payload_keeps_the_envelope() {
        let mut data = cop274_random(0x00c0_ffee_0274_0002, 4096);
        data[0] = COMPRESSION_MARKER;
        let wire = compress_payload(&data, true);
        assert_eq!(wire, cop274_envelope(&data));
        assert!(wire.len() > data.len(), "random bytes do not compress");
        assert_eq!(decompress_if_needed(wire, true).unwrap(), data);
    }

    #[test]
    fn cop274_previous_release_rule_returns_a_raw_frame_unchanged() {
        // The receive rule as of 6c317cb, copied so a later change to
        // `decompress_if_needed` cannot weaken this test.
        fn previous_release_receive(payload: Vec<u8>) -> Vec<u8> {
            if payload.first() == Some(&0xFE) {
                HuffmanCodec::new().decode(&lz4_decompress(&payload[1..]).unwrap())
            } else {
                payload
            }
        }
        let data = cop274_random(3, 56);
        let wire = compress_payload(&data, true);
        assert_eq!(wire, data, "the new sender sends incompressible bytes raw");
        assert_eq!(previous_release_receive(wire), data);
    }

    #[test]
    fn cop274_sender_rule_matches_spec_15_6_vectors() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        for (input, expected) in [
            (
                &b"CQ CQ CQ DE W1AW K"[..],
                "43512043512043512044452057314157204b",
            ),
            (
                &b"CQ CQ CQ DE W1AW W1AW W1AW PSE K"[..],
                "fe15000000f00605b3496692cd2568bf63de5fb1ef2fd8f798e68cc0",
            ),
            (&[0xFE][..], "fe030000003000fffe"),
            (&[0x7F][..], "7f"),
            (&[][..], ""),
        ] {
            assert_eq!(hex(&compress_payload(input, true)), expected, "{input:?}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

        /// COP-274 (SPEC §15.5): up to a full session chunk plus headers.
        #[test]
        fn cop274_sender_rule_round_trips_any_bytes(
            data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..=4117),
            marker_first in proptest::prelude::any::<bool>(),
        ) {
            let mut data = data;
            if marker_first && !data.is_empty() {
                data[0] = COMPRESSION_MARKER;
            }
            let wire = compress_payload(&data, true);
            let envelope = cop274_envelope(&data);
            if data.first() == Some(&COMPRESSION_MARKER) || envelope.len() < data.len() {
                proptest::prop_assert_eq!(&wire, &envelope);
            } else {
                proptest::prop_assert_eq!(&wire, &data);
            }
            proptest::prop_assert_eq!(decompress_if_needed(wire, true).unwrap(), data);
        }
    }

    #[test]
    fn test_engine_creation() {
        let core = CoppaCore::new();
        assert_eq!(core.config.sample_rate, 48000);
    }

    #[test]
    fn occupied_band_edges_are_profile_true() {
        let mut core =
            CoppaCore::with_config(EngineConfig::from_profile(&crate::profiles::HF_STANDARD));
        assert_eq!(core.occupied_band_edges_hz(), (350.0, 2750.0));
        core.set_ofdm_band(OfdmBand::Vhf).unwrap();
        assert_eq!(core.occupied_band_edges_hz(), (350.0, 5950.0));
        core.set_ofdm_band(OfdmBand::Hf).unwrap();
        assert_eq!(core.occupied_band_edges_hz(), (350.0, 2750.0));
    }

    #[test]
    fn test_engine_with_config() {
        let config = EngineConfig {
            speed_level: 3,
            ..Default::default()
        };
        let core = CoppaCore::with_config(config);
        assert_eq!(core.config.speed_level, 3);
    }

    #[test]
    fn test_engine_default_trait() {
        let core = CoppaCore::default();
        assert_eq!(core.config.sample_rate, 48000);
    }

    /// COP-41: `encoded_payload_len` is exact — for a matrix of input
    /// flavors × levels {1, 2, 9} × compression on/off,
    /// `encoded_payload_len(p) <= max_payload_for_level(l)` holds iff
    /// `set_speed_level(l)` + `encode_bytes(p)` succeeds. This is the
    /// invariant the daemon's TX chunker is built on, and it pins the
    /// `compress_payload` extraction (`encode_bytes` must measure and send
    /// the same bytes). Input lengths are swept across every budget on the
    /// ladder (56/117/198) so both directions of the iff are exercised.
    #[test]
    fn encoded_payload_len_predicts_encode_bytes_acceptance() {
        use coppa_protocol::modem::max_payload_for_level;

        // Deterministic input flavors spanning the compression pipeline's
        // behavior space (see COP-41's research probes): ham text compresses
        // well, LCG-random bytes are incompressible, all-unknown-high-bytes
        // are escape-heavy, and empty is the degenerate case.
        let mut seed: u32 = 0xC0_FF_EE;
        let mut next = move || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            seed
        };
        let base_flavors: Vec<Vec<u8>> = vec![
            b"cq de vk3abc qth melbourne winlink b2f chunk counter 000123456789 abcdefg".to_vec(),
            (0..220).map(|_| (next() >> 8) as u8).collect(),
            (0..220).map(|i| 0x80 | (i % 0x40) as u8).collect(),
            Vec::new(),
        ];
        for compression in [false, true] {
            for level in [1u8, 2, 9] {
                let budget = max_payload_for_level(level).unwrap();
                let mut core = CoppaCore::with_config(EngineConfig {
                    compression_enabled: compression,
                    ..Default::default()
                });
                core.set_speed_level(level)
                    .expect("levels 1/2/9 are valid on a level-derived engine");
                for flavor in &base_flavors {
                    for len in [0usize, 20, 40, 56, 80, 117, 150, 200, 220] {
                        let input = &flavor[..len.min(flavor.len())];
                        let predicted_fits = core.encoded_payload_len(input) <= budget;
                        let encoded_ok = core.encode_bytes(input).is_ok();
                        assert_eq!(
                            predicted_fits, encoded_ok,
                            "compression={compression} level={level} len={len}: \
                             encoded_payload_len must predict encode_bytes acceptance"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_encode_decode_loopback() {
        let core = CoppaCore::new();
        let message = "Hello Coppa";
        let samples = core.encode(message).expect("encode should succeed");
        assert!(!samples.is_empty(), "should produce audio samples");

        let decoded = core.decode(&samples).expect("decode should succeed");
        assert_eq!(decoded, message, "loopback should recover original message");
    }

    #[test]
    fn test_encode_decode_short_message() {
        let core = CoppaCore::new();
        let message = "Hi";
        let samples = core.encode(message).expect("encode short message");
        let decoded = core.decode(&samples).expect("decode short message");
        assert_eq!(decoded, message);
    }

    #[test]
    fn test_encode_produces_samples() {
        let core = CoppaCore::new();
        let samples = core.encode("test").expect("encode should succeed");
        assert!(
            samples.len() > 100,
            "should produce a reasonable number of samples"
        );
    }

    #[test]
    fn test_decode_empty_fails() {
        let core = CoppaCore::new();
        let result = core.decode(&[]);
        assert!(matches!(result, Err(EngineError::NoSamplesToDecode)));
    }

    #[test]
    fn test_squelch_rejects_silence() {
        let config = EngineConfig {
            squelch_threshold_db: -40.0,
            ..Default::default()
        };
        let core = CoppaCore::with_config(config);
        let silence = vec![1e-6; 48000];
        let result = core.decode(&silence);
        assert!(matches!(result, Err(EngineError::NoSignalDetected)));
        assert!(matches!(
            core.decode(&[]),
            Err(EngineError::NoSignalDetected)
        ));
    }

    #[test]
    fn test_squelch_disabled() {
        let config = EngineConfig {
            squelch_threshold_db: f32::NEG_INFINITY,
            ..Default::default()
        };
        let core = CoppaCore::with_config(config);
        // With squelch disabled, silence should not trigger "No signal detected"
        // (it will fail for another reason like sync failure)
        let silence = vec![1e-6; 48000];
        let result = core.decode(&silence);
        assert!(result.is_err());
        assert!(
            !result
                .unwrap_err()
                .to_string()
                .contains("No signal detected"),
            "disabled squelch should not reject signal"
        );
    }

    /// Regression test for a confirmed real bug: a spurious sync candidate near
    /// the tail of frame 1 fails `StreamingReceiver::header_peek`, and the
    /// resulting one-symbol-length skip-ahead used to overshoot the real frame
    /// 2 candidate -- already queued by the time the failure was resolved -- by
    /// a handful of samples, dropping it as stale and silently losing the
    /// frame. Confirmed via direct instrumentation at VHF speed level 7 with a
    /// 30ms inter-frame gap: a spurious candidate advanced `resume_from` one
    /// sample past the real candidate's `frame_start`. Deterministic at this
    /// exact level/gap/payload combination (verified repeatedly) -- reproduced
    /// directly here rather than swept. Exercises the same `CoppaCore::
    /// encode_bytes` -> `push_samples` path the original bug report used; a
    /// raw `CoppaTransceiver::transmit`-built frame does not reproduce this
    /// (content differences from `encode_bytes`'s own framing/compression
    /// evidently matter to whether the spurious candidate lands in the fatal
    /// window), so this test intentionally goes through the public engine API
    /// rather than `coppa-protocol`'s lower-level primitives.
    #[test]
    fn second_frame_survives_spurious_tail_candidate_at_level7() {
        let config = EngineConfig {
            speed_level: 7,
            ..Default::default()
        };
        let mut core = CoppaCore::with_config(config);

        let payload1: Vec<u8> = (0..15u8).collect();
        let payload2: Vec<u8> = (0..15u8).map(|i| (i * 7 + 3) % 251).collect();
        let samples1 = core.encode_bytes(&payload1).expect("encode payload1");
        let samples2 = core.encode_bytes(&payload2).expect("encode payload2");

        // 30ms gap at 48kHz -- the confirmed-failing gap length from direct
        // instrumentation of this exact repro.
        let gap = vec![0.0f32; 30 * 48];

        let mut chunk1 = samples1;
        chunk1.extend_from_slice(&gap);
        let frames1 = core.push_samples(&chunk1);
        assert_eq!(
            frames1.len(),
            1,
            "frame 1 should decode on its own chunk, got {} frames",
            frames1.len()
        );
        assert_eq!(
            frames1[0].payload.as_ref().expect("payload1 decompresses"),
            &payload1
        );

        let mut chunk2 = samples2;
        chunk2.extend_from_slice(&gap);
        let frames2 = core.push_samples(&chunk2);
        assert_eq!(
            frames2.len(),
            1,
            "frame 2 must decode; a spurious tail candidate near frame 1's end \
             must not cause the real second frame to be dropped, got {} frames",
            frames2.len()
        );
        assert_eq!(
            frames2[0].payload.as_ref().expect("payload2 decompresses"),
            &payload2
        );
    }

    /// COP-294 scenario 1: one long-lived streaming receiver on a VHF
    /// engine returns every clean frame, pass after pass. Before COP-294 the
    /// sync detector's real-part CFO hypothesis score depended on the
    /// receiver's absolute sample count, so about half of the passes confirmed
    /// the preamble at a +/-94 Hz comb alias and dropped the frame.
    #[test]
    fn vhf_stream_returns_every_clean_frame_across_100_passes() {
        let mut core = CoppaCore::with_config(EngineConfig {
            speed_level: 9,
            ofdm_band: OfdmBand::Vhf,
            ..Default::default()
        });
        assert!(core.on_vhf_profile());
        let len = coppa_protocol::modem::speed_levels::max_multi_payload_for_level(9, 1)
            .expect("level 9 exists");
        let payload: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) % 251) as u8).collect();
        let frame = core
            .encode_uncompressed_with_codewords(&payload, 1)
            .expect("encode");
        let mut clean = vec![0.0f32; 2 * 48_000];
        clean.extend_from_slice(&frame);
        clean.extend(std::iter::repeat_n(0.0f32, 2 * 48_000));
        let audio = coppa_channel::awgn_ref_seeded(
            &clean,
            100.0,
            coppa_channel::mean_power(&frame),
            48_000.0,
            0xC0FFEE,
        );
        let mut per_pass = String::new();
        let mut returned = 0usize;
        for _ in 0..100 {
            let mut got = 0usize;
            for chunk in audio.chunks(960) {
                for f in core.push_samples(chunk) {
                    assert_eq!(f.payload.as_deref().ok(), Some(&payload[..]));
                    got += 1;
                }
            }
            returned += got;
            per_pass.push(if got == 1 { '#' } else { '.' });
        }
        assert_eq!(returned, 100, "frames per pass: {per_pass}");
    }

    #[test]
    fn test_compression_roundtrip() {
        let config = EngineConfig {
            compression_enabled: true,
            ..Default::default()
        };
        let core = CoppaCore::with_config(config);
        let message = "CQ CQ CQ DE VK2ABC K";
        let samples = core.encode(message).expect("encode with compression");
        let decoded = core.decode(&samples).expect("decode with compression");
        assert_eq!(decoded, message);
    }

    #[test]
    fn test_binary_0xfe_roundtrip() {
        // Verify that binary data starting with 0xFE (the compression marker)
        // roundtrips correctly when compression is disabled.
        let core = CoppaCore::new();
        assert!(!core.config.compression_enabled);
        let data: Vec<u8> = vec![0xFE, 0x01, 0x02, 0x03];
        let samples = core.encode_bytes(&data).expect("encode 0xFE data");
        let decoded = core.decode_bytes(&samples).expect("decode 0xFE data");
        assert_eq!(decoded, data);
    }

    /// The streaming `SyncDetector` needs a clean silence baseline in its
    /// bootstrap window before a preamble arrives (see
    /// `coppa_codec::ofdm::sync_detector`'s own tests and
    /// `coppa_protocol::modem::streaming`'s tests, which all lead with silence
    /// before the first frame) — `encode()`'s output starts exactly at its own
    /// sample 0 with no such lead-in, so streaming tests prepend one. A trailing
    /// pad is needed too: the RX bandpass filter's group delay shifts the frame's
    /// content later in the filtered domain `StreamingReceiver` operates in, so
    /// without a little padding after the frame, `push_samples` sees end-of-input
    /// a few hundred samples before the (filtered-domain) frame is fully buffered.
    fn with_lead_and_trail(samples: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0f32; 8192];
        out.extend_from_slice(samples);
        out.extend(std::iter::repeat_n(0.0f32, 2048));
        out
    }

    #[test]
    fn encode_packet_with_seq_is_uncompressed_and_keyed() {
        let mut core = CoppaCore::with_config(EngineConfig {
            compression_enabled: true,
            ..Default::default()
        });
        let payload = b"uncompressed packet uncompressed packet";
        let samples = core.encode_packet_with_seq(payload, 2, 0x20).unwrap();
        let mut padded = samples.clone();
        padded.extend(vec![0.0; 2048]);
        let (header, decoded, _) = core
            .transmit
            .as_ref()
            .unwrap()
            .transceiver
            .receive(&padded)
            .unwrap();
        assert_eq!(header.seq_num, 0x20);
        assert_eq!(header.codewords, 1);
        assert_eq!(decoded, payload);
        let frames = core.push_samples(&with_lead_and_trail(&samples));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.as_deref().unwrap(), payload);
        assert!(core.encode_packet_with_seq(payload, 0, 1).is_err());
        assert!(core.encode_packet_with_seq(payload, 9, 1).is_err());
    }

    #[test]
    fn twelve_back_to_back_outer_packets_decode_with_six_erasures() {
        use coppa_protocol::outer_code::{
            encode_block, harq_key, shard_len_for_level, InsertOutcome, OuterBlockRx, OuterPacket,
        };
        let config = EngineConfig {
            speed_level: 2,
            ofdm_band: OfdmBand::Hf,
            ..Default::default()
        };
        let tx = CoppaCore::with_config(config.clone());
        let segment: Vec<_> = (0..587).map(|i| (i % 251) as u8).collect();
        let packets = encode_block(7, &segment, shard_len_for_level(2).unwrap()).unwrap();
        let encoded: Vec<_> = packets
            .iter()
            .map(|p| {
                tx.encode_packet_with_seq(&p.to_bytes().unwrap(), 2, harq_key(7, p.index))
                    .unwrap()
            })
            .collect();
        for erased in [vec![], vec![3, 4, 7, 8, 10, 11]] {
            let mut rx = CoppaCore::with_config(config.clone());
            let mut samples = vec![0.0; 8192];
            let mut expected = Vec::new();
            for (i, frame) in encoded.iter().enumerate() {
                if erased.contains(&i) {
                    samples.extend(vec![0.0; frame.len()]);
                } else {
                    samples.extend_from_slice(frame);
                    expected.push(packets[i].to_bytes().unwrap());
                }
            }
            samples.extend(vec![0.0; 24_000]);
            let frames: Vec<_> = samples
                .chunks(960)
                .flat_map(|chunk| rx.push_samples(chunk))
                .collect();
            let payloads: Vec<_> = frames.into_iter().map(|f| f.payload.unwrap()).collect();
            assert_eq!(payloads, expected);
            let mut block = OuterBlockRx::default();
            let mut rebuilt = None;
            for payload in payloads {
                if let InsertOutcome::Rebuilt(bytes) =
                    block.insert(&OuterPacket::from_bytes(&payload).unwrap())
                {
                    rebuilt = Some(bytes);
                }
            }
            assert_eq!(rebuilt.as_deref(), Some(segment.as_slice()));
        }
    }

    #[test]
    fn test_push_samples_roundtrip() {
        let mut core = CoppaCore::new();
        let samples = core
            .encode("Streaming works")
            .expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1, "expected exactly one decoded frame");
        assert_eq!(
            frames[0].payload.as_deref().unwrap(),
            "Streaming works".as_bytes(),
            "push_samples should recover the encoded message's raw bytes"
        );
        assert!(
            frames[0].snr_db.is_finite(),
            "snr_db should be a finite estimate on a clean channel"
        );
        assert!(
            frames[0].delay_spread_ms.is_finite() && frames[0].delay_spread_ms >= 0.0,
            "delay_spread_ms should be a finite, non-negative estimate on a clean channel"
        );
    }

    #[test]
    fn test_push_samples_compression_roundtrip() {
        let config = EngineConfig {
            compression_enabled: true,
            ..Default::default()
        };
        let mut core = CoppaCore::with_config(config);
        let message = "CQ CQ CQ DE VK2ABC K";
        let samples = core.encode(message).expect("encode with compression");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.as_deref().unwrap(), message.as_bytes());
    }

    #[test]
    fn test_push_samples_fed_in_chunks() {
        let mut core = CoppaCore::new();
        let samples = core
            .encode("Chunked streaming")
            .expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let mut frames = Vec::new();
        for chunk in samples.chunks(777) {
            frames.extend(core.push_samples(chunk));
        }
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].payload.as_deref().unwrap(),
            "Chunked streaming".as_bytes()
        );
    }

    // ── Task 3.5 (Phase 4): streaming decode must not force UTF-8 ─────────
    //
    // Regression tests for a real, pre-existing bug: `StreamFrame` used to be
    // `message: Result<String>`, and `push_samples` forced
    // `String::from_utf8` on every decoded frame's payload. Real binary
    // session/ARQ traffic (`MacPdu`/`TransportPdu`, especially once this
    // engine's own Huffman+LZ4 compression is applied) is essentially never
    // valid UTF-8, so every such frame landed in the `Err` branch and was
    // silently dropped by both real consumers (`coppa-daemon`,
    // `coppa-ffi`) -- real session establishment over actual RF audio
    // through the daemon's real streaming decode path has likely never
    // worked. Fixed by switching `StreamFrame::message: Result<String>` to
    // `StreamFrame::payload: Result<Vec<u8>, EngineError>` with no UTF-8 conversion.

    #[test]
    fn test_push_samples_recovers_non_utf8_binary_payload() {
        // A payload containing an invalid UTF-8 byte sequence (0xFF/0xFE are
        // never valid UTF-8 in this position, per se). Under the OLD code,
        // `frames[0].message` would have been `Err(FromUtf8Error)` here and
        // the frame would have been unusable to any caller that only
        // handled `Ok` (which is exactly what both real consumers did).
        let mut core = CoppaCore::new();
        let data: Vec<u8> = vec![b'A', b'B', 0xFF, 0xFE, b'C', 0x00, 0x01, 0x02, b'D'];
        assert!(
            String::from_utf8(data.clone()).is_err(),
            "test payload must actually be invalid UTF-8 for this regression test to mean anything"
        );

        let samples = core.encode_bytes(&data).expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1, "expected exactly one decoded frame");
        assert_eq!(
            frames[0].payload.as_deref().unwrap(),
            data.as_slice(),
            "binary payload should roundtrip exactly via push_samples, not be \
             silently dropped as a UTF-8 conversion error"
        );
    }

    #[test]
    fn test_push_samples_recovers_real_binary_mac_pdu() {
        // The exact real-world shape this bug broke: a `MacPdu` (packed
        // 6-bit callsigns + a binary payload) pushed through the engine's
        // real streaming decode path, then re-parsed with `MacPdu::from_bytes`
        // exactly like `coppa-daemon::event_loop::decode_and_dispatch_audio`
        // does. Under the OLD code this would have failed at the UTF-8
        // conversion step, before `MacPdu::from_bytes` ever ran.
        use coppa_protocol::mac::{Callsign, MacFrameType, MacPdu};

        let mut core = CoppaCore::new();
        let dest = Callsign::new("VK3ABC").unwrap();
        let src = Callsign::new("W1AW").unwrap();
        // Binary inner payload guaranteed not to be valid UTF-8.
        let inner_payload: Vec<u8> = vec![0xFF, 0xFE, 0x00, 0x80, 0x81, 0xC0];
        let mac_pdu = MacPdu::new(MacFrameType::Data, dest, src, 0, inner_payload);
        let pdu_bytes = mac_pdu.to_bytes();

        let samples = core
            .encode_bytes(&pdu_bytes)
            .expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1, "expected exactly one decoded frame");

        let decoded_payload = frames[0]
            .payload
            .as_deref()
            .expect("payload should decode successfully, not be dropped as a UTF-8 error");
        assert_eq!(decoded_payload, pdu_bytes.as_slice());

        let decoded_pdu =
            MacPdu::from_bytes(decoded_payload).expect("MacPdu::from_bytes should parse cleanly");
        assert_eq!(decoded_pdu.frame_type, MacFrameType::Data);
        assert_eq!(decoded_pdu.dest.as_str(), "VK3ABC");
        assert_eq!(decoded_pdu.src.as_str(), "W1AW");
    }

    #[test]
    fn test_push_samples_squelch_rejects_silence() {
        let config = EngineConfig {
            squelch_threshold_db: -40.0,
            ..Default::default()
        };
        let mut core = CoppaCore::with_config(config);
        let silence = vec![1e-6; 48000];
        let frames = core.push_samples(&silence);
        assert!(
            frames.is_empty(),
            "squelched silence should never reach the streaming receiver"
        );
    }

    // ── Task 3 (Phase 4): forced-level encoding (station ID / beacon) ─────

    #[test]
    fn test_encode_bytes_at_level_forces_level_regardless_of_config() {
        // Engine configured at speed_level 3, but we force level 1.
        let config = EngineConfig {
            speed_level: 3,
            ..Default::default()
        };
        let core = CoppaCore::with_config(config);
        let data = b"VK3ABC";
        let samples = core
            .encode_bytes_at_level(data, 1)
            .expect("encode at forced level 1 should succeed");
        assert!(!samples.is_empty());

        // Decoding via the transceiver directly should report speed_level 1,
        // not the engine's configured level 3.
        let decoded = core.decode_bytes(&samples).expect("decode should succeed");
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_bytes_at_level_roundtrips_via_push_samples() {
        let mut core = CoppaCore::new(); // default speed_level 1
        let data = b"ID payload";
        let samples = core
            .encode_bytes_at_level(data, 1)
            .expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].speed_level, 1);
    }

    #[test]
    fn stream_frame_carries_recommended_level() {
        let config = EngineConfig {
            speed_level: 2,
            ..Default::default()
        };
        let mut core = CoppaCore::with_config(config);
        let samples = core.encode_bytes(b"hello").expect("encode should succeed");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1);
        // A clean loopback should recommend a real level in the valid 1-9 range,
        // not a placeholder/zero value.
        let level = frames[0].recommended_level;
        assert!(
            (1..=9).contains(&level),
            "expected a valid recommended level, got {level}"
        );
    }

    #[test]
    fn test_encode_bytes_at_level_rejects_oversized_payload() {
        let core = CoppaCore::new();
        let data = vec![0u8; u16::MAX as usize + 1];
        assert!(core.encode_bytes_at_level(&data, 1).is_err());
    }

    // ── COP-68: compression-preserving forced-level encode (fade hold) ─────

    /// COP-68: `encode_bytes_with_level` keeps `encode_bytes`' compression
    /// pipeline and Data frame type, so a fallback frame decodes through the
    /// normal streaming path with the forced level in the header and the
    /// original payload after decompression.
    #[test]
    fn encode_bytes_with_level_roundtrips_with_compression() {
        let mut core = CoppaCore::with_config(EngineConfig {
            speed_level: 4,
            compression_enabled: true,
            ..Default::default()
        });
        let data = b"hold at level one";
        let samples = core
            .encode_bytes_with_level(data, 1)
            .expect("small payload fits level 1's budget");
        let samples = with_lead_and_trail(&samples);
        let frames = core.push_samples(&samples);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].speed_level, 1,
            "the fallback level must be the one in the header"
        );
        assert_eq!(
            frames[0].payload.as_ref().expect("decode succeeds"),
            data,
            "the compressed fallback frame must round-trip to the original bytes"
        );
    }

    /// COP-68: the forced level is validated against the profile in use and
    /// the target level's payload budget applies exactly as `encode_bytes`'s
    /// own does.
    #[test]
    fn encode_bytes_with_level_rejects_invalid_level_and_oversized_payload() {
        let core = CoppaCore::new();
        for level in [0u8, 10] {
            assert!(
                core.encode_bytes_with_level(b"x", level).is_err(),
                "level {level} is not a wire level"
            );
        }
        assert!(
            core.encode_bytes_with_level(&[0u8; 80], 1).is_err(),
            "80 encoded bytes cannot fit level 1's 56-byte budget"
        );
        core.encode_bytes_with_level(&[0u8; 80], 2)
            .expect("level 2's 117-byte budget fits 80 bytes");
    }

    // ── Task 6 (Phase 4): `set_speed_level` mutator for FFI v2 ────────────

    #[test]
    fn available_speed_levels_follow_the_configured_band() {
        for profile in [&crate::HF_STANDARD, &crate::HF_ROBUST, &crate::EMERGENCY] {
            let mut core = CoppaCore::from_profile(profile);
            assert_eq!(core.available_speed_levels(), (1..=8).collect::<Vec<_>>());
            core.set_speed_level(8).expect("HF accepts 64-QAM 2/3");
        }
        for mut core in [CoppaCore::from_profile(&crate::VHF_FAST), CoppaCore::new()] {
            assert_eq!(core.available_speed_levels(), (1..=9).collect::<Vec<_>>());
            core.set_speed_level(9).expect("VHF accepts 64-QAM 5/6");
        }
        for name in crate::profiles::list_profiles() {
            let profile = crate::profiles::get_profile(name).unwrap();
            assert!(CoppaCore::from_profile(profile)
                .available_speed_levels()
                .contains(&profile.speed_level));
        }
    }

    #[test]
    fn explicit_level_encoding_rejects_invalid_wire_levels() {
        let core = CoppaCore::new();
        for level in std::iter::once(0).chain(10..=255) {
            assert!(
                matches!(core.encode_bytes_at_level(b"beacon", level), Err(EngineError::InvalidSpeedLevel { level: actual }) if actual == level)
            );
        }
    }

    #[test]
    fn hf_engine_rejects_vhf_only_level_without_mutating_config() {
        for profile in [&crate::HF_STANDARD, &crate::HF_ROBUST, &crate::EMERGENCY] {
            let mut core = CoppaCore::from_profile(profile);
            let before = core.speed_level();
            assert!(matches!(
                core.set_speed_level(9),
                Err(EngineError::SpeedLevelUnavailableOnHf { level: 9 })
            ));
            assert_eq!(core.speed_level(), before);
            assert!(core.encode_bytes_at_level(b"HF beacon", 9).is_err());
            core.set_speed_level(8).expect("HF accepts its top level");
        }
    }

    /// `encode_bytes_at_level` never rebuilds the transceiver, so a level-derived
    /// engine still on `hf_standard` (level < 5) must not emit level 9 on HF.
    #[test]
    fn level_derived_engine_on_hf_profile_rejects_forced_level_9() {
        let mut core = CoppaCore::new();
        assert!(!core.on_vhf_profile());
        assert!(core.encode_bytes_at_level(b"HF beacon", 9).is_err());
        core.encode_bytes_at_level(b"HF beacon", 8)
            .expect("HF accepts its top level");
        core.set_speed_level(5).unwrap();
        assert!(core.on_vhf_profile());
        core.encode_bytes_at_level(b"VHF beacon", 9)
            .expect("level 9 is allowed once the transceiver is on vhf_wide");
    }

    #[test]
    fn test_set_speed_level_valid_updates_config_and_roundtrips() {
        let mut core = CoppaCore::new(); // default speed_level 1
        core.set_speed_level(3).expect("level 3 is valid");
        assert_eq!(core.config().speed_level, 3);

        let data = b"level three";
        let samples = core.encode_bytes(data).expect("encode should succeed");
        let decoded = core.decode_bytes(&samples).expect("decode should succeed");
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_set_speed_level_rejects_removed_level_10() {
        let mut core = CoppaCore::new();
        let before = core.config().speed_level;
        assert!(matches!(
            core.set_speed_level(10),
            Err(EngineError::InvalidSpeedLevel { level: 10 })
        ));
        assert_eq!(
            core.config().speed_level,
            before,
            "rejected level must not mutate the existing config"
        );
    }

    #[test]
    fn test_set_speed_level_rejects_out_of_range() {
        let mut core = CoppaCore::new();
        assert!(matches!(
            core.set_speed_level(0),
            Err(EngineError::InvalidSpeedLevel { level: 0 })
        ));
        assert!(matches!(
            core.set_speed_level(11),
            Err(EngineError::InvalidSpeedLevel { level: 11 })
        ));
        assert!(matches!(
            core.set_speed_level(255),
            Err(EngineError::InvalidSpeedLevel { level: 255 })
        ));
    }

    // ── Task 1 (Phase 4): TX level calibration (TUNE) ─────────────────────

    mod tune_tone {
        use super::*;
        use coppa_dsp::fft::FftProcessor;
        use num_complex::Complex32;

        /// Magnitude spectrum of a 1-second buffer at `sample_rate`: with a
        /// 1-second window, FFT bin `k` corresponds to exactly `k` Hz, so tone
        /// frequencies land on exact integer bins with no spectral leakage.
        fn magnitude_spectrum(samples: &[f32], sample_rate: usize) -> Vec<f32> {
            assert_eq!(samples.len(), sample_rate);
            let fft = FftProcessor::new(sample_rate);
            let input: Vec<Complex32> = samples.iter().map(|&s| Complex32::new(s, 0.0)).collect();
            fft.forward(&input).iter().map(|c| c.norm()).collect()
        }

        #[test]
        fn caps_duration_at_max_tune_seconds() {
            let core = CoppaCore::new();
            let sample_rate = core.config().sample_rate as f32;
            let capped = (MAX_TUNE_SECONDS * sample_rate).round() as usize;

            assert_eq!(core.tune_tone(f32::INFINITY, None).len(), capped);
            assert_eq!(core.tune_tone(1e12, None).len(), capped);
            assert!(core.tune_tone(f32::NAN, None).is_empty());
            assert!(core.tune_tone(-5.0, None).is_empty());
            assert_eq!(
                core.tune_tone(10.0, None).len(),
                (10.0 * sample_rate).round() as usize
            );
        }

        #[test]
        fn test_duration_correct() {
            let core = CoppaCore::new();
            let sample_rate = core.config().sample_rate;

            assert_eq!(core.tune_tone(1.0, None).len(), sample_rate as usize);
            assert_eq!(
                core.tune_tone(2.5, None).len(),
                (2.5 * sample_rate as f32).round() as usize
            );
            assert_eq!(core.tune_tone(0.0, None).len(), 0);
        }

        #[test]
        fn test_default_duration_matches_cli_default_of_10s() {
            // The CLI/daemon default is 10 seconds (task brief); the engine
            // itself takes an explicit duration, but confirm 10s produces the
            // expected sample count at the default profile's sample rate.
            let core = CoppaCore::new();
            let sample_rate = core.config().sample_rate;
            assert_eq!(core.tune_tone(10.0, None).len(), sample_rate as usize * 10);
        }

        #[test]
        fn test_peak_equals_tx_peak() {
            let core = CoppaCore::new();
            let samples = core.tune_tone(1.0, None);
            let peak = samples.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(
                (peak - TX_PEAK).abs() < 1e-4,
                "two-tone peak {} should equal TX_PEAK {}",
                peak,
                TX_PEAK
            );

            let single = core.tune_tone(1.0, Some(1500.0));
            let single_peak = single.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(
                (single_peak - TX_PEAK).abs() < 1e-4,
                "single-tone peak {} should equal TX_PEAK {}",
                single_peak,
                TX_PEAK
            );
        }

        #[test]
        fn test_two_tone_buffer_is_exactly_700_and_1900_hz_equal_amplitude() {
            let core = CoppaCore::new();
            let sample_rate = core.config().sample_rate as usize;
            let samples = core.tune_tone(1.0, None);
            let mag = magnitude_spectrum(&samples, sample_rate);

            let bin_low = mag[TUNE_TONE_LOW_HZ as usize];
            let bin_high = mag[TUNE_TONE_HIGH_HZ as usize];
            assert!(
                bin_low > 0.0 && bin_high > 0.0,
                "both tones must be present"
            );
            assert!(
                (bin_low - bin_high).abs() / bin_low.max(bin_high) < 0.01,
                "tones should be equal amplitude: {} vs {}",
                bin_low,
                bin_high
            );

            // A real-valued signal's spectrum mirrors around Nyquist; the tone
            // energy should live entirely in these four bins (mirror images
            // included). Nothing else should carry meaningful energy.
            let mirror_low = mag[sample_rate - TUNE_TONE_LOW_HZ as usize];
            let mirror_high = mag[sample_rate - TUNE_TONE_HIGH_HZ as usize];
            let tone_energy = bin_low + bin_high + mirror_low + mirror_high;
            let total_energy: f32 = mag.iter().sum();
            assert!(
                tone_energy / total_energy > 0.98,
                "tone energy should dominate the spectrum: {} / {}",
                tone_energy,
                total_energy
            );
        }

        #[test]
        fn test_single_tone_variant_is_exactly_one_frequency() {
            let core = CoppaCore::new();
            let sample_rate = core.config().sample_rate as usize;
            let samples = core.tune_tone(1.0, Some(1500.0));
            let mag = magnitude_spectrum(&samples, sample_rate);

            let bin = mag[1500];
            assert!(bin > 0.0, "1500 Hz tone must be present");

            // Every other bin (excluding the tone's mirror image) should be
            // negligible in comparison.
            let mirror = mag[sample_rate - 1500];
            let tone_energy = bin + mirror;
            let total_energy: f32 = mag.iter().sum();
            assert!(
                tone_energy / total_energy > 0.98,
                "single tone should dominate the spectrum: {} / {}",
                tone_energy,
                total_energy
            );

            // The two-tone frequencies should carry no meaningful energy here.
            assert!(mag[TUNE_TONE_LOW_HZ as usize] / bin < 0.01);
            assert!(mag[TUNE_TONE_HIGH_HZ as usize] / bin < 0.01);
        }
    }

    #[test]
    fn test_select_ofdm_profile_respects_cp_mode_within_hf_range() {
        use coppa_protocol::cp_negotiator::CpMode;
        let long_cp = CoppaCore::select_ofdm_profile(2, CpMode::LongCp, OfdmBand::LevelDerived);
        let short_cp = CoppaCore::select_ofdm_profile(2, CpMode::ShortCp, OfdmBand::LevelDerived);
        assert_eq!(long_cp.cp_samples, CoppaProfile::hf_standard().cp_samples);
        assert_eq!(
            short_cp.cp_samples,
            CoppaProfile::hf_standard_short_cp().cp_samples
        );
        assert_ne!(long_cp.cp_samples, short_cp.cp_samples);

        // COP-23: an HF-banded engine is in the HF range at EVERY level, so the
        // negotiated CP mode is respected at level 7 too, not ignored.
        let hf_long_cp = CoppaCore::select_ofdm_profile(7, CpMode::LongCp, OfdmBand::Hf);
        let hf_short_cp = CoppaCore::select_ofdm_profile(7, CpMode::ShortCp, OfdmBand::Hf);
        assert_eq!(
            hf_long_cp.cp_samples,
            CoppaProfile::hf_standard().cp_samples
        );
        assert_eq!(
            hf_short_cp.cp_samples,
            CoppaProfile::hf_standard_short_cp().cp_samples
        );
    }

    #[test]
    fn test_select_ofdm_profile_ignores_cp_mode_in_vhf_range() {
        use coppa_protocol::cp_negotiator::CpMode;
        let long_cp = CoppaCore::select_ofdm_profile(5, CpMode::LongCp, OfdmBand::LevelDerived);
        let short_cp = CoppaCore::select_ofdm_profile(5, CpMode::ShortCp, OfdmBand::LevelDerived);
        assert_eq!(long_cp.cp_samples, CoppaProfile::vhf_wide().cp_samples);
        assert_eq!(short_cp.cp_samples, CoppaProfile::vhf_wide().cp_samples);

        // COP-23: a VHF-banded engine is in the VHF range at EVERY level, so a
        // retained ShortCp is ignored at level 1 too.
        let vhf_long_cp = CoppaCore::select_ofdm_profile(1, CpMode::LongCp, OfdmBand::Vhf);
        let vhf_short_cp = CoppaCore::select_ofdm_profile(1, CpMode::ShortCp, OfdmBand::Vhf);
        assert_eq!(vhf_long_cp.cp_samples, CoppaProfile::vhf_wide().cp_samples);
        assert_eq!(vhf_short_cp.cp_samples, CoppaProfile::vhf_wide().cp_samples);
    }

    #[test]
    fn occupied_bandwidth_hz_matches_the_profile_on_air() {
        use coppa_protocol::cp_negotiator::CpMode;
        let mut hf = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        assert_eq!(hf.occupied_bandwidth_hz(), 2400); // 48 carriers x 50 Hz
        hf.set_cp_profile(CpMode::ShortCp);
        assert_eq!(hf.occupied_bandwidth_hz(), 2400); // short CP: same carriers
        assert_eq!(
            CoppaCore::from_profile(&crate::profiles::VHF_FAST).occupied_bandwidth_hz(),
            5600 // 112 x 50 Hz
        );
    }

    #[test]
    fn test_set_cp_profile_switches_cp_samples() {
        use coppa_protocol::cp_negotiator::CpMode;
        let mut core = CoppaCore::new(); // speed_level 1, hf_standard, LongCp default
        assert_eq!(core.cp_mode(), CpMode::LongCp);
        core.set_cp_profile(CpMode::ShortCp);
        assert_eq!(core.cp_mode(), CpMode::ShortCp);
        // Encoding still succeeds under the new profile.
        assert!(core.encode_bytes(b"hello").is_ok());
    }

    #[test]
    fn test_set_speed_level_preserves_cp_mode_within_hf_range() {
        use coppa_protocol::cp_negotiator::CpMode;
        let mut core = CoppaCore::new();
        core.set_cp_profile(CpMode::ShortCp);
        core.set_speed_level(3).unwrap(); // still HF range (< 5)
        assert_eq!(
            core.cp_mode(),
            CpMode::ShortCp,
            "a speed-level change within HF range must not silently drop the negotiated CP mode"
        );
    }

    /// COP-2: crossing into VHF must RETAIN the negotiated CP mode, and coming
    /// back down must land on the profile the peer is still listening on.
    ///
    /// This is a **deliberate inversion** of the pinning test that used to live
    /// here (`test_set_speed_level_resets_cp_mode_when_crossing_into_vhf`), not
    /// a test deleted to turn a suite green. The reset it pinned was
    /// redundant -- `select_ofdm_profile` ignores `cp_mode` entirely at
    /// `speed_level >= 5`, which
    /// `test_select_ofdm_profile_ignores_cp_mode_in_vhf_range` (kept unchanged)
    /// asserts directly, so a retained `ShortCp` cannot select a nonexistent
    /// VHF short-CP profile. It was also actively harmful: the reset was
    /// permanent, so a `RateLoop` excursion to level 5 and back rebuilt onto
    /// `hf_standard` (CP 300) while the peer stayed on `hf_standard_short_cp`
    /// (CP 144) -- a mutually-undecodable link with no give-up trigger armed
    /// anywhere (the negotiation had already succeeded) and no reachable
    /// recovery path. See `crates/coppa-daemon/src/event_loop.rs`'s
    /// `a_rate_loop_vhf_excursion_does_not_desync_a_negotiated_short_cp` for
    /// the same property proved end-to-end through the real daemon path.
    ///
    /// BOTH halves assert the PROFILE, not just the field: each reads the wire
    /// `bandwidth` id back out through a receiver built for the profile that half
    /// expects, the same waveform-level style as
    /// `test_encode_bytes_writes_real_bandwidth_id_not_hardcoded_one` below. A
    /// `cp_mode()` accessor check alone would pass even if `select_ofdm_profile`
    /// silently disagreed with the field.
    ///
    /// The level-5 half's waveform assertion matters specifically because this
    /// branch made `speed_level >= 5 && cp_mode == ShortCp` reachable through
    /// `set_speed_level` for the FIRST time, so `select_ofdm_profile`'s VHF branch
    /// is now entered with a retained `ShortCp` on a live engine. The only thing
    /// pinning "a retained ShortCp cannot corrupt a VHF frame" used to be
    /// `test_select_ofdm_profile_ignores_cp_mode_in_vhf_range`, which calls the pure
    /// function directly and never exercises `build()` / `encode_bytes()` -- so the
    /// property was proved of the mapping but never of a real transmitted frame.
    #[test]
    fn test_set_speed_level_preserves_cp_mode_across_a_vhf_excursion() {
        use coppa_protocol::cp_negotiator::CpMode;
        use coppa_protocol::modem::transceiver::CoppaTransceiver;

        let mut core = CoppaCore::new();
        core.set_cp_profile(CpMode::ShortCp);

        core.set_speed_level(5).unwrap(); // crosses into VHF
        assert_eq!(
            core.cp_mode(),
            CpMode::ShortCp,
            "crossing into VHF must RETAIN the negotiated CP mode (dormant while \
             `select_ofdm_profile` builds vhf_wide), not discard it -- the peer \
             still believes it is in force"
        );

        // The retained mode must be DORMANT, not merely retained: a real frame
        // encoded here has to be `vhf_wide` on the wire, decodable by a peer that
        // knows nothing about the CP negotiation.
        let vhf_samples = core.encode_bytes(b"x").unwrap();
        let vhf_rx = CoppaTransceiver::new(CoppaProfile::vhf_wide(), 1);
        let (vhf_header, _payload, _recommended_level) = vhf_rx
            .receive(&vhf_samples)
            .expect("a frame sent while dwelling at level 5 must decode as vhf_wide");
        assert_eq!(
            vhf_header.bandwidth,
            CoppaProfile::vhf_wide().bandwidth_id,
            "a RETAINED ShortCp must not leak into the VHF waveform -- \
             select_ofdm_profile ignores cp_mode at level >= 5"
        );

        core.set_speed_level(3).unwrap(); // back into the HF range
        assert_eq!(core.cp_mode(), CpMode::ShortCp);
        let samples = core.encode_bytes(b"x").unwrap();
        let transceiver = CoppaTransceiver::new(CoppaProfile::hf_standard_short_cp(), 1);
        let (header, _payload, _recommended_level) = transceiver
            .receive(&samples)
            .expect("a frame sent after returning from VHF must still decode under short CP");
        assert_eq!(
            header.bandwidth,
            CoppaProfile::hf_standard_short_cp().bandwidth_id,
            "returning below level 5 must rebuild onto hf_standard_short_cp, not hf_standard"
        );
    }

    /// `coppa --version` prints this; a bump is a deliberate, spec-visible
    /// wire-format break (`docs/SPEC.md` §0.1), never a side effect.
    #[test]
    fn wire_format_version_is_1() {
        assert_eq!(WIRE_FORMAT_VERSION, 1);
    }

    /// COP-178: one air-protocol version stamps both the PHY header (via
    /// the engine's wire constant) and the MAC header, and the host-API
    /// version is its own number. Literal expectations, not a comparison
    /// with the production constant alone.
    #[test]
    fn version_identities_agree_for_air_protocol_v1() {
        assert_eq!(
            coppa_protocol::AIR_PROTOCOL_VERSION,
            1,
            "air protocol v1: AIR_PROTOCOL_VERSION changed"
        );
        assert_eq!(
            WIRE_FORMAT_VERSION,
            coppa_protocol::AIR_PROTOCOL_VERSION,
            "air protocol v1: PHY wire version must equal AIR_PROTOCOL_VERSION"
        );
        assert_eq!(
            coppa_protocol::mac::MAC_VERSION,
            coppa_protocol::AIR_PROTOCOL_VERSION,
            "air protocol v1: MAC version must equal AIR_PROTOCOL_VERSION"
        );
        assert_eq!(HOST_API_VERSION, 1, "host API v1: HOST_API_VERSION changed");
        // The MAC header carries the version in its top nibble.
        let pdu = coppa_protocol::mac::MacPdu::new_data(
            coppa_protocol::mac::Callsign::new("N0CALL").unwrap(),
            coppa_protocol::mac::Callsign::new("W1AW").unwrap(),
            0,
            vec![0xAA],
        );
        assert_eq!(
            pdu.to_bytes()[0] >> 4,
            1,
            "air protocol v1: MAC header version nibble"
        );
    }

    /// The constant is the version the engine actually uses: a receiver built
    /// with it decodes `CoppaCore::encode` output.
    #[test]
    fn wire_format_version_decodes_engine_frames() {
        use coppa_protocol::modem::transceiver::CoppaTransceiver;
        let core = CoppaCore::new();
        let samples = core.encode("wire format").unwrap();
        let profile = CoppaCore::select_ofdm_profile(
            core.config.speed_level,
            core.config.cp_mode,
            core.config.ofdm_band,
        );
        let rx = CoppaTransceiver::new(profile, WIRE_FORMAT_VERSION);
        let (header, payload, _) = rx.receive(&samples).expect("decode");
        assert_eq!(header.version, WIRE_FORMAT_VERSION);
        assert_eq!(payload, b"wire format");
    }

    /// Decode `samples` through a receiver built for `profile` and return the wire
    /// `bandwidth` id, panicking with `context` if it does not decode. The
    /// waveform-level check every COP-23 test below uses: a frame encoded under a
    /// different OFDM profile (e.g. `vhf_wide` vs `hf_standard`) cannot sync here.
    fn decode_under(profile: CoppaProfile, samples: &[f32], context: &str) -> u8 {
        use coppa_protocol::modem::transceiver::CoppaTransceiver;
        let rx = CoppaTransceiver::new(profile, 1);
        let (header, _payload, _recommended_level) = rx
            .receive(samples)
            .unwrap_or_else(|e| panic!("{context}: {e}"));
        header.bandwidth
    }

    /// COP-23, the ticket's Gherkin scenario, executable: given an engine built
    /// from an HF profile, when `RateLoop` raises the speed level to 5 or above,
    /// then the OFDM profile stays HF-legal. Before the fix `select_ofdm_profile`
    /// re-derived the band from the level alone and built `vhf_wide` here.
    #[test]
    fn hf_configured_engine_stays_hf_across_a_speed_level_raise() {
        let mut core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        for level in [5u8, 6, 7, 8] {
            core.set_speed_level(level).unwrap();
            let samples = core.encode_bytes(b"stay on HF").unwrap();
            let bandwidth = decode_under(
                CoppaProfile::hf_standard(),
                &samples,
                &format!("an HF-configured engine at level {level} must still be on hf_standard"),
            );
            assert_eq!(bandwidth, CoppaProfile::hf_standard().bandwidth_id);
        }
        assert!(matches!(
            core.set_speed_level(9),
            Err(EngineError::SpeedLevelUnavailableOnHf { level: 9 })
        ));
    }

    #[test]
    fn vhf_configured_engine_stays_vhf_across_a_speed_level_drop() {
        let mut core = CoppaCore::from_profile(&crate::profiles::VHF_FAST);
        core.set_speed_level(2).unwrap();
        let samples = core.encode_bytes(b"stay on VHF").unwrap();
        let bandwidth = decode_under(
            CoppaProfile::vhf_wide(),
            &samples,
            "a VHF-configured engine dropped to level 2 must still be on vhf_wide",
        );
        assert_eq!(bandwidth, CoppaProfile::vhf_wide().bandwidth_id);
    }

    /// The FFI/CLI construction path: they never call `CoppaCore::from_profile`,
    /// they build `EngineConfig::from_profile` and hand it to `with_config`. Before
    /// COP-23 that path lost the band at construction, so this was `vhf_wide`.
    #[test]
    fn with_config_from_hf_profile_stays_hf_at_level_8() {
        let mut core =
            CoppaCore::with_config(EngineConfig::from_profile(&crate::profiles::HF_ROBUST));
        core.set_speed_level(8).unwrap();
        let samples = core.encode_bytes(b"level eight on HF").unwrap();
        let bandwidth = decode_under(
            CoppaProfile::hf_standard(),
            &samples,
            "an HF_ROBUST-configured engine at level 8 must still be on hf_standard",
        );
        assert_eq!(bandwidth, CoppaProfile::hf_standard().bandwidth_id);
    }

    /// COP-23: on an HF-configured engine the negotiated short CP is no longer
    /// dormant above level 5 -- the engine never leaves HF, so the mode stays on air.
    #[test]
    fn hf_configured_engine_keeps_negotiated_short_cp_in_effect_at_high_levels() {
        let mut core = CoppaCore::from_profile(&crate::profiles::HF_ROBUST);
        core.set_cp_profile(CpMode::ShortCp);
        core.set_speed_level(5).unwrap();
        assert!(
            !core.on_vhf_profile(),
            "an HF-configured engine at level 5 must not report the VHF profile"
        );
        let samples = core.encode_bytes(b"short CP at level 5").unwrap();
        let bandwidth = decode_under(
            CoppaProfile::hf_standard_short_cp(),
            &samples,
            "an HF-configured engine with ShortCp negotiated must stay on \
             hf_standard_short_cp at level 5",
        );
        assert_eq!(bandwidth, CoppaProfile::hf_standard_short_cp().bandwidth_id);
    }

    #[test]
    fn on_vhf_profile_truth_table() {
        let at = |speed_level: u8, ofdm_band: OfdmBand| {
            CoppaCore::with_config(EngineConfig {
                speed_level,
                ofdm_band,
                ..Default::default()
            })
            .on_vhf_profile()
        };
        assert!(!at(4, OfdmBand::LevelDerived), "LevelDerived below 5 is HF");
        assert!(at(5, OfdmBand::LevelDerived), "LevelDerived at 5 is VHF");
        assert!(!at(8, OfdmBand::Hf), "Hf stays HF at the top of the ladder");
        assert!(
            at(1, OfdmBand::Vhf),
            "Vhf stays VHF at the bottom of the ladder"
        );
    }

    #[test]
    fn test_encode_bytes_writes_real_bandwidth_id_not_hardcoded_one() {
        use coppa_protocol::cp_negotiator::CpMode;
        use coppa_protocol::modem::transceiver::CoppaTransceiver;

        let mut core = CoppaCore::new(); // hf_standard, bandwidth_id = 1
        core.set_cp_profile(CpMode::ShortCp); // hf_standard_short_cp, bandwidth_id = 4
        let samples = core.encode_bytes(b"x").unwrap();

        // Decode the header back out via CoppaTransceiver::receive (confirmed
        // signature: `pub fn receive(&self, samples: &[f32]) -> Result<(CoppaHeader,
        // Vec<u8>, u8), ReceiveError>`) to confirm the wire bandwidth field is
        // really 4, not the old hardcoded 1.
        let transceiver = CoppaTransceiver::new(CoppaProfile::hf_standard_short_cp(), 1);
        let (header, _payload, _recommended_level) =
            transceiver.receive(&samples).expect("frame should decode");
        assert_eq!(
            header.bandwidth,
            CoppaProfile::hf_standard_short_cp().bandwidth_id
        );
    }

    // ── COP-21: band rebinding for frequency-aware callers ────────────────

    #[test]
    fn occupied_bandwidth_hz_at_reports_the_profile_a_level_would_select() {
        let level_derived = CoppaCore::new();
        assert_eq!(level_derived.occupied_bandwidth_hz_at(4), 2400);
        assert_eq!(level_derived.occupied_bandwidth_hz_at(5), 5600);
        assert_eq!(level_derived.occupied_bandwidth_hz_at(9), 5600);
        let hf = CoppaCore::from_profile(&crate::HF_STANDARD);
        assert_eq!(hf.occupied_bandwidth_hz_at(5), 2400);
        assert_eq!(hf.occupied_bandwidth_hz_at(8), 2400);
        let vhf = CoppaCore::from_profile(&crate::VHF_FAST);
        assert_eq!(vhf.occupied_bandwidth_hz_at(1), 5600);
        // A pure query: nothing was rebuilt.
        assert_eq!(level_derived.speed_level(), 1);
        assert_eq!(level_derived.occupied_bandwidth_hz(), 2400);
    }

    #[test]
    fn set_ofdm_band_hf_moves_a_level_derived_engine_off_vhf_wide() {
        let mut core = CoppaCore::new();
        core.set_speed_level(5).unwrap();
        assert!(
            core.on_vhf_profile(),
            "test premise: level-derived level 5 is vhf_wide"
        );
        core.set_ofdm_band(OfdmBand::Hf)
            .expect("level 5 is available on HF");
        assert_eq!(core.config().ofdm_band, OfdmBand::Hf);
        assert_eq!(core.speed_level(), 5, "the level is kept");
        assert!(!core.on_vhf_profile());
        assert_eq!(core.occupied_bandwidth_hz(), 2400);
        let samples = core.encode("cop21").unwrap();
        assert_eq!(
            core.decode(&samples).unwrap(),
            "cop21",
            "a real hf_standard level-5 frame"
        );
        assert_eq!(core.available_speed_levels(), (1..=8).collect::<Vec<_>>());
        core.set_speed_level(8).unwrap();
        assert_eq!(
            core.occupied_bandwidth_hz(),
            2400,
            "later level changes stay on HF"
        );
    }

    #[test]
    fn set_ofdm_band_keeps_the_negotiated_cp_mode() {
        let mut core = CoppaCore::new();
        core.set_cp_profile(CpMode::ShortCp);
        core.set_speed_level(5).unwrap(); // vhf_wide; ShortCp dormant
        core.set_ofdm_band(OfdmBand::Hf).unwrap();
        assert_eq!(core.cp_mode(), CpMode::ShortCp);
        assert_eq!(
            core.ofdm_profile.cp_samples,
            CoppaProfile::hf_standard_short_cp().cp_samples
        );
    }

    #[test]
    fn set_ofdm_band_rejects_a_level_the_band_cannot_carry() {
        let mut core = CoppaCore::new();
        core.set_speed_level(9).unwrap();
        let err = core.set_ofdm_band(OfdmBand::Hf).unwrap_err().to_string();
        assert!(err.contains("not available on an HF profile"), "{err}");
        assert_eq!(core.config().ofdm_band, OfdmBand::LevelDerived, "untouched");
        assert_eq!(core.speed_level(), 9);
        assert!(core.on_vhf_profile());
    }

    // ---- COP-69: the codeword-aware encode twin ----

    /// A full-budget 8-codeword frame at level 8 on an explicitly-pinned HF
    /// engine roundtrips through the REAL streaming decode path
    /// (`push_samples`) — the exact capability the daemon's session link
    /// needs, and the gap COP-69 Phase 1 closed at the `StreamingReceiver`.
    /// `OfdmBand::Hf` is pinned explicitly: the default band rule resolves
    /// level 8 to `vhf_wide`, which cost the research phase a false reading.
    #[test]
    fn encode_bytes_with_codewords_roundtrips_through_push_samples() {
        use coppa_protocol::modem::speed_levels::max_multi_payload_for_level;

        let mut core = CoppaCore::with_config(EngineConfig {
            speed_level: 8,
            ofdm_band: OfdmBand::Hf,
            ..Default::default()
        });
        let payload: Vec<u8> = (0..max_multi_payload_for_level(8, 8).unwrap())
            .map(|i| (i % 251) as u8)
            .collect();

        let samples = core.encode_bytes_with_codewords(&payload, 8).unwrap();
        // One big frame, not 8 separate ones: 66 symbols (83160 samples)
        // carries 8 codewords' payload where 8 separate 15-symbol frames
        // would need 120 symbols — the preamble + protected header are paid
        // once, not 8 times.
        let single = core.encode_bytes(&payload[..158]).unwrap();
        assert!(
            samples.len() > single.len() * 4 && samples.len() < single.len() * 8,
            "8-codeword frame ({}) should be one big frame: well over 4x a \
             1-codeword frame ({}) but well under 8 of them",
            samples.len(),
            single.len()
        );

        // Feed through the real streaming path with leading silence.
        let symbol_len = 960 + 300; // hf_standard
        let mut stream = Vec::with_capacity(samples.len() + 8 * symbol_len);
        stream.extend(std::iter::repeat_n(0.0f32, 8 * symbol_len));
        stream.extend_from_slice(&samples);
        stream.extend(std::iter::repeat_n(0.0f32, 4 * symbol_len));
        let frames = core.push_samples(&stream);
        assert_eq!(frames.len(), 1, "exactly one 8-codeword frame");
        assert_eq!(frames[0].payload.as_ref().unwrap(), &payload);
    }

    /// COP-19: an out-of-range codeword count is an `Err` carrying the
    /// offending value, never a panic.
    #[test]
    fn encode_bytes_with_codewords_rejects_nine() {
        let core = CoppaCore::new();
        let err = core
            .encode_bytes_with_codewords(b"tiny", 9)
            .unwrap_err()
            .to_string();
        assert!(err.contains("codewords (9) exceeds max 8"), "{err}");
        let err = core
            .encode_bytes_with_codewords(b"tiny", 0)
            .unwrap_err()
            .to_string();
        assert!(err.contains("below the minimum"), "{err}");
    }

    /// COP-19: a payload over `max_multi_payload_for_level(level, codewords)`
    /// is an `Err`, and the boundary is exact — a full-budget payload passes.
    #[test]
    fn encode_bytes_with_codewords_rejects_oversize() {
        use coppa_protocol::modem::speed_levels::max_multi_payload_for_level;

        let core = CoppaCore::with_config(EngineConfig {
            speed_level: 8,
            ofdm_band: OfdmBand::Hf,
            ..Default::default()
        });
        let max = max_multi_payload_for_level(8, 8).unwrap();
        assert!(
            core.encode_bytes_with_codewords(&vec![0u8; max], 8).is_ok(),
            "exactly-full payload must encode"
        );
        let err = core
            .encode_bytes_with_codewords(&vec![0u8; max + 1], 8)
            .unwrap_err()
            .to_string();
        assert!(err.to_lowercase().contains("payload"), "{err}");
    }

    /// The chunker invariant, multi-codeword edition (mirrors COP-41's
    /// 1-codeword `encoded_payload_len_predicts_encode_bytes_acceptance`):
    /// `encoded_payload_len_with_codewords(p, cw) <=
    /// max_multi_payload_for_level(level, cw)` holds iff
    /// `encode_bytes_with_codewords(p, cw)` accepts `p` at that level.
    #[test]
    fn encoded_payload_len_with_codewords_matches_split() {
        use coppa_protocol::modem::speed_levels::max_multi_payload_for_level;

        for codewords in [1u8, 3, 8] {
            let core = CoppaCore::with_config(EngineConfig {
                speed_level: 8,
                ofdm_band: OfdmBand::Hf,
                ..Default::default()
            });
            let budget = max_multi_payload_for_level(8, codewords).unwrap();
            let at_budget = vec![0x41u8; budget];
            let over = vec![0x41u8; budget + 1];
            assert!(
                core.encoded_payload_len_with_codewords(&at_budget, codewords) <= budget,
                "full-budget payload must fit the multi-codeword budget"
            );
            assert!(core
                .encode_bytes_with_codewords(&at_budget, codewords)
                .is_ok());
            assert!(
                core.encoded_payload_len_with_codewords(&over, codewords) > budget,
                "budget+1 must exceed"
            );
            assert!(core.encode_bytes_with_codewords(&over, codewords).is_err());
        }
    }

    /// COP-300: compressible session-like bytes (uppercase text behind a
    /// MAC-style `0x10` first byte) that the envelope shrinks.
    fn cop300_compressible() -> Vec<u8> {
        let mut data = vec![0x10u8];
        data.extend(b"CQ CQ CQ DE W1AW W1AW W1AW PSE K ".repeat(8));
        data
    }

    /// COP-300: decode one frame's header and raw payload (no decompression).
    fn cop300_receive(core: &CoppaCore, samples: &[f32]) -> (CoppaHeader, Vec<u8>) {
        let transceiver = coppa_protocol::modem::transceiver::CoppaTransceiver::new(
            core.ofdm_profile().clone(),
            WIRE_FORMAT_VERSION,
        );
        let (header, payload, _) = transceiver.receive(samples).expect("frame decodes");
        (header, payload)
    }

    /// COP-300: the uncompressed level-and-codewords twin round-trips raw
    /// bytes at every offered level and codeword count, on a compressing
    /// engine, and never applies the envelope.
    #[test]
    fn cop300_uncompressed_level_twin_round_trips_raw_bytes() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        assert!(core.config().compression_enabled);
        let data = cop300_compressible();
        for level in core.available_speed_levels() {
            for codewords in 1u8..=8 {
                let budget = |c: u8| {
                    coppa_protocol::modem::speed_levels::max_multi_payload_for_level(level, c)
                        .unwrap()
                };
                let chunk = &data[..data.len().min(budget(codewords))];
                // The session sends the fewest codewords that hold a frame.
                if codewords > 1 && budget(codewords - 1) >= chunk.len() {
                    continue;
                }
                let frame = core
                    .encode_uncompressed_with_level_and_codewords(chunk, level, codewords)
                    .unwrap();
                let mut samples = vec![0.0f32; 4_800];
                samples.extend(frame);
                samples.extend(std::iter::repeat_n(0.0f32, 48_000));
                // A compressing streaming receiver: the raw frame starts
                // 0x10, so it is delivered as sent, never decompressed.
                let mut rx = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
                let frames = rx.push_samples(&samples);
                assert_eq!(frames.len(), 1, "level {level}, {codewords} codewords");
                assert_eq!(frames[0].speed_level, level);
                assert_eq!(
                    frames[0].payload.as_deref().unwrap(),
                    chunk,
                    "level {level}, {codewords} codewords"
                );
            }
        }
        assert!(core
            .encode_uncompressed_with_level_and_codewords(b"x", 1, 0)
            .is_err());
        assert!(core
            .encode_uncompressed_with_level_and_codewords(b"x", 9, 1)
            .is_err());
    }

    /// COP-300: on incompressible input the uncompressed twin's frame is
    /// the compressed twin's frame: same `Data` header fields, same payload.
    #[test]
    fn cop300_uncompressed_level_twin_header_matches_the_compressed_twin() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        let data = datagram_test_payload();
        let budget =
            coppa_protocol::modem::speed_levels::max_multi_payload_for_level(2, 5).unwrap();
        let data = &data[..data.len().min(budget)];
        assert_eq!(core.encoded_payload_len(data), data.len(), "incompressible");
        let raw = core
            .encode_uncompressed_with_level_and_codewords(data, 2, 5)
            .unwrap();
        let compressed = core
            .encode_bytes_with_level_and_codewords(data, 2, 5)
            .unwrap();
        let (raw_header, raw_payload) = cop300_receive(&core, &raw);
        let (header, payload) = cop300_receive(&core, &compressed);
        assert_eq!(raw_payload, payload);
        assert_eq!(raw_header.frame_type, CoppaFrameType::Data);
        assert_eq!(raw_header.frame_type, header.frame_type);
        assert_eq!(raw_header.speed_level, header.speed_level);
        assert_eq!(raw_header.codewords, header.codewords);
        assert_eq!(raw_header.seq_num, 0);
        assert_eq!(raw_header.seq_num, header.seq_num);
        assert_eq!(raw_header.fec_type, 0);
        assert_eq!(raw_header.fec_type, header.fec_type);
        assert_eq!(raw, compressed, "byte-identical samples");
    }

    /// COP-300: the raw length query is the input length, marker-first
    /// bytes included, and it measures exactly what the twin sends.
    #[test]
    fn cop300_uncompressed_len_measures_what_the_twin_sends() {
        let core = CoppaCore::from_profile(&crate::profiles::HF_STANDARD);
        let data = cop300_compressible();
        assert!(
            core.encoded_payload_len(&data) < data.len(),
            "precondition: the envelope shrinks this input"
        );
        assert_eq!(core.encoded_payload_len_uncompressed(&data), data.len());
        let mut marker_first = data.clone();
        marker_first[0] = COMPRESSION_MARKER;
        assert_eq!(
            core.encoded_payload_len_uncompressed(&marker_first),
            marker_first.len()
        );
        assert_eq!(core.encoded_payload_len_uncompressed(&[]), 0);
        let samples = core
            .encode_uncompressed_with_level_and_codewords(&data, 2, 3)
            .unwrap();
        let (header, payload) = cop300_receive(&core, &samples);
        assert_eq!(
            usize::from(header.payload_len),
            core.encoded_payload_len_uncompressed(&data)
        );
        assert_eq!(payload.len(), core.encoded_payload_len_uncompressed(&data));
        assert_ne!(payload[0], COMPRESSION_MARKER);
    }
}

#[cfg(test)]
mod cop279_narrow_tests {
    use super::*;
    use crate::profiles::{HF_NARROW, HF_STANDARD, VHF_FAST};

    #[test]
    fn narrow_profile_selects_hf_narrow_at_every_level_and_cp_mode() {
        let mut core = CoppaCore::from_profile(&HF_NARROW);
        assert_eq!(core.config().ofdm_band, OfdmBand::HfNarrow);
        for level in 1..=4 {
            core.set_speed_level(level).unwrap();
            for mode in [CpMode::LongCp, CpMode::ShortCp] {
                core.set_cp_profile(mode);
                assert_eq!(core.ofdm_profile(), &CoppaProfile::hf_narrow());
            }
        }
    }

    #[test]
    fn narrow_engine_offers_levels_1_to_4() {
        let mut core = CoppaCore::from_profile(&HF_NARROW);
        assert_eq!(core.available_speed_levels(), vec![1, 2, 3, 4]);
        for level in 5..=9 {
            assert!(matches!(
                core.set_speed_level(level),
                Err(EngineError::SpeedLevelUnavailableOnNarrow { .. })
            ));
        }
    }

    #[test]
    fn reported_bandwidth_is_450_on_narrow_and_occupied_elsewhere() {
        let narrow = CoppaCore::from_profile(&HF_NARROW);
        assert_eq!(
            (
                narrow.reported_bandwidth_hz(),
                narrow.occupied_bandwidth_hz()
            ),
            (450, 500)
        );
        assert_eq!(narrow.occupied_band_edges_hz(), (350.0, 850.0));
        for (profile, expected) in [(&HF_STANDARD, 2400), (&VHF_FAST, 5600)] {
            let core = CoppaCore::from_profile(profile);
            assert_eq!(core.reported_bandwidth_hz(), expected);
            assert_eq!(core.occupied_bandwidth_hz(), expected);
        }
    }

    #[test]
    fn cw_id_tone_is_575_hz_on_narrow() {
        assert_eq!(CoppaCore::from_profile(&HF_NARROW).cw_id_tone_hz(), 575.0);
        assert_eq!(
            CoppaCore::from_profile(&HF_STANDARD).cw_id_tone_hz(),
            1000.0
        );
    }
}
