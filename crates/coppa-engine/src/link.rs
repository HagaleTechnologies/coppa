//! A connected, reliable session over audio samples: coppad's session
//! protocol without the daemon (COP-139).
//!
//! A [`Link`] is one station's end of a point-to-point session. It runs the
//! same frames `coppad` puts on air (ADR-010): the three-way CONNECT
//! handshake, stop-and-wait ARQ with retransmission, keepalives and a
//! graceful DISCONNECT. It is sans-IO: the caller feeds captured audio and
//! takes audio to play through [`Link::process`], and supplies the time as a
//! `now: Instant` on every call. The link never reads a clock, so it runs on
//! `wasm32-unknown-unknown` and under virtual time in tests.
//!
//! # Driving a link
//!
//! Call [`Link::process`] once per audio block, as an audio callback would:
//! pass the samples captured since the last call and a buffer to fill with
//! samples to play. The return value is the number of signal samples at the
//! start of that buffer; key the transmitter while it is non-zero. While the
//! link is transmitting it ignores the captured samples, as a half-duplex
//! radio does.
//!
//! ```no_run
//! use coppa_engine::link::{Link, LinkConfig, LinkError, LinkEvent};
//! use std::time::{Duration, Instant};
//!
//! /// Connect A to B over a lockstep virtual cable and send 5 bytes. `base`
//! /// is any instant: the link only ever compares the times it is given.
//! fn exchange(base: Instant) -> Result<Vec<u8>, LinkError> {
//!     let mut a = Link::new(LinkConfig::new("N0AAA"))?;
//!     let mut b = Link::new(LinkConfig::new("N0BBB"))?;
//!     b.set_listening(true);
//!     a.connect("N0BBB", base)?;
//!
//!     // 960 samples (20 ms at 48 kHz) per tick, each way.
//!     let (mut a_out, mut b_out) = (vec![0.0f32; 960], vec![0.0f32; 960]);
//!     for tick in 0..6_000u64 {
//!         let now = base + Duration::from_millis(20 * tick);
//!         let (a_in, b_in) = (b_out.clone(), a_out.clone());
//!         a.process(now, &a_in, &mut a_out);
//!         b.process(now, &b_in, &mut b_out);
//!         while let Some(event) = a.poll_event() {
//!             if matches!(event, LinkEvent::Connected { .. }) {
//!                 a.send(b"hello")?;
//!             }
//!         }
//!         if b.received_len() == 5 {
//!             break;
//!         }
//!     }
//!     let mut buf = [0u8; 16];
//!     let n = b.recv(&mut buf);
//!     Ok(buf[..n].to_vec())
//! }
//! ```
//!
//! # Compatibility
//!
//! Both ends must use the same OFDM band and compression setting: a receiver
//! with compression off cannot parse a compressed frame. The link is a subset
//! of coppad's session. It follows coppad's restart and idle rules (ADR-015):
//! a listening link answers its connected peer's new call 30 s or more after
//! the session was established, each end keys its own keepalives, and an
//! idle link ends 180 s after it last heard its peer. See
//! `docs/LIMITATIONS.md` for what it still lacks (fade hold, multi-codeword
//! frames).
//!
//! # Busy channel
//!
//! The link feeds every captured block to a spectral-occupancy detector
//! ([`coppa_ml::BusyGate`], the one coppad uses) and reports its reading
//! through [`Link::channel_busy`], whatever the wait setting. With a positive
//! [`LinkConfig::busy_wait`] (or [`Link::set_busy_wait`]), the opening
//! CONNECT_REQ and its retries wait for a clear channel: after a busy reading
//! turns clear, the request keys only once the channel has stayed clear for
//! the turnaround plus 500 ms. A clear channel with no busy reading adds no
//! delay. The bound counts from the dial time; if it ends while the first
//! request is still held, the call ends with [`DisconnectReason::ChannelBusy`]
//! and nothing keyed. Replies inside an exchange (CONNECT_ACK, CONNECT_CFM,
//! ACKs) never wait on the busy reading, and neither does established-session
//! traffic. The wait is off by default; the caller still owns push-to-talk.
//!
//! Established traffic does follow half-duplex timing rules so two stations
//! with data queued both ways do not keep keying over each other (COP-298
//! on a floor-negotiated session, COP-384 on a v1 OFDM-only one). On a v1
//! session the hold window is fixed when the session starts: two
//! single-codeword frame airtimes at the session's level, this station's
//! turnaround, the larger of that turnaround and 1.5 s (for a slower peer),
//! and 1 s (about 5.7 s at level 1 and 4.6 s at level 4 by default). On a
//! floor session it follows the waveform of the peer's last data (COP-389):
//! the floor RTO floor (20 s at the default turnaround) after a floor
//! fragment, and one OFDM response window at the decoded frame's level, one
//! codeword and the larger of this station's turnaround and 1.5 s
//! (`floor_policy::ofdm_peer_data_hold`, about 5.7 s at level 2 by default)
//! after an OFDM data frame. The link passes the decoded level as that
//! function's `ack_level`, because it answers on the waveform it received,
//! so COP-405's ACK term is zero for it.
//!
//! - R1 (both): while the peer's last data frame or floor fragment was
//!   decoded less than the hold window ago, the link keys only replies (and
//!   a finished local drain's DISCONNECT) and pauses its own retransmission
//!   slot. A hold that would outlast a short `session_timeout` (no later
//!   than one turnaround after the hold ends) lets a queued keepalive key.
//! - R2 (both): the station whose callsign sorts after its peer's waits an
//!   extra time past every data RTO, fragment-exchange deadline and give-up
//!   check: `8 s + 2 × turnaround + 1 s` (10 s by default) on a floor
//!   session, the v1 hold window on a v1 one. The first send is not delayed.
//! - R3 (floor only): no keepalive keys while a segment is in flight or the
//!   backlog holds data, unless the next data retry could come after the
//!   session timeout. A v1 session keeps its keepalive schedule outside the
//!   R1 hold.
//! - R4 (both, COP-385): when peer data decodes on OFDM while own data
//!   waits, the link keys one own data frame in the reply slot instead of
//!   its ACK, keys nothing until a peer frame decodes or the reply deadline
//!   passes, then keys the ACK and holds again under R1 from that moment.
//!   The retransmission slot stays paused until then, and a due retry is
<<<<<<< HEAD
//!   charged only in the slot that keys it as the turn. If that retry
//!   would select the floor, the ACK keys instead and the retry waits for
//!   the R1 hold to end.
=======
//!   charged only in the slot that keys it as the turn.
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
//!   It is the one exception to R1's hold on own data, and it takes no turn
//!   after floor-carried peer data, while its own floor controller is on
//!   the floor, or during a fragment exchange.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

pub use coppa_protocol::floor_controller::LinkPhyMode;
use coppa_protocol::floor_controller::{self as floor_policy, FloorController};

use coppa_protocol::arq::{self, ArqConfig, ArqRx, ArqTx};
use coppa_protocol::floor_fragments::{self, Identity, Receive};
use coppa_protocol::mac::{Callsign, MacFrameType, MacPdu};
use coppa_protocol::session::{self, LinkCapabilities, Session};
use coppa_protocol::transport::{TransportPdu, TransportType, TRANSPORT_HEADER_SIZE};
use coppa_protocol::ProtocolError;

use coppa_ml::{BusyGate, SessionRateControl};

use crate::config::EngineConfig;
use crate::engine::CoppaCore;
use crate::error::EngineError;

#[cfg(test)]
mod tests;

/// coppad's session ARQ window (`SESSION_ARQ_WINDOW`): stop-and-wait.
const SESSION_ARQ_WINDOW: u8 = 1;

/// COP-307: recommendations per one-step raise of the session rate
/// controller, coppad's `RATE_LOOP_RAISE_DWELL`.
const SESSION_RATE_RAISE_DWELL: u8 = 1;

/// Default half-duplex turnaround: the wait after the last decoded frame
/// before this station keys up.
const DEFAULT_TURNAROUND: Duration = Duration::from_millis(500);

/// Added to the turnaround to give the clear time a held call waits for after
/// the channel's last busy reading (COP-309): 1 s at the default turnaround.
const BUSY_CLEAR_MARGIN: Duration = Duration::from_millis(500);

/// How long after establishment a CONNECT_REQ from the session's own peer
/// counts as that station restarting, not a late copy of the request that
/// opened the session. coppad's `SESSION_RESTART_GUARD` (COP-271, ADR-015
/// decision 2): the handshake timeout.
const RESTART_GUARD: Duration = Duration::from_secs(session::HANDSHAKE_TIMEOUT_SECS);

/// An idle connected link ends after this long with no frame heard from its
/// peer. coppad's `SESSION_FALLBACK_NO_EVIDENCE` (COP-271, ADR-015).
const IDLE_NO_PEER: Duration = Duration::from_secs(180);

/// The least time after the peer's last data frame before the idle rule may
/// end the link, so a peer still inside its retransmit budget and fade hold
/// is not dropped. coppad's `SESSION_PEER_HOLD_BOUND` (195 s + 180 s).
const PEER_DATA_HOLD: Duration = Duration::from_secs(195 + 180);

/// Settings for one [`Link`]. `LinkConfig::new(callsign)` fills coppad's defaults.
#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// Enable negotiated low-rate floor discovery and fallback. Default true.
    pub robust_floor: bool,
    /// Engine (modem) settings. Both ends must agree on the band and on
    /// compression. Default: [`EngineConfig::default()`].
    pub engine: EngineConfig,
    /// This station's callsign, 1-8 of `A-Z 0-9 / -` (validated by
    /// [`Link::new`]).
    pub callsign: String,
    /// Wait after the last decoded frame before keying up. Default 500 ms.
    pub turnaround: Duration,
    /// Retransmissions of one data frame before the link gives up.
    /// Default [`arq::DEFAULT_MAX_RETRANSMIT`] (5).
    pub max_retransmit: u8,
    /// Retransmit timeout before the first round-trip sample, and the
    /// minimum CONNECT_REQ retry interval. Handshake retries also wait for
    /// request/response airtime and two turnarounds. Default
    /// [`arq::DEFAULT_RTO_SECS`] (5 s).
    pub initial_rto: Duration,
    /// CONNECT_REQ retries before the handshake fails.
    /// Default [`session::MAX_CONNECT_RETRIES`] (3).
    pub connect_retries: u8,
    /// Time with nothing keyed by this link, and no data, ACK or handshake frame
    /// heard from the peer, before it keys a keepalive. A keepalive heard from the
    /// peer does not reset it, so both ends of an idle link key their own (as
    /// coppad since COP-271). Keep it at 60 s or less: an idle link ends after
    /// 180 s with nothing heard from the peer. A floor-negotiated session raises
    /// it to at least 60 s and caps it at a third of `session_timeout` (40 s at
    /// the defaults), and keys none while a segment is in flight or the
    /// backlog holds data, unless the next data retry could come after
    /// `session_timeout` (COP-298 rule R3, floor sessions only). On both
    /// floor and v1 sessions a queued keepalive also waits out the peer-data
    /// hold (rule R1) unless the session would otherwise time out within a
    /// turnaround of the hold's end. Default
    /// [`session::DEFAULT_KEEPALIVE_SECS`] (30 s).
    pub keepalive_interval: Duration,
    /// Time on an established link with nothing keyed or heard before it ends
    /// with [`DisconnectReason::Timeout`]. The link's own keepalives refresh it,
    /// so it ends an idle link only when keepalives are slower than it. A silent
    /// peer is caught by the fixed 180 s idle rule instead. It also caps a floor
    /// session's keepalive interval at a third of its value.
    /// Default [`session::DEFAULT_SESSION_TIMEOUT_SECS`] (120 s).
    pub session_timeout: Duration,
    /// How long an outbound call may wait for a clear channel (COP-309).
    /// [`Duration::ZERO`] (the default) keys the CONNECT_REQ as soon as the
    /// turnaround allows. A positive bound holds the opening CONNECT_REQ and
    /// its retries while [`Link::channel_busy`] reads busy, and until the
    /// channel has then stayed clear for `turnaround` + 500 ms. It counts from
    /// the [`Link::connect`] call; if it ends while the first request is still
    /// held, the call ends with [`DisconnectReason::ChannelBusy`].
    pub busy_wait: Duration,
    /// COP-307: change the OFDM data speed level with the channel during a
    /// connected session. Default `false`, as coppad's
    /// `session.adaptive_speed_level`.
    ///
    /// Each session starts at `engine.speed_level`. With this on, the link
    /// follows the recommendation its peer carries on session ACKs (SPEC
    /// §18.3): a lower recommendation drops the level at once, a higher one
    /// raises it one step per ACK, and an unanswered OFDM window drops it one
    /// step. It changes nothing until the first recommendation arrives, so a
    /// peer that sends bare ACKs leaves the level fixed. The level stays
    /// within the OFDM profile the session started on. The robust floor and
    /// its level-1 recovery probe ([`Self::robust_floor`]) take precedence.
    /// With it off, ordinary OFDM data stays at `engine.speed_level`.
    ///
    /// Either way the link's own session ACKs to OFDM data carry the
    /// decoded frame's recommendation, so an adaptive peer can adapt.
    /// [`Link::tx_speed_level`] reads the level in use.
    pub adaptive_speed_level: bool,
}

impl LinkConfig {
    /// A config for `callsign` with coppad's defaults and
    /// [`EngineConfig::default()`] (level 1, compression off).
    pub fn new(callsign: impl Into<String>) -> Self {
        Self {
            robust_floor: true,
            engine: EngineConfig::default(),
            callsign: callsign.into(),
            turnaround: DEFAULT_TURNAROUND,
            max_retransmit: arq::DEFAULT_MAX_RETRANSMIT,
            initial_rto: Duration::from_secs_f64(arq::DEFAULT_RTO_SECS),
            connect_retries: session::MAX_CONNECT_RETRIES,
            keepalive_interval: Duration::from_secs(session::DEFAULT_KEEPALIVE_SECS),
            session_timeout: Duration::from_secs(session::DEFAULT_SESSION_TIMEOUT_SECS),
            busy_wait: Duration::ZERO,
            adaptive_speed_level: false,
        }
    }
}

/// Where a [`Link`] is in its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkState {
    /// No session.
    Idle,
    /// A handshake is in progress, as caller or as answerer.
    Connecting,
    /// The session is established; [`Link::send`] is accepted.
    Connected,
    /// [`Link::disconnect`] was called; queued data is still being sent.
    Disconnecting,
}

impl fmt::Display for LinkState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LinkState::Idle => "IDLE",
            LinkState::Connecting => "CONNECTING",
            LinkState::Connected => "CONNECTED",
            LinkState::Disconnecting => "DISCONNECTING",
        })
    }
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisconnectReason {
    /// This station called [`Link::disconnect`].
    Local,
    /// The peer sent DISCONNECT, or called again after restarting: a listening
    /// link answers its connected peer's CONNECT_REQ 30 s or more after the
    /// session was established, and ends the old session first.
    Remote,
    /// Nothing was heard from the peer: for 180 s on an idle connected link
    /// (at least 375 s after the peer's last data frame), or for the handshake
    /// or session timeout.
    Timeout,
    /// A data frame went unacknowledged after every retransmission.
    RetriesExhausted,
    /// The handshake did not complete (no answer to any CONNECT_REQ, or an
    /// invalid CONNECT_CFM).
    HandshakeFailed,
    /// The channel stayed busy until [`LinkConfig::busy_wait`] ran out, so the
    /// first CONNECT_REQ was never keyed (COP-309).
    ChannelBusy,
}

/// Something the caller should know about, from [`Link::poll_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkEvent {
    /// The session with `remote` is established.
    Connected {
        /// The peer's callsign.
        remote: String,
    },
    /// The session with `remote` ended. When this end sends a DISCONNECT
    /// frame, the event comes only after `process` has returned that frame's
    /// last sample, so a caller may stop processing as soon as it sees it.
    Disconnected {
        /// The peer's callsign.
        remote: String,
        /// Why it ended.
        reason: DisconnectReason,
    },
}

/// The signal of one decoded OFDM frame, from [`LinkStats::last_frame`]
/// (COP-308).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct FrameSignal {
    /// Per-carrier SNR estimate of the frame, in dB.
    pub snr_db: f32,
    /// Carrier frequency offset the receiver measured for the frame, in Hz.
    pub cfo_hz: f32,
    /// Speed level (1-9) the sending station encoded the frame at.
    pub speed_level: u8,
}

/// A link's signal report, from [`Link::stats`] (COP-308).
///
/// Unrelated to coppad's WebSocket `status.link` object
/// (`coppa_host::websocket::LinkStats`), which describes a daemon session.
///
/// `last_frame` comes from OFDM frames only: a frame on the robust floor
/// waveform carries no SNR or offset, so it leaves `last_frame` at the last
/// OFDM frame. `frames_failed` misses frames whose header never decoded,
/// every floor-waveform decode failure, and failures heard while no session
/// is open. Handshake re-sends (CONNECT_REQ
/// retries, a repeated CONNECT_CFM) are not counted in
/// `frames_retransmitted`, because they carry no session data.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub struct LinkStats {
    /// The last OFDM frame this link decoded, from any station. `None` until
    /// the link decodes its first frame. Never cleared.
    pub last_frame: Option<FrameSignal>,
    /// Frames keyed again because their data was not acknowledged, since the
    /// current or last session started.
    pub frames_retransmitted: u64,
    /// Frames whose header decoded but whose payload did not, plus frames
    /// whose payload failed to decompress, heard while the current or last
    /// session was open.
    pub frames_failed: u64,
}

/// Errors from [`Link`]'s methods.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LinkError {
    /// The library Link does not implement narrow session timing.
    #[error("HF_NARROW sessions are not supported by the library Link; run them through coppad (COP-279)")]
    NarrowProfileUnsupported,
    /// A callsign failed validation.
    #[error("invalid callsign \"{callsign}\": {source}")]
    InvalidCallsign {
        /// The rejected text.
        callsign: String,
        /// Why it was rejected.
        source: ProtocolError,
    },
    /// The call needs an idle link.
    #[error("link is not idle (state {state})")]
    NotIdle {
        /// The link's state at the call.
        state: LinkState,
    },
    /// The call needs a connected link.
    #[error("link is not connected (state {state})")]
    NotConnected {
        /// The link's state at the call.
        state: LinkState,
    },
    /// A protocol-layer error.
    #[error("{0}")]
    Protocol(#[from] ProtocolError),
    /// An engine error.
    #[error("{0}")]
    Engine(#[from] EngineError),
}

/// The internal session phase; [`LinkState`] is its public view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// Initiator: CONNECT_REQ sent (or queued), waiting for CONNECT_ACK.
    Calling,
    /// Responder: CONNECT_ACK sent, waiting for CONNECT_CFM.
    Accepting,
    Connected,
    /// `disconnect` called; draining the backlog before DISCONNECT.
    Draining,
    /// The session is over and its DISCONNECT frame is queued or still
    /// being played; `closing` holds the `Disconnected` event until the
    /// last sample has been returned by `process`.
    Closing,
}

/// What a queued frame is, for the bookkeeping done when it is keyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Req,
    Ack,
    Data,
    Control,
    /// A floor fragment of the in-flight segment this link sends (COP-222).
    Fragment,
    /// This link's progress reply to a peer's floor fragment.
    FragmentAck,
    /// The initiator's CONNECT_CFM, first copy or replay (COP-272).
    Cfm,
}

#[derive(Debug)]
struct QueuedFrame {
    kind: FrameKind,
    bytes: Vec<u8>,
    mode: Option<LinkPhyMode>,
    /// COP-307: the OFDM level a data frame with no fixed `mode` keys at
    /// when the floor controller picks ordinary OFDM. `None` keys at the
    /// configured level.
    level: Option<u8>,
    /// Carries session data this link already keyed once; `key` counts it in
    /// [`LinkStats::frames_retransmitted`].
    retransmit: bool,
}

/// Reliable-delivery state of an established session.
#[derive(Debug)]
struct Arq {
    tx: ArqTx,
    rx: ArqRx,
    /// The rule R1 peer-data hold window for this session, fixed when the
    /// session starts: [`floor_policy::floor_rto_floor`] on a
    /// floor-negotiated session, [`ofdm_hold_window`] on a v1 one. The v1
    /// rule R2 yield is the same duration. COP-389: on a floor-negotiated
    /// session this is the window for floor-carried peer data only; see
    /// [`Link::peer_data_window`].
    hold_window: Duration,
    /// COP-307: the v1 hold window at the slowest level of the session's
    /// ladder, used instead of `hold_window` on a v1 session once the rate
    /// controller is engaged or the peer has sent data below the starting
    /// level, so a downshift on either side cannot outlast the start-level
    /// bound. Equal to `hold_window` on floor-negotiated sessions.
    engaged_hold_window: Duration,
    /// COP-307: the peer sent OFDM data below this station's starting level
    /// in this session (an adaptive peer stepped down on this link's advice).
    peer_below_start: bool,
    /// COP-307: the session's speed-level controller, when
    /// [`LinkConfig::adaptive_speed_level`] is on.
    rate: Option<SessionRateControl>,
    /// COP-307: the OFDM level the in-flight segment was given when it was
    /// cut (its first-send level). Retries never climb above it.
    sent_level: Option<u8>,
    /// COP-307: whether the last keyed attempt of the in-flight segment was
    /// ordinary OFDM data (not the floor and not a recovery probe). Taken by
    /// the next timeout, so one attempt steps the controller at most once.
    ordinary_attempt: bool,
    /// COP-307: the level of the last OFDM data frame keyed in this session,
    /// the value [`Link::tx_speed_level`] reports.
    tx_level: Option<u8>,
}

/// COP-384: the v1 (OFDM-only) session's rule R1 hold window and rule R2
/// yield: `arq::rto_floor(1, level, level, turnaround, profile)` (one
/// single-codeword frame, both direction switches at this station's
/// turnaround and the answering frame; every frame at one level and profile
/// has the same airtime), plus whatever a peer turnaround of up to
/// [`V1_PEER_TURNAROUND`] adds over this station's, plus a 1 s margin. About
/// 5.73 s at level 1 and 4.58 s at level 4 with the default 500 ms
/// turnaround. It covers the peer's data/ACK cycle for the hold and a
/// CONNECT_CFM replay plus data burst for the yield. The link cannot learn
/// the peer's turnaround, and with this station's alone a 1.5 s peer
/// against a 250 ms local turnaround let the hold end before the peer's
/// next data frame.
fn ofdm_hold_window(
    level: u8,
    turnaround: Duration,
    profile: &coppa_codec::ofdm::CoppaProfile,
) -> Duration {
    arq::rto_floor(1, level, level, turnaround, profile)
        + V1_PEER_TURNAROUND.saturating_sub(turnaround)
        + Duration::from_secs(1)
}

/// The slowest peer turnaround [`ofdm_hold_window`] allows for (the top of
/// the turnaround range the COP-298 sweep tested).
const V1_PEER_TURNAROUND: Duration = Duration::from_millis(1500);

/// One station's end of a connected, reliable session over audio samples.
/// See the [module docs](self).
#[derive(Debug)]
pub struct Link {
    config: LinkConfig,
    floor: FloorController,
    tx_mode: Option<LinkPhyMode>,
    rx_mode: Option<LinkPhyMode>,
    core: CoppaCore,
    local: Callsign,
    listening: bool,
    phase: Phase,
    session: Option<Session>,
    arq: Option<Arq>,
    /// Bytes from `send` not yet cut into a data frame.
    backlog: VecDeque<u8>,
    /// Delivered bytes not yet read by `recv`.
    received: VecDeque<u8>,
    events: VecDeque<LinkEvent>,
    /// The `Disconnected` event held back while in [`Phase::Closing`].
    closing: Option<LinkEvent>,
    /// Frames waiting for the channel, in key order.
    queue: VecDeque<QueuedFrame>,
    /// Samples of the frame being transmitted; `tx_pos` is the next one.
    tx_samples: Vec<f32>,
    tx_pos: usize,
    /// The CONNECT_REQ bytes, kept for retries.
    req_frame: Option<Vec<u8>>,
    /// CONNECT_REQs keyed in this handshake.
    req_attempts: u8,
    /// When the latest CONNECT_REQ was keyed; `None` while one is queued.
    req_keyed_at: Option<Instant>,
    /// Initiator: nothing heard from the answerer since its CONNECT_ACK (no
    /// data, ACK, keepalive or fragment), so the CONNECT_CFM may have been
    /// lost and is replayed.
    awaiting_first_ack: bool,
    /// Initiator: when the latest CONNECT_CFM copy was keyed.
    cfm_keyed_at: Option<Instant>,
    /// Initiator: timed CONNECT_CFM replays keyed in this session.
    cfm_replays: u8,
    /// When this session was established; never refreshed. The restart
    /// guard counts from it.
    established_at: Option<Instant>,
    /// When the last frame from the session's peer was decoded (any type,
    /// keepalives included). The idle rule counts from it.
    last_peer_frame: Option<Instant>,
    /// When the peer's last data frame or floor fragment was decoded.
    last_peer_data: Option<Instant>,
    /// COP-389: the waveform that carried the peer data `last_peer_data`
    /// stamped (`None` when unknown). It sizes the R1 window on a
    /// floor-negotiated session; see [`Link::peer_data_window`].
    last_peer_data_mode: Option<LinkPhyMode>,
    /// COP-385 R4: OFDM peer data was decoded while own data waited; the
    /// next reply slot keys one own data frame instead of the ACK.
    turn_due: bool,
    /// COP-385 R4: while set, nothing keys until a frame from the peer is
    /// decoded or this deadline passes; then the deferred ACK keys.
    turn_reply_deadline: Option<Instant>,
    /// COP-385 R4: when the last turn was released; R1 counts from the
    /// later of this and `last_peer_data`.
    turn_released_at: Option<Instant>,
    /// COP-385 R4: turn frames keyed this session (tests read it).
    turns: u32,
    /// When the in-flight data frame was last keyed.
    data_keyed_at: Option<Instant>,
    /// When the last frame was decoded (any station's).
    last_decode: Option<Instant>,
    /// The floor fragment exchange carrying the in-flight segment, if any.
    fragment_tx: Option<floor_fragments::Tx>,
    /// Reassembly of the peer's floor fragments.
    fragment_rx: floor_fragments::Rx,
    /// The last delivered segment's transport PDU, so a fragment of it from
    /// a peer that missed our ACK gets the ordinary ACK again.
    last_delivered_fragment: Option<(Identity, Vec<u8>)>,
    frames_tx: u64,
    frames_rx: u64,
    /// The signal report [`Self::stats`] returns.
    stats: LinkStats,
    /// Occupancy detector fed every captured block; kept across sessions.
    busy_gate: BusyGate,
    /// When the detector last reported busy-to-clear; `None` before any busy
    /// report and while it reads busy.
    busy_cleared_at: Option<Instant>,
    /// The current call's dial time and positive busy-wait bound, snapshot at
    /// [`Link::connect`]; `None` when the call does not wait.
    dial_wait: Option<(Instant, Duration)>,
}

impl Link {
    /// Build a link for `config`. It starts idle and not listening.
    ///
    /// Returns [`LinkError::InvalidCallsign`] for a callsign longer than 8
    /// characters or outside `A-Z 0-9 / -`, and
    /// [`LinkError::Engine`] for an engine config whose speed level is not
    /// available on its band.
    pub fn new(config: LinkConfig) -> Result<Link, LinkError> {
        if config.engine.ofdm_band == crate::OfdmBand::HfNarrow {
            return Err(LinkError::NarrowProfileUnsupported);
        }
        let local = parse_callsign(&config.callsign)?;
        let core = CoppaCore::with_config(config.engine.clone());
        // Validate the level against the band the same way `set_speed_level` does.
        let level = config.engine.speed_level;
        core.check_level(
            level,
            CoppaCore::resolves_to_vhf(level, config.engine.ofdm_band),
        )?;
        let busy_gate = BusyGate::new(config.engine.sample_rate as f32);
        Ok(Link {
            config,
            floor: FloorController::default(),
            tx_mode: None,
            rx_mode: None,
            core,
            local,
            listening: false,
            phase: Phase::Idle,
            session: None,
            arq: None,
            backlog: VecDeque::new(),
            received: VecDeque::new(),
            events: VecDeque::new(),
            closing: None,
            queue: VecDeque::new(),
            tx_samples: Vec::new(),
            tx_pos: 0,
            req_frame: None,
            req_attempts: 0,
            req_keyed_at: None,
            awaiting_first_ack: false,
            cfm_keyed_at: None,
            cfm_replays: 0,
            established_at: None,
            last_peer_frame: None,
            last_peer_data: None,
            last_peer_data_mode: None,
            turn_due: false,
            turn_reply_deadline: None,
            turn_released_at: None,
            turns: 0,
            data_keyed_at: None,
            last_decode: None,
            fragment_tx: None,
            fragment_rx: floor_fragments::Rx::default(),
            last_delivered_fragment: None,
            frames_tx: 0,
            frames_rx: 0,
            stats: LinkStats::default(),
            busy_gate,
            busy_cleared_at: None,
            dial_wait: None,
        })
    }

    /// Accept (`true`) or refuse (`false`) incoming CONNECT_REQs while idle, and
    /// a CONNECT_REQ from the connected peer 30 s or more after the session was
    /// established (the peer restarted). That one ends the old session with
    /// [`DisconnectReason::Remote`] and is answered as a new call.
    pub fn set_listening(&mut self, on: bool) {
        self.listening = on;
    }

    /// Whether the link accepts incoming CONNECT_REQs while idle.
    pub fn is_listening(&self) -> bool {
        self.listening
    }

    /// Start a session with `remote`. The CONNECT_REQ goes out on the next
    /// [`Self::process`] call that may key up: after the turnaround and, with
    /// a positive [`LinkConfig::busy_wait`], once the channel is clear (see
    /// the module docs' busy-channel section). Needs an idle link.
    pub fn connect(&mut self, remote: &str, now: Instant) -> Result<(), LinkError> {
        if self.phase != Phase::Idle {
            return Err(LinkError::NotIdle {
                state: self.state(),
            });
        }
        let remote = parse_callsign(remote)?;
        let mut session = self.new_session(remote, 0, now);
        let req = session.initiate(now)?.to_bytes();
        self.restart_session_counters();
        self.reset_session_state();
        self.session = Some(session);
        self.phase = Phase::Calling;
        self.dial_wait = (!self.config.busy_wait.is_zero()).then_some((now, self.config.busy_wait));
        self.req_frame = Some(req.clone());
        self.queue.push_back(QueuedFrame {
            level: None,
            kind: FrameKind::Req,
            mode: None,
            bytes: req,
            retransmit: false,
        });
        Ok(())
    }

    /// Queue `data` for reliable delivery. Needs a connected link. An empty
    /// `data` is accepted and sends nothing.
    pub fn send(&mut self, data: &[u8]) -> Result<(), LinkError> {
        if self.phase != Phase::Connected {
            return Err(LinkError::NotConnected {
                state: self.state(),
            });
        }
        self.backlog.extend(data.iter().copied());
        Ok(())
    }

    /// End the session. A connected link first sends every queued byte, then
    /// DISCONNECT, then reports [`DisconnectReason::Local`] once
    /// [`Self::process`] has returned the DISCONNECT frame's last sample. A
    /// link still in its handshake stops at once. Calling it while already
    /// disconnecting does nothing. Returns [`LinkError::NotConnected`] on an idle link.
    pub fn disconnect(&mut self, now: Instant) -> Result<(), LinkError> {
        match self.phase {
            Phase::Idle => Err(LinkError::NotConnected {
                state: self.state(),
            }),
            Phase::Calling | Phase::Accepting => {
                self.end_session(DisconnectReason::Local, now, false);
                Ok(())
            }
            Phase::Connected => {
                self.phase = Phase::Draining;
                if let Some(s) = self.session.as_mut() {
                    s.touch(now);
                }
                Ok(())
            }
            Phase::Draining | Phase::Closing => Ok(()),
        }
    }

    /// Run the link for one audio block: decode `rx` (48 kHz mono samples
    /// captured since the last call, any count), run the timers, and write
    /// the samples to play into `tx`.
    ///
    /// The signal is written at the start of `tx` and the rest is zeroed; the
    /// return value is the signal length. Key the transmitter while it is
    /// non-zero. `rx` is ignored while the link has samples left to send.
    /// `now` must not go backwards between calls.
    pub fn process(&mut self, now: Instant, rx: &[f32], tx: &mut [f32]) -> usize {
        if !self.is_transmitting() {
            self.observe_channel(now, rx);
            self.receive(now, rx);
            self.run_timers(now);
            self.key_up(now);
        }
        let pending = &self.tx_samples[self.tx_pos..];
        let n = pending.len().min(tx.len());
        tx[..n].copy_from_slice(&pending[..n]);
        tx[n..].fill(0.0);
        self.tx_pos += n;
        if self.tx_pos >= self.tx_samples.len() {
            self.tx_samples.clear();
            self.tx_pos = 0;
        }
        // Report the end only after the DISCONNECT has fully left `tx`, so a
        // caller that stops on `Disconnected` cannot truncate it.
        if self.phase == Phase::Closing && !self.is_transmitting() && self.queue.is_empty() {
            self.phase = Phase::Idle;
            self.events.extend(self.closing.take());
        }
        n
    }

    /// Copy up to `buf.len()` delivered bytes into `buf`, in order, and
    /// return how many were copied.
    pub fn recv(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.received.len());
        for (slot, byte) in buf.iter_mut().zip(self.received.drain(..n)) {
            *slot = byte;
        }
        n
    }

    /// Delivered bytes waiting for [`Self::recv`].
    pub fn received_len(&self) -> usize {
        self.received.len()
    }

    /// The oldest event not yet returned, if any.
    pub fn poll_event(&mut self) -> Option<LinkEvent> {
        self.events.pop_front()
    }

    /// The link's state.
    pub fn state(&self) -> LinkState {
        match self.phase {
            Phase::Idle => LinkState::Idle,
            Phase::Calling | Phase::Accepting => LinkState::Connecting,
            Phase::Connected => LinkState::Connected,
            Phase::Draining | Phase::Closing => LinkState::Disconnecting,
        }
    }

    /// Last transmitted and validated received physical modes. Cleared at disconnect.
    pub fn phy_mode(&self) -> (Option<LinkPhyMode>, Option<LinkPhyMode>) {
        (self.tx_mode, self.rx_mode)
    }

    /// COP-300: the session's negotiated `compression` capability (flags
    /// bit 0, the AND of both sides). False with no session or before the
    /// negotiated value exists, so the Link then sends raw. Read per call,
    /// so the key-up `reconfigure` cannot change a session's choice.
    fn session_compress(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.negotiated.as_ref())
            .is_some_and(|caps| caps.compression)
    }

    fn floor_negotiated(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.negotiated.as_ref())
            .is_some_and(|caps| caps.robust_floor)
    }

    /// Whether the session negotiated both the floor (bit 6) and floor
    /// fragments (bit 7).
    fn fragments_negotiated(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.negotiated.as_ref())
            .is_some_and(|caps| caps.robust_floor && caps.floor_fragments)
    }

    /// The session's rule R1 hold window (also the v1 rule R2 yield): see
    /// [`Arq::hold_window`]. Zero without an established session.
    fn hold_window(&self) -> Duration {
        self.arq.as_ref().map_or(Duration::ZERO, |a| {
            if a.peer_below_start || a.rate.as_ref().is_some_and(SessionRateControl::is_engaged) {
                a.engaged_hold_window
            } else {
                a.hold_window
            }
        })
    }

    /// COP-389 (SPEC §23): the rule R1 window the peer's last data starts.
    /// On a v1 session it is the session's [`ofdm_hold_window`]. On a
    /// floor-negotiated session it follows the waveform that carried that
    /// data: one [`floor_policy::ofdm_peer_data_hold`] at the decoded
    /// frame's level for an OFDM data frame (about 5.7 s at level 2 with the
    /// default turnaround), and the floor RTO floor (20 s) for a floor
    /// fragment or an unknown waveform. The OFDM window is sized for one
    /// codeword: the link advertises no `multi_frame_ack`, the bit
    /// negotiates as an AND, and a peer sends multi-codeword frames only
    /// when it is negotiated, so every data frame a session peer sends this
    /// link is one codeword long. COP-405: the decoded level is also the
    /// `ack_level`, because the link answers on the waveform it received
    /// (the received-mode rule in `receive`), so the ACK is as long as
    /// the decoded frame and adds nothing to the window.
    fn peer_data_window(&self) -> Duration {
        match self.last_peer_data_mode {
            Some(LinkPhyMode::Ofdm { level }) if self.floor_negotiated() => {
                let profile = CoppaCore::select_ofdm_profile(
                    level,
                    self.core.cp_mode(),
                    self.core.config().ofdm_band,
                );
                floor_policy::ofdm_peer_data_hold(level, 1, level, self.config.turnaround, &profile)
            }
            _ => self.hold_window(),
        }
    }

    /// COP-298 rule R1 (COP-384 on v1, COP-389 on OFDM): on an established
    /// session, the peer's stop-and-wait direction owns the channel while
    /// its last data frame or floor fragment was decoded less than
    /// [`Self::peer_data_window`] ago: one floor RTO floor
    /// (`floor_rto_floor`, 20 s at the default turnaround) after floor peer
    /// data and one OFDM response window after OFDM peer data on a
    /// floor-negotiated session, and [`ofdm_hold_window`] (about 5.7 s at
    /// level 1, 4.6 s at level 4) on a v1 one. The link then keys only
    /// replies and pauses its own retransmission slot, so two stations with
    /// data queued serialize their directions instead of keying over each
    /// other on the half-duplex channel. COP-385: the hold counts from the
    /// later of the peer's last data and the release of the last R4 turn
    /// ([`Self::hold_start`]).
    fn peer_data_hold(&self, now: Instant) -> bool {
        matches!(self.phase, Phase::Connected | Phase::Draining)
            && self
                .hold_start()
                .is_some_and(|t| now.saturating_duration_since(t) < self.peer_data_window())
    }

    /// COP-385 R4: where the R1 hold counts from, the later of the peer's
    /// last data and the release of the last turn. `last_peer_data` itself
    /// is left alone because the idle rule reads it.
    fn hold_start(&self) -> Option<Instant> {
        match (self.last_peer_data, self.turn_released_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// COP-385 R4: whether own data waits for the channel. The link can cut
    /// a new segment (nothing in flight, bytes in the backlog), or its
    /// in-flight segment's retry, including any R2 yield, is already due. A
    /// segment in flight whose retry is not yet due does not count, and
    /// neither does a fragment exchange.
    fn own_data_waits(&self, now: Instant) -> bool {
        let Some(arq) = self.arq.as_ref() else {
            return false;
        };
        if self.fragment_tx.is_some() {
            return false;
        }
        if arq.tx.in_flight() == 0 {
            return !self.backlog.is_empty();
        }
        let due = arq.tx.rto() + self.yield_hold();
        self.data_keyed_at
            .is_some_and(|t| now.saturating_duration_since(t) >= due)
    }

    /// Stamp a decoded peer data frame or floor fragment carried on `mode`
    /// (R1), and arm an R4 turn when it came on OFDM while own data waits.
    fn note_peer_data(&mut self, now: Instant, mode: Option<LinkPhyMode>) {
        self.last_peer_data = Some(now);
        self.last_peer_data_mode = mode;
        self.turn_due = matches!(mode, Some(LinkPhyMode::Ofdm { .. })) && self.own_data_waits(now);
    }

    /// COP-385 R4: any frame decoded from the peer answers an outstanding
    /// turn frame, so the deferred reply may key and R1 counts from here.
    fn on_peer_frame(&mut self, now: Instant) {
        if self.turn_reply_deadline.take().is_some() {
            self.turn_released_at = Some(now);
        }
    }

    /// COP-385 R4: whether a turn frame still waits for its answer. A reply
    /// deadline that has passed releases the turn here, and R1 counts from
    /// the release.
    fn turn_reply_pending(&mut self, now: Instant) -> bool {
        match self.turn_reply_deadline {
            Some(deadline) if now < deadline => true,
            Some(_) => {
                self.turn_reply_deadline = None;
                self.turn_released_at = Some(now);
                false
            }
            None => false,
        }
    }

    /// COP-385 R4: key one own data frame (a queued retry, else a new
    /// segment) in the reply slot and arm the reply deadline. Returns
    /// whether a frame keyed; the caller keys its reply otherwise.
    fn take_turn(&mut self, now: Instant) -> bool {
        if self.floor.floor_active() || self.fragment_tx.is_some() {
            return false;
        }
        let before = self.frames_tx;
        if !self.queue.iter().any(|f| f.kind == FrameKind::Data)
            && self.arq.as_ref().is_some_and(|a| a.tx.in_flight() > 0)
        {
<<<<<<< HEAD
            // R1 keeps `run_retransmits` paused. A floor-bound retry cannot
            // take this short OFDM turn; leave its attempt and RTO untouched
            // and let the queued ACK key instead.
            self.fire_retransmits(now, false);
=======
            // R1 keeps `run_retransmits` paused, so the due retry is charged
            // here, where it keys at once. If its timeout hands the level to
            // the floor, the retry still keys there, as it would unheld.
            self.fire_retransmits(now);
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
        }
        if let Some(idx) = self.queue.iter().position(|f| f.kind == FrameKind::Data) {
            if let Some(frame) = self.queue.remove(idx) {
                self.key(frame, now);
            }
        } else if self.arq.as_ref().is_some_and(|a| a.tx.in_flight() == 0)
            && !self.backlog.is_empty()
        {
            self.key_new_chunk(now);
        }
        if self.frames_tx == before {
            return false;
        }
        // The slowest answer a peer may send is an ACK at level 1 (a coppad
        // answering on its floor level), so wait for that before keying the
        // deferred reply over it.
        let window = match self.tx_mode {
            Some(LinkPhyMode::Ofdm { level }) => {
                let profile = CoppaCore::select_ofdm_profile(
                    level,
                    self.core.cp_mode(),
                    self.core.config().ofdm_band,
                );
                floor_policy::ofdm_peer_data_hold(level, 1, 1, self.config.turnaround, &profile)
            }
            _ => floor_policy::floor_rto_floor(self.config.turnaround),
        };
        self.turn_reply_deadline = Some(now + window);
        self.turns += 1;
        true
    }

    /// Whether the R1 hold would outlast the session: with nothing more
    /// keyed, the session reaches `session_timeout` no later than one
    /// turnaround after the hold ends (once the hold lapses, a held frame
    /// still waits out the turnaround after the last decode). The peer data
    /// that starts the hold also refreshes the session, so during the hold
    /// only a `session_timeout` no longer than the hold window plus one
    /// turnaround (20.5 s at the floor defaults) can make this true.
    fn hold_outlasts_session(&self, now: Instant) -> bool {
        let (Some(heard), Some(s)) = (self.hold_start(), self.session.as_ref()) else {
            return false;
        };
        let hold_left = self
            .peer_data_window()
            .saturating_sub(now.saturating_duration_since(heard));
        let session_left = s
            .session_timeout
            .saturating_sub(now.saturating_duration_since(s.last_activity));
        session_left <= hold_left.saturating_add(self.config.turnaround)
    }

    /// COP-298 rule R2 (COP-384 on v1): the extra wait the station whose
    /// callsign sorts after its peer's (the one
    /// [`floor_policy::answers_simultaneous_call`] makes the answerer) adds
    /// past every data RTO, every fragment-exchange deadline and the matching
    /// give-up checks. On a floor-negotiated session it is
    /// `8 s + 2 × turnaround + 1 s` (10 s at the default 500 ms turnaround):
    /// after a mutual collision one floor frame (about 8 s) plus a turnaround
    /// must pass before this station re-keys, so the other station's retry
    /// lands on a listening peer. On a v1 session it is the session's
    /// [`ofdm_hold_window`], which fits the other station's CONNECT_CFM
    /// replay and data frame. It applies on every rung because the 60 s cap
    /// would otherwise equalize the two ladders. Zero for the other station,
    /// whose timing is unchanged, and outside the connected and draining
    /// phases.
    fn yield_hold(&self) -> Duration {
        let yields = matches!(self.phase, Phase::Connected | Phase::Draining)
            && self.remote().is_some_and(|peer| {
                floor_policy::answers_simultaneous_call(self.local.as_str(), peer)
            });
        if !yields {
            Duration::ZERO
        } else if self.floor_negotiated() {
            Duration::from_secs(8) + self.config.turnaround * 2 + Duration::from_secs(1)
        } else {
            self.hold_window()
        }
    }

    /// The peer's callsign while a session exists.
    pub fn remote(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.remote.as_str())
    }

    /// Whether samples of a keyed frame are still waiting to be played.
    pub fn is_transmitting(&self) -> bool {
        self.tx_pos < self.tx_samples.len()
    }

    /// Bytes sent with [`Self::send`] and not yet acknowledged: the backlog
    /// plus the in-flight frame's payload.
    pub fn pending_tx_bytes(&self) -> usize {
        self.backlog.len() + self.arq.as_ref().map_or(0, |a| a.tx.unacked_bytes())
    }

    /// Frames keyed since the link was built.
    pub fn frames_transmitted(&self) -> u64 {
        self.frames_tx
    }

    /// Frames decoded since the link was built, including frames for other
    /// stations.
    pub fn frames_received(&self) -> u64 {
        self.frames_rx
    }

    /// This link's signal report: the last decoded OFDM frame's SNR, carrier
    /// offset and speed level (`None` until the link decodes a frame), and
    /// counts of frames retransmitted and frames that failed to decode.
    ///
    /// The report is not cleared at disconnect, so it stays readable after
    /// [`LinkEvent::Disconnected`]. The two counters start over with each
    /// session: at [`Self::connect`], or when an idle link accepts a
    /// CONNECT_REQ.
    pub fn stats(&self) -> LinkStats {
        self.stats
    }

    /// COP-307: the OFDM speed level (1-9) of the last data frame this link
    /// keyed in the current session, a retry or level-1 recovery probe
    /// included. Before the session's first OFDM data frame, and with no
    /// session, it is the configured `engine.speed_level`. A frame on the
    /// robust floor leaves it unchanged; [`Self::phy_mode`] tells the floor
    /// apart. ACKs and control frames do not change it. Receive-side levels
    /// are in [`Self::stats`].
    pub fn tx_speed_level(&self) -> u8 {
        self.arq
            .as_ref()
            .and_then(|a| a.tx_level)
            .unwrap_or(self.config.engine.speed_level)
    }

    /// The config the link was built with, with any later
    /// [`Self::set_busy_wait`] applied.
    pub fn config(&self) -> &LinkConfig {
        &self.config
    }

    /// Whether the occupancy detector reads the channel busy (COP-309). It
    /// starts `false`, needs about 250 ms of disagreeing audio to change, and
    /// keeps its last reading while the link transmits or is given no
    /// captured samples. It reports regardless of [`LinkConfig::busy_wait`],
    /// and can read clear while a held call still waits out its clear time.
    pub fn channel_busy(&self) -> bool {
        self.busy_gate.current()
    }

    /// Set [`LinkConfig::busy_wait`] for the next successful [`Self::connect`].
    /// A call already in progress keeps the bound it started with.
    /// [`Duration::ZERO`] turns the wait off.
    pub fn set_busy_wait(&mut self, bound: Duration) {
        self.config.busy_wait = bound;
    }

    // ── internals ──────────────────────────────────────────────────

    fn new_session(&self, remote: Callsign, ssid: u8, now: Instant) -> Session {
        let mut s = Session::new(
            0,
            self.local.clone(),
            remote,
            ssid,
            LinkCapabilities {
                // COP-300: advertise flags bit 0 truthfully from the engine,
                // as coppad does; the AND decides whether session frames
                // carry the §15.1 envelope (SPEC §15.5).
                compression: self.config.engine.compression_enabled,
                robust_floor: self.config.robust_floor,
                // Bit 7 follows bit 6, as coppad's `local_link_caps` does: a
                // segment cut at the OFDM budget can then fall back to the
                // floor as fragments (COP-293).
                floor_fragments: self.config.robust_floor,
                ..Default::default()
            },
            now,
        );
        s.keepalive_interval = self.config.keepalive_interval;
        s.session_timeout = self.config.session_timeout;
        s
    }

    /// Zero the per-session counters of [`LinkStats`]. Called when a new
    /// session starts, not at its end, so a host can read the final counts
    /// after [`LinkEvent::Disconnected`].
    fn restart_session_counters(&mut self) {
        self.stats.frames_retransmitted = 0;
        self.stats.frames_failed = 0;
    }

    fn reset_session_state(&mut self) {
        self.arq = None;
        self.backlog.clear();
        self.queue.clear();
        self.req_frame = None;
        self.req_attempts = 0;
        self.req_keyed_at = None;
        self.awaiting_first_ack = false;
        self.cfm_keyed_at = None;
        self.cfm_replays = 0;
        self.established_at = None;
        self.last_peer_frame = None;
        self.last_peer_data = None;
        self.last_peer_data_mode = None;
        self.turn_due = false;
        self.turn_reply_deadline = None;
        self.turn_released_at = None;
        self.turns = 0;
        self.data_keyed_at = None;
        self.fragment_tx = None;
        self.fragment_rx.reset();
        self.last_delivered_fragment = None;
        self.dial_wait = None;
    }

    /// Feed `rx` to the occupancy detector and note when it turns clear.
    fn observe_channel(&mut self, now: Instant, rx: &[f32]) {
        match self.busy_gate.observe(rx) {
            Some(true) => self.busy_cleared_at = None,
            Some(false) => self.busy_cleared_at = Some(now),
            None => {}
        }
    }

    /// Whether the busy wait holds the CONNECT_REQ at the front of the queue:
    /// the call waits, the channel reads busy or has not yet been clear for
    /// the turnaround plus [`BUSY_CLEAR_MARGIN`].
    fn busy_wait_holds(&self, now: Instant) -> bool {
        if self.dial_wait.is_none()
            || self.phase != Phase::Calling
            || self.queue.front().is_none_or(|f| f.kind != FrameKind::Req)
        {
            return false;
        }
        if self.busy_gate.current() {
            return true;
        }
        self.busy_cleared_at.is_some_and(|t| {
            now.saturating_duration_since(t)
                < self.config.turnaround.saturating_add(BUSY_CLEAR_MARGIN)
        })
    }

    /// Whether the call's busy-wait bound has run out with its request still
    /// held.
    fn busy_wait_expired(&self, now: Instant) -> bool {
        self.dial_wait
            .is_some_and(|(dial, bound)| now.saturating_duration_since(dial) >= bound)
            && self.busy_wait_holds(now)
    }

    /// Whether the call's first CONNECT_REQ is still queued behind the busy
    /// wait's dial window, so the handshake clock has not started.
    fn first_req_waiting(&self) -> bool {
        self.dial_wait.is_some()
            && self.phase == Phase::Calling
            && self.req_attempts == 0
            && self.queue.front().is_some_and(|f| f.kind == FrameKind::Req)
    }

    fn start_arq(&mut self) {
        let level = self.core.speed_level();
        let profile = CoppaCore::select_ofdm_profile(
            level,
            self.core.cp_mode(),
            self.core.config().ofdm_band,
        );
        let hold_window = if self.floor_negotiated() {
            floor_policy::floor_rto_floor(self.config.turnaround)
        } else {
            ofdm_hold_window(level, self.config.turnaround, &profile)
        };
        let config = ArqConfig::new(
            SESSION_ARQ_WINDOW,
            self.config.max_retransmit,
            if self.floor_negotiated() {
                self.config
                    .initial_rto
                    .max(floor_policy::floor_rto_floor(self.config.turnaround))
            } else {
                self.config.initial_rto
            },
        )
        .map(|c| c.with_airtime_params(level, self.config.turnaround, profile.clone()));
        let ladder = self.rate_ladder();
        let slowest = ladder.first().copied().unwrap_or(level).min(level);
        let engaged_hold_window = if self.floor_negotiated() {
            hold_window
        } else {
            ofdm_hold_window(slowest, self.config.turnaround, &profile).max(hold_window)
        };
        let rate = self.config.adaptive_speed_level.then(|| {
            SessionRateControl::new(ladder, SESSION_RATE_RAISE_DWELL, level).unwrap_or_else(|_| {
                SessionRateControl::new(vec![level], SESSION_RATE_RAISE_DWELL, level)
                    .expect("a one-level ladder is valid")
            })
        });
        // A window of 1 is always valid, so neither step can fail.
        if let Ok(tx) = config.and_then(ArqTx::new) {
            self.arq = Some(Arq {
                tx,
                rx: ArqRx::new(SESSION_ARQ_WINDOW),
                hold_window,
                engaged_hold_window,
                peer_below_start: false,
                rate,
                sent_level: None,
                ordinary_attempt: false,
                tx_level: None,
            });
        }
    }

    /// COP-307: the levels the session's rate controller may choose: the
    /// engine's levels on its band that resolve to the same OFDM profile as
    /// the configured starting level, since a Link never rebuilds its
    /// profile mid-session. Explicit HF gives 1-8 and explicit VHF 1-9; a
    /// level-derived engine gives 1-4 below level 5 and 5-9 from it.
    fn rate_ladder(&self) -> Vec<u8> {
        let band = self.core.config().ofdm_band;
        let start_vhf = CoppaCore::resolves_to_vhf(self.config.engine.speed_level, band);
        self.core
            .available_speed_levels()
            .into_iter()
            .filter(|&l| CoppaCore::resolves_to_vhf(l, band) == start_vhf)
            .collect()
    }

    /// COP-307: the OFDM level for the next new data segment: the engaged
    /// controller's level, else the configured level.
    fn data_level(&self) -> u8 {
        self.arq
            .as_ref()
            .and_then(|a| a.rate.as_ref())
            .and_then(SessionRateControl::level)
            .unwrap_or_else(|| self.core.speed_level())
    }

    fn remote_string(&self) -> String {
        self.remote().unwrap_or_default().to_owned()
    }

    /// End the session with `reason`. With `send_disconnect`, queue one
    /// best-effort DISCONNECT frame, as coppad's `fail_session_link` does,
    /// and hold the `Disconnected` event in [`Phase::Closing`] until
    /// `process` has returned that frame's last sample.
    fn end_session(&mut self, reason: DisconnectReason, now: Instant, send_disconnect: bool) {
        let remote = self.remote_string();
        let frame = if send_disconnect {
            self.session
                .as_mut()
                .and_then(|s| s.disconnect(now).ok())
                .map(|p| p.to_bytes())
        } else {
            None
        };
        let closing_mode = self.floor.mode(self.core.speed_level());
        self.reset_session_state();
        self.session = None;
        self.floor = FloorController::default();
        self.tx_mode = None;
        self.rx_mode = None;
        let event = LinkEvent::Disconnected { remote, reason };
        if let Some(bytes) = frame {
            self.queue.push_back(QueuedFrame {
                level: None,
                kind: FrameKind::Control,
                mode: Some(closing_mode),
                bytes,
                retransmit: false,
            });
            self.phase = Phase::Closing;
            self.closing = Some(event);
        } else {
            self.phase = Phase::Idle;
            self.events.push_back(event);
        }
    }

    fn established(&mut self) {
        // A failed OFDM probe may consume a backed-off RTO before an eight-second
        // retry arrives. Do not key a keepalive across that recovery window.
        if self.floor_negotiated() {
            if let Some(s) = self.session.as_mut() {
                s.keepalive_interval =
                    floor_policy::floor_keepalive_interval(s.keepalive_interval, s.session_timeout);
            }
        }
        self.phase = Phase::Connected;
        self.start_arq();
        let remote = self.remote_string();
        self.events.push_back(LinkEvent::Connected { remote });
    }

    /// Queue the session ACK. `advice` is the recommendation the engine
    /// decoded with the OFDM frame this ACK answers (SPEC §18.3), `None` for
    /// a floor frame or a reassembled or repeated fragment.
    fn queue_ack(&mut self, advice: Option<u8>) {
        let (Some(session), Some(arq)) = (self.session.as_ref(), self.arq.as_ref()) else {
            return;
        };
        let bytes = session_ack_frame(session, &arq.rx, advice);
        // One ACK covers everything received, so a newer one replaces any
        // ACK still waiting for the channel, and supersedes a fragment
        // progress reply.
        self.queue
            .retain(|f| !matches!(f.kind, FrameKind::Ack | FrameKind::FragmentAck));
        self.queue.push_back(QueuedFrame {
            level: None,
            kind: FrameKind::Ack,
            mode: None,
            bytes,
            retransmit: false,
        });
    }

    fn receive(&mut self, now: Instant, rx: &[f32]) {
        if rx.is_empty() {
            return;
        }
        let mut frames = Vec::new();
        // Failures count only while a session is open, so the counts a host
        // reads after `Disconnected` stay final while the link sits idle.
        let in_session = self.phase != Phase::Idle;
        let mut failed = 0u64;
        for frame in self.core.push_samples(rx) {
            match frame.payload {
                Ok(payload) => {
                    self.stats.last_frame = Some(FrameSignal {
                        snr_db: frame.snr_db,
                        cfo_hz: frame.cfo_hz,
                        speed_level: frame.speed_level,
                    });
                    frames.push((
                        payload,
                        LinkPhyMode::Ofdm {
                            level: frame.speed_level,
                        },
                        Some(frame.recommended_level),
                    ));
                }
                // The PHY decoded the frame but its payload did not decompress.
                Err(_) => failed += 1,
            }
        }
        // Frames whose header decoded and whose payload did not. Drain them
        // on every call, in session or not: `key` rebuilds the receiver,
        // which drops the queue.
        failed += self.core.take_failed_frames().len() as u64;
        if in_session {
            self.stats.frames_failed += failed;
        }
        if self.config.robust_floor {
            frames.extend(
                self.core
                    .push_floor_samples(rx)
                    .into_iter()
                    .map(|p| (p, LinkPhyMode::Floor, None)),
            );
        }
        for (payload, mode, advice) in frames {
            self.frames_rx += 1;
            self.last_decode = Some(now);
            // Only the floor waveform carries fragment frame types.
            let parsed = if mode == LinkPhyMode::Floor {
                MacPdu::from_floor_bytes(&payload)
            } else {
                MacPdu::from_bytes(&payload)
            };
            let Ok(pdu) = parsed else {
                continue;
            };
            if pdu.dest != self.local {
                continue;
            }
            if mode == LinkPhyMode::Floor
                && !floor_policy::admits_floor_pdu(
                    pdu.frame_type,
                    &pdu.payload,
                    self.session.as_ref().filter(|_| self.is_from_peer(&pdu)),
                    self.config.robust_floor,
                )
            {
                continue;
            }
            let from_peer = self.is_from_peer(&pdu);
            if from_peer {
                // As coppad stamps peer evidence before dispatch: any frame
                // from the peer, even one the filter below drops, shows it is
                // alive (ADR-015).
                self.last_peer_frame = Some(now);
                // COP-385 R4: any peer frame answers an outstanding turn.
                self.on_peer_frame(now);
            }
            let connected = matches!(self.phase, Phase::Connected | Phase::Draining);
            let valid = match pdu.frame_type {
                MacFrameType::ConnectReq => {
                    ((self.phase == Phase::Idle && self.listening)
                        || (from_peer && self.phase == Phase::Accepting)
                        || (from_peer
                            && self.phase == Phase::Calling
                            && self.local.as_str() > pdu.src.as_str())
                        || self.is_restart(from_peer, now))
                        && LinkCapabilities::from_bytes(&pdu.payload).is_ok()
                }
                MacFrameType::ConnectAck => {
                    from_peer
                        && self.phase == Phase::Calling
                        && LinkCapabilities::from_bytes(&pdu.payload).is_ok()
                }
                MacFrameType::ConnectCfm => {
                    from_peer
                        && self.phase == Phase::Accepting
                        && LinkCapabilities::from_bytes(&pdu.payload).is_ok()
                }
                MacFrameType::Data | MacFrameType::Ack => {
                    from_peer
                        && connected
                        && TransportPdu::from_bytes(&pdu.payload).is_ok_and(|t| {
                            t.transport_type
                                == if pdu.frame_type == MacFrameType::Data {
                                    TransportType::Reliable
                                } else {
                                    TransportType::Ack
                                }
                        })
                }
                MacFrameType::Keepalive | MacFrameType::Disconnect => from_peer,
                MacFrameType::FloorFragment | MacFrameType::FloorFragmentAck => {
                    from_peer
                        && connected
                        && mode == LinkPhyMode::Floor
                        && self.fragments_negotiated()
                }
                _ => false,
            };
            if !valid {
                continue;
            }
            if matches!(
                pdu.frame_type,
                MacFrameType::ConnectReq | MacFrameType::ConnectAck | MacFrameType::ConnectCfm
            ) {
                if let Ok(caps) = LinkCapabilities::from_bytes(&pdu.payload) {
                    if self.config.robust_floor && floor_policy::floor_caps_unusable(&caps) {
                        continue;
                    }
                }
            }
            self.rx_mode = Some(mode);
            self.handle_pdu(pdu, now, advice);
            // Replies stay on the received waveform, including OFDM probes.
            for reply in &mut self.queue {
                if reply.mode.is_none()
                    && matches!(
                        reply.kind,
                        FrameKind::Ack | FrameKind::Control | FrameKind::Cfm
                    )
                {
                    reply.mode = Some(mode);
                }
            }
        }
    }

    fn is_from_peer(&self, pdu: &MacPdu) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.remote == pdu.src && s.local == pdu.dest && s.ssid & 0x0F == pdu.ssid
        })
    }

    /// Whether a CONNECT_REQ (`from_peer` as [`Self::is_from_peer`]) is the
    /// connected peer calling again after a restart, as coppad's
    /// `restartable_session` (ADR-015 decisions 1 and 2): this link is
    /// connected (not draining a local disconnect), listening, and the
    /// session was established at least [`RESTART_GUARD`] ago. An earlier
    /// copy is a late request of the handshake that opened the session.
    fn is_restart(&self, from_peer: bool, now: Instant) -> bool {
        from_peer
            && self.listening
            && self.phase == Phase::Connected
            && self
                .established_at
                .is_some_and(|t| now.saturating_duration_since(t) >= RESTART_GUARD)
    }

    /// Act on one validated PDU. `advice` is the recommendation decoded with
    /// its OFDM frame (`None` on the floor), echoed on the ACK to a data
    /// frame (COP-307).
    fn handle_pdu(&mut self, pdu: MacPdu, now: Instant, advice: Option<u8>) {
        if pdu.dest != self.local
            || matches!(pdu.frame_type, MacFrameType::Beacon | MacFrameType::Relay)
        {
            return;
        }
        let from_peer = self.is_from_peer(&pdu);
        match pdu.frame_type {
            MacFrameType::ConnectReq => self.on_connect_req(&pdu, from_peer, now),
            MacFrameType::ConnectAck if from_peer && self.phase == Phase::Calling => {
                let cfm = self
                    .session
                    .as_mut()
                    .and_then(|s| s.handle_connect_ack(&pdu.payload, now).ok());
                if let Some(cfm) = cfm {
                    self.queue.retain(|f| f.kind != FrameKind::Req);
                    self.req_keyed_at = None;
                    self.dial_wait = None;
                    self.queue.push_back(QueuedFrame {
                        level: None,
                        kind: FrameKind::Cfm,
                        mode: None,
                        bytes: cfm.to_bytes(),
                        retransmit: false,
                    });
                    if let Some(mode) = self.rx_mode {
                        self.floor.received(mode);
                    }
                    self.established();
                    self.established_at = Some(now);
                    self.last_peer_frame = Some(now);
                    self.awaiting_first_ack = true;
                }
            }
            MacFrameType::ConnectCfm if from_peer && self.phase == Phase::Accepting => {
                let result = self
                    .session
                    .as_mut()
                    .map(|s| s.handle_connect_cfm(&pdu.payload, now));
                match result {
                    Some(Ok(())) => {
                        if let Some(s) = self.session.as_mut() {
                            s.confirm_established();
                        }
                        self.established();
                        self.established_at = Some(now);
                        self.last_peer_frame = Some(now);
                    }
                    Some(Err(_)) => {
                        self.end_session(DisconnectReason::HandshakeFailed, now, false);
                        return;
                    }
                    None => {}
                }
            }
            MacFrameType::Data
                if from_peer && matches!(self.phase, Phase::Connected | Phase::Draining) =>
            {
                let segment = TransportPdu::from_bytes(&pdu.payload)
                    .ok()
                    .filter(|t| t.transport_type == TransportType::Reliable);
                if let Some(segment) = segment.filter(|_| self.arq.is_some()) {
                    if let Some(mode) = self.rx_mode {
                        self.floor.received(mode);
                        // COP-307: a peer below our starting level sends
                        // longer frames; hold for its slowest airtime.
                        if let (LinkPhyMode::Ofdm { level }, Some(arq)) = (mode, self.arq.as_mut())
                        {
                            if level < self.config.engine.speed_level {
                                arq.peer_below_start = true;
                            }
                        }
                    }
                    self.note_peer_data(now, self.rx_mode);
                    self.deliver_segment(segment, &pdu.payload, advice);
                }
            }
            MacFrameType::FloorFragment
                if from_peer && matches!(self.phase, Phase::Connected | Phase::Draining) =>
            {
                self.note_peer_data(now, Some(LinkPhyMode::Floor));
                self.on_floor_fragment(&pdu);
            }
            MacFrameType::FloorFragmentAck
                if from_peer && matches!(self.phase, Phase::Connected | Phase::Draining) =>
            {
                self.on_floor_fragment_ack(&pdu, now);
            }
            MacFrameType::Ack
                if from_peer && matches!(self.phase, Phase::Connected | Phase::Draining) =>
            {
                self.on_ack(&pdu, now);
            }
            MacFrameType::Disconnect
                if from_peer && !matches!(self.phase, Phase::Idle | Phase::Closing) =>
            {
                if let Some(s) = self.session.as_mut() {
                    s.handle_disconnect();
                }
                self.end_session(DisconnectReason::Remote, now, false);
                return;
            }
            _ => {}
        }
        if self.is_from_peer(&pdu) {
            // A received keepalive does not refresh the session, so each end
            // of an idle link keys its own (coppad's `handle_keepalive_rx`,
            // ADR-015 decision 6).
            if pdu.frame_type != MacFrameType::Keepalive {
                if let Some(s) = self.session.as_mut() {
                    s.touch(now);
                }
            }
            // Any session frame from the answerer after establishment proves
            // it took our CONNECT_CFM: stop replaying it.
            if self.awaiting_first_ack
                && matches!(self.phase, Phase::Connected | Phase::Draining)
                && matches!(
                    pdu.frame_type,
                    MacFrameType::Keepalive
                        | MacFrameType::Data
                        | MacFrameType::Ack
                        | MacFrameType::FloorFragment
                        | MacFrameType::FloorFragmentAck
                )
            {
                self.awaiting_first_ack = false;
                self.queue.retain(|f| f.kind != FrameKind::Cfm);
                if let Some(s) = self.session.as_mut() {
                    s.confirm_established();
                }
            }
        }
    }

    /// Deliver one reliable segment through ARQ and queue the ACK. `transport`
    /// is the segment's transport PDU as received (or reassembled), kept so a
    /// floor fragment of it from a peer that missed the ACK is re-ACKed.
    /// `advice` is the ACK's recommendation (see [`Self::queue_ack`]).
    fn deliver_segment(&mut self, segment: TransportPdu, transport: &[u8], advice: Option<u8>) {
        let Some(arq) = self.arq.as_mut() else {
            return;
        };
        let seq = segment.seq_num;
        let mut released = false;
        for (_seq, data) in arq.rx.receive(seq, segment.payload) {
            self.received.extend(data);
            released = true;
        }
        if released {
            self.fragment_rx.reset();
            self.last_delivered_fragment =
                Identity::new(transport, seq).map(|id| (id, transport.to_vec()));
        }
        // Built after `receive`, so a duplicate is re-ACKed too.
        self.queue_ack(advice);
    }

    /// A peer's floor fragment (COP-222), as coppad's `handle_floor_fragment`.
    fn on_floor_fragment(&mut self, pdu: &MacPdu) {
        let Some((id, index, bytes)) = Identity::parse(&pdu.payload) else {
            return;
        };
        let Some(expected) = self.arq.as_ref().map(|a| a.rx.recv_base()) else {
            return;
        };
        // A fragment of the segment delivered last: the peer missed our ACK.
        let delivered = id.seq == expected.wrapping_sub(1)
            && id.expected(index) == Some(bytes.len())
            && self
                .last_delivered_fragment
                .as_ref()
                .is_some_and(|(last, data)| {
                    let start = index as usize * floor_fragments::CHUNK;
                    *last == id && data.get(start..start + bytes.len()) == Some(bytes)
                });
        if delivered {
            self.floor.received(LinkPhyMode::Floor);
            self.queue_ack(None);
            return;
        }
        match self.fragment_rx.push(id, index, bytes, expected) {
            Receive::Ignore => {}
            Receive::Progress(next) => {
                self.floor.received(LinkPhyMode::Floor);
                let Some(session) = self.session.as_ref() else {
                    return;
                };
                let bytes = MacPdu::new(
                    MacFrameType::FloorFragmentAck,
                    session.remote.clone(),
                    session.local.clone(),
                    session.ssid,
                    id.header(next),
                )
                .to_bytes();
                self.queue.retain(|f| f.kind != FrameKind::FragmentAck);
                self.queue.push_back(QueuedFrame {
                    level: None,
                    kind: FrameKind::FragmentAck,
                    mode: Some(LinkPhyMode::Floor),
                    bytes,
                    retransmit: false,
                });
            }
            Receive::Complete(segment) => {
                self.floor.received(LinkPhyMode::Floor);
                let transport = segment.to_bytes();
                self.deliver_segment(segment, &transport, None);
            }
        }
    }

    /// The peer's progress reply to our floor fragment, as coppad's
    /// `handle_floor_fragment_ack`. It does not retire the slot, so the
    /// controller's acknowledged count is left alone.
    fn on_floor_fragment_ack(&mut self, pdu: &MacPdu, now: Instant) {
        let Some((id, next, rest)) = Identity::parse(&pdu.payload) else {
            return;
        };
        let Some(tx) = self.fragment_tx.as_mut() else {
            return;
        };
        let advances = next == tx.index.saturating_add(1) && (next as usize) < id.count();
        let restarts = next == 0 && tx.index > 0;
        if !rest.is_empty() || !tx.keyed || id != tx.id || !(advances || restarts) {
            return;
        }
        tx.index = next;
        tx.keyed = false;
        tx.failed_exchanges = 0;
        if restarts {
            if let Some(arq) = self.arq.as_mut() {
                let _ = arq.tx.mark_retransmitted(id.seq, now);
            }
        }
        self.floor.received(LinkPhyMode::Floor);
        self.queue_fragment(restarts);
    }

    /// The frame carrying the current fragment of the exchange.
    fn fragment_frame(&self) -> Option<QueuedFrame> {
        let tx = self.fragment_tx.as_ref()?;
        let session = self.session.as_ref()?;
        Some(QueuedFrame {
            level: None,
            kind: FrameKind::Fragment,
            mode: Some(LinkPhyMode::Floor),
            bytes: MacPdu::new(
                MacFrameType::FloorFragment,
                session.remote.clone(),
                session.local.clone(),
                session.ssid,
                tx.frame_payload(),
            )
            .to_bytes(),
            retransmit: false,
        })
    }

    /// Queue the current fragment, replacing any older one still waiting.
    /// `retransmit` marks a fragment that re-sends session data (see
    /// [`QueuedFrame::retransmit`]).
    fn queue_fragment(&mut self, retransmit: bool) {
        self.queue.retain(|f| f.kind != FrameKind::Fragment);
        if let Some(mut frame) = self.fragment_frame() {
            frame.retransmit = retransmit;
            self.queue.push_back(frame);
        }
    }

    /// Start a fragment exchange for the plain data frame `bytes`, too large
    /// for one floor frame. `None` when bit 7 was not negotiated or the
    /// segment is outside the fragmentable range.
    fn start_fragments(&mut self, bytes: &[u8], now: Instant) -> Option<QueuedFrame> {
        if !self.fragments_negotiated() {
            return None;
        }
        let transport = MacPdu::from_bytes(bytes).ok()?.payload;
        let seq = TransportPdu::from_bytes(&transport).ok()?.seq_num;
        let id = Identity::new(&transport, seq)?;
        self.fragment_tx = Some(floor_fragments::Tx {
            id,
            data: transport,
            index: 0,
            deadline: now,
            keyed: false,
            failed_exchanges: 0,
        });
        self.fragment_frame()
    }

    fn on_connect_req(&mut self, pdu: &MacPdu, from_peer: bool, now: Instant) {
        let simultaneous = self.phase == Phase::Calling
            && from_peer
            && floor_policy::answers_simultaneous_call(self.local.as_str(), pdu.src.as_str());
        let repeat = (self.phase == Phase::Accepting && from_peer) || simultaneous;
        let restart = self.is_restart(from_peer, now);
        if !(repeat || restart || (self.phase == Phase::Idle && self.listening)) {
            return;
        }
        // A repeat REQ from a caller that missed our ACK restarts the
        // handshake with a fresh ACK (coppad's COP-44 handling).
        let mut session = self.new_session(pdu.src.clone(), pdu.ssid, now);
        let Ok(ack) = session.handle_connect_req(&pdu.payload, now) else {
            return;
        };
        if restart {
            // The peer restarted (ADR-015 decision 3): end the old session
            // without a DISCONNECT, which the peer would apply to its new
            // call, then answer the request as a new call on its waveform.
            let rx_mode = self.rx_mode;
            self.end_session(DisconnectReason::Remote, now, false);
            self.rx_mode = rx_mode;
        }
        // A repeated or simultaneous REQ belongs to a session already started;
        // a restart has just ended the old one, so it counts as a new session.
        if self.phase == Phase::Idle {
            self.restart_session_counters();
        }
        self.reset_session_state();
        self.session = Some(session);
        if let Some(mode) = self.rx_mode {
            self.floor.received(mode);
        }
        self.phase = Phase::Accepting;
        self.queue.push_back(QueuedFrame {
            level: None,
            kind: FrameKind::Control,
            mode: None,
            bytes: ack.to_bytes(),
            retransmit: false,
        });
    }

    fn on_ack(&mut self, pdu: &MacPdu, now: Instant) {
        let Ok(ack) = TransportPdu::from_bytes(&pdu.payload) else {
            return;
        };
        if ack.transport_type != TransportType::Ack {
            return;
        }
        let Some(arq) = self.arq.as_mut() else {
            return;
        };
        // coppad's in-flight guard: an ACK beyond what is in flight is stale
        // or foreign.
        if ack.ack_num.wrapping_sub(arq.tx.send_base()) > arq.tx.in_flight() {
            return;
        }
        let before = arq.tx.in_flight();
        let seq = arq.tx.send_base();
        arq.tx.process_ack(ack.ack_num, ack.ack_bitmap, now);
        if arq.tx.in_flight() < before {
            if let Some(mode) = self.rx_mode {
                self.floor.acknowledged(seq, mode);
            }
            // COP-307: an ACK that newly acknowledges the segment drives the
            // rate controller, after the floor policy has seen it, and only
            // when it came on OFDM (a successful recovery probe's ACK
            // included). A bare ACK carries no advice and changes nothing.
            arq.ordinary_attempt = false;
            arq.sent_level = None;
            if matches!(self.rx_mode, Some(LinkPhyMode::Ofdm { .. })) {
                if let Some(rate) = arq.rate.as_mut() {
                    rate.on_ack(ack.suggested_rate());
                }
            }
        }
        if arq.tx.in_flight() == 0 {
            self.data_keyed_at = None;
            self.fragment_tx = None;
            // Retransmissions queued behind a turnaround hold are now stale;
            // keying them would only waste half-duplex airtime.
            self.queue
                .retain(|f| !matches!(f.kind, FrameKind::Data | FrameKind::Fragment));
        }
        if self.awaiting_first_ack && arq.tx.in_flight() < before {
            self.awaiting_first_ack = false;
            if let Some(s) = self.session.as_mut() {
                s.confirm_established();
            }
        }
    }

    fn run_timers(&mut self, now: Instant) {
        let mut handshake_timeout = Duration::from_secs(session::HANDSHAKE_TIMEOUT_SECS);
        if self.phase == Phase::Accepting
            && self.floor.mode(self.core.speed_level()) == LinkPhyMode::Floor
        {
            let window = FloorController::response_window(
                LinkPhyMode::Floor,
                Duration::ZERO,
                self.config.turnaround,
            );
            // From ACK key-up, allow the lost CFM, first data transmission,
            // its initial RTO and a replayed CFM, including delivery margins.
            handshake_timeout = handshake_timeout
                .max(window * 3 + self.config.initial_rto.max(window + Duration::from_secs(1)));
        }
        if self.phase == Phase::Calling {
            if let Some(keyed) = self.req_keyed_at {
                let level = self.core.speed_level();
                let retry_interval = self.handshake_retry_interval();
                // The lexical answerer listens through the caller's two OFDM
                // windows and first complete floor request. Unlike callsign hash
                // buckets, these complementary roles cannot have equal delays
                // for distinct callsigns. This matches on_connect_req's tie-break.
                // Floor retries retain their normal response window.
                let stagger = self.remote().map_or(Duration::ZERO, |peer| {
                    floor_policy::calling_retry_stagger(
                        self.local.as_str(),
                        peer,
                        self.config.robust_floor,
                        self.tx_mode.unwrap_or(LinkPhyMode::Ofdm { level }),
                        retry_interval,
                        self.config.turnaround,
                    )
                });
                // Keep the idle reaper beyond the retry and its turnaround
                // hold. Retry exhaustion still bounds an unanswered call.
                handshake_timeout = handshake_timeout.max(floor_policy::calling_handshake_timeout(
                    retry_interval + stagger,
                    self.config.turnaround,
                ));
                if now.saturating_duration_since(keyed) >= retry_interval + stagger {
                    self.floor.timeout(self.config.robust_floor);
                    if self.req_attempts <= self.config.connect_retries {
                        if let Some(req) = self.req_frame.clone() {
                            self.req_keyed_at = None;
                            self.queue.push_back(QueuedFrame {
                                level: None,
                                kind: FrameKind::Req,
                                mode: None,
                                bytes: req,
                                retransmit: false,
                            });
                        }
                    } else {
                        self.end_session(DisconnectReason::HandshakeFailed, now, false);
                        return;
                    }
                }
            }
        }
        // The busy wait's bound ends a held call before the handshake reaper,
        // whatever the turnaround: no request keyed is a busy channel, a held
        // retry is a failed handshake.
        if self.busy_wait_expired(now) {
            let reason = if self.req_attempts == 0 {
                DisconnectReason::ChannelBusy
            } else {
                DisconnectReason::HandshakeFailed
            };
            self.end_session(reason, now, false);
            return;
        }
        // The handshake clock starts when the first request keys (`key`
        // touches the session), not while it waits for a clear channel. A
        // first request the turnaround still holds after the bound, with the
        // channel clear, gets the handshake timeout from the bound's end.
        let held_until = self
            .first_req_waiting()
            .then_some(self.dial_wait)
            .flatten()
            .map(|(dial, bound)| dial.checked_add(bound));
        if self.session.as_ref().is_some_and(|s| {
            if matches!(self.phase, Phase::Calling | Phase::Accepting) {
                let since = match held_until {
                    None => Some(s.last_activity),
                    Some(end) => end.map(|end| end.max(s.last_activity)),
                };
                since.is_some_and(|t| now.saturating_duration_since(t) >= handshake_timeout)
            } else {
                s.is_timed_out(now)
            }
        }) {
            let reason = if matches!(self.phase, Phase::Calling | Phase::Accepting) {
                DisconnectReason::HandshakeFailed
            } else {
                DisconnectReason::Timeout
            };
            self.end_session(reason, now, false);
            return;
        }
        if self.idle_without_peer(now) {
            // coppad's `end_idle_session_without_peer` (ADR-015 decision 5):
            // one DISCONNECT, then the event once it has been played.
            self.end_session(DisconnectReason::Timeout, now, true);
            return;
        }
        self.replay_cfm(now);
        // COP-298 rule R3: on a floor-negotiated session no keepalive keys
        // while a segment is in flight or the backlog holds data. A data retry
        // already proves liveness; a keepalive would only spend floor airtime
        // and leave this station deaf to the peer's frames. A session timeout
        // too short for the next retry (RTO plus any yield) keeps keepalives.
        let retry_gap =
            self.arq.as_ref().map_or(Duration::ZERO, |a| a.tx.rto()) + self.yield_hold();
        let data_pending = self.floor_negotiated()
            && (self.arq.as_ref().is_some_and(|a| a.tx.in_flight() > 0)
                || !self.backlog.is_empty())
            && self
                .session
                .as_ref()
                .is_some_and(|s| retry_gap < s.session_timeout);
        if self.phase == Phase::Connected
            && self.queue.is_empty()
            && self.fragment_tx.is_none()
            && !data_pending
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.needs_keepalive(now))
        {
            if let Some(Ok(pdu)) = self.session.as_mut().map(|s| s.keepalive(now)) {
                self.queue.push_back(QueuedFrame {
                    level: None,
                    kind: FrameKind::Control,
                    mode: None,
                    bytes: pdu.to_bytes(),
                    retransmit: false,
                });
            }
        }
        self.run_retransmits(now);
    }

    /// The CONNECT_REQ retry interval, also the timed CONNECT_CFM replay's.
    /// Both handshake frames use this link's fixed level/profile. As for data
    /// ARQ, allow the request, the answer and both direction switches before
    /// a retry can interrupt the incoming answer; at least `initial_rto`, and
    /// at least the floor controller's response window for the current
    /// transmit mode.
    fn handshake_retry_interval(&self) -> Duration {
        let level = self.core.speed_level();
        let profile = CoppaCore::select_ofdm_profile(
            level,
            self.core.cp_mode(),
            self.core.config().ofdm_band,
        );
        let retry_interval = coppa_protocol::modem::frame_airtime_s(level, &profile)
            .map(|airtime| {
                coppa_protocol::session::connect_req_retry_interval(
                    Duration::from_secs_f64(airtime),
                    self.config.turnaround,
                )
            })
            .unwrap_or_default()
            .max(self.config.initial_rto);
        retry_interval.max(FloorController::response_window(
            self.tx_mode.unwrap_or(LinkPhyMode::Ofdm { level }),
            Duration::ZERO,
            self.config.turnaround,
        ))
    }

    /// Whether coppad's idle rule ends this link at `now`: connected with
    /// nothing to send or in flight, nothing heard from the peer for
    /// [`IDLE_NO_PEER`], and no peer data for [`PEER_DATA_HOLD`].
    fn idle_without_peer(&self, now: Instant) -> bool {
        self.phase == Phase::Connected
            && self.backlog.is_empty()
            && self.fragment_tx.is_none()
            && self.arq.as_ref().is_none_or(|a| a.tx.in_flight() == 0)
            && self
                .last_peer_frame
                .is_some_and(|t| now.saturating_duration_since(t) >= IDLE_NO_PEER)
            && self
                .last_peer_data
                .is_none_or(|t| now.saturating_duration_since(t) >= PEER_DATA_HOLD)
    }

    /// Initiator: re-send the cached CONNECT_CFM at the CONNECT_REQ retry
    /// interval, at most [`session::MAX_CFM_RETRIES`] times, while nothing
    /// else is going out and the answerer has not been heard since its
    /// CONNECT_ACK. An answerer that lost the CFM is still accepting and
    /// would otherwise time out while this end reports connected.
    fn replay_cfm(&mut self, now: Instant) {
        if self.phase != Phase::Connected
            || !self.awaiting_first_ack
            || self.cfm_replays >= session::MAX_CFM_RETRIES
            || !self.backlog.is_empty()
            || self.fragment_tx.is_some()
            || self.arq.as_ref().is_some_and(|a| a.tx.in_flight() > 0)
            || self.queue.iter().any(|f| f.kind == FrameKind::Cfm)
        {
            return;
        }
        let Some(keyed) = self.cfm_keyed_at else {
            return;
        };
        if now.saturating_duration_since(keyed) < self.handshake_retry_interval() {
            return;
        }
        let Some(bytes) = self
            .session
            .as_ref()
            .and_then(|s| s.last_cfm.as_ref())
            .map(MacPdu::to_bytes)
        else {
            return;
        };
        self.cfm_replays += 1;
        // A handshake re-send, not a retransmission (see `LinkStats`).
        self.queue.push_back(QueuedFrame {
            level: None,
            kind: FrameKind::Cfm,
            mode: None,
            bytes,
            retransmit: false,
        });
    }

    fn run_retransmits(&mut self, now: Instant) {
        // COP-298 rule R1 (COP-384 on v1): while the peer's direction owns
        // the channel this station's slot (and any fragment exchange) neither
        // fires nor backs off, as an active fragment exchange already owns the
        // slot below. COP-385 R4: nor while a turn frame waits for its
        // answer; a turn charges its own retry in `take_turn`, in the slot
        // that keys it, so a declined turn spends no retry.
        if self.turn_reply_pending(now) || self.peer_data_hold(now) {
            return;
        }
<<<<<<< HEAD
        self.fire_retransmits(now, true);
=======
        self.fire_retransmits(now);
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
    }

    /// The retransmission slot past the R1 and R4 pauses: a due fragment
    /// exchange or data retry is charged and queued, or an exhausted segment
<<<<<<< HEAD
    /// ends the session. An R4 turn may defer a floor-bound retry without
    /// charging it; the ordinary slot permits floor fallback.
    fn fire_retransmits(&mut self, now: Instant, allow_floor_retry: bool) {
=======
    /// ends the session. `run_retransmits` and an R4 turn call it.
    fn fire_retransmits(&mut self, now: Instant) {
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
        // COP-298 rule R2 (COP-384 on v1): zero except on the yielding
        // station.
        let hold = self.yield_hold();
        if let Some(tx) = self.fragment_tx.as_ref() {
            if self.floor.mode(self.core.speed_level()) != LinkPhyMode::Floor {
                // The controller left the floor: the slot's next retry
                // follows it (coppad stops the exchange the same way).
                self.fragment_tx = None;
                self.queue.retain(|f| f.kind != FrameKind::Fragment);
            } else {
                // The exchange owns the slot: its RTO neither fires nor backs
                // off until the exchange ends.
                let queued = self.queue.iter().any(|f| f.kind == FrameKind::Fragment);
                if tx.keyed && now >= tx.deadline + hold && !queued {
                    let seq = tx.id.seq;
                    if self.arq.as_ref().is_some_and(|a| a.tx.is_failed(seq)) {
                        self.end_session(DisconnectReason::RetriesExhausted, now, true);
                    } else {
                        // As before a Data retry: an answerer that missed the
                        // CONNECT_CFM is still Accepting and drops fragments.
                        if self.awaiting_first_ack {
                            if let Some(cfm) =
                                self.session.as_ref().and_then(|s| s.last_cfm.as_ref())
                            {
                                let bytes = cfm.to_bytes();
                                self.queue.push_back(QueuedFrame {
                                    level: None,
                                    kind: FrameKind::Cfm,
                                    mode: None,
                                    bytes,
                                    retransmit: false,
                                });
                            }
                        }
                        self.queue_fragment(true);
                    }
                }
                return;
            }
        }
        let floor_enabled = self.floor_negotiated();
        let Some(arq) = self.arq.as_mut() else {
            return;
        };
        let rto = arq.tx.rto();
        if hold > Duration::ZERO
            && self
                .data_keyed_at
                .is_some_and(|t| now.saturating_duration_since(t) < rto + hold)
        {
            // The yielding station's retry (and give-up) waits `hold` past
            // the RTO counted from the last key-up.
            return;
        }
        // The last allowed transmission went unanswered for a full RTO.
        let base = arq.tx.send_base();
        let failed = arq.tx.in_flight() > 0
            && arq.tx.is_failed(base)
            && self
                .data_keyed_at
                .is_some_and(|t| now.saturating_duration_since(t) >= rto + hold);
        if failed {
            self.end_session(DisconnectReason::RetriesExhausted, now, true);
            return;
        }
        if !allow_floor_retry
            && arq.tx.in_flight() > 0
            && self.floor.would_timeout_select_floor(floor_enabled)
        {
            return;
        }
        let seqs = arq.tx.get_retransmits(now);
        if !seqs.is_empty() {
            // COP-307: the attempt this timeout ends, taken so a retry still
            // queued behind the turnaround is not counted a second time.
            let ordinary = std::mem::take(&mut arq.ordinary_attempt);
            self.floor.timeout(floor_enabled);
            // One unanswered ordinary OFDM window steps the engaged
            // controller down one level, unless that timeout just handed
            // the level to the floor, which takes precedence.
            if ordinary && !self.floor.floor_active() {
                if let Some(rate) = self.arq.as_mut().and_then(|a| a.rate.as_mut()) {
                    rate.on_timeout();
                }
            }
        }
        if !seqs.is_empty() {
            // The window is one frame, so an older queued copy of the same
            // segment that never got keyed is superseded by this one.
            self.queue.retain(|f| f.kind != FrameKind::Data);
        }
        for seq in seqs {
            let Some(arq) = self.arq.as_mut() else {
                return;
            };
            let Some(data) = arq.tx.get_segment_data(seq).map(<[u8]>::to_vec) else {
                continue;
            };
            let _ = arq.tx.mark_retransmitted(seq, now);
            let Some(session) = self.session.as_ref() else {
                return;
            };
            if self.awaiting_first_ack {
                if let Some(cfm) = session.last_cfm.as_ref() {
                    self.queue.push_back(QueuedFrame {
                        level: None,
                        kind: FrameKind::Cfm,
                        mode: None,
                        bytes: cfm.to_bytes(),
                        retransmit: false,
                    });
                }
            }
            let bytes = session_data_frame(session, seq, &data);
            let level = self.retry_level(&bytes);
            self.queue.push_back(QueuedFrame {
                level: Some(level),
                kind: FrameKind::Data,
                mode: None,
                bytes,
                retransmit: true,
            });
        }
    }

    /// COP-307: the OFDM level for a retry of the in-flight segment, whose
    /// plain data frame is `bytes`. Without an engaged controller it is the
    /// segment's first-send level (the configured level on a fixed link).
    /// Engaged, it may step down towards the controller's level, to the most
    /// robust level whose one-codeword budget still holds the frame as
    /// `key` sends it; it never climbs above the first-send level.
    fn retry_level(&self, bytes: &[u8]) -> u8 {
        let Some(arq) = self.arq.as_ref() else {
            return self.core.speed_level();
        };
        let sent = arq.sent_level.unwrap_or_else(|| self.core.speed_level());
        let Some(rate) = arq.rate.as_ref() else {
            return sent;
        };
        let len = if self.session_compress() {
            self.core.encoded_payload_len(bytes)
        } else {
            self.core.encoded_payload_len_uncompressed(bytes)
        };
        rate.retry_level(sent, |l| {
            coppa_protocol::modem::max_payload_for_level(l).is_some_and(|budget| len <= budget)
        })
    }

    fn key_up(&mut self, now: Instant) {
        if self
            .last_decode
            .is_some_and(|t| now.saturating_duration_since(t) < self.config.turnaround)
        {
            return;
        }
        // COP-385 R4: after a turn frame, key nothing until a peer frame
        // answers it (`on_peer_frame`) or its reply deadline passes; R1 then
        // counts from the release.
        if self.turn_reply_pending(now) {
            return;
        }
        if self.busy_wait_holds(now) {
            return;
        }
        if self.peer_data_hold(now) {
            // COP-298 rule R1 (COP-384 on v1): the peer's direction owns the
            // channel. Key a reply (ACK, fragment progress reply, CONNECT_CFM)
            // and hold own
            // data, fragments and keepalives; cut no new chunk.
            // A hold that would outlast the session timeout lets a queued
            // keepalive (the only Control frame an established session
            // queues) key instead of holding it until the session times out.
            let is_reply = |f: &QueuedFrame| {
                matches!(
                    f.kind,
                    FrameKind::Ack | FrameKind::FragmentAck | FrameKind::Cfm
                )
            };
            // COP-385 R4: OFDM peer data arrived while own data waited. Key
            // one own data frame in this reply slot and keep the ACK queued.
            if self.turn_due
                && self
                    .queue
                    .iter()
                    .find(|f| is_reply(f))
                    .is_some_and(|f| f.kind == FrameKind::Ack)
            {
                if self.take_turn(now) {
                    return;
                }
                // No turn in this slot (the floor controller is on the
                // floor, or nothing could key): the turn is forfeited.
                self.turn_due = false;
                if !matches!(self.phase, Phase::Connected | Phase::Draining) {
                    // The turn's retry found the segment exhausted and
                    // ended the session; key its DISCONNECT as unheld.
                    if let Some(frame) = self.queue.pop_front() {
                        self.key(frame, now);
                    }
                    return;
                }
            }
            let reply = self.queue.iter().position(is_reply);
            let next = reply.or_else(|| {
                self.queue
                    .iter()
                    .position(|f| f.kind == FrameKind::Control)
                    .filter(|_| self.hold_outlasts_session(now))
            });
            if let Some(idx) = next {
                if let Some(frame) = self.queue.remove(idx) {
                    self.key(frame, now);
                }
                return;
            }
            // A finished local drain still ends the session at once: its
            // DISCONNECT keys at the turnaround, as an ACK would, so the
            // caller's `disconnect()` does not wait out the peer's backlog.
            let drained = self.phase == Phase::Draining
                && self.backlog.is_empty()
                && self.arq.as_ref().map_or(0, |a| a.tx.in_flight()) == 0;
            if !drained {
                return;
            }
            self.end_session(DisconnectReason::Local, now, true);
            if let Some(frame) = self.queue.pop_front() {
                self.key(frame, now);
            }
            return;
        }
        if let Some(frame) = self.queue.pop_front() {
            self.key(frame, now);
            return;
        }
        let draining = self.phase == Phase::Draining;
        if !(self.phase == Phase::Connected || draining) {
            return;
        }
        let in_flight = self.arq.as_ref().map_or(0, |a| a.tx.in_flight());
        if in_flight > 0 {
            return;
        }
        if !self.backlog.is_empty() {
            self.key_new_chunk(now);
        } else if draining {
            self.end_session(DisconnectReason::Local, now, true);
            if let Some(frame) = self.queue.pop_front() {
                self.key(frame, now);
            }
        }
    }

    fn key_new_chunk(&mut self, now: Instant) {
        let Some(seq) = self.arq.as_ref().map(|a| a.tx.next_seq()) else {
            return;
        };
        self.floor.prepare_data(seq);
        // COP-307: choose the level before cutting, and cut and key at it.
        let level = self.data_level();
        let take = self.fit_chunk_len(seq, level);
        let chunk: Vec<u8> = self.backlog.iter().take(take).copied().collect();
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let bytes = session_data_frame(session, seq, &chunk);
        if let Some(arq) = self.arq.as_mut() {
            arq.sent_level = Some(level);
        }
        if !self.key(
            QueuedFrame {
                level: Some(level),
                kind: FrameKind::Data,
                mode: None,
                bytes,
                retransmit: false,
            },
            now,
        ) {
            return;
        }
        self.backlog.drain(..take);
        if let Some(arq) = self.arq.as_mut() {
            let sent = arq.tx.send(chunk, now);
            debug_assert_eq!(sent.ok(), Some(seq), "ArqTx assigned an unexpected seq");
        }
    }

    /// Encode and start transmitting `frame`. Returns whether it was keyed.
    fn key(&mut self, frame: QueuedFrame, now: Instant) -> bool {
        if frame.kind == FrameKind::Fragment && self.fragment_tx.is_none() {
            // A stale fragment of an exchange that already ended.
            return false;
        }
        let data_level = frame.level.unwrap_or_else(|| self.core.speed_level());
        let mut mode = frame.mode.unwrap_or_else(|| self.floor.mode(data_level));
        // COP-307: ordinary OFDM data, neither the floor nor a recovery probe.
        let ordinary = frame.kind == FrameKind::Data
            && frame.mode.is_none()
            && matches!(mode, LinkPhyMode::Ofdm { .. })
            && !self.floor.floor_active();
        if frame.kind == FrameKind::Data
            && mode == LinkPhyMode::Floor
            && frame.bytes.len() > coppa_protocol::modem::floor::MAX_PAYLOAD
        {
            // A segment cut at the OFDM budget is in flight on the floor:
            // carry it as fragments under its sequence (COP-222), or, when
            // the peer cannot reassemble them, retry it on OFDM.
            if let Some(mut fragment) = self.start_fragments(&frame.bytes, now) {
                fragment.retransmit = frame.retransmit;
                return self.key(fragment, now);
            }
            mode = LinkPhyMode::Ofdm { level: data_level };
        }
        let encoded =
            match mode {
                LinkPhyMode::Floor => self.core.floor().encode(&frame.bytes).map_err(|_| {
                    EngineError::PayloadTooLarge {
                        len: frame.bytes.len(),
                        max: 40,
                    }
                }),
                // COP-300: the §15.1 envelope only while the session's
                // negotiated `compression` bit is set; raw otherwise, matching
                // `fit_chunk_len`'s measure.
                LinkPhyMode::Ofdm { level } if self.session_compress() => {
                    self.core.encode_bytes_with_level(&frame.bytes, level)
                }
                LinkPhyMode::Ofdm { level } => self
                    .core
                    .encode_uncompressed_with_level_and_codewords(&frame.bytes, level, 1),
                _ => unreachable!("unknown physical mode"),
            };
        match encoded {
            Ok(samples) => {
                // Capture is discontinuous while keyed. Discard both receive
                // histories so samples across a transmission are not joined.
                self.core.reconfigure(self.config.engine.clone());
                self.core.push_floor_samples(&[f32::NAN]);
                if self.phase != Phase::Closing {
                    self.tx_mode = Some(mode);
                }
                self.tx_samples.extend_from_slice(&samples);
                self.frames_tx += 1;
                if matches!(frame.kind, FrameKind::Data | FrameKind::Fragment) {
                    // COP-385 R4: own data keyed, in a turn or not; the turn
                    // is spent.
                    self.turn_due = false;
                }
                if let Some(s) = self.session.as_mut() {
                    s.touch(now);
                }
                let mut resent = frame.retransmit;
                match frame.kind {
                    FrameKind::Req => {
                        self.req_attempts = self.req_attempts.saturating_add(1);
                        self.req_keyed_at = Some(now);
                    }
                    FrameKind::Data => {
                        self.data_keyed_at = Some(now);
                        let mut segment_floor = self
                            .floor_negotiated()
                            .then(|| floor_policy::floor_rto_floor(self.config.turnaround));
                        if let LinkPhyMode::Ofdm { level } = mode {
                            // COP-307: an adapted OFDM attempt waits for its
                            // own airtime, a level-1 ACK and both turnarounds.
                            if self.config.adaptive_speed_level {
                                let profile = CoppaCore::select_ofdm_profile(
                                    self.core.speed_level(),
                                    self.core.cp_mode(),
                                    self.core.config().ofdm_band,
                                );
                                let adapted =
                                    arq::rto_floor(1, level, 1, self.config.turnaround, &profile);
                                segment_floor =
                                    Some(segment_floor.map_or(adapted, |f| f.max(adapted)));
                            }
                        }
                        if let Some(arq) = self.arq.as_mut() {
                            if let Some(floor) = segment_floor {
                                arq.tx.set_segment_floor(floor);
                            }
                            arq.ordinary_attempt = ordinary;
                            if let LinkPhyMode::Ofdm { level } = mode {
                                arq.tx_level = Some(level);
                            }
                        }
                    }
                    FrameKind::Fragment => {
                        let window = floor_policy::floor_rto_floor(self.config.turnaround);
                        if let Some(tx) = self.fragment_tx.as_mut() {
                            // The retransmission the first fragment replaces
                            // was already counted when it was queued.
                            let retry = tx.keyed;
                            tx.failed_exchanges = if tx.keyed {
                                tx.failed_exchanges.saturating_add(1)
                            } else {
                                0
                            };
                            tx.keyed = true;
                            let backoff = window.saturating_mul(1 << tx.failed_exchanges.min(2));
                            tx.deadline = now + backoff.min(Duration::from_secs(60)).max(window);
                            let seq = tx.id.seq;
                            self.data_keyed_at = Some(now);
                            if retry {
                                resent = true;
                                if let Some(arq) = self.arq.as_mut() {
                                    let _ = arq.tx.mark_retransmitted(seq, now);
                                }
                            }
                        }
                    }
                    FrameKind::Cfm => self.cfm_keyed_at = Some(now),
                    FrameKind::Ack | FrameKind::Control | FrameKind::FragmentAck => {}
                }
                if resent {
                    self.stats.frames_retransmitted += 1;
                }
                true
            }
            Err(e) => {
                // Every frame is sized by the link itself, so this is a bug.
                debug_assert!(false, "link frame failed to encode: {e}");
                if !matches!(self.phase, Phase::Idle | Phase::Closing) {
                    self.end_session(DisconnectReason::Local, now, false);
                }
                false
            }
        }
    }

    /// The largest prefix of the backlog that fits one codeword at this
    /// speed level, framed with `seq`. A private copy of the single-codeword
    /// algorithm in `coppa_daemon::tx_chunker::next_chunk_len`; unify after
    /// COP-110 (PR #204) lands.
    ///
    /// While a floor session is on the floor or probing, the segment is cut
    /// so its plain MAC PDU fits one floor frame and its encoded payload one
    /// level-1 codeword. Otherwise it is cut at the speed level's budget, and
    /// a larger segment in flight at fallback travels as floor fragments
    /// (COP-293, as coppad does). A session without bit 7 keeps the floor cut
    /// throughout, because nothing else can carry an oversized segment on
    /// the floor.
    ///
    /// `level` is the OFDM level the segment will key at (COP-307).
    fn fit_chunk_len(&self, seq: u8, level: u8) -> usize {
        let floor_cut =
            self.floor_negotiated() && (self.floor.floor_active() || !self.fragments_negotiated());
        let floor_limit = if floor_cut {
            let negotiated = self
                .session
                .as_ref()
                .and_then(|s| s.negotiated.as_ref())
                .map_or(40, |c| c.max_payload_size);
            floor_policy::floor_segment_limit(negotiated)
        } else {
            usize::MAX
        };
        // Floor-capable segments can be retransmitted on a level-1 recovery
        // probe. Bound both the raw floor PDU and its compressed OFDM payload.
        let level = if floor_cut { 1 } else { level };
        let budget = coppa_protocol::modem::max_payload_for_level(level).unwrap_or(0);
        let header = MacPdu::HEADER_SIZE + TRANSPORT_HEADER_SIZE;
        let optimistic = budget.saturating_sub(header + 1).max(1).min(floor_limit);
        // Only the first `optimistic` bytes can go in one chunk; copying the
        // whole backlog here would make a large send() quadratic.
        let rest: Vec<u8> = self.backlog.iter().take(optimistic).copied().collect();
        let Some(session) = self.session.as_ref() else {
            return 1;
        };
        // COP-300: measure what `key` sends, the envelope only while the
        // session's negotiated `compression` bit is set.
        let compress = self.session_compress();
        let fits = |c: &[u8]| {
            let frame = session_data_frame(session, seq, c);
            let len = if compress {
                self.core.encoded_payload_len(&frame)
            } else {
                self.core.encoded_payload_len_uncompressed(&frame)
            };
            len <= budget
        };
        let mut target = optimistic.min(rest.len());
        let mut rejected = None;
        while target > 1 && !fits(&rest[..target]) {
            rejected = Some(target);
            target /= 2;
        }
        if let Some(mut hi) = rejected {
            let mut lo = target;
            if lo > 1 || fits(&rest[..lo]) {
                while hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    if fits(&rest[..mid]) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                target = lo;
            }
        }
        target.max(1)
    }
}

/// Validate a callsign, mapping the error to [`LinkError::InvalidCallsign`].
fn parse_callsign(text: &str) -> Result<Callsign, LinkError> {
    Callsign::new(text).map_err(|source| LinkError::InvalidCallsign {
        callsign: text.to_owned(),
        source,
    })
}

/// One session data frame, as coppad's `session_stream_frame` with stream 0
/// (`crates/coppa-daemon/src/event_loop.rs`): the transport ACK fields stay
/// zero so a retransmission is byte-identical, and the transport
/// `session_id` is 0. `builders_emit_spec_21_vectors` pins it to SPEC §21,
/// and `crates/coppa-daemon/tests/link_interop.rs` runs it against coppad.
fn session_data_frame(session: &Session, seq: u8, data: &[u8]) -> Vec<u8> {
    let segment = TransportPdu::new_reliable(0, seq, 0, data.to_vec());
    MacPdu::new_data(
        session.remote.clone(),
        session.local.clone(),
        session.ssid,
        segment.to_bytes(),
    )
    .to_bytes()
}

/// The session ACK frame for everything `rx` holds, as coppad's
/// `session_ack_frame` (`crates/coppa-daemon/src/event_loop.rs`): with
/// `advice`, the decoded frame's recommended level as the optional SPEC §18.3
/// byte (COP-307), else the bare 7-byte transport ACK.
/// `builders_emit_spec_21_vectors` pins the bare form to SPEC §21, and
/// `crates/coppa-daemon/tests/link_interop.rs` runs it against coppad.
fn session_ack_frame(session: &Session, rx: &ArqRx, advice: Option<u8>) -> Vec<u8> {
    let (ack_num, bitmap) = rx.ack_info();
    let ack = match advice {
        Some(level) => TransportPdu::new_ack_with_rate(0, ack_num, bitmap, level),
        None => TransportPdu::new_ack(0, ack_num, bitmap),
    };
    MacPdu::new(
        MacFrameType::Ack,
        session.remote.clone(),
        session.local.clone(),
        session.ssid,
        ack.to_bytes(),
    )
    .to_bytes()
}

#[cfg(test)]
mod cop279_narrow_tests {
    use super::*;
    use crate::profiles::HF_NARROW;
    #[test]
    fn link_refuses_the_narrow_profile() {
        let mut config = LinkConfig::new("W1AW");
        config.engine = crate::EngineConfig::from_profile(&HF_NARROW);
        assert!(matches!(
            Link::new(config),
            Err(LinkError::NarrowProfileUnsupported)
        ));
    }
}
