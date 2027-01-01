//! WebSocket JSON API for web-based clients.

use base64::Engine as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

use crate::http_route;
use crate::HostEvent;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::{header, HeaderValue, StatusCode};

/// JSON message from a WebSocket client.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum WsClientMessage {
    /// Set station callsign.
    #[serde(rename = "mycall")]
    MyCall { callsign: String },
    /// Connect to remote station.
    #[serde(rename = "connect")]
    Connect { source: String, destination: String },
    /// Disconnect.
    #[serde(rename = "disconnect")]
    Disconnect,
    /// Send data.
    #[serde(rename = "send")]
    Send {
        data: String,
        #[serde(default)]
        encoding: DataEncoding,
    },
    /// Get status.
    #[serde(rename = "status")]
    Status,
    /// Opt in/out of periodic `spectrum` broadcast messages (Phase 4 Task 4).
    /// See [`WsServerMessage::Spectrum`]'s doc for why this is opt-in rather
    /// than broadcast to every client unconditionally.
    #[serde(rename = "spectrum")]
    Spectrum { enabled: bool },
    /// Opt in/out of periodic `audio_level` broadcast messages (COP-65). See
    /// [`WsServerMessage::AudioLevel`].
    #[serde(rename = "audio_level")]
    AudioLevel { enabled: bool },
    #[serde(rename = "log")]
    Log { enabled: bool },
    /// COP-83: key the TX-level calibration tone. `seconds` defaults to 10
    /// and must be greater than 0 and at most `status.max_tune_s`. Without
    /// `single_hz` the tone is 450 + 700 Hz on HF_NARROW and 700 + 1900 Hz
    /// on other profiles; with it, a single tone at that frequency (300-3000 Hz).
    /// Needs a callsign in force.
    #[serde(rename = "tune")]
    Tune {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seconds: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        single_hz: Option<f32>,
    },
    /// COP-83: pin the TX speed level every new frame uses, or clear the pin
    /// with `"auto"`. The level must be one of
    /// `status.speed_levels`.
    #[serde(rename = "set_speed_level")]
    SetSpeedLevel { level: SpeedLevelSetting },
    /// COP-121: send a chat message to the session peer. 1 to 512 UTF-8
    /// bytes with at least one non-whitespace character; needs a session
    /// whose peer accepts chat (`status.chat` is `true`). The message itself
    /// arrives as a `chat` push with `"state":"sending"`.
    #[serde(rename = "chat")]
    Chat { text: String },
    /// COP-121: the last [`CHAT_HISTORY_LEN`] chat messages since the daemon
    /// started, oldest first, each with its current state.
    #[serde(rename = "chat_history")]
    ChatHistory,
    /// COP-280: offer a file to the session peer. `data` is always base64:
    /// 1 to 65,536 bytes once decoded, at most 87,384 base64 characters.
    /// coppad computes the size and SHA-256 itself and sanitises `name`.
    /// Needs a session whose peer accepts application messages
    /// (`status.chat` is `true`) and no other outgoing transfer. The offer
    /// itself arrives as a `file_offer` push.
    #[serde(rename = "file_offer")]
    FileOffer { name: String, data: String },
    /// COP-280: accept an incoming file offer that is still waiting.
    #[serde(rename = "file_accept")]
    FileAccept { transfer_id: u64 },
    /// COP-280: decline an incoming file offer that is still waiting.
    #[serde(rename = "file_decline")]
    FileDecline { transfer_id: u64 },
    /// COP-280: stop a live transfer in either direction, or withdraw this
    /// station's own offer. On an incoming offer that is still waiting it
    /// acts as `file_decline`.
    #[serde(rename = "file_cancel")]
    FileCancel { transfer_id: u64 },
    /// COP-275: opt in to (or, with `false`, out of) the lossy
    /// [`WsServerMessage::Monitor`] stream: one message for every coppa MAC
    /// frame this station decodes or keys. Off by default for every client.
    #[serde(rename = "monitor")]
    Monitor { enabled: bool },
    /// COP-270: turn answering inbound calls on or off for the whole daemon,
    /// as VARA `LISTEN ON`/`OFF` does. Off ends a pending inbound attempt.
    /// Every client then gets a `listening` push when the value changed.
    #[serde(rename = "listen")]
    Listen { enabled: bool },
}

/// COP-83: the `level` of a `set_speed_level` request: a speed level, or the
/// string `"auto"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SpeedLevelSetting {
    /// Clear the pin. The TX level becomes the session controller's level when
    /// a session is up and its controller has engaged (only with
    /// `[session] adaptive_speed_level`), otherwise the rate loop's current level.
    Auto(AutoKeyword),
    /// Pin the TX level.
    Level(u8),
}

/// The literal `"auto"` of [`SpeedLevelSetting::Auto`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum AutoKeyword {
    #[serde(rename = "auto")]
    Auto,
}

/// COP-83: whether the TX speed level in force is pinned by `set_speed_level`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SpeedLevelMode {
    /// No manual speed-level pin. Sessionless, the rate loop sets the level.
    /// A connected session normally keeps its starting level. ACKs change it
    /// only with `[session] adaptive_speed_level` on (default `false`, COP-305).
    /// Clearing a pin can apply the rate loop's current level.
    Auto,
    /// Pinned by `set_speed_level`.
    Manual,
}

/// COP-210: the waveform a session frame used, for `status.phy_mode` and the
/// `phy_mode` push. Serialized as `"floor"` or `"ofdm:<level>"` (level 1-9).
/// Not the 4-bit PHY header field of the same name (SPEC §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PhyMode {
    /// The COP-190 low-rate floor waveform.
    Floor,
    /// OFDM at the given speed level.
    Ofdm { level: u8 },
}

impl PhyMode {
    /// The wire string: `"floor"` or `"ofdm:<level>"`.
    pub fn as_wire(&self) -> String {
        match self {
            PhyMode::Floor => "floor".to_owned(),
            PhyMode::Ofdm { level } => format!("ofdm:{level}"),
        }
    }

    /// Parse the wire string. Accepts `"floor"` and `"ofdm:1"` to `"ofdm:9"`.
    pub fn from_wire(text: &str) -> Option<Self> {
        if text == "floor" {
            return Some(PhyMode::Floor);
        }
        let digits = text.strip_prefix("ofdm:")?;
        if digits.len() != 1 {
            return None;
        }
        let level: u8 = digits.parse().ok()?;
        (1..=9).contains(&level).then_some(PhyMode::Ofdm { level })
    }
}

impl Serialize for PhyMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_wire())
    }
}

impl<'de> Deserialize<'de> for PhyMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        PhyMode::from_wire(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid phy_mode {text:?}: expected \"floor\" or \"ofdm:1\" to \"ofdm:9\""
            ))
        })
    }
}

impl JsonSchema for PhyMode {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "PhyMode".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "COP-210: the waveform a session frame used: \"floor\" or \"ofdm:<level>\".",
            "type": "string",
            "pattern": "^(floor|ofdm:[1-9])$"
        })
    }
}

/// COP-210: the waveform pair `status.phy_mode` reports. `tx` is the waveform
/// of the last session frame keyed; `rx` is the waveform of the last session
/// frame a session handler accepted. Both are `null` before session activity
/// and after the session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct PhyModeReport {
    #[serde(default)]
    pub tx: Option<PhyMode>,
    #[serde(default)]
    pub rx: Option<PhyMode>,
}

/// COP-83: the session ARQ link's state, for `status.link`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkStats {
    /// Segments sent and not yet acknowledged.
    pub in_flight: u8,
    /// Transmissions of the oldest in-flight segment minus one.
    pub retries: u8,
    /// Retransmissions allowed before the link gives up.
    pub max_retries: u8,
    /// Current retransmission timeout, ms.
    pub rto_ms: u64,
    /// COP-68 fade hold: retransmitting at a lower level.
    pub fade_hold: bool,
    /// Negotiated session mode: "rs12-6" or "off".
    pub fade_protection: String,
}

/// JSON message sent to a WebSocket client.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum WsServerMessage {
    /// Connection status update.
    #[serde(rename = "status")]
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        connected: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        remote_call: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        snr: Option<i32>,
        /// Current speed level (1-9) of the last decoded frame (decision 8).
        #[serde(skip_serializing_if = "Option::is_none")]
        level: Option<u8>,
        /// Carrier frequency offset (Hz) estimated on the last decoded frame
        /// (decision 8).
        #[serde(skip_serializing_if = "Option::is_none")]
        cfo: Option<f32>,
        /// `coppa_ml::CpGate`'s live short-CP recommendation: `Some(true)` =
        /// `CpRecommendation::ShortCp`, `Some(false)` = `CpRecommendation::
        /// LongCp`, `None` = `[engine] cp_gate_enabled` is off or no frame has
        /// decoded yet. Measurement/telemetry only -- does not mean the daemon
        /// has switched (or will switch) CP profile. See `BENCHMARKS.md`'s
        /// "Short-CP coherence-time lever" section (2026-07-25 `CpGate` daemon
        /// wiring entry).
        #[serde(skip_serializing_if = "Option::is_none")]
        short_cp_ok: Option<bool>,
        /// COP-2: count of distinct CP-mode desync episodes the daemon has observed
        /// since start (`EventLoop::check_cp_desync`). A non-zero value means this
        /// station has, at least once, been transmitting a waveform its peer could
        /// not decode -- see that method's doc for the two conditions. `0` is the
        /// healthy value and the only one an operator should ever see.
        ///
        /// Always serialized (not `skip_serializing_if`), unlike `short_cp_ok`: an
        /// absent field is indistinguishable from "no episodes" to a client, and the
        /// whole point of surfacing this is that the daemon used to report a healthy
        /// station through every operator-facing channel while the link was dead.
        ///
        /// `#[serde(default)]` on the READ side only: a client built against this
        /// version still always SERIALIZES the field (no `skip_serializing_if`
        /// above), but deserializing an older daemon's reply (or a persisted
        /// pre-COP-2 status message) that lacks it must not fail outright --
        /// default to `0`, the healthy value, rather than erroring the whole
        /// message over one new telemetry field.
        #[serde(default)]
        cp_desync_episodes: u32,
        /// COP-83: PTT state the daemon last commanded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ptt: Option<bool>,
        /// COP-83: milliseconds PTT has been keyed, computed when the reply
        /// is built. Present only while `ptt` is true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ptt_keyed_ms: Option<u64>,
        /// COP-83: last `busy` push value (RX-band occupancy).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        busy: Option<bool>,
        /// COP-83: true while a transmission is held by
        /// `[station_id] busy_hold_ms` for a clear channel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waiting_for_clear_channel: Option<bool>,
        /// COP-83: host bytes not yet sent or acknowledged (the VARA `BUFFER`
        /// count).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buffer: Option<u64>,
        /// COP-83: speed level our next frame is encoded at. `level` is the
        /// peer's, as decoded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_level: Option<u8>,
        /// COP-83: `auto` (no manual speed-level pin) or `manual` (pinned by
        /// `set_speed_level`). It reports only whether a level is pinned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_level_mode: Option<SpeedLevelMode>,
        /// COP-83: levels `set_speed_level` accepts on this engine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_levels: Option<Vec<u8>>,
        /// COP-83: callsign in force; absent when none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mycall: Option<String>,
        /// COP-83: `[radio] max_tx_duration_s`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_tx_s: Option<u64>,
        /// COP-83: longest TUNE accepted, in seconds: the smaller of
        /// `max_tx_s` and 120.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_tune_s: Option<u64>,
        /// COP-83: milliseconds since the daemon's event loop last completed
        /// its 500 ms housekeeping tick or a busy-channel wait step, computed
        /// when the reply is built.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loop_age_ms: Option<u64>,
        /// COP-83: the same snapshot the `heard` push carries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heard: Option<Vec<HeardStation>>,
        /// COP-83: the session ARQ link; absent without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<Box<LinkStats>>,
        /// COP-121: `true` while a session that negotiated chat is up,
        /// `false` while a session without it is up, absent with no session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<bool>,
        /// COP-210: the waveform of the last session frame keyed (`tx`) and
        /// accepted (`rx`). Present once the daemon has published; both
        /// members are `null` with no session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phy_mode: Option<PhyModeReport>,
        /// COP-280: live file transfers (at most one each way) with their
        /// current state and byte count; absent when there are none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileSummary>,
        /// COP-270: `true` while the daemon answers inbound calls. Present
        /// once the daemon has published; absent means unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listening: Option<bool>,
    },
    /// Data received from remote station.
    #[serde(rename = "data")]
    Data {
        data: String,
        #[serde(default)]
        encoding: DataEncoding,
    },
    /// Error message.
    #[serde(rename = "error")]
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
    },
    /// Sent once after successful authentication (COP-178 adds the three
    /// separate version fields). Clients must ignore fields they do not
    /// know; a field missing from an older server means unknown, not zero.
    #[serde(rename = "hello")]
    Hello {
        /// Legacy alias of `host_api_version`.
        version: u32,
        /// Human-readable `coppa <crate version>`; do not parse it.
        server: String,
        /// The crate semver, e.g. `0.12.0`. Absent (`None`) from a server
        /// older than 0.12.0: unknown, not empty.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crate_version: Option<String>,
        /// The air-protocol version (`docs/SPEC.md` §0.3). Absent from a
        /// server older than 0.12.0: unknown, not zero.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        air_protocol_version: Option<u32>,
        /// The host-API version (`docs/HOST-API.md`). Absent from a server
        /// older than 0.12.0: unknown, not zero (`version` carries the same
        /// number there).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_api_version: Option<u32>,
    },
    #[serde(rename = "ack")]
    Ack { id: u64 },
    #[serde(rename = "session")]
    Session {
        state: SessionState,
        #[serde(skip_serializing_if = "Option::is_none")]
        remote_call: Option<String>,
    },
    #[serde(rename = "ptt")]
    Ptt { state: bool },
    #[serde(rename = "busy")]
    Busy { state: bool },
    #[serde(rename = "snr")]
    Snr { db: i32 },
    #[serde(rename = "level")]
    Level { level: u8 },
    #[serde(rename = "heard")]
    Heard { stations: Vec<HeardStation> },
    /// COP-83: host bytes not yet sent or acknowledged, sent when the count
    /// changes (the same moment VARA `BUFFER` goes out). Reliable.
    #[serde(rename = "buffer")]
    Buffer { bytes: u64 },
    /// COP-83: the TX speed level our next frame uses and whether it is pinned, sent
    /// whenever either changes. Reliable.
    #[serde(rename = "speed_level")]
    SpeedLevel { level: u8, mode: SpeedLevelMode },
    /// COP-210: the session waveform pair, sent when `tx` or `rx` has
    /// changed (within one 500 ms tick), and at once with both `null` when
    /// the session ends. Reliable.
    #[serde(rename = "phy_mode")]
    PhyMode {
        tx: Option<PhyMode>,
        rx: Option<PhyMode>,
    },
    /// COP-270: the daemon-wide listening switch changed, by any host.
    /// Reliable.
    #[serde(rename = "listening")]
    Listening { state: bool },
    #[serde(rename = "log")]
    Log {
        level: String,
        message: String,
        timestamp_ms: u64,
    },
    #[serde(rename = "decode_fail")]
    DecodeFail { count: u64, timestamp_ms: u64 },
    /// Opt-in 128-bin spectrum of the engine's current occupied band.
    /// Bins span [freq_low_hz, freq_high_hz), lowest frequency first.
    #[serde(rename = "spectrum")]
    Spectrum {
        freq_low_hz: f32,
        freq_high_hz: f32,
        /// 128 log-magnitude (dB) bins spanning the reported occupied band.
        /// A wider waveform uses wider bins at the same bin count.
        bins: Vec<f32>,
        /// Wall-clock time this spectrum was computed (Unix epoch, ms).
        timestamp_ms: u64,
    },
    /// RX/TX audio level (COP-65): `rx` once per 100 ms of received audio (not
    /// while transmitting), `tx` once per transmission. Opt-in per client
    /// (`WsClientMessage::AudioLevel { enabled: true }`), like `spectrum`,
    /// because it is periodic. Named `audio_level`, not `level`, because
    /// `status`'s `level` is the speed level.
    ///
    /// Full scale is sample value 1.0 for every dBFS field. The daemon computes
    /// these in `crates/coppa-daemon/src/level_meter.rs`.
    #[serde(rename = "audio_level")]
    AudioLevel {
        /// `rx`: one 100 ms window of raw received audio. `tx`: one whole
        /// transmission as queued for the sound card, including any prepended
        /// station-ID frame.
        direction: AudioLevelDirection,
        /// `20·log10(max |s|)` over the span, floored at -120.0, rounded to
        /// 0.1 dB.
        peak_dbfs: f32,
        /// `20·log10(sqrt(mean(s²)))` over the span, floored at -120.0, rounded
        /// to 0.1 dB. A full-scale sine reads -3.0 (no AES17 +3 dB correction).
        rms_dbfs: f32,
        /// Fraction (0.0-1.0) of samples in the span with `|s| >= 0.99`.
        /// Non-finite samples count as clipped.
        clip_fraction: f32,
        /// `rx`: the daemon's hysteresis state after this window. `tx`:
        /// `clipping` if any sample of the transmission is clipped, else `ok`
        /// (never `underdrive`).
        state: AudioLevelState,
        /// Audio span this reading covers: 100 for `rx`, the transmission's
        /// length for `tx`.
        duration_ms: u32,
        /// Wall-clock time this message was produced (Unix epoch, ms).
        timestamp_ms: u64,
    },
    /// COP-121: a chat message this station queued (`"direction":"out"`)
    /// or received (`"direction":"in"`). Reliable.
    #[serde(rename = "chat")]
    Chat(ChatEntry),
    /// COP-121: an outgoing chat message's state became `delivered` or
    /// `failed` (`reason` with `failed`). Reliable.
    #[serde(rename = "chat_receipt")]
    ChatReceipt {
        /// This station's id for the message (the `chat` push's).
        message_id: u64,
        /// `delivered` or `failed`.
        state: ChatState,
        /// Why the message failed; absent unless `state` is `failed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Wall-clock time the state changed (Unix epoch, ms).
        timestamp_ms: u64,
    },
    /// COP-121: reply to `chat_history`: the last [`CHAT_HISTORY_LEN`] chat
    /// messages since the daemon started, oldest first.
    #[serde(rename = "chat_history")]
    ChatHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        messages: Vec<ChatEntry>,
    },
    /// COP-280: this station queued an offer (`"direction":"out"`,
    /// `"state":"offered"`), refused a `file_offer` request after its `ack`
    /// (`"state":"failed"` with `reason`), or received an offer
    /// (`"direction":"in"`, `"state":"offered"`). Reliable.
    #[serde(rename = "file_offer")]
    FileOffer(FileOfferEntry),
    /// COP-280: a transfer changed state: `accepted`, or a final state.
    /// Every transfer ends with exactly one `file_state` in a final state.
    /// Reliable.
    #[serde(rename = "file_state")]
    FileState {
        /// This station's id for the transfer (the `file_offer` push's).
        transfer_id: u64,
        /// `out` (sending) or `in` (receiving).
        direction: FileDirection,
        /// `accepted`, or a final state.
        state: FileTransferState,
        /// Why the transfer ended; present with every final state except
        /// `delivered` and `complete`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Wall-clock time the state changed (Unix epoch, ms).
        timestamp_ms: u64,
    },
    /// COP-280: the sender's peer acknowledged more file bytes
    /// (`"direction":"out"`), or the receiver got more file bytes
    /// (`"direction":"in"`). At most one per acknowledged or delivered
    /// segment; the sender's last one has `bytes` equal to `size`. Reliable.
    #[serde(rename = "file_progress")]
    FileProgress {
        /// This station's id for the transfer.
        transfer_id: u64,
        /// `out` (sending) or `in` (receiving).
        direction: FileDirection,
        /// File bytes acknowledged (sender) or received (receiver) so far.
        bytes: u32,
        /// The file's size in bytes.
        size: u32,
    },
    /// COP-280: the receiver has every byte and the SHA-256 matches. Carries
    /// the whole file as base64; coppad writes nothing to disk and keeps no
    /// copy. Goes once, to the clients connected at that moment. Reliable.
    #[serde(rename = "file_complete")]
    FileComplete {
        /// This station's id for the transfer.
        transfer_id: u64,
        /// The sanitised file name.
        name: String,
        /// The file's size in bytes.
        size: u32,
        /// The file's SHA-256, 64 lowercase hex digits.
        sha256: String,
        /// The whole file, base64.
        data: String,
        /// Always `base64`.
        encoding: DataEncoding,
        /// The session peer's callsign.
        remote_call: String,
        /// Wall-clock time the file completed (Unix epoch, ms).
        timestamp_ms: u64,
    },
    /// COP-275: one coppa MAC frame this station decoded (`"direction":"rx"`)
    /// or keyed (`"direction":"tx"`), including frames between other
    /// stations. Sent only to a client that sent `monitor` with `enabled:
    /// true`. Lossy, like `spectrum`: a slow client skips messages.
    #[serde(rename = "monitor")]
    Monitor(MonitorFrame),
}

/// COP-280: which way a file transfer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileDirection {
    /// Sent by this station.
    Out,
    /// Received from the session peer.
    In,
}

/// COP-280: a file transfer's state. `delivered` (sender), `complete`
/// (receiver), `declined`, `unanswered`, `cancelled` and `failed` are final.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileTransferState {
    /// Offered; the receiver has not answered yet.
    Offered,
    /// The receiver accepted; file data is flowing.
    Accepted,
    /// Sender: the peer's coppad acknowledged every byte.
    Delivered,
    /// Receiver: every byte arrived and the SHA-256 matches.
    Complete,
    /// The receiver declined the offer.
    Declined,
    /// Nobody answered the offer within 120 seconds.
    Unanswered,
    /// A client on either station cancelled the transfer.
    Cancelled,
    /// Refused, or the transfer could not finish.
    Failed,
}

impl FileTransferState {
    /// `true` for the final states: `delivered`, `complete`, `declined`,
    /// `unanswered`, `cancelled` and `failed`.
    pub fn is_final(self) -> bool {
        !matches!(self, Self::Offered | Self::Accepted)
    }
}

/// COP-280: one file offer, as the `file_offer` push carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileOfferEntry {
    /// The `file_offer` request's id, echoed only to the originating
    /// WebSocket client on its outgoing offer or a refusal after the ack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<u64>,
    /// This station's id for the transfer; ids are per station and start at
    /// 1 each time the daemon starts.
    pub transfer_id: u64,
    /// `out` (offered by this station) or `in` (offered by the peer).
    pub direction: FileDirection,
    /// The sanitised file name.
    pub name: String,
    /// The file's size in bytes.
    pub size: u32,
    /// The file's SHA-256, 64 lowercase hex digits; empty only on a refused
    /// (`failed`) request.
    pub sha256: String,
    /// The session peer's callsign.
    pub remote_call: String,
    /// Wall-clock time the offer was queued, refused or received (Unix
    /// epoch, ms).
    pub timestamp_ms: u64,
    /// `offered`, or `failed` for a refused request.
    pub state: FileTransferState,
    /// Why the request was refused; absent unless `state` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// COP-280: one live file transfer, as `status.files` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileSummary {
    /// This station's id for the transfer.
    pub transfer_id: u64,
    /// `out` (sending) or `in` (receiving).
    pub direction: FileDirection,
    /// The sanitised file name.
    pub name: String,
    /// The file's size in bytes.
    pub size: u32,
    /// The file's SHA-256, 64 lowercase hex digits.
    pub sha256: String,
    /// The session peer's callsign.
    pub remote_call: String,
    /// `offered` or `accepted`.
    pub state: FileTransferState,
    /// File bytes acknowledged (sender) or received (receiver) so far.
    pub bytes: u32,
}

/// COP-280: the live file transfers, at most one outgoing and one incoming,
/// shared between the daemon (which writes it before each file push) and
/// the WebSocket task (which answers `status` and pre-checks file requests
/// from it).
#[derive(Debug, Clone, Default)]
pub struct FileBoard {
    outgoing: Option<FileSummary>,
    incoming: Option<FileSummary>,
}

impl FileBoard {
    fn slot(&mut self, direction: FileDirection) -> &mut Option<FileSummary> {
        match direction {
            FileDirection::Out => &mut self.outgoing,
            FileDirection::In => &mut self.incoming,
        }
    }

    /// Store `summary` as its direction's live transfer. A summary in a
    /// final state removes that direction's entry instead, when the entry
    /// has the same `transfer_id`.
    pub fn upsert(&mut self, summary: FileSummary) {
        let slot = self.slot(summary.direction);
        if summary.state.is_final() {
            if slot
                .as_ref()
                .is_some_and(|s| s.transfer_id == summary.transfer_id)
            {
                *slot = None;
            }
        } else {
            *slot = Some(summary);
        }
    }

    /// Remove transfer `transfer_id`, whichever way it goes.
    pub fn remove(&mut self, transfer_id: u64) {
        for slot in [&mut self.outgoing, &mut self.incoming] {
            if slot.as_ref().is_some_and(|s| s.transfer_id == transfer_id) {
                *slot = None;
            }
        }
    }

    /// The live transfers, outgoing first.
    pub fn snapshot(&self) -> Vec<FileSummary> {
        self.outgoing
            .iter()
            .chain(self.incoming.iter())
            .cloned()
            .collect()
    }

    /// The live outgoing transfer.
    pub fn outgoing(&self) -> Option<&FileSummary> {
        self.outgoing.as_ref()
    }

    /// The live incoming transfer.
    pub fn incoming(&self) -> Option<&FileSummary> {
        self.incoming.as_ref()
    }

    /// Refuse a `file_offer` while an outgoing transfer is live.
    pub fn check_offer(&self) -> Result<(), String> {
        use coppa_protocol::app_file::file_reason;
        match self.outgoing {
            Some(_) => Err(file_reason::OUTGOING_BUSY.to_owned()),
            None => Ok(()),
        }
    }

    /// Refuse a `file_accept` or `file_decline` unless `transfer_id` is an
    /// incoming offer that is still waiting.
    pub fn check_answer(&self, transfer_id: u64) -> Result<(), String> {
        use coppa_protocol::app_file::file_reason;
        match &self.incoming {
            Some(s) if s.transfer_id == transfer_id && s.state == FileTransferState::Offered => {
                Ok(())
            }
            _ => Err(file_reason::no_offer_waiting(transfer_id)),
        }
    }

    /// Refuse a `file_cancel` unless `transfer_id` is live in either
    /// direction.
    pub fn check_cancel(&self, transfer_id: u64) -> Result<(), String> {
        use coppa_protocol::app_file::file_reason;
        if self.snapshot().iter().any(|s| s.transfer_id == transfer_id) {
            Ok(())
        } else {
            Err(file_reason::no_transfer(transfer_id))
        }
    }
}

/// COP-280: check a `file_offer` request's `data` and decode it. The
/// base64 length is checked before decoding, so an oversized request costs
/// no decode. Each error is the `error.message` the request gets.
///
/// # Errors
///
/// More than [`coppa_protocol::app_file::FILE_MAX_BASE64_LEN`] characters,
/// invalid base64 (the `send` request's `Invalid base64: ...` wording), or a
/// decoded size outside 1 to 65,536 bytes.
pub fn decode_file_offer(data: &str) -> Result<Vec<u8>, String> {
    use coppa_protocol::app_file::{check_file_size, file_reason, FILE_MAX_BASE64_LEN};
    if data.len() > FILE_MAX_BASE64_LEN {
        return Err(file_reason::BASE64_TOO_LONG.to_owned());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("Invalid base64: {e}"))?;
    check_file_size(bytes.len()).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// COP-275: which way a monitored frame went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MonitorDirection {
    /// This station decoded the frame.
    Rx,
    /// This station keyed the frame.
    Tx,
}

/// COP-275: a monitored frame's MAC frame type, by its wire name. A client
/// must ignore a kind it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MonitorFrameKind {
    /// Session data (the payload after the 7-byte transport header).
    Data,
    /// Session acknowledgement.
    Ack,
    /// Connect request.
    ConnectReq,
    /// Connect acknowledgement.
    ConnectAck,
    /// Connect confirmation.
    ConnectCfm,
    /// Disconnect.
    Disconnect,
    /// Station identification beacon; source and destination are both the
    /// sender.
    Beacon,
    /// Session keepalive.
    Keepalive,
    /// Relay frame.
    Relay,
    /// Connectionless datagram; the destination is empty for a broadcast.
    Datagram,
    /// One RS(12,6) fade-protection frame of a 12-frame burst.
    OuterData,
    /// A floor-waveform fragment.
    FloorFragment,
    /// A floor-waveform fragment acknowledgement.
    FloorFragmentAck,
}

/// COP-275: the waveform a monitored frame was carried on. A client must
/// ignore a value it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MonitorWaveform {
    /// The OFDM waveform at one of the speed levels.
    Ofdm,
    /// The robust floor waveform, which has no speed level.
    Floor,
}

/// COP-275: one coppa MAC frame, as the `monitor` message carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonitorFrame {
    /// `rx`: this station decoded the frame. `tx`: this station keyed it.
    pub direction: MonitorDirection,
    /// Wall-clock time (Unix epoch, ms) this station decoded the frame
    /// (`rx`) or keyed the transmission that carries it (`tx`).
    pub timestamp_ms: u64,
    /// The MAC header's source callsign.
    pub source: String,
    /// The MAC header's destination callsign; empty for a broadcast
    /// datagram.
    pub destination: String,
    /// The MAC header's SSID, 0 to 15.
    pub ssid: u8,
    /// The MAC frame type.
    pub kind: MonitorFrameKind,
    /// `ofdm` or `floor`.
    pub waveform: MonitorWaveform,
    /// OFDM frames only: the speed level the transmitting station encoded
    /// at. Absent for floor frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_level: Option<u8>,
    /// Received OFDM frames only: S/N in whole dB, rounded as the `snr`
    /// message rounds it. Absent for `tx` and for floor frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snr_db: Option<i32>,
    /// Bytes after the 14-byte MAC header. For `data`, the 7-byte transport
    /// header is excluded too, so the value equals the bytes the sending
    /// host wrote.
    pub payload_bytes: u32,
    /// `data` and `datagram` only: the payload, when it is valid UTF-8 and
    /// not empty. Never present together with `base64`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `data` and `datagram` only: the payload in standard base64, when it
    /// is not valid UTF-8. Never present together with `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}

impl MonitorFrame {
    /// Sets `text` when `bytes` is valid UTF-8, otherwise `base64`; neither
    /// when `bytes` is empty. Clears whichever of the two it does not set.
    pub fn set_content(&mut self, bytes: &[u8]) {
        self.text = None;
        self.base64 = None;
        if bytes.is_empty() {
            return;
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => self.text = Some(text.to_owned()),
            Err(_) => {
                self.base64 = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
            }
        }
    }
}

/// COP-121: which way a chat message went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ChatDirection {
    /// Sent by this station.
    Out,
    /// Received from the session peer.
    In,
}

/// COP-121: a chat message's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ChatState {
    /// Queued; the peer has not acknowledged its last byte yet.
    Sending,
    /// The peer's ARQ ACK covered the message's last byte.
    Delivered,
    /// Refused, or the session ended before the peer acknowledged it.
    Failed,
    /// Received from the peer.
    Received,
}

/// COP-121: one chat message, as the `chat` push, the `chat_history` reply
/// and [`ChatLog`] carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatEntry {
    /// This station's id for the message; ids are per station and start at 1
    /// each time the daemon starts.
    pub message_id: u64,
    /// `out` (sent) or `in` (received).
    pub direction: ChatDirection,
    /// The message text.
    pub text: String,
    /// The session peer's callsign.
    pub remote_call: String,
    /// Wall-clock time the message was queued or received (Unix epoch, ms).
    pub timestamp_ms: u64,
    /// Current state.
    pub state: ChatState,
    /// Why the message failed; absent unless `state` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// COP-121: how many chat messages [`ChatLog`] keeps.
pub const CHAT_HISTORY_LEN: usize = 100;

/// COP-121: the last [`CHAT_HISTORY_LEN`] chat messages, oldest first, shared
/// between the daemon (which writes it before each `chat` or `chat_receipt`
/// push) and the WebSocket task (which answers `chat_history` from it).
#[derive(Debug, Clone, Default)]
pub struct ChatLog {
    entries: std::collections::VecDeque<ChatEntry>,
}

impl ChatLog {
    /// Append `entry`, dropping the oldest once the log holds
    /// [`CHAT_HISTORY_LEN`] messages.
    pub fn push(&mut self, entry: ChatEntry) {
        while self.entries.len() >= CHAT_HISTORY_LEN {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Set message `message_id`'s state and reason. Returns `false` when the
    /// log no longer holds it.
    pub fn update(&mut self, message_id: u64, state: ChatState, reason: Option<String>) -> bool {
        match self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.message_id == message_id)
        {
            Some(entry) => {
                entry.state = state;
                entry.reason = reason;
                true
            }
            None => false,
        }
    }

    /// Every message held, oldest first.
    pub fn snapshot(&self) -> Vec<ChatEntry> {
        self.entries.iter().cloned().collect()
    }
}

/// Version of the JSON text protocol announced after authentication: the
/// host-API version ([`coppa_engine::HOST_API_VERSION`], COP-178).
pub const PROTOCOL_VERSION: u32 = coppa_engine::HOST_API_VERSION;

impl WsServerMessage {
    /// The `hello` this build sends after authentication: the legacy
    /// `version`/`server` pair plus the crate semver, air-protocol version
    /// and host-API version as separate fields (COP-178).
    pub fn hello() -> Self {
        WsServerMessage::Hello {
            version: PROTOCOL_VERSION,
            server: format!("coppa {}", env!("CARGO_PKG_VERSION")),
            crate_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            air_protocol_version: Some(u32::from(coppa_engine::AIR_PROTOCOL_VERSION)),
            host_api_version: Some(coppa_engine::HOST_API_VERSION),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DataEncoding {
    #[default]
    Utf8,
    Base64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Connected,
    Disconnected,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HeardStation {
    pub call: String,
    pub last_heard_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr_db: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    /// COP-120: Maidenhead grid decoded from a received station-ID beacon.
    /// Absent (`None`) for session peers, which carry no grid, and for
    /// beacons whose payload failed to decode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<String>,
}

/// Optional correlation id applies to every request without changing its shape.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub message: WsClientMessage,
}

impl WsServerMessage {
    /// Encode decoded bytes without replacing invalid UTF-8 sequences.
    pub fn data_from_bytes(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self::Data {
                data: text.to_owned(),
                encoding: DataEncoding::Utf8,
            },
            Err(_) => Self::Data {
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                encoding: DataEncoding::Base64,
            },
        }
    }

    /// COP-280: the `file_complete` push for the finished file `data`,
    /// base64-encoded with the standard engine.
    pub fn file_complete(
        transfer_id: u64,
        name: String,
        size: u32,
        sha256: String,
        data: &[u8],
        remote_call: String,
        timestamp_ms: u64,
    ) -> Self {
        Self::FileComplete {
            transfer_id,
            name,
            size,
            sha256,
            data: base64::engine::general_purpose::STANDARD.encode(data),
            encoding: DataEncoding::Base64,
            remote_call,
            timestamp_ms,
        }
    }
}

/// Disposable telemetry alone may use the lossy broadcast path.
fn is_lossy_telemetry(message: &WsServerMessage) -> bool {
    matches!(
        message,
        WsServerMessage::Spectrum { .. }
            | WsServerMessage::AudioLevel { .. }
            | WsServerMessage::Log { .. }
            | WsServerMessage::DecodeFail { .. }
            | WsServerMessage::Monitor(_)
    )
}

const RELIABLE_QUEUE_DEPTH: usize = 256;
struct ReliableClient {
    tx: mpsc::Sender<WsServerMessage>,
    close: tokio::sync::watch::Sender<bool>,
}
type ClientRegistry = Arc<Mutex<HashMap<u32, ReliableClient>>>;

/// Nonblocking reliable fan-out. Overflow disconnects the lagging client.
#[derive(Clone)]
pub struct WsPush {
    clients: ClientRegistry,
}
impl WsPush {
    pub fn push(&self, message: &WsServerMessage) {
        assert!(
            !is_lossy_telemetry(message),
            "telemetry belongs on the broadcast path"
        );
        self.push_each(|_| message.clone());
    }

    /// Broadcast an offer with the request id attached only for its requester.
    pub fn push_file_offer(&self, offer: FileOfferEntry, requester: Option<(u32, u64)>) {
        self.push_each(|client_id| {
            let mut offer = offer.clone();
            offer.request_id = requester
                .filter(|&(request_client, _)| request_client == client_id)
                .map(|(_, request_id)| request_id);
            WsServerMessage::FileOffer(offer)
        });
    }

    fn push_each(&self, message: impl Fn(u32) -> WsServerMessage) {
        self.clients
            .lock()
            .unwrap()
            .retain(|id, client| match client.tx.try_send(message(*id)) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        client_id = id,
                        "WebSocket reliable queue full, disconnecting client"
                    );
                    let _ = client.close.send(true);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
    }

    /// COP-270: send `message` to the one client `client_id` names. Returns
    /// `false` when no such WebSocket client is connected (for example, a
    /// VARA command-port id). Overflow disconnects the client, as in
    /// [`WsPush::push`].
    pub fn push_to(&self, client_id: u32, message: &WsServerMessage) -> bool {
        assert!(
            !is_lossy_telemetry(message),
            "telemetry belongs on the broadcast path"
        );
        let mut clients = self.clients.lock().unwrap();
        let Some(client) = clients.get(&client_id) else {
            return false;
        };
        match client.tx.try_send(message.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    client_id,
                    "WebSocket reliable queue full, disconnecting client"
                );
                let _ = client.close.send(true);
                clients.remove(&client_id);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                clients.remove(&client_id);
                false
            }
        }
    }
}

/// Which audio stream an [`WsServerMessage::AudioLevel`] reading measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AudioLevelDirection {
    /// Received audio (sound-card input).
    Rx,
    /// Transmitted audio (as Coppa queues it for the sound-card output).
    Tx,
}

/// Level state carried by [`WsServerMessage::AudioLevel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AudioLevelState {
    /// Level is usable.
    Ok,
    /// Samples are reaching full scale.
    Clipping,
    /// RX input is too quiet (RX only).
    Underdrive,
}

/// Maximum number of concurrent WebSocket client connections.
const MAX_CONCURRENT_CONNECTIONS: usize = 16;

/// First WebSocket client ID. VARA command-port IDs count from 1 and data-port
/// IDs from `0x8000_0001`; starting here keeps the three ranges apart, so the
/// daemon's reply to one command-port client can never be addressed by a
/// WebSocket client's ID.
pub const FIRST_CLIENT_ID: u32 = 0x4000_0001;

/// Maximum size (bytes) of a complete WebSocket message we will buffer.
const MAX_WS_MESSAGE_SIZE: usize = 1 << 20; // 1 MiB

/// Maximum size (bytes) of a single WebSocket frame.
const MAX_WS_FRAME_SIZE: usize = 256 * 1024;

/// Live status snapshot the daemon updates as frames decode (and as
/// connect/disconnect events happen), read by [`WebSocketServer::run`] whenever a
/// client sends a `status` request. Phase 3 Task 7 / decision 8: "WebSocket
/// `status` reply carries real values (connected, snr, level, cfo)" — before this,
/// every `status` reply was a hardcoded `connected: false` placeholder.
#[derive(Debug, Clone, Default)]
pub struct WsStatus {
    pub connected: bool,
    pub remote_call: Option<String>,
    pub snr: Option<i32>,
    pub level: Option<u8>,
    pub cfo: Option<f32>,
    /// See `WsServerMessage::Status::short_cp_ok`'s doc.
    pub short_cp_ok: Option<bool>,
    /// See `WsServerMessage::Status::cp_desync_episodes`'s doc.
    pub cp_desync_episodes: u32,
    /// COP-83: PTT state the daemon last commanded.
    pub ptt: Option<bool>,
    /// COP-83: when PTT was keyed; `status.ptt_keyed_ms` is its age.
    pub ptt_since: Option<std::time::Instant>,
    /// COP-83: last `busy` push value.
    pub busy: Option<bool>,
    /// COP-83: a transmission is waiting for a clear channel.
    pub waiting_for_clear_channel: Option<bool>,
    /// COP-83: host bytes not yet sent or acknowledged.
    pub buffer: Option<u64>,
    /// COP-83: speed level our next frame is encoded at.
    pub speed_level: Option<u8>,
    /// COP-83: whether `speed_level` is pinned (`manual`) or not (`auto`).
    pub speed_level_mode: Option<SpeedLevelMode>,
    /// COP-83: levels `set_speed_level` accepts.
    pub speed_levels: Option<Vec<u8>>,
    /// COP-83: callsign in force.
    pub mycall: Option<String>,
    /// COP-83: `[radio] max_tx_duration_s`.
    pub max_tx_s: Option<u64>,
    /// COP-83: longest TUNE accepted, seconds. `Some` once the daemon has
    /// published, which turns on the WS task's `tune` checks.
    pub max_tune_s: Option<u64>,
    /// COP-83: when the event loop last ticked; `status.loop_age_ms` is its
    /// age.
    pub loop_heartbeat: Option<std::time::Instant>,
    /// COP-83: the `heard` push's snapshot.
    pub heard: Option<Vec<HeardStation>>,
    /// COP-83: the session ARQ link.
    pub link: Option<LinkStats>,
    /// COP-121: whether the session negotiated chat; `None` with no session.
    pub chat: Option<bool>,
    /// COP-210: the session waveform pair; `Some` once the daemon has
    /// published.
    pub phy_mode: Option<PhyModeReport>,
    /// COP-270: whether the daemon answers inbound calls; `Some` once the
    /// daemon has published.
    pub listening: Option<bool>,
    /// COP-270: the callsign of the station whose session holds the link,
    /// as the daemon's own dial check sees it. Internal: read by
    /// [`WsStatus::check_connect`] and never serialised.
    pub link_holder: Option<String>,
}

impl WsStatus {
    /// COP-83: the `status` reply for this snapshot, with `ptt_keyed_ms` and
    /// `loop_age_ms` computed now.
    pub fn reply(self, id: Option<u64>) -> WsServerMessage {
        let millis = |since: std::time::Instant| since.elapsed().as_millis() as u64;
        let ptt_keyed_ms = match (self.ptt, self.ptt_since) {
            (Some(true), Some(since)) => Some(millis(since)),
            (Some(true), None) => Some(0),
            _ => None,
        };
        WsServerMessage::Status {
            id,
            connected: self.connected,
            remote_call: self.remote_call,
            snr: self.snr,
            level: self.level,
            cfo: self.cfo,
            short_cp_ok: self.short_cp_ok,
            cp_desync_episodes: self.cp_desync_episodes,
            ptt: self.ptt,
            ptt_keyed_ms,
            busy: self.busy,
            waiting_for_clear_channel: self.waiting_for_clear_channel,
            buffer: self.buffer,
            speed_level: self.speed_level,
            speed_level_mode: self.speed_level_mode,
            speed_levels: self.speed_levels,
            mycall: self.mycall,
            max_tx_s: self.max_tx_s,
            max_tune_s: self.max_tune_s,
            loop_age_ms: self.loop_heartbeat.map(millis),
            heard: self.heard,
            link: self.link.map(Box::new),
            chat: self.chat,
            phy_mode: self.phy_mode,
            files: Vec::new(),
            listening: self.listening,
        }
    }

    /// COP-270: refuse a `connect` while this snapshot shows a session
    /// holding the link. The daemon re-checks.
    pub fn check_connect(&self) -> Result<(), String> {
        match &self.link_holder {
            Some(holder) => Err(link_busy_message(holder)),
            None => Ok(()),
        }
    }

    /// COP-83: refuse a `tune` this snapshot shows the daemon would refuse.
    /// Checks nothing until the daemon has published (`max_tune_s` is
    /// `Some`); the daemon re-validates everything.
    pub fn check_tune(&self, seconds: Option<f32>, single_hz: Option<f32>) -> Result<(), String> {
        let Some(max) = self.max_tune_s else {
            return Ok(());
        };
        if self.mycall.is_none() {
            return Err("No callsign is set; set MYCALL before TUNE".to_owned());
        }
        if let Some(seconds) = seconds {
            if !(seconds > 0.0 && seconds <= max as f32) {
                return Err(format!(
                    "TUNE seconds must be greater than 0 and at most {max}"
                ));
            }
        }
        if let Some(hz) = single_hz {
            if !(coppa_engine::TUNE_SINGLE_MIN_HZ..=coppa_engine::TUNE_SINGLE_MAX_HZ).contains(&hz)
            {
                return Err(format!(
                    "TUNE single_hz must be between {} and {} Hz",
                    coppa_engine::TUNE_SINGLE_MIN_HZ,
                    coppa_engine::TUNE_SINGLE_MAX_HZ
                ));
            }
        }
        Ok(())
    }

    /// COP-121: refuse a `chat` this snapshot shows the daemon would refuse.
    /// The text is always checked; the session checks wait until the daemon
    /// has published (`max_tune_s` is `Some`). The daemon re-checks
    /// everything.
    pub fn check_chat(&self, text: &str) -> Result<(), String> {
        use coppa_protocol::app_stream::{chat_reason, check_chat_text};
        check_chat_text(text).map_err(|e| e.to_string())?;
        if self.max_tune_s.is_none() {
            return Ok(());
        }
        if !self.connected {
            return Err(chat_reason::NO_SESSION.to_owned());
        }
        if self.chat == Some(false) {
            return Err(chat_reason::PEER_WITHOUT_CHAT.to_owned());
        }
        Ok(())
    }

    /// COP-280: refuse a `file_offer` this snapshot shows the daemon would
    /// refuse: no session, or a peer without application messages. Checks
    /// nothing until the daemon has published (`max_tune_s` is `Some`); the
    /// daemon re-checks everything.
    pub fn check_file_offer(&self) -> Result<(), String> {
        use coppa_protocol::app_file::file_reason;
        if self.max_tune_s.is_none() {
            return Ok(());
        }
        if !self.connected {
            return Err(file_reason::NO_SESSION.to_owned());
        }
        if self.chat == Some(false) {
            return Err(file_reason::PEER_WITHOUT_FILES.to_owned());
        }
        Ok(())
    }

    /// COP-83: refuse a `set_speed_level` level outside `speed_levels`.
    /// Checks nothing until the daemon has published the ladder.
    pub fn check_speed_level(&self, level: SpeedLevelSetting) -> Result<(), String> {
        match (level, &self.speed_levels) {
            (SpeedLevelSetting::Level(n), Some(ladder)) if !ladder.contains(&n) => {
                Err(speed_level_unavailable(n, ladder))
            }
            _ => Ok(()),
        }
    }
}

/// COP-83: the refusal text for a speed level outside `ladder`, shared by the
/// WS task and the daemon's log line.
pub fn speed_level_unavailable(level: u8, ladder: &[u8]) -> String {
    match (ladder.first(), ladder.last()) {
        (Some(first), Some(last)) => {
            format!("Speed level {level} is not available on this profile (levels {first}-{last})")
        }
        _ => format!("Speed level {level} is not available on this profile"),
    }
}

/// COP-270: the refusal text for a dial while a session with `holder` holds
/// the link, shared by the WS task and the daemon's backstop.
pub fn link_busy_message(holder: &str) -> String {
    format!("The link is busy: a session with {holder} holds it; disconnect first")
}

/// Periodic broadcast streams a connection must opt into before
/// [`WebSocketServer::run`]'s forwarding loop delivers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptInStream {
    /// `WsServerMessage::Spectrum`.
    Spectrum,
    /// `WsServerMessage::AudioLevel`.
    AudioLevel,
    Log,
    /// COP-275: `WsServerMessage::Monitor`.
    Monitor,
}

/// Read a serialized telemetry message's type to apply each client's opt-ins.
/// Decode-failure diagnostics need no opt-in; data and state use `WsPush`.
/// Parsing the object keeps this independent of JSON field order.
fn opt_in_stream(json: &str) -> Option<OptInStream> {
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    match value.get("type")?.as_str()? {
        "spectrum" => Some(OptInStream::Spectrum),
        "audio_level" => Some(OptInStream::AudioLevel),
        "log" => Some(OptInStream::Log),
        "monitor" => Some(OptInStream::Monitor),
        _ => None,
    }
}

/// COP-53: who may complete a WebSocket handshake. Every handshake must
/// present `token` (as `Authorization: Bearer <token>` or a `token` query
/// parameter; every value presented must be the token), and a handshake carrying an `Origin` header -- every browser
/// sends one -- must name one of `allowed_origins` exactly (ASCII case
/// ignored). Checked during the HTTP upgrade, so a refused client never
/// becomes a WebSocket. An empty token matches nothing.
///
/// COP-176: with [`WsAuth::allow_address_origin`], an `Origin` equal to
/// `http://` plus the IP address and port the connection reached is also
/// allowed (the page a phone opens by the host's address). The token is still
/// required.
#[derive(Clone)]
pub struct WsAuth {
    token: String,
    allowed_origins: Vec<String>,
    allow_address_origin: bool,
}

impl WsAuth {
    /// Require `token` on every handshake and allow browser pages served from
    /// `allowed_origins` (exact `scheme://host[:port]` strings).
    pub fn new<I, S>(token: impl Into<String>, allowed_origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            token: token.into(),
            allowed_origins: allowed_origins
                .into_iter()
                .map(|o| o.as_ref().to_ascii_lowercase())
                .collect(),
            allow_address_origin: false,
        }
    }

    /// COP-176: also allow a browser page whose origin is `http://` plus the
    /// IP address and port the connection reached, for example
    /// `http://192.168.1.40:8400`. Only an IP literal equal to the accepted
    /// connection's local address, with its local port, matches: a host name
    /// never does (so DNS rebinding cannot use the rule), `https` never does,
    /// and the token is still required. Off unless called with `true`.
    #[must_use]
    pub fn allow_address_origin(mut self, allow: bool) -> Self {
        self.allow_address_origin = allow;
        self
    }
}

impl std::fmt::Debug for WsAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsAuth")
            .field("token", &"<redacted>")
            .field("allowed_origins", &self.allowed_origins)
            .field("allow_address_origin", &self.allow_address_origin)
            .finish()
    }
}

/// Why a WebSocket handshake was refused (COP-53).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsRejection {
    /// 403: an `Origin` header that is not exactly one allowed origin.
    OriginNotAllowed,
    /// 401: no token, or not the configured one.
    TokenMissingOrInvalid,
}

impl WsRejection {
    /// The HTTP response written in place of `101 Switching Protocols`.
    fn error_response(self) -> ErrorResponse {
        let mut response = ErrorResponse::new(None);
        *response.status_mut() = self.status();
        if self == WsRejection::TokenMissingOrInvalid {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }

    fn status(self) -> StatusCode {
        match self {
            WsRejection::OriginNotAllowed => StatusCode::FORBIDDEN,
            WsRejection::TokenMissingOrInvalid => StatusCode::UNAUTHORIZED,
        }
    }
}

/// COP-53: decide whether a WebSocket upgrade request may proceed. The
/// origin is checked first, so a page from a disallowed origin is refused
/// even if the token leaked to it. `None` (a server built without
/// [`WebSocketServer::with_auth`]) refuses everything. `local` is the address
/// the connection reached, used only by the COP-176 address-origin rule; with
/// `None` that rule matches nothing.
fn authorize_handshake(
    auth: Option<&WsAuth>,
    request: &Request,
    local: Option<SocketAddr>,
) -> Result<(), WsRejection> {
    let Some(auth) = auth else {
        return Err(WsRejection::TokenMissingOrInvalid);
    };
    let address = local
        .filter(|_| auth.allow_address_origin)
        .map(address_origin);
    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    if let Some(first) = origins.next() {
        let allowed = origins.next().is_none()
            && first.to_str().is_ok_and(|o| {
                !o.eq_ignore_ascii_case("null")
                    && (auth
                        .allowed_origins
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(o))
                        || address
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(o)))
            });
        if !allowed {
            return Err(WsRejection::OriginNotAllowed);
        }
    }
    // Every presented value must match, so one request is one guess: a
    // request stuffed with many `token=` values cannot test them all at once.
    let mut presented = false;
    for value in presented_tokens(request) {
        if !token_eq(value, &auth.token) {
            return Err(WsRejection::TokenMissingOrInvalid);
        }
        presented = true;
    }
    if presented {
        Ok(())
    } else {
        Err(WsRejection::TokenMissingOrInvalid)
    }
}

/// COP-176: the origin a browser sends for a page opened by `local`'s IP
/// address and port over plain `http`. An IPv4-mapped IPv6 address (a
/// listener on `[::]` accepting IPv4) is written as plain IPv4; any other IPv6
/// address is bracketed in its RFC 5952 form, as browsers serialize it.
/// Port 80, the `http` default, is omitted, as browsers omit it.
fn address_origin(local: SocketAddr) -> String {
    let host = match local.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => format!("[{ip}]"),
        },
    };
    match local.port() {
        80 => format!("http://{host}"),
        port => format!("http://{host}:{port}"),
    }
}

/// Bearer values from `Authorization` headers (scheme matched ignoring ASCII
/// case), then every `token=` query value. Values are compared as sent: the
/// daemon restricts tokens to RFC 3986 unreserved characters, which need no
/// percent-decoding.
fn presented_tokens(request: &Request) -> impl Iterator<Item = &str> {
    let bearer = request
        .headers()
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|value| {
            let value = value.to_str().ok()?;
            let (scheme, rest) = value.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| rest.trim_matches(' '))
        });
    let query = request
        .uri()
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.strip_prefix("token="));
    bearer.chain(query)
}

/// Constant-time over equal lengths; an empty `expected` never matches. A
/// length mismatch returns early, which leaks only the length.
fn token_eq(presented: &str, expected: &str) -> bool {
    if expected.is_empty() || presented.len() != expected.len() {
        return false;
    }
    let diff = presented
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    std::hint::black_box(diff) == 0
}

/// COP-53: the tungstenite handshake callback. Runs [`authorize_handshake`]
/// and, on refusal, records why (with the `Origin` for the log line) and
/// answers with the rejection's status instead of `101`.
struct HandshakeGate<'a> {
    auth: Option<&'a WsAuth>,
    /// COP-176: the address this connection reached, for the address-origin
    /// rule; `None` when the socket could not report it.
    local: Option<SocketAddr>,
    rejection: &'a mut Option<(WsRejection, Option<String>)>,
}

impl Callback for HandshakeGate<'_> {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        match authorize_handshake(self.auth, request, self.local) {
            Ok(()) => Ok(response),
            Err(r) => {
                *self.rejection = Some((r, origin_for_log(request)));
                Err(r.error_response())
            }
        }
    }
}

/// The `Origin` header value(s) for a rejection log line. Never reads the
/// `Authorization` header or the request URI, which can carry the token.
fn origin_for_log(request: &Request) -> Option<String> {
    let values: Vec<String> = request
        .headers()
        .get_all(header::ORIGIN)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join(", "))
    }
}

/// COP-140: what a plain `GET /health` on the WebSocket port reports. The
/// daemon sets it from its startup verdict (`Daemon ready` or `Daemon running
/// degraded`); see [`WebSocketServer::with_health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Answered as `{"status":"ok"}`.
    Ok,
    /// Answered as `{"status":"degraded"}`, still with HTTP 200.
    Degraded,
}

/// WebSocket server configuration.
pub struct WebSocketServer {
    clients: ClientRegistry,
    port: u16,
    bind_addr: String,
    event_tx: mpsc::Sender<HostEvent>,
    event_rx: Option<mpsc::Receiver<HostEvent>>,
    /// Broadcast channel for pushing messages from the engine to all connected WS clients.
    broadcast_tx: tokio::sync::broadcast::Sender<String>,
    /// Shared live status snapshot; see [`WsStatus`]. The daemon holds the sender
    /// side (via [`Self::status`]) and updates it as frames decode.
    status: std::sync::Arc<tokio::sync::Mutex<WsStatus>>,
    tune_single_hz: Option<u32>,
    /// COP-121: chat history; see [`ChatLog`] and [`Self::chat_log`].
    chat_log: Arc<Mutex<ChatLog>>,
    /// COP-280: live file transfers; see [`FileBoard`] and
    /// [`Self::file_board`].
    file_board: Arc<Mutex<FileBoard>>,
    /// COP-53 handshake gate; see [`WsAuth`]. `None` refuses every handshake.
    auth: Option<std::sync::Arc<WsAuth>>,
    /// COP-79: the page served to a plain (non-upgrade) `GET /`. `None`
    /// answers such a request `404`.
    index_html: Option<std::sync::Arc<str>>,
    /// COP-140: the status a plain `GET /health` reports. `None` answers such
    /// a request `404`.
    health: Option<Health>,
    ptt_fault: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// COP-140: how long a connection has to send its whole request head
    /// before it is closed, so idle sockets cannot hold every permit.
    head_read_timeout: std::time::Duration,
}

impl WebSocketServer {
    /// Create a new WebSocket server on the given port, bound to loopback (127.0.0.1).
    pub fn new(port: u16) -> Self {
        Self::with_bind_addr(port, "127.0.0.1".to_string())
    }

    /// Create a new WebSocket server binding `port` on the given address.
    pub fn with_bind_addr(port: u16, bind_addr: String) -> Self {
        let (event_tx, event_rx) = mpsc::channel(256);
        let (broadcast_tx, _) = tokio::sync::broadcast::channel(64);
        Self {
            clients: Arc::new(Mutex::new(HashMap::new())),
            port,
            bind_addr,
            event_tx,
            event_rx: Some(event_rx),
            broadcast_tx,
            status: std::sync::Arc::new(tokio::sync::Mutex::new(WsStatus::default())),
            tune_single_hz: None,
            chat_log: Arc::new(Mutex::new(ChatLog::default())),
            file_board: Arc::new(Mutex::new(FileBoard::default())),
            auth: None,
            index_html: None,
            health: None,
            ptt_fault: None,
            head_read_timeout: http_route::HEAD_READ_TIMEOUT,
        }
    }

    /// Advertise the profile's dashboard single-tone calibration frequency.
    #[must_use]
    pub fn with_tune_single_hz(mut self, hz: u32) -> Self {
        self.tune_single_hz = Some(hz);
        self
    }

    /// COP-53: require `auth` on every handshake. Without this, `run` and
    /// `run_with_listener` refuse every handshake with 401.
    #[must_use]
    pub fn with_auth(mut self, auth: WsAuth) -> Self {
        self.auth = Some(std::sync::Arc::new(auth));
        self
    }

    /// COP-79: answer a plain HTTP `GET /` (or `GET /index.html`) on the
    /// WebSocket port with `html`, so a browser can load a page from the
    /// same port it then upgrades on. The page is served without a token, so
    /// it must hold no secret; every upgrade, the page's own included, still
    /// passes the [`WsAuth`] gate. Without this, such a request gets `404`.
    #[must_use]
    pub fn with_index_html(mut self, html: impl Into<String>) -> Self {
        self.index_html = Some(std::sync::Arc::from(html.into()));
        self
    }

    /// COP-140: answer a plain HTTP `GET /health` (or `HEAD /health`) on the
    /// WebSocket port with `200` and `{"status":"ok"}` or
    /// `{"status":"degraded"}`, for monitoring tools. The answer needs no
    /// token, so it carries the status and nothing else. Without this, such a
    /// request gets `404`.
    #[must_use]
    pub fn with_health(mut self, health: Health) -> Self {
        self.health = Some(health);
        self
    }

    /// Read a shared runtime key-down fault when answering `/health`.
    #[must_use]
    pub fn with_ptt_fault(mut self, fault: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.ptt_fault = Some(fault);
        self
    }

    /// Shorten the request-head deadline so a test does not wait 5 s.
    #[cfg(test)]
    pub(crate) fn with_head_read_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.head_read_timeout = timeout;
        self
    }

    /// Default WebSocket port (8400).
    pub fn default_port() -> Self {
        Self::new(8400)
    }

    /// Get the configured port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Take the event receiver.
    pub fn take_event_rx(&mut self) -> Option<mpsc::Receiver<HostEvent>> {
        self.event_rx.take()
    }

    /// Get a clone of the event sender.
    pub fn event_sender(&self) -> mpsc::Sender<HostEvent> {
        self.event_tx.clone()
    }

    /// Handle for data and state events; never routed through broadcast.
    pub fn push_handle(&self) -> WsPush {
        WsPush {
            clients: self.clients.clone(),
        }
    }

    /// Lossy sender for serialized spectrum, audio-level, log and decode-failure
    /// telemetry. Use [`Self::push_handle`] for decoded data and state changes.
    pub fn broadcast_sender(&self) -> tokio::sync::broadcast::Sender<String> {
        self.broadcast_tx.clone()
    }

    /// Get a clone of the shared live status snapshot. The daemon updates this
    /// (e.g. on each decoded frame) so that `run()`'s `status` reply reflects real
    /// values instead of a hardcoded placeholder — see [`WsStatus`].
    pub fn status(&self) -> std::sync::Arc<tokio::sync::Mutex<WsStatus>> {
        self.status.clone()
    }

    /// COP-121: the shared chat history. The daemon writes each message and
    /// state change here before pushing it, and the server answers
    /// `chat_history` requests from it.
    pub fn chat_log(&self) -> Arc<Mutex<ChatLog>> {
        self.chat_log.clone()
    }

    /// COP-280: the shared live file transfers. The daemon writes each
    /// transfer and state change here before pushing it, and the server
    /// answers `status` and pre-checks file requests from it.
    pub fn file_board(&self) -> Arc<Mutex<FileBoard>> {
        self.file_board.clone()
    }

    /// Run the WebSocket server, accepting connections and piping events.
    ///
    /// Every handshake is gated by the [`WsAuth`] set with [`Self::with_auth`]
    /// (COP-53); without one, every handshake is refused with 401. A request
    /// that is not a WebSocket upgrade gets a static answer instead (COP-79):
    /// the [`Self::with_index_html`] page at `GET /`, the [`Self::with_health`]
    /// status at `GET /health` (COP-140), else `404`/`405`; `HEAD` gets the
    /// `GET` answer without its body. A connection that sends no complete
    /// request head within 5 s is closed. Each
    /// accepted connection gets a unique client ID. Incoming JSON messages are
    /// parsed as `WsClientMessage` and translated to `HostEvent`s.
    /// Data/state events use per-client queues via [`Self::push_handle`].
    /// Only disposable telemetry uses [`Self::broadcast_sender`].
    #[cfg(feature = "websocket")]
    pub async fn run(&self) -> Result<(), crate::HostError> {
        let addr = format!("{}:{}", self.bind_addr, self.port);
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        tracing::info!(%addr, "WebSocket server listening");
        self.run_with_listener(listener).await
    }

    /// Run the accept loop on a listener the caller already bound.
    ///
    /// `run` binds `bind_addr:port` and delegates here. A caller that must
    /// see a bind failure before it reports itself ready (coppad) binds
    /// first and passes the listener in. The configured `port` is ignored on
    /// this path. Handshakes are gated as described on [`Self::run`].
    #[cfg(feature = "websocket")]
    pub async fn run_with_listener(
        &self,
        listener: tokio::net::TcpListener,
    ) -> Result<(), crate::HostError> {
        use futures_util::{SinkExt, StreamExt};
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        use tokio::sync::Semaphore;
        use tokio_tungstenite::accept_hdr_async_with_config;
        use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

        // Bound per-connection memory: cap WebSocket message/frame sizes.
        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_WS_FRAME_SIZE));

        let next_id = Arc::new(AtomicU32::new(FIRST_CLIENT_ID));
        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));

        loop {
            let (mut stream, peer) = listener.accept().await?;
            // COP-176: the address and port this connection reached, for the
            // address-origin rule.
            let local = stream.local_addr().ok();
            // Cap concurrent connections; drop the client if at capacity.
            let permit = match semaphore.clone().try_acquire_owned() {
                Ok(p) => p,
                Err(_) => {
                    tracing::warn!(%peer, "WebSocket connection limit reached, dropping client");
                    drop(stream);
                    continue;
                }
            };
            let next_id = next_id.clone();
            let auth = self.auth.clone();
            let broadcast_tx = self.broadcast_tx.clone();
            let event_tx = self.event_tx.clone();
            let status = self.status.clone();
            let tune_single_hz = self.tune_single_hz;
            let chat_log = self.chat_log.clone();
            let file_board = self.file_board.clone();
            let index_html = self.index_html.clone();
            let health = self.health;
            let ptt_fault = self.ptt_fault.clone();
            let head_read_timeout = self.head_read_timeout;
            let clients = self.clients.clone();

            tokio::spawn(async move {
                let _permit = permit;
                // COP-79: read the request head once and fork on its shape. An
                // upgrade is replayed unchanged into the COP-53 gate below;
                // anything else gets a static answer and the connection closes.
                // Never log the request target or headers: both can carry the
                // token.
                // COP-140: a deadline on the head, so a socket that sends
                // nothing gives its permit back.
                let head = match tokio::time::timeout(
                    head_read_timeout,
                    http_route::read_head(&mut stream),
                )
                .await
                {
                    Ok(Ok(head)) => head,
                    Err(_elapsed) => {
                        tracing::debug!(%peer, "HTTP request head timed out");
                        return;
                    }
                    Ok(Err(e)) => {
                        if let Some(response) = e.response() {
                            http_route::respond_and_close(&mut stream, &response).await;
                        }
                        tracing::debug!(%peer, error = %e, "HTTP request head refused");
                        return;
                    }
                };
                let stream = match head.request {
                    http_route::ClientRequest::Upgrade => {
                        http_route::PrefixedStream::new(head.bytes, stream)
                    }
                    http_route::ClientRequest::Static { method, path } => {
                        let response = http_route::static_answer(
                            &method,
                            &path,
                            index_html.as_deref(),
                            health.map(|verdict| {
                                if ptt_fault.as_ref().is_some_and(|fault| {
                                    fault.load(std::sync::atomic::Ordering::Relaxed)
                                }) {
                                    http_route::ResolvedHealth::PttFault
                                } else {
                                    verdict.into()
                                }
                            }),
                        );
                        http_route::respond_and_close(&mut stream, &response).await;
                        tracing::debug!(%peer, "Answered a plain HTTP request");
                        return;
                    }
                };
                // COP-53: refuse the upgrade itself, so a rejected client never
                // gets a client ID, a broadcast subscription or a parsed message.
                let mut rejection: Option<(WsRejection, Option<String>)> = None;
                let gate = HandshakeGate {
                    auth: auth.as_deref(),
                    local,
                    rejection: &mut rejection,
                };
                let ws = match accept_hdr_async_with_config(stream, gate, Some(ws_config)).await {
                    Ok(ws) => ws,
                    Err(e) => {
                        // Never log the token, `Authorization` or the URI.
                        match rejection {
                            Some((r @ WsRejection::OriginNotAllowed, origin)) => tracing::warn!(
                                %peer,
                                status = r.status().as_u16(),
                                origin = ?origin.unwrap_or_default(),
                                "WebSocket handshake rejected: origin is not allowed"
                            ),
                            Some((r @ WsRejection::TokenMissingOrInvalid, _)) => tracing::warn!(
                                %peer,
                                status = r.status().as_u16(),
                                "WebSocket handshake rejected: token missing or invalid"
                            ),
                            None => tracing::warn!(%peer, error = %e, "WebSocket handshake failed"),
                        }
                        return;
                    }
                };

                let client_id = next_id.fetch_add(1, Ordering::Relaxed);
                // Subscribe before announcing the client, so no broadcast sent
                // after `Connected` can be missed.
                let mut broadcast_rx = broadcast_tx.subscribe();
                let (reliable_tx, mut reliable_rx) = mpsc::channel(RELIABLE_QUEUE_DEPTH);
                let (close_tx, mut close_rx) = tokio::sync::watch::channel(false);
                clients.lock().unwrap().insert(
                    client_id,
                    ReliableClient {
                        tx: reliable_tx,
                        close: close_tx,
                    },
                );
                tracing::info!(client_id, %peer, "WebSocket client connected");

                let (mut sink, mut ws_stream) = ws.split();
                // Overflow must cancel every wait after registration, including
                // host notification and the first socket write.
                tokio::select! {
                    biased;
                    _ = close_rx.changed() => {},
                    _ = async {
                let _ = event_tx.send(HostEvent::Connected { client_id }).await;

                let hello =
                    serde_json::to_string(&WsServerMessage::hello()).expect("hello serializes");
                if sink
                    .send(tokio_tungstenite::tungstenite::Message::Text(hello.into()))
                    .await
                    .is_err()
                {
                    return;
                }
                let mut log_enabled = false;

                // Per-connection opt-in state for the `spectrum` broadcast stream
                // (Phase 4 Task 4) -- see `WsServerMessage::Spectrum`'s doc for why
                // this defaults to off and must be explicitly requested.
                let mut spectrum_enabled = false;
                // Same, for the `audio_level` stream (COP-65). Independent of
                // `spectrum_enabled`: a client can want one without the other.
                let mut audio_level_enabled = false;
                // Same, for the COP-275 `monitor` stream.
                let mut monitor_enabled = false;

                // Handle client messages and engine broadcasts.
                loop {
                    tokio::select! {
                        biased;
                        message = reliable_rx.recv() => {
                            let Some(message) = message else { break };
                            let json = serde_json::to_string(&message).expect("server message serializes");
                            if sink.send(tokio_tungstenite::tungstenite::Message::Text(json.into())).await.is_err() {break;}
                        }
                        // Engine broadcast → client
                        result = broadcast_rx.recv() => {
                            match result {
                                Ok(json) => {
                                    // Only subscribed telemetry streams are delivered.
                                    // Decode-failure aggregates are unconditional.
                                    match opt_in_stream(&json) {
                                        Some(OptInStream::Spectrum) if !spectrum_enabled => continue,
                                        Some(OptInStream::AudioLevel) if !audio_level_enabled => continue,
                                        Some(OptInStream::Log) if !log_enabled => continue,
                                        Some(OptInStream::Monitor) if !monitor_enabled => continue,
                                        _ => {}
                                    }
                                    if sink.send(tokio_tungstenite::tungstenite::Message::Text(json.into())).await.is_err() {
                                        break;
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            }
                        }
                        // Client → engine
                        msg = ws_stream.next() => {
                            let msg = match msg {
                                Some(Ok(m)) => m,
                                _ => break,
                            };

                            if msg.is_close() {
                                break;
                            }

                            if msg.is_text() {
                                let text = msg.to_text().unwrap_or("");
                                let id = serde_json::from_str::<serde_json::Value>(text).ok().and_then(|v| v.get("id").and_then(serde_json::Value::as_u64));
                                let response = match serde_json::from_str::<WsRequest>(text) {
                                    Ok(WsRequest { id, message }) => {
                                        let mut host_event = None;
                                        let mut error = None;
                                        match message {
                                            WsClientMessage::MyCall {callsign} => host_event = Some(HostEvent::VaraCommand {client_id, command: format!("MYCALL {callsign}")}),
                                            WsClientMessage::Connect {source, destination} => match status.lock().await.check_connect() {
                                                Ok(()) => host_event = Some(HostEvent::ConnectRequest {client_id, source, destination}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::Listen {enabled} => host_event = Some(HostEvent::VaraCommand {client_id, command: if enabled {"LISTEN ON"} else {"LISTEN OFF"}.to_owned()}),
                                            WsClientMessage::Disconnect => host_event = Some(HostEvent::DisconnectRequest {client_id}),
                                            WsClientMessage::Send {data, encoding} => {
                                                let bytes = match encoding {
                                                    DataEncoding::Utf8 => Ok(data.into_bytes()),
                                                    DataEncoding::Base64 => base64::engine::general_purpose::STANDARD.decode(data),
                                                };
                                                match bytes {
                                                    Ok(data) => host_event = Some(HostEvent::DataReceived {client_id, data}),
                                                    Err(e) => error = Some(format!("Invalid base64: {e}")),
                                                }
                                            }
                                            WsClientMessage::Status => {
                                                let mut response = status.lock().await.clone().reply(id);
                                                if let WsServerMessage::Status {files, ..} = &mut response {
                                                    *files = file_board.lock().unwrap_or_else(std::sync::PoisonError::into_inner).snapshot();
                                                }
                                                let mut value = serde_json::to_value(&response).expect("status serializes");
                                                if let Some(hz) = tune_single_hz {
                                                    value["tune_single_hz"] = serde_json::json!(hz);
                                                }
                                                let json = value.to_string();
                                                if sink.send(tokio_tungstenite::tungstenite::Message::Text(json.into())).await.is_err() {break;}
                                                continue;
                                            }
                                            WsClientMessage::Spectrum {enabled} => spectrum_enabled = enabled,
                                            WsClientMessage::AudioLevel {enabled} => audio_level_enabled = enabled,
                                            WsClientMessage::Log {enabled} => log_enabled = enabled,
                                            WsClientMessage::Monitor {enabled} => monitor_enabled = enabled,
                                            WsClientMessage::Tune {seconds, single_hz} => match status.lock().await.check_tune(seconds, single_hz) {
                                                Ok(()) => host_event = Some(HostEvent::Tune {client_id, seconds, single_hz}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::SetSpeedLevel {level} => match status.lock().await.check_speed_level(level) {
                                                Ok(()) => host_event = Some(HostEvent::SetSpeedLevel {client_id, level: match level {SpeedLevelSetting::Auto(_) => None, SpeedLevelSetting::Level(n) => Some(n)}}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::Chat {text} => match status.lock().await.check_chat(&text) {
                                                Ok(()) => host_event = Some(HostEvent::ChatSend {client_id, text}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::ChatHistory => {
                                                let messages = chat_log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).snapshot();
                                                let response = WsServerMessage::ChatHistory {id, messages};
                                                let json = serde_json::to_string(&response).expect("chat history serializes");
                                                if sink.send(tokio_tungstenite::tungstenite::Message::Text(json.into())).await.is_err() {break;}
                                                continue;
                                            }
                                            WsClientMessage::FileOffer {name, data} => {
                                                let checked = match decode_file_offer(&data) {
                                                    Ok(bytes) => status.lock().await.check_file_offer().map(|()| bytes),
                                                    Err(message) => Err(message),
                                                }
                                                .and_then(|bytes| file_board.lock().unwrap_or_else(std::sync::PoisonError::into_inner).check_offer().map(|()| bytes));
                                                match checked {
                                                    Ok(data) => host_event = Some(HostEvent::FileOffer {client_id, request_id: id, name, data}),
                                                    Err(message) => error = Some(message),
                                                }
                                            }
                                            WsClientMessage::FileAccept {transfer_id} => match file_board.lock().unwrap_or_else(std::sync::PoisonError::into_inner).check_answer(transfer_id) {
                                                Ok(()) => host_event = Some(HostEvent::FileAccept {client_id, transfer_id}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::FileDecline {transfer_id} => match file_board.lock().unwrap_or_else(std::sync::PoisonError::into_inner).check_answer(transfer_id) {
                                                Ok(()) => host_event = Some(HostEvent::FileDecline {client_id, transfer_id}),
                                                Err(message) => error = Some(message),
                                            },
                                            WsClientMessage::FileCancel {transfer_id} => match file_board.lock().unwrap_or_else(std::sync::PoisonError::into_inner).check_cancel(transfer_id) {
                                                Ok(()) => host_event = Some(HostEvent::FileCancel {client_id, transfer_id}),
                                                Err(message) => error = Some(message),
                                            },
                                        }
                                        if let Some(event) = host_event {
                                            if event_tx.send(event).await.is_err() { error = Some("Daemon unavailable".to_owned()); }
                                        }
                                        if let Some(message) = error { Some(WsServerMessage::Error {message, id}) }
                                        else { id.map(|id| WsServerMessage::Ack {id}) }
                                    }
                                    Err(e) => Some(WsServerMessage::Error {message: format!("Invalid message: {e}"), id}),
                                };
                                if let Some(response) = response {
                                    let json = serde_json::to_string(&response).expect("response serializes");
                                    if sink.send(tokio_tungstenite::tungstenite::Message::Text(json.into())).await.is_err() {break;}
                                }
                            }
                        }
                    }
                }

                    } => {},
                }
                clients.lock().unwrap().remove(&client_id);
                // Close the transport before reporting to a backpressured daemon.
                drop(sink);
                drop(ws_stream);
                let _ = event_tx.send(HostEvent::Disconnected { client_id }).await;
                tracing::info!(client_id, "WebSocket client disconnected");
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123";

    fn auth() -> WsAuth {
        WsAuth::new(TOKEN, ["http://localhost:3000"])
    }

    fn request(uri: &str, headers: &[(&str, &str)]) -> Request {
        let mut builder = Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(()).unwrap()
    }

    fn bearer() -> String {
        format!("Bearer {TOKEN}")
    }

    /// The ticket's scenario, at the gate: an untrusted Origin with no token.
    #[test]
    fn handshake_from_untrusted_origin_without_token_is_forbidden() {
        let req = request("/", &[("Origin", "https://evil.example")]);
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn handshake_from_untrusted_origin_with_valid_token_is_forbidden() {
        let bearer = bearer();
        let req = request(
            "/",
            &[
                ("Origin", "https://evil.example"),
                ("Authorization", bearer.as_str()),
            ],
        );
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn handshake_from_allowed_origin_without_token_is_unauthorized() {
        let req = request("/", &[("Origin", "http://localhost:3000")]);
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
    }

    #[test]
    fn handshake_with_wrong_token_is_unauthorized() {
        let req = request(
            "/?token=wrong-token-0000000",
            &[("Origin", "http://localhost:3000")],
        );
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
    }

    #[test]
    fn handshake_from_allowed_origin_with_query_token_is_accepted() {
        let uri = format!("/?token={TOKEN}");
        let req = request(&uri, &[("Origin", "http://localhost:3000")]);
        assert_eq!(authorize_handshake(Some(&auth()), &req, None), Ok(()));
    }

    #[test]
    fn handshake_without_origin_with_bearer_token_is_accepted() {
        let bearer = bearer();
        let req = request("/", &[("Authorization", bearer.as_str())]);
        assert_eq!(authorize_handshake(Some(&auth()), &req, None), Ok(()));
    }

    #[test]
    fn handshake_without_origin_or_token_is_unauthorized() {
        let req = request("/", &[]);
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
    }

    #[test]
    fn handshake_from_null_origin_is_forbidden_even_if_listed() {
        let auth = WsAuth::new(TOKEN, ["null"]);
        let bearer = bearer();
        let req = request(
            "/",
            &[("Origin", "null"), ("Authorization", bearer.as_str())],
        );
        assert_eq!(
            authorize_handshake(Some(&auth), &req, None),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn handshake_origin_match_ignores_ascii_case() {
        let bearer = bearer();
        let req = request(
            "/",
            &[
                ("Origin", "http://LOCALHOST:3000"),
                ("Authorization", bearer.as_str()),
            ],
        );
        assert_eq!(authorize_handshake(Some(&auth()), &req, None), Ok(()));

        let upper = WsAuth::new(TOKEN, ["HTTP://localhost:3000"]);
        let req = request(
            "/",
            &[
                ("Origin", "http://localhost:3000"),
                ("Authorization", bearer.as_str()),
            ],
        );
        assert_eq!(authorize_handshake(Some(&upper), &req, None), Ok(()));
    }

    #[test]
    fn handshake_with_two_origin_headers_is_forbidden() {
        let bearer = bearer();
        let req = request(
            "/",
            &[
                ("Origin", "http://localhost:3000"),
                ("Origin", "https://evil.example"),
                ("Authorization", bearer.as_str()),
            ],
        );
        assert_eq!(
            authorize_handshake(Some(&auth()), &req, None),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn handshake_bearer_scheme_is_case_insensitive() {
        let lower = format!("bearer {TOKEN}");
        let req = request("/", &[("Authorization", lower.as_str())]);
        assert_eq!(authorize_handshake(Some(&auth()), &req, None), Ok(()));
    }

    #[test]
    fn handshake_token_only_counts_in_the_token_query_parameter() {
        let wrong_key = format!("/?xtoken={TOKEN}");
        assert_eq!(
            authorize_handshake(Some(&auth()), &request(&wrong_key, &[]), None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
        let second = format!("/?a=1&token={TOKEN}");
        assert_eq!(
            authorize_handshake(Some(&auth()), &request(&second, &[]), None),
            Ok(())
        );
    }

    #[test]
    fn handshake_with_several_tokens_needs_every_one_to_match() {
        let many = format!("/?token=guess-0000000000001&token={TOKEN}");
        assert_eq!(
            authorize_handshake(Some(&auth()), &request(&many, &[]), None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
        let bearer = bearer();
        let both = format!("/?token={TOKEN}");
        assert_eq!(
            authorize_handshake(
                Some(&auth()),
                &request(&both, &[("Authorization", bearer.as_str())]),
                None
            ),
            Ok(())
        );
    }

    #[test]
    fn server_without_auth_refuses_every_handshake() {
        let bearer = bearer();
        let req = request("/", &[("Authorization", bearer.as_str())]);
        assert_eq!(
            authorize_handshake(None, &req, None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
    }

    #[test]
    fn empty_configured_token_never_matches() {
        let empty = WsAuth::new("", Vec::<String>::new());
        assert_eq!(
            authorize_handshake(Some(&empty), &request("/?token=", &[]), None),
            Err(WsRejection::TokenMissingOrInvalid)
        );
        assert_eq!(
            authorize_handshake(
                Some(&empty),
                &request("/", &[("Authorization", "Bearer ")]),
                None
            ),
            Err(WsRejection::TokenMissingOrInvalid)
        );
    }

    // COP-176: the address-origin rule, one case per row of the plan's table.
    // The connection reached 192.168.1.40:8400 unless a test says otherwise.

    fn ip(addr: &str) -> Option<SocketAddr> {
        Some(addr.parse().unwrap())
    }

    fn address_auth() -> WsAuth {
        WsAuth::new(TOKEN, Vec::<String>::new()).allow_address_origin(true)
    }

    fn with_origin_and_token(origin: &str) -> Request {
        let bearer = bearer();
        request(
            "/",
            &[("Origin", origin), ("Authorization", bearer.as_str())],
        )
    }

    #[test]
    fn address_origin_is_refused_while_the_rule_is_off() {
        let off = WsAuth::new(TOKEN, Vec::<String>::new());
        assert_eq!(
            authorize_handshake(
                Some(&off),
                &with_origin_and_token("http://192.168.1.40:8400"),
                ip("192.168.1.40:8400")
            ),
            Err(WsRejection::OriginNotAllowed)
        );
        // `allow_address_origin(false)` is the same as never calling it.
        let off = off.allow_address_origin(false);
        assert_eq!(
            authorize_handshake(
                Some(&off),
                &with_origin_and_token("http://192.168.1.40:8400"),
                ip("192.168.1.40:8400")
            ),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn address_origin_admits_the_exact_ip_and_port() {
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://192.168.1.40:8400"),
                ip("192.168.1.40:8400")
            ),
            Ok(())
        );
        // Port 80 is the http default, which browsers leave out of the origin.
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://192.168.1.40"),
                ip("192.168.1.40:80")
            ),
            Ok(())
        );
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://192.168.1.40:80"),
                ip("192.168.1.40:80")
            ),
            Err(WsRejection::OriginNotAllowed)
        );
        // The configured list still works alongside the rule.
        let both = WsAuth::new(TOKEN, ["http://coppad.local:8400"]).allow_address_origin(true);
        assert_eq!(
            authorize_handshake(
                Some(&both),
                &with_origin_and_token("http://coppad.local:8400"),
                ip("192.168.1.40:8400")
            ),
            Ok(())
        );
    }

    #[test]
    fn address_origin_refuses_host_names_other_ports_other_ips_and_https() {
        for origin in [
            "http://radio.example:8400",
            "http://192.168.1.40:8401",
            "http://192.168.1.41:8400",
            "https://192.168.1.40:8400",
            "http://192.168.1.40",
            "http://192.168.1.40:8400/",
            "null",
        ] {
            assert_eq!(
                authorize_handshake(
                    Some(&address_auth()),
                    &with_origin_and_token(origin),
                    ip("192.168.1.40:8400")
                ),
                Err(WsRejection::OriginNotAllowed),
                "{origin}"
            );
        }
        // A loopback connection does not admit the `localhost` host name.
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://localhost:8400"),
                ip("127.0.0.1:8400")
            ),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn address_origin_still_needs_the_token() {
        let no_token = request("/", &[("Origin", "http://192.168.1.40:8400")]);
        assert_eq!(
            authorize_handshake(Some(&address_auth()), &no_token, ip("192.168.1.40:8400")),
            Err(WsRejection::TokenMissingOrInvalid)
        );
        let wrong = request(
            "/?token=wrong-token-0000000",
            &[("Origin", "http://192.168.1.40:8400")],
        );
        assert_eq!(
            authorize_handshake(Some(&address_auth()), &wrong, ip("192.168.1.40:8400")),
            Err(WsRejection::TokenMissingOrInvalid)
        );
        assert_eq!(WsRejection::TokenMissingOrInvalid.status().as_u16(), 401);
    }

    #[test]
    fn address_origin_matches_an_ipv4_mapped_local_address() {
        // A listener on `[::]` reports an IPv4 client's local address as
        // `::ffff:a.b.c.d`; the browser's origin is plain IPv4.
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://192.168.1.40:8400"),
                ip("[::ffff:192.168.1.40]:8400")
            ),
            Ok(())
        );
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://[::ffff:192.168.1.40]:8400"),
                ip("[::ffff:192.168.1.40]:8400")
            ),
            Err(WsRejection::OriginNotAllowed)
        );
    }

    #[test]
    fn address_origin_matches_a_bracketed_ipv6_address() {
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://[2001:db8::5]:8400"),
                ip("[2001:db8::5]:8400")
            ),
            Ok(())
        );
        // ASCII case is ignored, as for listed origins.
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://[2001:DB8::5]:8400"),
                ip("[2001:db8::5]:8400")
            ),
            Ok(())
        );
        for origin in ["http://2001:db8::5:8400", "http://[2001:db8::6]:8400"] {
            assert_eq!(
                authorize_handshake(
                    Some(&address_auth()),
                    &with_origin_and_token(origin),
                    ip("[2001:db8::5]:8400")
                ),
                Err(WsRejection::OriginNotAllowed),
                "{origin}"
            );
        }
    }

    #[test]
    fn address_origin_needs_a_local_address() {
        assert_eq!(
            authorize_handshake(
                Some(&address_auth()),
                &with_origin_and_token("http://192.168.1.40:8400"),
                None
            ),
            Err(WsRejection::OriginNotAllowed)
        );
        assert_eq!(WsRejection::OriginNotAllowed.status().as_u16(), 403);
    }

    #[test]
    fn token_eq_compares_whole_values() {
        assert!(token_eq(TOKEN, TOKEN));
        assert!(!token_eq("0123456789abcdef0124", TOKEN));
        assert!(!token_eq("0123456789", TOKEN));
        assert!(!token_eq("0123456789abcdef01234", TOKEN));
        assert!(!token_eq("", ""));
    }

    #[test]
    fn ws_auth_debug_redacts_the_token() {
        let debug = format!("{:?}", auth());
        assert!(debug.contains("http://localhost:3000"), "{debug}");
        assert!(!debug.contains(TOKEN), "{debug}");
    }

    #[test]
    fn rejection_responses_are_403_or_401_with_www_authenticate() {
        let forbidden = WsRejection::OriginNotAllowed.error_response();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        assert!(forbidden.headers().get(header::WWW_AUTHENTICATE).is_none());
        assert!(forbidden.body().is_none());

        let unauthorized = WsRejection::TokenMissingOrInvalid.error_response();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthorized
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .unwrap(),
            "Bearer"
        );
        assert!(unauthorized.body().is_none());
    }

    #[test]
    fn rejection_log_origin_never_reads_the_uri_or_authorization() {
        let bearer = bearer();
        let uri = format!("/?token={TOKEN}");
        let req = request(
            &uri,
            &[
                ("Origin", "https://evil.example"),
                ("Authorization", bearer.as_str()),
            ],
        );
        assert_eq!(
            origin_for_log(&req).as_deref(),
            Some("https://evil.example")
        );
        assert_eq!(origin_for_log(&request(&uri, &[])), None);
    }

    #[test]
    fn test_ws_client_message_parse() {
        let json = r#"{"type":"mycall","callsign":"VK2ABC"}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        match msg {
            WsClientMessage::MyCall { callsign } => assert_eq!(callsign, "VK2ABC"),
            _ => panic!("Wrong variant"),
        }
    }

    #[test]
    fn test_ws_server_message_format() {
        let msg = WsStatus {
            connected: true,
            remote_call: Some("VK3DEF".to_string()),
            snr: Some(15),
            level: Some(4),
            cfo: Some(12.5),
            short_cp_ok: Some(true),
            ..WsStatus::default()
        }
        .reply(None);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("connected"));
        assert!(json.contains("VK3DEF"));
        assert!(json.contains("\"level\":4"));
        assert!(json.contains("\"cfo\":12.5"));
    }

    #[test]
    fn test_ws_spectrum_client_message_parse() {
        let json = r#"{"type":"spectrum","enabled":true}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        match msg {
            WsClientMessage::Spectrum { enabled } => assert!(enabled),
            _ => panic!("Wrong variant"),
        }

        let json_off = r#"{"type":"spectrum","enabled":false}"#;
        let msg: WsClientMessage = serde_json::from_str(json_off).unwrap();
        match msg {
            WsClientMessage::Spectrum { enabled } => assert!(!enabled),
            _ => panic!("Wrong variant"),
        }
    }

    #[test]
    fn test_ws_spectrum_server_message_format() {
        let msg = WsServerMessage::Spectrum {
            freq_low_hz: 350.0,
            freq_high_hz: 2750.0,
            bins: vec![-80.0; 128],
            timestamp_ms: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"spectrum""#));
        assert!(json.contains("\"timestamp_ms\":1700000000000"));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["bins"].as_array().unwrap().len(), 128);
    }

    #[test]
    fn test_opt_in_stream_classifies_spectrum_and_audio_level_only() {
        let spectrum_json = serde_json::to_string(&WsServerMessage::Spectrum {
            freq_low_hz: 350.0,
            freq_high_hz: 2750.0,
            bins: vec![0.0; 128],
            timestamp_ms: 0,
        })
        .unwrap();
        assert_eq!(opt_in_stream(&spectrum_json), Some(OptInStream::Spectrum));

        let audio_level_json = serde_json::to_string(&WsServerMessage::AudioLevel {
            direction: AudioLevelDirection::Rx,
            peak_dbfs: -12.1,
            rms_dbfs: -31.4,
            clip_fraction: 0.0,
            state: AudioLevelState::Ok,
            duration_ms: 100,
            timestamp_ms: 0,
        })
        .unwrap();
        assert_eq!(
            opt_in_stream(&audio_level_json),
            Some(OptInStream::AudioLevel)
        );

        let data_json = serde_json::to_string(&WsServerMessage::Data {
            encoding: DataEncoding::Utf8,
            data: "hello".to_string(),
        })
        .unwrap();
        assert_eq!(opt_in_stream(&data_json), None);

        let status_json = serde_json::to_string(&WsStatus::default().reply(None)).unwrap();
        assert_eq!(opt_in_stream(&status_json), None);

        assert_eq!(opt_in_stream("not valid json"), None);
    }

    #[test]
    fn test_ws_audio_level_client_message_parse() {
        let msg: WsClientMessage =
            serde_json::from_str(r#"{"type":"audio_level","enabled":true}"#).unwrap();
        match msg {
            WsClientMessage::AudioLevel { enabled } => assert!(enabled),
            other => panic!("Wrong variant: {:?}", other),
        }

        let msg: WsClientMessage =
            serde_json::from_str(r#"{"type":"audio_level","enabled":false}"#).unwrap();
        match msg {
            WsClientMessage::AudioLevel { enabled } => assert!(!enabled),
            other => panic!("Wrong variant: {:?}", other),
        }
    }

    #[test]
    fn test_ws_audio_level_server_message_format() {
        let msg = WsServerMessage::AudioLevel {
            direction: AudioLevelDirection::Rx,
            peak_dbfs: -12.1,
            rms_dbfs: -31.4,
            clip_fraction: 0.0,
            state: AudioLevelState::Clipping,
            duration_ms: 100,
            timestamp_ms: 7,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        let obj = parsed.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "clip_fraction",
                "direction",
                "duration_ms",
                "peak_dbfs",
                "rms_dbfs",
                "state",
                "timestamp_ms",
                "type",
            ]
        );
        assert_eq!(parsed["type"], "audio_level");
        assert_eq!(parsed["direction"], "rx");
        assert_eq!(parsed["state"], "clipping");
        assert_eq!(parsed["duration_ms"], 100);
        assert_eq!(parsed["timestamp_ms"], 7);

        match serde_json::from_str::<WsServerMessage>(&json).unwrap() {
            WsServerMessage::AudioLevel {
                direction,
                peak_dbfs,
                rms_dbfs,
                clip_fraction,
                state,
                duration_ms,
                timestamp_ms,
            } => {
                assert_eq!(direction, AudioLevelDirection::Rx);
                assert_eq!(peak_dbfs, -12.1);
                assert_eq!(rms_dbfs, -31.4);
                assert_eq!(clip_fraction, 0.0);
                assert_eq!(state, AudioLevelState::Clipping);
                assert_eq!(duration_ms, 100);
                assert_eq!(timestamp_ms, 7);
            }
            other => panic!("expected AudioLevel, got {:?}", other),
        }
    }

    #[test]
    fn test_audio_level_enums_serialize_lowercase() {
        assert_eq!(
            serde_json::to_string(&AudioLevelDirection::Rx).unwrap(),
            r#""rx""#
        );
        assert_eq!(
            serde_json::to_string(&AudioLevelDirection::Tx).unwrap(),
            r#""tx""#
        );
        assert_eq!(
            serde_json::to_string(&AudioLevelState::Ok).unwrap(),
            r#""ok""#
        );
        assert_eq!(
            serde_json::to_string(&AudioLevelState::Clipping).unwrap(),
            r#""clipping""#
        );
        assert_eq!(
            serde_json::to_string(&AudioLevelState::Underdrive).unwrap(),
            r#""underdrive""#
        );
    }

    #[test]
    fn test_ws_connect_message() {
        let json = r#"{"type":"connect","source":"VK2ABC","destination":"VK3DEF"}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        match msg {
            WsClientMessage::Connect {
                source,
                destination,
            } => {
                assert_eq!(source, "VK2ABC");
                assert_eq!(destination, "VK3DEF");
            }
            _ => panic!("Wrong variant"),
        }
    }

    #[test]
    fn test_ws_server_default() {
        let server = WebSocketServer::default_port();
        assert_eq!(server.port(), 8400);
    }

    /// COP-28: the WebSocket ID range must sit well above any realistic
    /// command-port ID (which counts from 1) and below the data-port range
    /// (`0x8000_0001`), so an ID-keyed VARA reply can never land on a
    /// WebSocket client's number or vice versa.
    #[test]
    fn first_client_id_is_outside_the_vara_id_ranges() {
        const {
            assert!(FIRST_CLIENT_ID > 0xFFFF); // above any u16-sized id
            assert!(FIRST_CLIENT_ID < 0x8000_0001);
        }
    }

    #[test]
    fn test_ws_error_message() {
        let msg = WsServerMessage::Error {
            id: None,
            message: "Not connected".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("Not connected"));
    }

    #[test]
    fn test_ws_send_message_parse() {
        let json = r#"{"type":"send","data":"Hello World"}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        match msg {
            WsClientMessage::Send { data, .. } => assert_eq!(data, "Hello World"),
            _ => panic!("Wrong variant"),
        }
    }

    #[test]
    fn test_ws_disconnect_message_parse() {
        let json = r#"{"type":"disconnect"}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, WsClientMessage::Disconnect));
    }

    #[test]
    fn test_ws_status_message_parse() {
        let json = r#"{"type":"status"}"#;
        let msg: WsClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, WsClientMessage::Status));
    }

    #[test]
    fn test_ws_server_event_rx() {
        let mut server = WebSocketServer::new(9400);
        assert!(server.take_event_rx().is_some());
        assert!(server.take_event_rx().is_none());
    }

    #[test]
    fn test_ws_connected_message_format() {
        let msg = WsServerMessage::Session {
            state: SessionState::Connected,
            remote_call: Some("VK3DEF".to_string()),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("VK3DEF"));
        assert!(json.contains("connected"));
    }

    #[test]
    fn test_ws_disconnected_message_format() {
        let msg = WsServerMessage::Session {
            state: SessionState::Disconnected,
            remote_call: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("disconnected"));
    }

    #[test]
    fn test_ws_data_message_format() {
        let msg = WsServerMessage::Data {
            encoding: DataEncoding::Utf8,
            data: "test payload".to_string(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("test payload"));
    }

    #[test]
    fn test_ws_status_omits_null_fields() {
        let msg = WsStatus::default().reply(None);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("remote_call"));
        assert!(!json.contains("snr"));
        assert!(!json.contains("level"));
        assert!(!json.contains("cfo"));
        assert!(!json.contains("short_cp_ok"));
        // COP-2: the deliberate exception. `cp_desync_episodes` is NOT
        // `skip_serializing_if`, because to a client an absent field and "zero
        // episodes" are indistinguishable -- and the reason this field exists is that
        // a desynced daemon used to look healthy through every operator-facing
        // channel. A healthy `0` must be positively reported, not inferred.
        assert!(
            json.contains(r#""cp_desync_episodes":0"#),
            "cp_desync_episodes must be serialized even at its healthy value: {json}"
        );
    }

    /// COP-2 review finding: a client built against this version must still be able
    /// to deserialize a `status` message from an OLDER daemon (or a persisted
    /// pre-COP-2 message) that predates `cp_desync_episodes` and so never included
    /// it. Without `#[serde(default)]` this fails outright with a missing-field
    /// error instead of defaulting to the healthy `0`.
    #[test]
    fn test_ws_status_deserializes_without_cp_desync_episodes_field() {
        let json = r#"{"type":"status","connected":false}"#;
        let msg: WsServerMessage = serde_json::from_str(json).unwrap();
        match msg {
            WsServerMessage::Status {
                cp_desync_episodes, ..
            } => assert_eq!(cp_desync_episodes, 0),
            other => panic!("expected Status, got {other:?}"),
        }
    }
    fn golden_messages() -> Vec<&'static str> {
        vec![
            r#"{"type":"hello","version":1,"server":"coppa 0.3.0"}"#,
            r#"{"type":"hello","version":1,"server":"coppa 0.12.0","crate_version":"0.12.0","air_protocol_version":1,"host_api_version":1}"#,
            r#"{"type":"ack","id":1}"#,
            r#"{"type":"error","message":"bad"}"#,
            r#"{"type":"error","message":"bad","id":2}"#,
            r#"{"type":"data","data":"hello","encoding":"utf8"}"#,
            r#"{"type":"data","data":"/wA=","encoding":"base64"}"#,
            r#"{"type":"session","state":"connected","remote_call":"W1AW"}"#,
            r#"{"type":"session","state":"disconnected"}"#,
            r#"{"type":"ptt","state":true}"#,
            r#"{"type":"busy","state":false}"#,
            r#"{"type":"snr","db":14}"#,
            r#"{"type":"level","level":2}"#,
            r#"{"type":"buffer","bytes":15}"#,
            r#"{"type":"speed_level","level":3,"mode":"manual"}"#,
            r#"{"type":"speed_level","level":2,"mode":"auto"}"#,
            r#"{"type":"status","id":1,"connected":true,"remote_call":"W1AW","snr":14,"level":2,"cfo":3.2,"cp_desync_episodes":0,"ptt":true,"ptt_keyed_ms":1234,"busy":false,"waiting_for_clear_channel":false,"buffer":412,"speed_level":3,"speed_level_mode":"manual","speed_levels":[1,2,3,4,5,6,7,8],"mycall":"N0CALL","max_tx_s":30,"max_tune_s":30,"loop_age_ms":95,"heard":[{"call":"W1AW","last_heard_ms":1761452712300,"snr_db":14,"level":2}],"link":{"in_flight":1,"retries":1,"max_retries":10,"rto_ms":5200,"fade_hold":false,"fade_protection":"off"}}"#,
            r#"{"type":"heard","stations":[{"call":"W1AW","last_heard_ms":1,"snr_db":14,"level":2},{"call":"N0CALL","last_heard_ms":2},{"call":"VK3ABC","last_heard_ms":3,"snr_db":14,"level":1,"grid":"QF22"}]}"#,
            r#"{"type":"log","level":"info","message":"decoded","timestamp_ms":3}"#,
            r#"{"type":"decode_fail","count":6,"timestamp_ms":4}"#,
            r#"{"type":"spectrum","freq_low_hz":350.0,"freq_high_hz":5950.0,"bins":[-90.0],"timestamp_ms":5}"#,
            r#"{"type":"status","connected":false,"cp_desync_episodes":0}"#,
            r#"{"type":"status","id":2,"connected":false,"cp_desync_episodes":0}"#,
            r#"{"type":"audio_level","direction":"rx","peak_dbfs":-6.0,"rms_dbfs":-9.0,"clip_fraction":0.0,"state":"ok","duration_ms":100,"timestamp_ms":6}"#,
            r#"{"type":"chat","message_id":7,"direction":"out","text":"Good morning","remote_call":"W1AW","timestamp_ms":7,"state":"sending"}"#,
            r#"{"type":"chat","message_id":3,"direction":"in","text":"73","remote_call":"VK3ABC","timestamp_ms":8,"state":"received"}"#,
            r#"{"type":"chat_receipt","message_id":7,"state":"delivered","timestamp_ms":9}"#,
            r#"{"type":"chat_receipt","message_id":8,"state":"failed","reason":"The session ended before the peer acknowledged the message","timestamp_ms":10}"#,
            r#"{"type":"chat_history","id":4,"messages":[{"message_id":7,"direction":"out","text":"Good morning","remote_call":"W1AW","timestamp_ms":7,"state":"delivered"}]}"#,
            r#"{"type":"status","id":3,"connected":true,"remote_call":"W1AW","cp_desync_episodes":0,"chat":true}"#,
            r#"{"type":"phy_mode","tx":"floor","rx":"ofdm:2"}"#,
            r#"{"type":"phy_mode","tx":null,"rx":null}"#,
            r#"{"type":"status","id":4,"connected":true,"remote_call":"W1AW","cp_desync_episodes":0,"speed_level":2,"speed_level_mode":"auto","phy_mode":{"tx":"floor","rx":null}}"#,
            r#"{"type":"file_offer","request_id":20,"transfer_id":1,"direction":"out","name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"W1AW","timestamp_ms":1766455200000,"state":"offered"}"#,
            r#"{"type":"file_offer","transfer_id":4,"direction":"in","name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"VK3ABC","timestamp_ms":1766455202400,"state":"offered"}"#,
            r#"{"type":"file_offer","request_id":21,"transfer_id":2,"direction":"out","name":"report.txt","size":13,"sha256":"","remote_call":"W1AW","timestamp_ms":1766455203000,"state":"failed","reason":"The session is closing"}"#,
            r#"{"type":"file_state","transfer_id":4,"direction":"in","state":"accepted","timestamp_ms":1766455210000}"#,
            r#"{"type":"file_state","transfer_id":1,"direction":"out","state":"declined","reason":"The peer declined the file","timestamp_ms":1766455213100}"#,
            r#"{"type":"file_state","transfer_id":1,"direction":"out","state":"delivered","timestamp_ms":1766455218500}"#,
            r#"{"type":"file_progress","transfer_id":1,"direction":"out","bytes":13,"size":13}"#,
            r#"{"type":"file_complete","transfer_id":4,"name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","data":"NzMgZGUgVkszQUJDCg==","encoding":"base64","remote_call":"VK3ABC","timestamp_ms":1766455216000}"#,
            r#"{"type":"status","id":9,"connected":true,"remote_call":"VK3ABC","cp_desync_episodes":0,"chat":true,"files":[{"transfer_id":1,"direction":"out","name":"notes.txt","size":600,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"VK3ABC","state":"accepted","bytes":512},{"transfer_id":4,"direction":"in","name":"report.txt","size":3000,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"VK3ABC","state":"offered","bytes":0}]}"#,
            r#"{"type":"listening","state":true}"#,
            r#"{"type":"listening","state":false}"#,
            r#"{"type":"status","id":5,"connected":false,"cp_desync_episodes":0,"listening":true}"#,
            r#"{"type":"monitor","direction":"rx","timestamp_ms":11,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"data","waveform":"ofdm","speed_level":2,"snr_db":26,"payload_bytes":5,"text":"hello"}"#,
            r#"{"type":"monitor","direction":"rx","timestamp_ms":12,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"data","waveform":"ofdm","speed_level":2,"snr_db":24,"payload_bytes":20,"base64":"gIGCg4SFhoeIiYqLjI2Oj5CRkpM="}"#,
            r#"{"type":"monitor","direction":"tx","timestamp_ms":13,"source":"N0CCC","destination":"N0CCC","ssid":0,"kind":"beacon","waveform":"ofdm","speed_level":1,"payload_bytes":8}"#,
            r#"{"type":"monitor","direction":"rx","timestamp_ms":14,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"keepalive","waveform":"floor","payload_bytes":0}"#,
            r#"{"type":"monitor","direction":"rx","timestamp_ms":15,"source":"KD9XYZ","destination":"","ssid":0,"kind":"datagram","waveform":"ofdm","speed_level":3,"snr_db":18,"payload_bytes":2,"base64":"gsA="}"#,
            r#"{"type":"monitor","direction":"tx","timestamp_ms":16,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"outer_data","waveform":"ofdm","speed_level":2,"payload_bytes":103}"#,
        ]
    }

    fn monitor_frame() -> MonitorFrame {
        MonitorFrame {
            direction: MonitorDirection::Rx,
            timestamp_ms: 1,
            source: "VK3ABC".into(),
            destination: "W1AW".into(),
            ssid: 0,
            kind: MonitorFrameKind::Data,
            waveform: MonitorWaveform::Ofdm,
            speed_level: Some(2),
            snr_db: Some(20),
            payload_bytes: 0,
            text: None,
            base64: None,
        }
    }

    /// COP-275: valid UTF-8 sets only `text`, anything else only `base64`,
    /// and an empty payload neither.
    #[test]
    fn monitor_content_is_text_or_base64_never_both() {
        let mut frame = monitor_frame();
        frame.set_content(b"hello");
        assert_eq!(frame.text.as_deref(), Some("hello"));
        assert_eq!(frame.base64, None);

        let binary: Vec<u8> = (0x80..=0x93).collect();
        assert_eq!(binary.len(), 20);
        frame.set_content(&binary);
        assert_eq!(frame.text, None);
        assert_eq!(
            frame.base64.as_deref(),
            Some("gIGCg4SFhoeIiYqLjI2Oj5CRkpM=")
        );
        let json = serde_json::to_value(WsServerMessage::Monitor(frame.clone())).unwrap();
        assert!(json.get("text").is_none(), "{json}");

        frame.set_content(&[]);
        assert_eq!(frame.text, None);
        assert_eq!(frame.base64, None);
        let json = serde_json::to_value(WsServerMessage::Monitor(frame)).unwrap();
        assert!(json.get("text").is_none() && json.get("base64").is_none());
    }

    /// COP-275: the forwarding loop gates `monitor` on its own opt-in.
    #[test]
    fn opt_in_stream_classifies_monitor() {
        let json = serde_json::to_string(&WsServerMessage::Monitor(monitor_frame())).unwrap();
        assert_eq!(opt_in_stream(&json), Some(OptInStream::Monitor));
    }

    /// COP-275: `monitor` is lossy telemetry; the reliable path refuses it.
    #[test]
    #[should_panic(expected = "telemetry belongs on the broadcast path")]
    fn monitor_is_lossy_telemetry() {
        let push = WsPush {
            clients: Arc::new(Mutex::new(HashMap::new())),
        };
        push.push(&WsServerMessage::Monitor(monitor_frame()));
    }

    /// COP-178: the hello carries the crate semver, the air-protocol
    /// version and the host-API version as separate fields; the legacy
    /// `version` equals `host_api_version`.
    #[test]
    fn cop178_hello_carries_separate_versions() {
        let hello = serde_json::to_value(WsServerMessage::hello()).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["crate_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(hello["air_protocol_version"], 1, "air protocol v1");
        assert_eq!(hello["host_api_version"], 1, "host API v1");
        assert_eq!(hello["version"], hello["host_api_version"]);
        assert_eq!(
            hello["server"],
            format!("coppa {}", env!("CARGO_PKG_VERSION"))
        );
    }

    /// A client written against the pre-COP-178 hello (`version` and
    /// `server` only) still reads the new one: the added fields are ignored.
    #[test]
    fn cop178_legacy_hello_reader_ignores_new_fields() {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename = "hello")]
        struct LegacyHello {
            version: u32,
            server: String,
        }
        let json = serde_json::to_string(&WsServerMessage::hello()).unwrap();
        let legacy: LegacyHello = serde_json::from_str(&json).unwrap();
        assert_eq!(legacy.version, 1);
        assert!(legacy.server.starts_with("coppa "));
        // And the new type reads an older server's hello, with the added
        // fields unknown rather than zero.
        let old: WsServerMessage =
            serde_json::from_str(r#"{"type":"hello","version":1,"server":"coppa 0.11.0"}"#)
                .unwrap();
        match old {
            WsServerMessage::Hello {
                crate_version,
                air_protocol_version,
                host_api_version,
                ..
            } => {
                assert_eq!(crate_version, None);
                assert_eq!(air_protocol_version, None);
                assert_eq!(host_api_version, None);
            }
            other => panic!("expected hello, got {other:?}"),
        }
    }

    #[test]
    fn protocol_v1_golden_serialization() {
        for golden in golden_messages() {
            let message: WsServerMessage = serde_json::from_str(golden).unwrap();
            assert_eq!(serde_json::to_string(&message).unwrap(), golden);
        }
        assert_eq!(
            serde_json::to_string(&WsServerMessage::data_from_bytes(&[255, 0])).unwrap(),
            r#"{"type":"data","data":"/wA=","encoding":"base64"}"#
        );
        let complete = WsServerMessage::file_complete(
            4,
            "report.txt".to_owned(),
            13,
            "09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7".to_owned(),
            b"73 de VK3ABC\n",
            "VK3ABC".to_owned(),
            1766455216000,
        );
        assert_eq!(
            serde_json::to_string(&complete).unwrap(),
            r#"{"type":"file_complete","transfer_id":4,"name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","data":"NzMgZGUgVkszQUJDCg==","encoding":"base64","remote_call":"VK3ABC","timestamp_ms":1766455216000}"#
        );
    }

    #[test]
    fn every_request_accepts_optional_ids() {
        for request in [
            serde_json::json!({"type":"mycall","callsign":"N0CALL"}),
            serde_json::json!({"type":"connect","source":"N0CALL","destination":"W1AW"}),
            serde_json::json!({"type":"disconnect"}),
            serde_json::json!({"type":"send","data":"hi"}),
            serde_json::json!({"type":"send","data":"/wA=","encoding":"base64"}),
            serde_json::json!({"type":"status"}),
            serde_json::json!({"type":"spectrum","enabled":true}),
            serde_json::json!({"type":"audio_level","enabled":true}),
            serde_json::json!({"type":"log","enabled":true}),
            serde_json::json!({"type":"tune"}),
            serde_json::json!({"type":"tune","seconds":5,"single_hz":1500}),
            serde_json::json!({"type":"set_speed_level","level":3}),
            serde_json::json!({"type":"set_speed_level","level":"auto"}),
            serde_json::json!({"type":"chat","text":"hi"}),
            serde_json::json!({"type":"chat_history"}),
            serde_json::json!({"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg=="}),
            serde_json::json!({"type":"file_accept","transfer_id":4}),
            serde_json::json!({"type":"file_decline","transfer_id":4}),
            serde_json::json!({"type":"file_cancel","transfer_id":1}),
            serde_json::json!({"type":"listen","enabled":true}),
            serde_json::json!({"type":"listen","enabled":false}),
            serde_json::json!({"type":"monitor","enabled":true}),
        ] {
            let parsed: WsRequest = serde_json::from_value(request.clone()).unwrap();
            assert_eq!(parsed.id, None);
            let mut with_id = request;
            with_id["id"] = 17.into();
            let parsed: WsRequest = serde_json::from_value(with_id).unwrap();
            assert_eq!(parsed.id, Some(17));
        }
        assert!(serde_json::from_str::<WsRequest>(r#"{"type":"unknown","id":1}"#).is_err());
    }

    /// COP-270: `status` carries `listening`; the internal `link_holder`
    /// never reaches the wire.
    #[test]
    fn status_reply_carries_listening_but_not_the_link_holder() {
        let snapshot = WsStatus {
            listening: Some(false),
            link_holder: Some("W1AW".to_owned()),
            ..WsStatus::default()
        };
        let json = serde_json::to_string(&snapshot.reply(Some(1))).unwrap();
        assert!(json.contains(r#""listening":false"#), "{json}");
        assert!(!json.contains("link_holder"), "{json}");
        assert!(!json.contains("W1AW"), "{json}");
        let unknown = serde_json::to_string(&WsStatus::default().reply(None)).unwrap();
        assert!(!unknown.contains("listening"), "{unknown}");
    }

    /// COP-270: the `connect` pre-check refuses only while the daemon has
    /// published a session holding the link.
    #[test]
    fn check_connect_refuses_only_while_a_holder_is_published() {
        assert_eq!(WsStatus::default().check_connect(), Ok(()));
        let held = WsStatus {
            link_holder: Some("W1AW".to_owned()),
            ..WsStatus::default()
        };
        let message = held.check_connect().unwrap_err();
        assert_eq!(message, link_busy_message("W1AW"));
        assert!(message.contains("busy"), "{message}");
        assert!(message.contains("W1AW"), "{message}");
    }

    /// COP-270: `push_to` reaches only the named client, reports a missing
    /// one, and drops a client whose queue is full, as `push` does.
    #[test]
    fn push_to_reaches_only_the_named_client() {
        let (tx1, mut rx1) = mpsc::channel(1);
        let (tx2, mut rx2) = mpsc::channel(1);
        let (close1, close1_rx) = tokio::sync::watch::channel(false);
        let (close2, _close2_rx) = tokio::sync::watch::channel(false);
        let clients: ClientRegistry = Arc::new(Mutex::new(HashMap::new()));
        clients.lock().unwrap().insert(
            1,
            ReliableClient {
                tx: tx1,
                close: close1,
            },
        );
        clients.lock().unwrap().insert(
            2,
            ReliableClient {
                tx: tx2,
                close: close2,
            },
        );
        let push = WsPush {
            clients: clients.clone(),
        };
        let message = WsServerMessage::Error {
            message: link_busy_message("W1AW"),
            id: None,
        };
        assert!(push.push_to(1, &message));
        assert!(matches!(
            rx1.try_recv(),
            Ok(WsServerMessage::Error { id: None, .. })
        ));
        assert!(rx2.try_recv().is_err(), "client 2 must get nothing");
        assert!(!push.push_to(99, &message));
        assert!(push.push_to(1, &message));
        assert!(!push.push_to(1, &message), "a full queue drops the client");
        assert!(*close1_rx.borrow(), "the full client is told to close");
        assert!(!clients.lock().unwrap().contains_key(&1));
        assert!(clients.lock().unwrap().contains_key(&2));
    }

    pub(super) fn chat_entry(message_id: u64, state: ChatState) -> ChatEntry {
        ChatEntry {
            message_id,
            direction: ChatDirection::Out,
            text: format!("message {message_id}"),
            remote_call: "W1AW".to_owned(),
            timestamp_ms: message_id,
            state,
            reason: None,
        }
    }

    /// The daemon has published: `max_tune_s` is `Some`.
    pub(super) fn published_status(connected: bool, chat: Option<bool>) -> WsStatus {
        WsStatus {
            max_tune_s: Some(30),
            connected,
            chat,
            ..WsStatus::default()
        }
    }

    #[test]
    fn check_chat_refuses_bad_text_before_the_daemon_publishes() {
        let status = WsStatus::default();
        assert_eq!(status.max_tune_s, None);
        assert_eq!(status.check_chat("  ").unwrap_err(), "Message is empty");
        assert_eq!(
            status.check_chat(&"a".repeat(513)).unwrap_err(),
            "Message is 513 bytes; the limit is 512"
        );
        // Nothing about the session is checked before the daemon publishes.
        assert_eq!(status.check_chat("hello"), Ok(()));
    }

    #[test]
    fn check_chat_refuses_without_a_session_once_published() {
        assert_eq!(
            published_status(false, None)
                .check_chat("hello")
                .unwrap_err(),
            "No session: call a station first"
        );
    }

    #[test]
    fn check_chat_refuses_a_peer_without_chat() {
        assert_eq!(
            published_status(true, Some(false)).check_chat("hello").unwrap_err(),
            "The peer's coppad does not accept chat: it needs coppad 0.11.0 or later with its WebSocket API enabled"
        );
    }

    #[test]
    fn check_chat_accepts_a_chat_session() {
        assert_eq!(
            published_status(true, Some(true)).check_chat("hello"),
            Ok(())
        );
        // `chat` not yet published with a session: the daemon re-checks.
        assert_eq!(published_status(true, None).check_chat("hello"), Ok(()));
    }

    #[test]
    fn chat_log_keeps_the_last_100_oldest_first() {
        let mut log = ChatLog::default();
        for id in 1..=(CHAT_HISTORY_LEN as u64 + 5) {
            log.push(chat_entry(id, ChatState::Sending));
        }
        let ids: Vec<u64> = log.snapshot().iter().map(|e| e.message_id).collect();
        assert_eq!(ids.len(), CHAT_HISTORY_LEN);
        assert_eq!(ids.first(), Some(&6));
        assert_eq!(ids.last(), Some(&(CHAT_HISTORY_LEN as u64 + 5)));
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn chat_log_update_changes_state_and_reason() {
        let mut log = ChatLog::default();
        log.push(chat_entry(1, ChatState::Sending));
        log.push(chat_entry(2, ChatState::Sending));
        assert!(log.update(1, ChatState::Delivered, None));
        assert!(log.update(
            2,
            ChatState::Failed,
            Some("The session ended before the peer acknowledged the message".to_owned())
        ));
        assert!(!log.update(3, ChatState::Delivered, None));
        let snapshot = log.snapshot();
        assert_eq!(snapshot[0].state, ChatState::Delivered);
        assert_eq!(snapshot[0].reason, None);
        assert_eq!(snapshot[1].state, ChatState::Failed);
        assert_eq!(
            snapshot[1].reason.as_deref(),
            Some("The session ended before the peer acknowledged the message")
        );
    }

    #[test]
    fn status_carries_chat_only_when_set() {
        let json = serde_json::to_value(WsStatus::default().reply(None)).unwrap();
        assert!(json.get("chat").is_none(), "{json}");
        let json = serde_json::to_value(
            WsStatus {
                chat: Some(false),
                ..WsStatus::default()
            }
            .reply(None),
        )
        .unwrap();
        assert_eq!(json["chat"], false);
        let json = serde_json::to_value(
            WsStatus {
                chat: Some(true),
                ..WsStatus::default()
            }
            .reply(None),
        )
        .unwrap();
        assert_eq!(json["chat"], true);
    }

    /// COP-280: a live transfer of 13 bytes named `report.txt`.
    pub(super) fn file_summary(
        transfer_id: u64,
        direction: FileDirection,
        state: FileTransferState,
    ) -> FileSummary {
        FileSummary {
            transfer_id,
            direction,
            name: "report.txt".to_owned(),
            size: 13,
            sha256: "09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7".to_owned(),
            remote_call: "W1AW".to_owned(),
            state,
            bytes: 0,
        }
    }

    /// COP-280: each `file_offer` error row in the design, from the size and
    /// base64 checks, the published status and the file board.
    #[test]
    fn file_offer_is_prechecked() {
        use base64::engine::general_purpose::STANDARD;
        use coppa_protocol::app_file::{file_reason, FILE_MAX_BASE64_LEN, FILE_MAX_BYTES};
        // 65,537 bytes encode to exactly 87,384 characters: past the length
        // check, refused by the size check.
        let over = STANDARD.encode(vec![0u8; FILE_MAX_BYTES + 1]);
        assert_eq!(over.len(), FILE_MAX_BASE64_LEN);
        assert_eq!(
            decode_file_offer(&over).unwrap_err(),
            "The file is 65537 bytes; the limit is 65536"
        );
        let max = STANDARD.encode(vec![7u8; FILE_MAX_BYTES]);
        assert_eq!(decode_file_offer(&max).unwrap().len(), FILE_MAX_BYTES);
        // More than 87,384 characters is refused before decoding: these
        // are not even base64.
        assert_eq!(
            decode_file_offer(&"!".repeat(FILE_MAX_BASE64_LEN + 1)).unwrap_err(),
            file_reason::BASE64_TOO_LONG
        );
        assert_eq!(
            decode_file_offer(&"A".repeat(FILE_MAX_BASE64_LEN + 4)).unwrap_err(),
            "The file is over the 65536-byte limit"
        );
        assert_eq!(decode_file_offer("").unwrap_err(), "The file is empty");
        // The `send` request's wording.
        let decoder_message = STANDARD.decode("not base64!").unwrap_err().to_string();
        assert_eq!(
            decode_file_offer("not base64!").unwrap_err(),
            format!("Invalid base64: {decoder_message}")
        );
        assert_eq!(
            decode_file_offer("NzMgZGUgVkszQUJDCg==").unwrap(),
            b"73 de VK3ABC\n"
        );

        // Session checks wait for the daemon to publish.
        assert_eq!(WsStatus::default().check_file_offer(), Ok(()));
        assert_eq!(
            published_status(false, None)
                .check_file_offer()
                .unwrap_err(),
            "No session: call a station first"
        );
        assert_eq!(
            published_status(true, Some(false))
                .check_file_offer()
                .unwrap_err(),
            "The peer's coppad does not accept files: it needs coppad 0.22.0 or later with its WebSocket API enabled"
        );
        assert_eq!(
            published_status(true, Some(true)).check_file_offer(),
            Ok(())
        );

        let mut board = FileBoard::default();
        assert_eq!(board.check_offer(), Ok(()));
        board.upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Accepted,
        ));
        assert_eq!(
            board.check_offer(),
            Ok(()),
            "an incoming transfer is no bar"
        );
        board.upsert(file_summary(
            1,
            FileDirection::Out,
            FileTransferState::Offered,
        ));
        assert_eq!(
            board.check_offer().unwrap_err(),
            "A file transfer to the peer is already in progress"
        );
    }

    /// COP-280: `file_accept` and `file_decline` need a waiting incoming
    /// offer; `file_cancel` needs a live transfer either way.
    #[test]
    fn file_answers_are_prechecked() {
        let mut board = FileBoard::default();
        assert_eq!(
            board.check_answer(4).unwrap_err(),
            "No file offer with transfer_id 4 is waiting"
        );
        assert_eq!(
            board.check_cancel(9).unwrap_err(),
            "No file transfer with transfer_id 9 is in progress"
        );
        // An outgoing offer cannot be answered here, only cancelled.
        board.upsert(file_summary(
            4,
            FileDirection::Out,
            FileTransferState::Offered,
        ));
        assert!(board.check_answer(4).is_err());
        assert_eq!(board.check_cancel(4), Ok(()));
        board.remove(4);
        assert!(board.check_cancel(4).is_err());

        board.upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Offered,
        ));
        assert_eq!(board.check_answer(4), Ok(()));
        assert_eq!(
            board.check_answer(5).unwrap_err(),
            "No file offer with transfer_id 5 is waiting"
        );
        assert_eq!(board.check_cancel(4), Ok(()));
        board.upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Accepted,
        ));
        assert!(board.check_answer(4).is_err(), "already answered");
        assert_eq!(board.check_cancel(4), Ok(()));
        board.upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Complete,
        ));
        assert!(board.check_cancel(4).is_err(), "finished");
    }

    /// COP-280: the board keeps one live transfer each way, outgoing first,
    /// and a final state removes only the transfer it names.
    #[test]
    fn file_board_keeps_one_live_transfer_each_way() {
        let mut board = FileBoard::default();
        assert!(board.snapshot().is_empty());
        board.upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Offered,
        ));
        board.upsert(file_summary(
            1,
            FileDirection::Out,
            FileTransferState::Accepted,
        ));
        let ids: Vec<u64> = board.snapshot().iter().map(|s| s.transfer_id).collect();
        assert_eq!(ids, [1, 4]);
        assert_eq!(board.outgoing().map(|s| s.transfer_id), Some(1));
        assert_eq!(board.incoming().map(|s| s.transfer_id), Some(4));
        // A final state for another id leaves the live entry alone.
        board.upsert(file_summary(
            2,
            FileDirection::Out,
            FileTransferState::Failed,
        ));
        assert_eq!(board.outgoing().map(|s| s.transfer_id), Some(1));
        board.upsert(file_summary(
            1,
            FileDirection::Out,
            FileTransferState::Delivered,
        ));
        assert!(board.outgoing().is_none());
        board.remove(4);
        assert!(board.snapshot().is_empty());

        use FileTransferState as S;
        for state in [S::Offered, S::Accepted] {
            assert!(!state.is_final(), "{state:?}");
        }
        for state in [
            S::Delivered,
            S::Complete,
            S::Declined,
            S::Unanswered,
            S::Cancelled,
            S::Failed,
        ] {
            assert!(state.is_final(), "{state:?}");
        }
    }

    #[derive(JsonSchema)]
    #[serde(untagged)]
    #[allow(dead_code)]
    enum ProtocolMessage {
        Request(WsRequest),
        Server(WsServerMessage),
    }

    fn schema_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/schema/websocket-protocol-v1.json")
    }

    #[test]
    fn schema_file_matches_derived() {
        let schema = schemars::schema_for!(ProtocolMessage);
        let mut generated = serde_json::to_string_pretty(&schema).unwrap();
        let server = generated
            .find("\"WsServerMessage\": {")
            .expect("server schema");
        let status = generated[server..]
            .find("\"const\": \"status\"")
            .expect("status variant")
            + server;
        let property = generated[..status]
            .rfind("            \"type\": {")
            .expect("status property");
        generated.insert_str(property, "            \"tune_single_hz\": {\n              \"description\": \"Optional profile default for dashboard single-tone TUNE, in Hz.\",\n              \"type\": \"integer\",\n              \"format\": \"uint32\",\n              \"minimum\": 0\n            },\n");
        generated.push('\n');
        if std::env::var_os("UPDATE_WS_SCHEMA").is_some() {
            std::fs::create_dir_all(schema_path().parent().unwrap()).unwrap();
            std::fs::write(schema_path(), &generated).unwrap();
        }
        assert_eq!(std::fs::read_to_string(schema_path()).expect("run UPDATE_WS_SCHEMA=1 cargo test -p coppa-host --features websocket --lib schema_file_matches_derived"), generated);
    }

    /// The schema is a tracked, published contract: its doc-comment-derived
    /// descriptions must not cite gitignored local working notes; see
    /// CLAUDE.md's documentation policy.
    #[test]
    fn schema_cites_no_local_working_notes() {
        let schema = schemars::schema_for!(ProtocolMessage);
        let generated = serde_json::to_string(&schema).unwrap();
        assert!(
            !generated.contains("superpowers"),
            "schema cites local notes"
        );
    }

    #[test]
    fn golden_examples_validate_against_schema() {
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(schema_path()).unwrap()).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        for golden in golden_messages() {
            let instance: serde_json::Value = serde_json::from_str(golden).unwrap();
            assert!(validator.is_valid(&instance), "invalid golden: {golden}");
        }
        for request in [
            r#"{"type":"send","data":"/wA=","encoding":"base64","id":1}"#,
            r#"{"type":"log","enabled":true,"id":2}"#,
            r#"{"type":"status","id":3}"#,
            r#"{"type":"tune","seconds":5,"single_hz":1500,"id":4}"#,
            r#"{"type":"set_speed_level","level":3,"id":5}"#,
            r#"{"type":"set_speed_level","level":"auto","id":6}"#,
            r#"{"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg==","id":20}"#,
            r#"{"type":"file_accept","transfer_id":4,"id":5}"#,
            r#"{"type":"file_decline","transfer_id":4,"id":6}"#,
            r#"{"type":"file_cancel","transfer_id":1,"id":7}"#,
            r#"{"type":"listen","enabled":false,"id":7}"#,
            r#"{"type":"monitor","enabled":true,"id":7}"#,
        ] {
            assert!(
                validator.is_valid(&serde_json::from_str(request).unwrap()),
                "invalid request: {request}"
            );
        }
        assert!(!validator.is_valid(&serde_json::json!({"type":"bogus"})));
        assert!(
            !validator.is_valid(&serde_json::json!({"type":"data","encoding":"binary","data":"x"}))
        );
    }
}

/// Integration tests that require the `websocket` feature (tokio-tungstenite).
#[cfg(test)]
#[cfg(feature = "websocket")]
mod integration_tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;

    const TOKEN: &str = "0123456789abcdef0123";

    fn test_auth() -> WsAuth {
        WsAuth::new(TOKEN, ["http://localhost:3000"])
    }

    /// A client handshake request for `url` with an optional `Origin` and an
    /// optional `Authorization: Bearer` token (COP-53).
    fn client_request(
        url: &str,
        origin: Option<&str>,
        bearer: Option<&str>,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        let mut request = url.into_client_request().unwrap();
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        if let Some(token) = bearer {
            request.headers_mut().insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
            );
        }
        request
    }

    /// Start a real server on an ephemeral listener; return its address, its
    /// event receiver and its broadcast sender.
    async fn start_real_server(
        auth: Option<WsAuth>,
    ) -> (
        std::net::SocketAddr,
        mpsc::Receiver<HostEvent>,
        tokio::sync::broadcast::Sender<String>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = WebSocketServer::with_bind_addr(0, "127.0.0.1".to_string());
        if let Some(auth) = auth {
            server = server.with_auth(auth);
        }
        let event_rx = server.take_event_rx().expect("fresh server");
        let broadcast = server.broadcast_sender();
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });
        (addr, event_rx, broadcast)
    }

    async fn connect_test(
        request: tokio_tungstenite::tungstenite::handshake::client::Request,
    ) -> Result<
        (
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            tokio_tungstenite::tungstenite::handshake::client::Response,
        ),
        tokio_tungstenite::tungstenite::Error,
    > {
        use futures_util::StreamExt;
        let (mut ws, response) = tokio_tungstenite::connect_async(request).await?;
        let message = ws.next().await.unwrap()?;
        let hello: WsServerMessage = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert!(matches!(hello, WsServerMessage::Hello { version: 1, .. }));
        assert_eq!(
            serde_json::to_value(&hello).unwrap(),
            serde_json::to_value(WsServerMessage::hello()).unwrap()
        );
        Ok((ws, response))
    }

    /// Expect the handshake to fail with HTTP `status`; return the response.
    async fn expect_refused(
        request: tokio_tungstenite::tungstenite::handshake::client::Request,
        status: u16,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Response {
        match tokio_tungstenite::connect_async(request).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status().as_u16(), status, "{resp:?}");
                *resp
            }
            Err(other) => panic!("expected HTTP {status}, got error {other:?}"),
            Ok(_) => panic!("expected HTTP {status}, but the handshake succeeded"),
        }
    }

    async fn expect_no_event(event_rx: &mut mpsc::Receiver<HostEvent>) {
        if let Ok(event) =
            tokio::time::timeout(std::time::Duration::from_millis(300), event_rx.recv()).await
        {
            panic!("a refused handshake must emit no event, got {event:?}");
        }
    }

    async fn expect_connected(event_rx: &mut mpsc::Receiver<HostEvent>) -> u32 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv())
            .await
            .expect("timed out waiting for the Connected event")
            .expect("event channel closed");
        match event {
            HostEvent::Connected { client_id } => client_id,
            other => panic!("expected Connected, got {other:?}"),
        }
    }

    /// COP-53, the ticket's scenario: a browser page from an untrusted Origin
    /// with no token is refused at the HTTP upgrade, before any command is
    /// processed -- no `Connected` event, no broadcast subscription.
    #[tokio::test]
    async fn real_server_rejects_cross_origin_handshake_before_any_event() {
        let (addr, mut event_rx, broadcast) = start_real_server(Some(test_auth())).await;
        let url = format!("ws://{addr}/");
        expect_refused(
            client_request(&url, Some("https://evil.example"), None),
            403,
        )
        .await;
        expect_no_event(&mut event_rx).await;
        assert_eq!(broadcast.receiver_count(), 0);
    }

    #[tokio::test]
    async fn real_server_rejects_missing_token_with_401_and_no_event() {
        let (addr, mut event_rx, broadcast) = start_real_server(Some(test_auth())).await;
        let url = format!("ws://{addr}/");
        let resp = expect_refused(
            client_request(&url, Some("http://localhost:3000"), None),
            401,
        )
        .await;
        assert_eq!(
            resp.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
        expect_no_event(&mut event_rx).await;
        assert_eq!(broadcast.receiver_count(), 0);
    }

    #[tokio::test]
    async fn real_server_accepts_allowed_origin_with_query_token() {
        let (addr, mut event_rx, _broadcast) = start_real_server(Some(test_auth())).await;
        let url = format!("ws://{addr}/?token={TOKEN}");
        let (mut ws, _) = connect_test(client_request(&url, Some("http://localhost:3000"), None))
            .await
            .unwrap();
        expect_connected(&mut event_rx).await;

        ws.send(Message::Text(r#"{"type":"status"}"#.into()))
            .await
            .unwrap();
        let resp = ws.next().await.unwrap().unwrap();
        let msg: WsServerMessage = serde_json::from_str(resp.to_text().unwrap()).unwrap();
        assert!(matches!(msg, WsServerMessage::Status { .. }), "{msg:?}");

        ws.send(Message::Text(r#"{"type":"send","data":"Hello"}"#.into()))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            HostEvent::DataReceived { data, .. } => assert_eq!(data, b"Hello"),
            other => panic!("expected DataReceived, got {other:?}"),
        }
        ws.close(None).await.ok();
    }

    #[tokio::test]
    async fn real_server_accepts_bearer_token_without_origin() {
        let (addr, mut event_rx, _broadcast) = start_real_server(Some(test_auth())).await;
        let url = format!("ws://{addr}/");
        let (ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut event_rx).await;
        drop(ws);
    }

    #[tokio::test]
    async fn real_server_without_auth_refuses_every_handshake() {
        let (addr, mut event_rx, broadcast) = start_real_server(None).await;
        let url = format!("ws://{addr}/");
        expect_refused(client_request(&url, None, Some(TOKEN)), 401).await;
        expect_no_event(&mut event_rx).await;
        assert_eq!(broadcast.receiver_count(), 0);
    }

    #[tokio::test]
    async fn rejected_handshakes_do_not_consume_client_ids() {
        let (addr, mut event_rx, _broadcast) = start_real_server(Some(test_auth())).await;
        let url = format!("ws://{addr}/");
        expect_refused(
            client_request(&url, Some("https://evil.example"), Some(TOKEN)),
            403,
        )
        .await;
        expect_refused(client_request(&url, None, None), 401).await;
        let (ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        assert_eq!(expect_connected(&mut event_rx).await, FIRST_CLIENT_ID);
        drop(ws);
    }

    const PAGE: &str = "<html>COP-79</html>";

    /// COP-79: start a real, authenticated server that serves `index_html`
    /// (if any) to plain HTTP requests.
    async fn start_page_server(
        index_html: Option<&str>,
    ) -> (std::net::SocketAddr, mpsc::Receiver<HostEvent>) {
        start_http_server(index_html, None, None).await
    }

    /// COP-140: [`start_page_server`] that also reports `health` (if any) at
    /// `/health`, and closes idle connections after `head_timeout` (if set).
    async fn start_http_server(
        index_html: Option<&str>,
        health: Option<Health>,
        head_timeout: Option<std::time::Duration>,
    ) -> (std::net::SocketAddr, mpsc::Receiver<HostEvent>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server =
            WebSocketServer::with_bind_addr(0, "127.0.0.1".to_string()).with_auth(test_auth());
        if let Some(html) = index_html {
            server = server.with_index_html(html);
        }
        if let Some(health) = health {
            server = server.with_health(health);
        }
        if let Some(timeout) = head_timeout {
            server = server.with_head_read_timeout(timeout);
        }
        let event_rx = server.take_event_rx().expect("fresh server");
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });
        (addr, event_rx)
    }

    /// Send `request` raw over TCP and return everything the server writes
    /// before it closes the connection.
    async fn raw_exchange(addr: std::net::SocketAddr, request: &[u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_end(&mut response),
        )
        .await
        .expect("the server must close the connection after a static answer")
        .unwrap();
        String::from_utf8(response).unwrap()
    }

    fn plain_get(path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/html\r\n\r\n").into_bytes()
    }

    #[tokio::test]
    async fn plain_get_root_serves_the_configured_index() {
        let (addr, mut event_rx) = start_page_server(Some(PAGE)).await;
        let response = raw_exchange(addr, &plain_get("/")).await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            response.contains("\r\nContent-Type: text/html; charset=utf-8\r\n"),
            "{response}"
        );
        assert!(
            response.contains(&format!("\r\nContent-Length: {}\r\n", PAGE.len())),
            "{response}"
        );
        assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, PAGE);
        expect_no_event(&mut event_rx).await;
    }

    #[tokio::test]
    async fn plain_get_index_html_serves_the_configured_index() {
        let (addr, _event_rx) = start_page_server(Some(PAGE)).await;
        let response = raw_exchange(addr, &plain_get("/index.html")).await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with(&format!("\r\n\r\n{PAGE}")), "{response}");
    }

    #[tokio::test]
    async fn plain_get_root_without_an_index_configured_is_404() {
        let (addr, _event_rx) = start_page_server(None).await;
        let response = raw_exchange(addr, &plain_get("/")).await;
        assert!(
            response.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{response}"
        );
        assert!(response.ends_with("\r\n\r\nnot found\n"), "{response}");
    }

    #[tokio::test]
    async fn unknown_path_is_404() {
        let (addr, _event_rx) = start_page_server(Some(PAGE)).await;
        let response = raw_exchange(addr, &plain_get("/nope")).await;
        assert!(
            response.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{response}"
        );
        assert!(response.ends_with("\r\n\r\nnot found\n"), "{response}");
        assert!(!response.contains("nope"), "no request byte is echoed");
    }

    #[tokio::test]
    async fn post_root_is_405() {
        let (addr, _event_rx) = start_page_server(Some(PAGE)).await;
        let response = raw_exchange(
            addr,
            b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 6\r\n\r\nTUNE 1",
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nAllow: GET, HEAD\r\n"), "{response}");
        assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
        assert!(!response.contains(PAGE), "{response}");
    }

    #[tokio::test]
    async fn plain_get_health_reports_the_configured_status() {
        for (health, body) in [
            (Health::Ok, "{\"status\":\"ok\"}\n"),
            (Health::Degraded, "{\"status\":\"degraded\"}\n"),
        ] {
            let (addr, mut event_rx) = start_http_server(Some(PAGE), Some(health), None).await;
            let response = raw_exchange(addr, &plain_get("/health")).await;
            assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
            assert!(
                response.contains("\r\nContent-Type: application/json\r\n"),
                "{response}"
            );
            assert!(
                response.contains("\r\nCache-Control: no-store\r\n"),
                "{response}"
            );
            assert!(
                !response.contains("Access-Control-Allow-Origin"),
                "{response}"
            );
            let (_, got) = response.split_once("\r\n\r\n").unwrap();
            assert_eq!(got, body);
            expect_no_event(&mut event_rx).await;
        }
    }

    #[tokio::test]
    async fn health_ptt_fault_preserves_both_startup_verdicts() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for (verdict, startup_body) in [
            (Health::Ok, "{\"status\":\"ok\"}\n"),
            (Health::Degraded, "{\"status\":\"degraded\"}\n"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let fault = Arc::new(AtomicBool::new(false));
            let server = WebSocketServer::with_bind_addr(0, "127.0.0.1".to_string())
                .with_health(verdict)
                .with_ptt_fault(Arc::clone(&fault));
            tokio::spawn(async move {
                let _ = server.run_with_listener(listener).await;
            });
            for (failed, expected) in [
                (false, startup_body),
                (true, "{\"status\":\"degraded\",\"fault\":\"ptt\"}\n"),
                (false, startup_body),
            ] {
                fault.store(failed, Ordering::Relaxed);
                let get = raw_exchange(addr, &plain_get("/health")).await;
                let (headers, body) = get.split_once("\r\n\r\n").unwrap();
                assert_eq!(body, expected);
                assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
                assert!(headers.contains("Cache-Control: no-store"));
                assert!(headers.contains(&format!("Content-Length: {}", expected.len())));
                let head =
                    raw_exchange(addr, b"HEAD /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
                assert_eq!(head, format!("{headers}\r\n\r\n"));
            }
        }
    }

    #[tokio::test]
    async fn head_health_returns_headers_only() {
        let (addr, _event_rx) = start_http_server(None, Some(Health::Ok), None).await;
        let get = raw_exchange(addr, &plain_get("/health")).await;
        let head = raw_exchange(
            addr,
            b"HEAD /health HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/html\r\n\r\n",
        )
        .await;
        let (get_head, _) = get.split_once("\r\n\r\n").unwrap();
        assert_eq!(head, format!("{get_head}\r\n\r\n"), "no body after HEAD");
        assert!(head.contains("\r\nContent-Length: 16\r\n"), "{head}");
    }

    #[tokio::test]
    async fn health_is_404_when_not_configured() {
        let (addr, _event_rx) = start_page_server(Some(PAGE)).await;
        let response = raw_exchange(addr, &plain_get("/health")).await;
        assert!(
            response.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{response}"
        );
    }

    /// COP-140: sixteen sockets that never send a request head used to hold
    /// every permit for as long as they stayed open, so a health probe was
    /// reset. With the deadline they are closed and the probe gets through.
    #[tokio::test]
    async fn idle_connections_cannot_lock_out_a_health_probe() {
        use tokio::io::AsyncReadExt;
        let (addr, _event_rx) = start_http_server(
            None,
            Some(Health::Ok),
            Some(std::time::Duration::from_millis(300)),
        )
        .await;
        let mut idle = Vec::new();
        for _ in 0..MAX_CONCURRENT_CONNECTIONS {
            idle.push(tokio::net::TcpStream::connect(addr).await.unwrap());
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        for stream in &mut idle {
            let mut buf = [0u8; 16];
            let n = tokio::time::timeout(std::time::Duration::from_secs(1), stream.read(&mut buf))
                .await
                .expect("an idle connection must be closed by the head deadline")
                .unwrap_or(0);
            assert_eq!(n, 0, "an idle connection gets no response, only EOF");
        }
        let response = raw_exchange(addr, &plain_get("/health")).await;
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    }

    /// COP-140: the deadline covers the whole head, not each read, and a head
    /// that arrives in pieces before it still upgrades.
    #[tokio::test]
    async fn a_head_sent_in_time_is_not_cut_off() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (addr, mut event_rx) = start_http_server(
            None,
            Some(Health::Ok),
            Some(std::time::Duration::from_millis(300)),
        )
        .await;
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                b"GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\n\
                  Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n",
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        stream
            .write_all(
                format!(
                    "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                     Origin: http://localhost:3000\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = Vec::new();
        let mut buf = [0u8; 512];
        while !response.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
                .await
                .expect("the upgrade must be answered")
                .unwrap();
            assert!(n > 0, "closed before answering the upgrade");
            response.extend_from_slice(&buf[..n]);
        }
        let response = String::from_utf8_lossy(&response);
        assert!(
            response.starts_with("HTTP/1.1 101 Switching Protocols\r\n"),
            "{response}"
        );
        assert_eq!(expect_connected(&mut event_rx).await, FIRST_CLIENT_ID);
    }

    #[tokio::test]
    async fn oversized_request_head_is_refused() {
        let (addr, mut event_rx) = start_page_server(Some(PAGE)).await;
        let mut request = b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: ".to_vec();
        request.resize(9 * 1024, b'a');
        let response = raw_exchange(addr, &request).await;
        assert!(
            response.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
        expect_no_event(&mut event_rx).await;
    }

    /// The pre-read must hand an upgrade to the unchanged COP-53 gate, at the
    /// canonical `/ws` and at `/` as before, with a page configured.
    #[tokio::test]
    async fn upgrade_still_handshakes_through_the_pre_read() {
        let (addr, mut event_rx) = start_page_server(Some(PAGE)).await;
        for path in ["/ws", "/"] {
            let url = format!("ws://{addr}{path}");
            let (ws, response) =
                tokio_tungstenite::connect_async(client_request(&url, None, Some(TOKEN)))
                    .await
                    .unwrap();
            assert_eq!(response.status().as_u16(), 101, "{path}");
            expect_connected(&mut event_rx).await;
            drop(ws);
            // Drain this client's Disconnected before the next one connects.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv()).await;
        }
        let url = format!("ws://{addr}/ws");
        expect_refused(
            client_request(&url, Some("https://evil.example"), Some(TOKEN)),
            403,
        )
        .await;
        expect_refused(
            client_request(&url, Some("http://localhost:3000"), None),
            401,
        )
        .await;
        expect_no_event(&mut event_rx).await;
    }

    /// Helper: start a WebSocket server on a random port and return (port, event_rx).
    async fn start_server() -> (u16, mpsc::Receiver<HostEvent>) {
        let (addr, events, _) = start_real_server(Some(test_auth())).await;
        (addr.port(), events)
    }

    #[tokio::test]
    async fn test_ws_integration_send_data() {
        let (port, mut event_rx) = start_server().await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (mut ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        // Should get Connected event
        let event = event_rx.recv().await.unwrap();
        assert!(matches!(event, HostEvent::Connected { .. }));

        // Send data
        ws.send(Message::Text(r#"{"type":"send","data":"Hello"}"#.into()))
            .await
            .unwrap();

        let event = event_rx.recv().await.unwrap();
        match event {
            HostEvent::DataReceived { data, .. } => {
                assert_eq!(data, b"Hello");
            }
            other => panic!("Expected DataReceived, got {:?}", other),
        }

        ws.close(None).await.ok();
    }

    #[tokio::test]
    async fn test_ws_integration_status_response() {
        let (port, mut event_rx) = start_server().await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (mut ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        // Consume Connected event
        let _ = event_rx.recv().await.unwrap();

        // Request status
        ws.send(Message::Text(r#"{"type":"status"}"#.into()))
            .await
            .unwrap();

        // Should get a JSON response back (not a HostEvent)
        let resp = ws.next().await.unwrap().unwrap();
        let text = resp.to_text().unwrap();
        let msg: WsServerMessage = serde_json::from_str(text).unwrap();
        assert!(matches!(
            msg,
            WsServerMessage::Status {
                id: None,
                connected: false,
                ..
            }
        ));

        ws.close(None).await.ok();
    }

    /// Task 7 required scenario: "WebSocket `status` carries real `snr`/`level`."
    /// Unlike `test_ws_integration_status_response` above (which exercises the
    /// hand-rolled `start_server()` test helper, a separate stand-in that predates
    /// this task and still hardcodes `connected: false`), this test runs the real
    /// `WebSocketServer::run()` and verifies its `status` reply reflects whatever
    /// the daemon last wrote into `WebSocketServer::status()` -- e.g. after a frame
    /// decodes with a known SNR/speed level/CFO.
    #[tokio::test]
    async fn test_ws_integration_real_server_status_carries_live_values() {
        // Bind on an ephemeral port so we can discover it before calling run().
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener); // free it up for the real server to bind

        let server =
            WebSocketServer::with_bind_addr(port, "127.0.0.1".to_string()).with_auth(test_auth());
        let status = server.status();

        // Simulate what the daemon does after a frame decodes: write real values
        // into the shared status snapshot.
        {
            let mut snap = status.lock().await;
            snap.connected = true;
            snap.remote_call = Some("VK3DEF".to_string());
            snap.snr = Some(18);
            snap.level = Some(5);
            snap.cfo = Some(-3.5);
        }

        tokio::spawn(async move {
            let _ = server.run().await;
        });
        // Give the server a moment to bind.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (mut ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        ws.send(Message::Text(r#"{"type":"status"}"#.into()))
            .await
            .unwrap();

        let resp = ws.next().await.unwrap().unwrap();
        let text = resp.to_text().unwrap();
        let msg: WsServerMessage = serde_json::from_str(text).unwrap();
        match msg {
            WsServerMessage::Status {
                connected,
                remote_call,
                snr,
                level,
                cfo,
                short_cp_ok,
                cp_desync_episodes,
                ..
            } => {
                assert!(connected, "status should reflect the live connected flag");
                assert_eq!(remote_call.as_deref(), Some("VK3DEF"));
                assert_eq!(snr, Some(18), "status should carry the real SNR");
                assert_eq!(level, Some(5), "status should carry the real speed level");
                assert_eq!(cfo, Some(-3.5), "status should carry the real CFO estimate");
                assert_eq!(
                    short_cp_ok, None,
                    "short_cp_ok should stay None when cp_gate isn't fed"
                );
                assert_eq!(
                    cp_desync_episodes, 0,
                    "a station that never desynced must report 0, and must report it \
                     over the wire rather than by omission"
                );
            }
            other => panic!("Expected Status, got {:?}", other),
        }

        ws.close(None).await.ok();
    }

    /// COP-32: `run_with_listener` serves the listener its caller bound, so
    /// coppad can bind (and fail) before it reports itself ready.
    #[tokio::test]
    async fn run_with_listener_serves_the_callers_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // The configured port is ignored on this path.
        let mut server =
            WebSocketServer::with_bind_addr(0, "127.0.0.1".to_string()).with_auth(test_auth());
        let mut event_rx = server.take_event_rx().expect("fresh server");
        tokio::spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });

        let url = format!("ws://{addr}");
        let (ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv())
            .await
            .expect("timed out waiting for the Connected event")
            .expect("event channel closed");
        assert!(matches!(event, HostEvent::Connected { .. }), "{event:?}");
        drop(ws);
    }

    /// COP-28: the real `run()` numbers WebSocket clients from
    /// `FIRST_CLIENT_ID` (`0x4000_0001`), outside both the VARA command-port
    /// range (from 1) and the data-port range (from `0x8000_0001`), so an
    /// ID-keyed VARA reply can never be addressed by a WebSocket client's ID.
    #[tokio::test]
    async fn real_server_numbers_clients_from_first_client_id() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut server =
            WebSocketServer::with_bind_addr(port, "127.0.0.1".to_string()).with_auth(test_auth());
        let mut event_rx = server.take_event_rx().expect("fresh server");

        tokio::spawn(async move {
            let _ = server.run().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        let event = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv())
            .await
            .expect("timed out waiting for the first client's Connected event")
            .expect("event channel closed");
        assert!(matches!(
            event,
            HostEvent::Connected {
                client_id: FIRST_CLIENT_ID
            }
        ));

        drop(ws);
    }

    #[tokio::test]
    async fn test_ws_integration_invalid_json() {
        let (port, mut event_rx) = start_server().await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (mut ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        let _ = event_rx.recv().await.unwrap();

        // Send garbage JSON
        ws.send(Message::Text("not valid json".into()))
            .await
            .unwrap();

        // Should get an error response
        let resp = ws.next().await.unwrap().unwrap();
        let text = resp.to_text().unwrap();
        let msg: WsServerMessage = serde_json::from_str(text).unwrap();
        assert!(matches!(msg, WsServerMessage::Error { .. }));

        ws.close(None).await.ok();
    }

    #[tokio::test]
    async fn test_ws_integration_disconnect_event() {
        let (port, mut event_rx) = start_server().await;

        let url = format!("ws://127.0.0.1:{}", port);
        let (ws, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        // Connected
        let event = event_rx.recv().await.unwrap();
        assert!(matches!(event, HostEvent::Connected { .. }));

        // Drop the connection
        drop(ws);

        // Should get Disconnected
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), event_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, HostEvent::Disconnected { .. }));
    }

    /// Phase 4 Task 4 required scenario: "WS client subscribing gets spectrum
    /// frames" -- AND the flip side, which is the actual point of making this
    /// opt-in: a client that never sends `{"type":"spectrum","enabled":true}`
    /// must NOT receive `spectrum` broadcasts, even though every other
    /// broadcast message type (e.g. `data`) reaches every connection
    /// unconditionally. Runs the real `WebSocketServer::run()` (not the
    /// hand-rolled `start_server()` helper, which doesn't touch the broadcast
    /// channel at all).
    #[tokio::test]
    async fn test_ws_spectrum_is_opt_in_per_client() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let server =
            WebSocketServer::with_bind_addr(port, "127.0.0.1".to_string()).with_auth(test_auth());
        let broadcast_tx = server.broadcast_sender();

        tokio::spawn(async move {
            let _ = server.run().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let url = format!("ws://127.0.0.1:{}", port);

        // Client A subscribes to spectrum.
        let (mut ws_a, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        ws_a.send(Message::Text(
            r#"{"type":"spectrum","enabled":true}"#.into(),
        ))
        .await
        .unwrap();

        // Client B never opts in.
        let (mut ws_b, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();

        // Give both connections' select loops a moment to register the
        // subscribe message (Client A) before broadcasting.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let spectrum_msg = WsServerMessage::Spectrum {
            freq_low_hz: 350.0,
            freq_high_hz: 2750.0,
            bins: vec![-90.0; 128],
            timestamp_ms: 12345,
        };
        let spectrum_json = serde_json::to_string(&spectrum_msg).unwrap();
        broadcast_tx.send(spectrum_json.clone()).unwrap();

        // Client A (subscribed) must receive it.
        let resp = tokio::time::timeout(std::time::Duration::from_secs(2), ws_a.next())
            .await
            .expect("subscribed client should receive the spectrum broadcast")
            .unwrap()
            .unwrap();
        let received: WsServerMessage = serde_json::from_str(resp.to_text().unwrap()).unwrap();
        match received {
            WsServerMessage::Spectrum {
                bins, timestamp_ms, ..
            } => {
                assert_eq!(bins.len(), 128);
                assert_eq!(timestamp_ms, 12345);
            }
            other => panic!("expected Spectrum, got {:?}", other),
        }

        // Client B (not subscribed) must NOT receive the spectrum message.
        // Prove it not merely by a timeout (which could also mean "arriving
        // late") but by following up with a distinguishable broadcast Client
        // B unconditionally SHOULD receive (a `data` message, gated on
        // nothing) and confirming THAT is the first thing Client B sees.
        let canary = WsServerMessage::Data {
            encoding: DataEncoding::Utf8,
            data: "canary".to_string(),
        };
        broadcast_tx
            .send(serde_json::to_string(&canary).unwrap())
            .unwrap();

        let resp_b = tokio::time::timeout(std::time::Duration::from_secs(2), ws_b.next())
            .await
            .expect("client B should still receive the unconditional canary broadcast")
            .unwrap()
            .unwrap();
        let received_b: WsServerMessage = serde_json::from_str(resp_b.to_text().unwrap()).unwrap();
        match received_b {
            WsServerMessage::Data { data, .. } => {
                assert_eq!(
                    data, "canary",
                    "non-subscribed client's first received message must be the canary, \
                     not the filtered-out spectrum broadcast"
                );
            }
            other => panic!("expected the canary Data message, got {:?}", other),
        }

        ws_a.close(None).await.ok();
        ws_b.close(None).await.ok();
    }

    /// Receive one text message within 2 s and parse it as a `WsServerMessage`.
    async fn next_server_message<S>(ws: &mut S, who: &str) -> WsServerMessage
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        let resp = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap_or_else(|_| panic!("{who} should receive a message"))
            .unwrap()
            .unwrap();
        serde_json::from_str(resp.to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn test_ws_audio_level_and_spectrum_opt_ins_are_independent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let server =
            WebSocketServer::with_bind_addr(port, "127.0.0.1".to_string()).with_auth(test_auth());
        let broadcast_tx = server.broadcast_sender();

        tokio::spawn(async move {
            let _ = server.run().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let url = format!("ws://127.0.0.1:{}", port);

        // Client A opts into audio_level only; client B into spectrum only.
        let (mut ws_a, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        ws_a.send(Message::Text(
            r#"{"type":"audio_level","enabled":true}"#.into(),
        ))
        .await
        .unwrap();
        let (mut ws_b, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        ws_b.send(Message::Text(
            r#"{"type":"spectrum","enabled":true}"#.into(),
        ))
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let audio_level_json = serde_json::to_string(&WsServerMessage::AudioLevel {
            direction: AudioLevelDirection::Rx,
            peak_dbfs: -12.1,
            rms_dbfs: -31.4,
            clip_fraction: 0.0,
            state: AudioLevelState::Ok,
            duration_ms: 100,
            timestamp_ms: 1,
        })
        .unwrap();
        let spectrum_json = serde_json::to_string(&WsServerMessage::Spectrum {
            freq_low_hz: 350.0,
            freq_high_hz: 2750.0,
            bins: vec![-90.0; 128],
            timestamp_ms: 2,
        })
        .unwrap();
        let canary = |data: &str| {
            serde_json::to_string(&WsServerMessage::Data {
                encoding: DataEncoding::Utf8,
                data: data.to_string(),
            })
            .unwrap()
        };

        broadcast_tx.send(audio_level_json.clone()).unwrap();
        broadcast_tx.send(spectrum_json).unwrap();
        broadcast_tx.send(canary("canary")).unwrap();

        // A: audio_level, then the canary -- never the spectrum.
        match next_server_message(&mut ws_a, "client A").await {
            WsServerMessage::AudioLevel { timestamp_ms, .. } => assert_eq!(timestamp_ms, 1),
            other => panic!("client A expected AudioLevel, got {:?}", other),
        }
        match next_server_message(&mut ws_a, "client A").await {
            WsServerMessage::Data { data, .. } => assert_eq!(data, "canary"),
            other => panic!("client A expected the canary, got {:?}", other),
        }

        // B: spectrum, then the canary -- never the audio_level.
        match next_server_message(&mut ws_b, "client B").await {
            WsServerMessage::Spectrum { timestamp_ms, .. } => assert_eq!(timestamp_ms, 2),
            other => panic!("client B expected Spectrum, got {:?}", other),
        }
        match next_server_message(&mut ws_b, "client B").await {
            WsServerMessage::Data { data, .. } => assert_eq!(data, "canary"),
            other => panic!("client B expected the canary, got {:?}", other),
        }

        // A opts back out: the next audio_level is dropped for it.
        ws_a.send(Message::Text(
            r#"{"type":"audio_level","enabled":false}"#.into(),
        ))
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        broadcast_tx.send(audio_level_json).unwrap();
        broadcast_tx.send(canary("canary2")).unwrap();
        match next_server_message(&mut ws_a, "client A").await {
            WsServerMessage::Data { data, .. } => assert_eq!(data, "canary2"),
            other => panic!("opted-out client A expected canary2, got {:?}", other),
        }

        ws_a.close(None).await.ok();
        ws_b.close(None).await.ok();
    }
    #[tokio::test]
    async fn hello_is_first_and_ids_are_echoed() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (addr, mut events, _) = start_real_server(Some(test_auth())).await;
        let (mut ws, _) = tokio_tungstenite::connect_async(client_request(
            &format!("ws://{addr}"),
            None,
            Some(TOKEN),
        ))
        .await
        .unwrap();
        expect_connected(&mut events).await;
        let hello = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .expect("hello must arrive first")
            .unwrap()
            .unwrap();
        let hello: serde_json::Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["version"], 1);
        // COP-178: the same values the FFI and VERSIONINFO report.
        assert_eq!(hello["crate_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(hello["air_protocol_version"], 1);
        assert_eq!(hello["host_api_version"], 1);
        println!("{hello}");
        for (request, kind) in [
            (r#"{"type":"mycall","callsign":"N0CALL","id":1}"#, "ack"),
            (r#"{"type":"status","id":2}"#, "status"),
            (
                r#"{"type":"send","encoding":"base64","data":"/wA=","id":3}"#,
                "ack",
            ),
            (
                r#"{"type":"send","encoding":"base64","data":"?","id":4}"#,
                "error",
            ),
            (r#"{"type":"unknown","id":5}"#, "error"),
        ] {
            ws.send(Message::Text(request.into())).await.unwrap();
            let response = ws.next().await.unwrap().unwrap();
            let response: serde_json::Value =
                serde_json::from_str(response.to_text().unwrap()).unwrap();
            let request: serde_json::Value = serde_json::from_str(request).unwrap();
            assert_eq!(response["type"], kind);
            assert_eq!(response["id"], request["id"]);
        }
        assert!(
            matches!(events.recv().await.unwrap(), HostEvent::VaraCommand {command,..} if command == "MYCALL N0CALL")
        );
        assert!(
            matches!(events.recv().await.unwrap(), HostEvent::DataReceived {data,..} if data == [255,0])
        );
    }

    /// COP-121: a real server whose status snapshot and chat log (and, for
    /// COP-280, file board) the test can reach, with one authenticated
    /// client past its `hello`.
    use super::tests::{chat_entry, file_summary, published_status};

    async fn start_chat_server() -> (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        mpsc::Receiver<HostEvent>,
        Arc<tokio::sync::Mutex<WsStatus>>,
        Arc<Mutex<ChatLog>>,
        Arc<Mutex<FileBoard>>,
    ) {
        use futures_util::StreamExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = WebSocketServer::new(0).with_auth(test_auth());
        let mut events = server.take_event_rx().unwrap();
        let status = server.status();
        let chat_log = server.chat_log();
        let file_board = server.file_board();
        tokio::spawn(async move {
            server.run_with_listener(listener).await.unwrap();
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(client_request(
            &format!("ws://{addr}"),
            None,
            Some(TOKEN),
        ))
        .await
        .unwrap();
        expect_connected(&mut events).await;
        let hello = ws.next().await.unwrap().unwrap();
        assert!(hello.to_text().unwrap().contains(r#""type":"hello""#));
        (ws, events, status, chat_log, file_board)
    }

    async fn chat_reply(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        request: &str,
    ) -> serde_json::Value {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        ws.send(Message::Text(request.into())).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .expect("reply in time")
            .unwrap()
            .unwrap();
        serde_json::from_str(reply.to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn chat_request_becomes_a_chat_send_event() {
        let (mut ws, mut events, status, _, _) = start_chat_server().await;
        *status.lock().await = published_status(true, Some(true));
        let reply = chat_reply(&mut ws, r#"{"type":"chat","text":"hi","id":9}"#).await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":9}));
        match events.recv().await.unwrap() {
            HostEvent::ChatSend { text, .. } => assert_eq!(text, "hi"),
            other => panic!("expected ChatSend, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn refused_chat_gets_an_error_with_its_id_and_no_event() {
        let (mut ws, mut events, status, _, _) = start_chat_server().await;
        let reply = chat_reply(&mut ws, r#"{"type":"chat","text":"   ","id":13}"#).await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":"Message is empty","id":13})
        );
        *status.lock().await = published_status(false, None);
        let reply = chat_reply(&mut ws, r#"{"type":"chat","text":"hello","id":15}"#).await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":"No session: call a station first","id":15})
        );
        *status.lock().await = published_status(true, Some(false));
        let reply = chat_reply(&mut ws, r#"{"type":"chat","text":"hello","id":16}"#).await;
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["id"], 16);
        assert_eq!(
            reply["message"],
            coppa_protocol::app_stream::chat_reason::PEER_WITHOUT_CHAT
        );
        expect_no_event(&mut events).await;
    }

    #[tokio::test]
    async fn chat_history_is_answered_from_the_shared_log() {
        let (mut ws, mut events, _, chat_log, _) = start_chat_server().await;
        {
            let mut log = chat_log.lock().unwrap();
            log.push(chat_entry(1, ChatState::Delivered));
            log.push(ChatEntry {
                direction: ChatDirection::In,
                state: ChatState::Received,
                ..chat_entry(2, ChatState::Received)
            });
        }
        let reply = chat_reply(&mut ws, r#"{"type":"chat_history","id":17}"#).await;
        let message: WsServerMessage = serde_json::from_value(reply.clone()).unwrap();
        match message {
            WsServerMessage::ChatHistory { id, messages } => {
                assert_eq!(id, Some(17));
                assert_eq!(messages, chat_log.lock().unwrap().snapshot());
                assert_eq!(messages.len(), 2);
                assert_eq!(messages[0].message_id, 1);
                assert_eq!(messages[0].state, ChatState::Delivered);
                assert_eq!(messages[1].direction, ChatDirection::In);
            }
            other => panic!("expected chat_history, got {other:?}"),
        }
        expect_no_event(&mut events).await;
    }

    /// COP-280: `status.files` mirrors the shared board, and is absent when
    /// the board is empty.
    #[tokio::test]
    async fn status_lists_live_file_transfers() {
        let (mut ws, mut events, status, _, file_board) = start_chat_server().await;
        *status.lock().await = published_status(true, Some(true));
        let reply = chat_reply(&mut ws, r#"{"type":"status","id":8}"#).await;
        assert!(reply.get("files").is_none(), "{reply}");
        {
            let mut board = file_board.lock().unwrap();
            board.upsert(file_summary(
                4,
                FileDirection::In,
                FileTransferState::Offered,
            ));
            board.upsert(FileSummary {
                bytes: 5,
                ..file_summary(1, FileDirection::Out, FileTransferState::Accepted)
            });
        }
        let reply = chat_reply(&mut ws, r#"{"type":"status","id":9}"#).await;
        assert_eq!(reply["id"], 9);
        let message: WsServerMessage = serde_json::from_value(reply).unwrap();
        match message {
            WsServerMessage::Status { files, .. } => {
                assert_eq!(files, file_board.lock().unwrap().snapshot());
                assert_eq!(files.len(), 2);
                assert_eq!(files[0].transfer_id, 1);
                assert_eq!(files[0].bytes, 5);
                assert_eq!(files[1].transfer_id, 4);
                assert_eq!(files[1].state, FileTransferState::Offered);
            }
            other => panic!("expected status, got {other:?}"),
        }
        expect_no_event(&mut events).await;
    }

    /// COP-280: once the board shows the offer accepted, a second
    /// `file_accept` gets an error and no event.
    #[tokio::test]
    async fn a_second_answer_gets_an_error() {
        let (mut ws, mut events, _, _, file_board) = start_chat_server().await;
        file_board.lock().unwrap().upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Offered,
        ));
        let reply = chat_reply(&mut ws, r#"{"type":"file_accept","transfer_id":4,"id":5}"#).await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":5}));
        match events.recv().await.unwrap() {
            HostEvent::FileAccept { transfer_id, .. } => assert_eq!(transfer_id, 4),
            other => panic!("expected FileAccept, got {other:?}"),
        }
        file_board.lock().unwrap().upsert(file_summary(
            4,
            FileDirection::In,
            FileTransferState::Accepted,
        ));
        let reply = chat_reply(&mut ws, r#"{"type":"file_accept","transfer_id":4,"id":6}"#).await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":"No file offer with transfer_id 4 is waiting","id":6})
        );
        let reply = chat_reply(&mut ws, r#"{"type":"file_decline","transfer_id":4,"id":7}"#).await;
        assert_eq!(
            reply["message"],
            "No file offer with transfer_id 4 is waiting"
        );
        expect_no_event(&mut events).await;
    }

    /// COP-280: the four file requests reach the daemon as host events once
    /// their checks pass, and a refused one gets an error with its id.
    #[tokio::test]
    async fn file_requests_become_host_events() {
        let (mut ws, mut events, status, _, file_board) = start_chat_server().await;
        *status.lock().await = published_status(true, Some(true));
        let reply = chat_reply(
            &mut ws,
            r#"{"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg==","id":20}"#,
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":20}));
        match events.recv().await.unwrap() {
            HostEvent::FileOffer { name, data, .. } => {
                assert_eq!(name, "report.txt");
                assert_eq!(data, b"73 de VK3ABC\n");
            }
            other => panic!("expected FileOffer, got {other:?}"),
        }
        {
            let mut board = file_board.lock().unwrap();
            board.upsert(file_summary(
                1,
                FileDirection::Out,
                FileTransferState::Offered,
            ));
            board.upsert(file_summary(
                4,
                FileDirection::In,
                FileTransferState::Offered,
            ));
        }
        let reply = chat_reply(
            &mut ws,
            r#"{"type":"file_offer","name":"b.txt","data":"NzMgZGUgVkszQUJDCg==","id":21}"#,
        )
        .await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":coppa_protocol::app_file::file_reason::OUTGOING_BUSY,"id":21})
        );
        let reply = chat_reply(
            &mut ws,
            r#"{"type":"file_offer","name":"c.txt","data":"","id":22}"#,
        )
        .await;
        assert_eq!(reply["message"], "The file is empty");
        expect_no_event(&mut events).await;
        let reply = chat_reply(&mut ws, r#"{"type":"file_decline","transfer_id":4,"id":6}"#).await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":6}));
        match events.recv().await.unwrap() {
            HostEvent::FileDecline { transfer_id, .. } => assert_eq!(transfer_id, 4),
            other => panic!("expected FileDecline, got {other:?}"),
        }
        let reply = chat_reply(&mut ws, r#"{"type":"file_cancel","transfer_id":1,"id":7}"#).await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":7}));
        match events.recv().await.unwrap() {
            HostEvent::FileCancel { transfer_id, .. } => assert_eq!(transfer_id, 1),
            other => panic!("expected FileCancel, got {other:?}"),
        }
        let reply = chat_reply(&mut ws, r#"{"type":"file_cancel","transfer_id":9,"id":8}"#).await;
        assert_eq!(
            reply["message"],
            "No file transfer with transfer_id 9 is in progress"
        );
        expect_no_event(&mut events).await;
    }

    async fn start_push_server() -> (
        std::net::SocketAddr,
        mpsc::Receiver<HostEvent>,
        WsPush,
        tokio::sync::broadcast::Sender<String>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = WebSocketServer::new(0).with_auth(test_auth());
        let events = server.take_event_rx().unwrap();
        let push = server.push_handle();
        let broadcast = server.broadcast_sender();
        tokio::spawn(async move {
            server.run_with_listener(listener).await.unwrap();
        });
        (addr, events, push, broadcast)
    }

    #[tokio::test]
    async fn reliable_events_reach_a_client_that_reads_slowly() {
        let (addr, mut events, push, _) = start_push_server().await;
        let (mut ws, _) = connect_test(client_request(&format!("ws://{addr}"), None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        for n in 0..200 {
            push.push(&WsServerMessage::data_from_bytes(n.to_string().as_bytes()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        for n in 0..200 {
            let message = next_server_message(&mut ws, "client").await;
            assert!(matches!(message, WsServerMessage::Data {data, ..} if data == n.to_string()));
        }
        println!("200 sent, 200 received, zero drops");
    }

    #[tokio::test]
    async fn client_that_never_reads_is_disconnected() {
        let (addr, mut events, push, _) = start_push_server().await;
        let (_ws, _) = connect_test(client_request(&format!("ws://{addr}"), None, Some(TOKEN)))
            .await
            .unwrap();
        let id = expect_connected(&mut events).await;
        // Current-thread runtime cannot drain the queue during this synchronous burst.
        for _ in 0..=RELIABLE_QUEUE_DEPTH {
            push.push(&WsServerMessage::data_from_bytes(b"x"));
        }
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, HostEvent::Disconnected {client_id} if client_id == id));
        assert!(push.clients.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reliable_overflow_closes_socket_even_when_host_events_are_full() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = WebSocketServer::new(0).with_auth(test_auth());
        let event_tx = server.event_sender();
        let mut events = server.take_event_rx().unwrap();
        let push = server.push_handle();
        let task = tokio::spawn(async move {
            server.run_with_listener(listener).await.unwrap();
        });
        let (mut ws, _) = connect_test(client_request(&format!("ws://{addr}"), None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        for _ in 0..256 {
            event_tx
                .try_send(HostEvent::Disconnected { client_id: 0 })
                .unwrap();
        }
        for _ in 0..=RELIABLE_QUEUE_DEPTH {
            push.push(&WsServerMessage::data_from_bytes(b"x"));
        }
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap();
        assert!(
            closed.is_none() || closed.is_some_and(|result| result.is_err()),
            "transport must close without draining host events"
        );
        drop(events);
        task.abort();
    }

    #[tokio::test]
    async fn reliable_overflow_closes_socket_during_startup() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = WebSocketServer::new(0).with_auth(test_auth());
        let event_tx = server.event_sender();
        let events = server.take_event_rx().unwrap();
        let push = server.push_handle();
        let task = tokio::spawn(async move {
            server.run_with_listener(listener).await.unwrap();
        });
        // Block Connected before the server has written hello.
        for _ in 0..256 {
            event_tx
                .try_send(HostEvent::Disconnected { client_id: 0 })
                .unwrap();
        }
        let (mut ws, _) = tokio_tungstenite::connect_async(client_request(
            &format!("ws://{addr}"),
            None,
            Some(TOKEN),
        ))
        .await
        .unwrap();
        assert_eq!(push.clients.lock().unwrap().len(), 1);
        for _ in 0..=RELIABLE_QUEUE_DEPTH {
            push.push(&WsServerMessage::data_from_bytes(b"x"));
        }
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap();
        assert!(
            closed.is_none() || closed.is_some_and(|result| result.is_err()),
            "transport must close without draining host events"
        );
        drop(events);
        task.abort();
    }

    #[tokio::test]
    async fn reliable_send_after_client_disconnect_is_silent() {
        let (addr, mut events, push, _) = start_push_server().await;
        let (mut ws, _) = connect_test(client_request(&format!("ws://{addr}"), None, Some(TOKEN)))
            .await
            .unwrap();
        let id = expect_connected(&mut events).await;
        ws.close(None).await.unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(event, HostEvent::Disconnected {client_id} if client_id == id));
        push.push(&WsServerMessage::data_from_bytes(b"x"));
        assert!(push.clients.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn telemetry_lag_does_not_disconnect() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        let (addr, mut events, _, broadcast) = start_push_server().await;
        let (mut ws, _) = connect_test(client_request(&format!("ws://{addr}"), None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        ws.send(Message::Text(
            r#"{"type":"spectrum","enabled":true,"id":1}"#.into(),
        ))
        .await
        .unwrap();
        assert!(matches!(
            next_server_message(&mut ws, "client").await,
            WsServerMessage::Ack { id: 1 }
        ));
        for timestamp_ms in 0..200 {
            let json = serde_json::to_string(&WsServerMessage::Spectrum {
                bins: vec![-90.0; 128],
                timestamp_ms,
                freq_low_hz: 350.0,
                freq_high_hz: 5950.0,
            })
            .unwrap();
            broadcast.send(json).unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(matches!(
            next_server_message(&mut ws, "client").await,
            WsServerMessage::Spectrum { .. }
        ));
        assert!(
            events.try_recv().is_err(),
            "telemetry lag must not disconnect"
        );
    }

    fn monitor_json(source: &str, timestamp_ms: u64) -> String {
        serde_json::to_string(&WsServerMessage::Monitor(MonitorFrame {
            direction: MonitorDirection::Rx,
            timestamp_ms,
            source: source.into(),
            destination: "W1AW".into(),
            ssid: 0,
            kind: MonitorFrameKind::Data,
            waveform: MonitorWaveform::Ofdm,
            speed_level: Some(2),
            snr_db: Some(20),
            payload_bytes: 5,
            text: Some("hello".into()),
            base64: None,
        }))
        .unwrap()
    }

    async fn opt_in<S>(ws: &mut S, request: &str, id: u64)
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
            + Unpin,
    {
        ws.send(Message::Text(request.into())).await.unwrap();
        assert!(matches!(
            next_server_message(ws, "client").await,
            WsServerMessage::Ack { id: got } if got == id
        ));
    }

    async fn status_barrier<S>(ws: &mut S, id: u64)
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
            + Unpin,
    {
        ws.send(Message::Text(
            format!(r#"{{"type":"status","id":{id}}}"#).into(),
        ))
        .await
        .unwrap();
        match next_server_message(ws, "client").await {
            WsServerMessage::Status { id: Some(got), .. } if got == id => {}
            other => panic!("expected status {id} with no monitor before it, got {other:?}"),
        }
    }

    /// COP-275: only a client that opted in gets `monitor` messages; a
    /// client that opted in to `log` alone does not.
    #[tokio::test]
    async fn monitor_is_opt_in_per_client() {
        let (addr, mut events, _push, broadcast) = start_push_server().await;
        let url = format!("ws://{addr}");
        let (mut x, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        let (mut y, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        opt_in(&mut x, r#"{"type":"monitor","enabled":true,"id":1}"#, 1).await;
        opt_in(&mut y, r#"{"type":"log","enabled":true,"id":2}"#, 2).await;
        broadcast.send(monitor_json("VK3ABC", 1)).unwrap();
        match next_server_message(&mut x, "client").await {
            WsServerMessage::Monitor(frame) => assert_eq!(frame.source, "VK3ABC"),
            other => panic!("expected monitor, got {other:?}"),
        }
        // Y never opted in: the status reply is the next thing it reads.
        status_barrier(&mut y, 7).await;
        opt_in(&mut y, r#"{"type":"monitor","enabled":true,"id":3}"#, 3).await;
        broadcast.send(monitor_json("W1AW", 2)).unwrap();
        match next_server_message(&mut y, "client").await {
            WsServerMessage::Monitor(frame) => assert_eq!(frame.source, "W1AW"),
            other => panic!("expected monitor, got {other:?}"),
        }
    }

    /// COP-275: `enabled: false` stops the stream for that client only.
    #[tokio::test]
    async fn monitor_false_stops_the_stream() {
        let (addr, mut events, _push, broadcast) = start_push_server().await;
        let url = format!("ws://{addr}");
        let (mut a, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        let (mut b, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        opt_in(&mut a, r#"{"type":"monitor","enabled":true,"id":1}"#, 1).await;
        opt_in(&mut b, r#"{"type":"monitor","enabled":true,"id":2}"#, 2).await;
        opt_in(&mut b, r#"{"type":"monitor","enabled":false,"id":3}"#, 3).await;
        broadcast.send(monitor_json("VK3ABC", 1)).unwrap();
        match next_server_message(&mut a, "client").await {
            WsServerMessage::Monitor(frame) => assert_eq!(frame.timestamp_ms, 1),
            other => panic!("expected monitor, got {other:?}"),
        }
        status_barrier(&mut b, 4).await;
    }

    #[tokio::test]
    async fn log_is_opt_in_per_client() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        let (addr, mut events, push, broadcast) = start_push_server().await;
        let url = format!("ws://{addr}");
        let (mut a, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        let (mut b, _) = connect_test(client_request(&url, None, Some(TOKEN)))
            .await
            .unwrap();
        expect_connected(&mut events).await;
        a.send(Message::Text(
            r#"{"type":"log","enabled":true,"id":1}"#.into(),
        ))
        .await
        .unwrap();
        assert!(matches!(
            next_server_message(&mut a, "client").await,
            WsServerMessage::Ack { id: 1 }
        ));
        broadcast
            .send(
                serde_json::to_string(&WsServerMessage::Log {
                    level: "info".into(),
                    message: "decoded".into(),
                    timestamp_ms: 1,
                })
                .unwrap(),
            )
            .unwrap();
        assert!(
            matches!(next_server_message(&mut a, "client").await, WsServerMessage::Log {message,..} if message == "decoded")
        );
        // A correlated status request acts as a barrier after the filtered log.
        b.send(Message::Text(r#"{"type":"status","id":2}"#.into()))
            .await
            .unwrap();
        assert!(matches!(
            next_server_message(&mut b, "client").await,
            WsServerMessage::Status { id: Some(2), .. }
        ));
        push.push(&WsServerMessage::data_from_bytes(b"canary"));
        assert!(matches!(
            next_server_message(&mut b, "client").await,
            WsServerMessage::Data { .. }
        ));
    }
}

/// COP-83: `status` mirroring, `buffer`, and the `tune` and
/// `set_speed_level` requests against a real server.
#[cfg(test)]
mod cop83_tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::time::{Duration, Instant};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;

    const TOKEN: &str = "0123456789abcdef0123";

    type Client = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// A real server whose snapshot is `snapshot`, a connected client past
    /// `hello`, the server's event receiver (past `Connected`) and its push
    /// handle.
    async fn serve(snapshot: WsStatus) -> (Client, mpsc::Receiver<HostEvent>, WsPush) {
        serve_with_tune(snapshot, None).await
    }

    async fn serve_with_tune(
        snapshot: WsStatus,
        hz: Option<u32>,
    ) -> (Client, mpsc::Receiver<HostEvent>, WsPush) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server =
            WebSocketServer::new(0).with_auth(WsAuth::new(TOKEN, Vec::<String>::new()));
        if let Some(hz) = hz {
            server = server.with_tune_single_hz(hz);
        }
        *server.status().lock().await = snapshot;
        let mut events = server.take_event_rx().unwrap();
        let push = server.push_handle();
        tokio::spawn(async move {
            server.run_with_listener(listener).await.unwrap();
        });
        let mut request = format!("ws://{addr}").into_client_request().unwrap();
        request.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {TOKEN}")).unwrap(),
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let hello = next_json(&mut ws).await;
        assert_eq!(hello["type"], "hello");
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Some(HostEvent::Connected { .. })) => {}
            other => panic!("expected Connected, got {other:?}"),
        }
        (ws, events, push)
    }

    #[tokio::test]
    async fn cop357_status_reports_optional_tune_frequency() {
        use futures_util::SinkExt;
        for hz in [None, Some(575), Some(1500)] {
            let (mut ws, _, _) = serve_with_tune(WsStatus::default(), hz).await;
            ws.send(Message::Text(r#"{"type":"status","id":357}"#.into()))
                .await
                .unwrap();
            let status = next_json(&mut ws).await;
            assert_eq!(status["type"], "status");
            assert_eq!(status["id"], 357);
            assert_eq!(
                status.get("tune_single_hz").and_then(|v| v.as_u64()),
                hz.map(u64::from)
            );
            assert_eq!(status["connected"], false);
        }
    }

    async fn next_json(ws: &mut Client) -> serde_json::Value {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("a message within 2 s")
                .unwrap()
                .unwrap();
            if let Message::Text(text) = msg {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    async fn ask(ws: &mut Client, request: serde_json::Value) -> serde_json::Value {
        ws.send(Message::Text(request.to_string().into()))
            .await
            .unwrap();
        next_json(ws).await
    }

    async fn no_event(events: &mut mpsc::Receiver<HostEvent>) {
        let got = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        assert!(got.is_err(), "expected no host event, got {got:?}");
    }

    async fn next_event(events: &mut mpsc::Receiver<HostEvent>) -> HostEvent {
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("a host event within 2 s")
            .unwrap()
    }

    fn published() -> WsStatus {
        WsStatus {
            mycall: Some("N0CALL".to_owned()),
            max_tx_s: Some(30),
            max_tune_s: Some(30),
            speed_levels: Some((1..=8).collect()),
            ..WsStatus::default()
        }
    }

    #[tokio::test]
    async fn status_reply_mirrors_the_snapshot() {
        let heard = vec![HeardStation {
            call: "W1AW".to_owned(),
            last_heard_ms: 1_761_452_712_300,
            snr_db: Some(14),
            level: Some(2),
            grid: None,
        }];
        let link = LinkStats {
            in_flight: 1,
            retries: 1,
            max_retries: 10,
            rto_ms: 5200,
            fade_hold: false,
            fade_protection: "off".into(),
        };
        let snapshot = WsStatus {
            ptt: Some(true),
            ptt_since: Some(Instant::now()),
            busy: Some(true),
            waiting_for_clear_channel: Some(false),
            buffer: Some(412),
            speed_level: Some(3),
            speed_level_mode: Some(SpeedLevelMode::Manual),
            loop_heartbeat: Some(Instant::now()),
            heard: Some(heard),
            link: Some(link),
            ..published()
        };
        let (mut ws, _events, _push) = serve(snapshot).await;
        let reply = ask(&mut ws, serde_json::json!({"type":"status","id":1})).await;
        assert_eq!(reply["type"], "status");
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["ptt"], true);
        assert!(reply["ptt_keyed_ms"].as_u64().is_some());
        assert_eq!(reply["busy"], true);
        assert_eq!(reply["waiting_for_clear_channel"], false);
        assert_eq!(reply["buffer"], 412);
        assert_eq!(reply["speed_level"], 3);
        assert_eq!(reply["speed_level_mode"], "manual");
        assert_eq!(
            reply["speed_levels"],
            serde_json::json!([1, 2, 3, 4, 5, 6, 7, 8])
        );
        assert_eq!(reply["mycall"], "N0CALL");
        assert_eq!(reply["max_tx_s"], 30);
        assert_eq!(reply["max_tune_s"], 30);
        assert!(reply["loop_age_ms"].as_u64().is_some_and(|ms| ms < 1000));
        assert_eq!(reply["heard"][0]["call"], "W1AW");
        assert_eq!(
            reply["link"],
            serde_json::json!({"in_flight":1,"retries":1,"max_retries":10,"rto_ms":5200,"fade_hold":false,"fade_protection":"off"})
        );
    }

    #[test]
    fn status_reply_computes_ages_when_built() {
        let now = Instant::now();
        let reply = WsStatus {
            ptt: Some(true),
            ptt_since: Some(now - Duration::from_millis(1500)),
            loop_heartbeat: Some(now - Duration::from_millis(4000)),
            ..WsStatus::default()
        }
        .reply(Some(1));
        let json = serde_json::to_value(&reply).unwrap();
        assert!(json["ptt_keyed_ms"].as_u64().unwrap() >= 1500);
        assert!(json["loop_age_ms"].as_u64().unwrap() >= 4000);

        let reply = WsStatus {
            ptt: Some(false),
            ptt_since: Some(now),
            ..WsStatus::default()
        }
        .reply(Some(1));
        let json = serde_json::to_value(&reply).unwrap();
        assert_eq!(json["ptt"], false);
        assert!(json.get("ptt_keyed_ms").is_none());
    }

    #[test]
    fn status_without_daemon_data_keeps_the_v1_shape() {
        let json = serde_json::to_string(&WsStatus::default().reply(Some(1))).unwrap();
        assert_eq!(
            json,
            r#"{"type":"status","id":1,"connected":false,"cp_desync_episodes":0}"#
        );
    }

    /// COP-210: `phy_mode` values are the strings `"floor"` and
    /// `"ofdm:<level>"`, level 1-9; anything else is refused.
    #[test]
    fn phy_mode_values_serialize_as_strings() {
        assert_eq!(
            serde_json::to_string(&PhyMode::Floor).unwrap(),
            r#""floor""#
        );
        assert_eq!(
            serde_json::to_string(&PhyMode::Ofdm { level: 2 }).unwrap(),
            r#""ofdm:2""#
        );
        assert_eq!(
            serde_json::from_str::<PhyMode>(r#""floor""#).unwrap(),
            PhyMode::Floor
        );
        assert_eq!(
            serde_json::from_str::<PhyMode>(r#""ofdm:2""#).unwrap(),
            PhyMode::Ofdm { level: 2 }
        );
        for bad in [r#""ofdm:0""#, r#""ofdm:10""#, r#""bogus""#, r#""ofdm:""#] {
            assert!(serde_json::from_str::<PhyMode>(bad).is_err(), "{bad}");
        }
        let report = PhyModeReport {
            tx: Some(PhyMode::Floor),
            rx: None,
        };
        assert_eq!(
            serde_json::to_string(&report).unwrap(),
            r#"{"tx":"floor","rx":null}"#
        );
        assert_eq!(
            serde_json::from_str::<PhyModeReport>("{}").unwrap(),
            PhyModeReport::default()
        );
    }

    /// COP-210: a client that predates `phy_mode` still reads the new status.
    #[test]
    fn legacy_status_reader_ignores_phy_mode() {
        #[derive(Deserialize)]
        struct LegacyStatus {
            connected: bool,
        }
        let snapshot = WsStatus {
            connected: true,
            phy_mode: Some(PhyModeReport {
                tx: Some(PhyMode::Floor),
                rx: Some(PhyMode::Ofdm { level: 1 }),
            }),
            ..WsStatus::default()
        };
        let json = serde_json::to_string(&snapshot.reply(Some(1))).unwrap();
        assert!(
            json.contains(r#""phy_mode":{"tx":"floor","rx":"ofdm:1"}"#),
            "{json}"
        );
        let legacy: LegacyStatus = serde_json::from_str(&json).unwrap();
        assert!(legacy.connected);
    }

    #[tokio::test]
    async fn phy_mode_travels_on_the_reliable_queue() {
        let message = WsServerMessage::PhyMode {
            tx: Some(PhyMode::Floor),
            rx: None,
        };
        assert!(!is_lossy_telemetry(&message));
        let (mut ws, _events, push) = serve(WsStatus::default()).await;
        push.push(&message);
        assert_eq!(
            next_json(&mut ws).await,
            serde_json::json!({"type":"phy_mode","tx":"floor","rx":null})
        );
    }

    #[tokio::test]
    async fn buffer_travels_on_the_reliable_queue() {
        assert!(!is_lossy_telemetry(&WsServerMessage::Buffer { bytes: 15 }));
        assert!(!is_lossy_telemetry(&WsServerMessage::SpeedLevel {
            level: 3,
            mode: SpeedLevelMode::Manual
        }));
        let (mut ws, _events, push) = serve(WsStatus::default()).await;
        push.push(&WsServerMessage::Buffer { bytes: 15 });
        assert_eq!(
            next_json(&mut ws).await,
            serde_json::json!({"type":"buffer","bytes":15})
        );
    }

    /// COP-270: `listen` becomes the VARA `LISTEN` command, and a `connect`
    /// while the snapshot names a link holder is refused with its id and
    /// never reaches the daemon.
    #[tokio::test]
    async fn listen_becomes_a_listen_command_and_a_held_link_refuses_connect() {
        let (mut ws, mut events, _push) = serve(WsStatus::default()).await;
        for (enabled, command) in [(true, "LISTEN ON"), (false, "LISTEN OFF")] {
            let reply = ask(
                &mut ws,
                serde_json::json!({"type":"listen","enabled":enabled,"id":1}),
            )
            .await;
            assert_eq!(reply, serde_json::json!({"type":"ack","id":1}));
            match next_event(&mut events).await {
                HostEvent::VaraCommand { command: got, .. } => assert_eq!(got, command),
                other => panic!("expected VaraCommand, got {other:?}"),
            }
        }

        let held = WsStatus {
            link_holder: Some("W1AW".to_owned()),
            ..WsStatus::default()
        };
        let (mut ws, mut events, _push) = serve(held).await;
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"connect","source":"N0CALL","destination":"W1AW","id":7}),
        )
        .await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":link_busy_message("W1AW"),"id":7})
        );
        let got = tokio::time::timeout(Duration::from_millis(300), events.recv()).await;
        assert!(
            !matches!(got, Ok(Some(HostEvent::ConnectRequest { .. }))),
            "a refused connect must not reach the daemon: {got:?}"
        );
    }

    #[tokio::test]
    async fn tune_request_becomes_a_tune_event() {
        let (mut ws, mut events, _push) = serve(published()).await;
        let reply = ask(&mut ws, serde_json::json!({"type":"tune","id":1})).await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":1}));
        assert!(matches!(
            next_event(&mut events).await,
            HostEvent::Tune {
                seconds: None,
                single_hz: None,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn tune_with_seconds_and_single_hz_is_forwarded() {
        let (mut ws, mut events, _push) = serve(published()).await;
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"tune","seconds":5,"single_hz":1500,"id":2}),
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":2}));
        match next_event(&mut events).await {
            HostEvent::Tune {
                seconds, single_hz, ..
            } => {
                assert_eq!(seconds, Some(5.0));
                assert_eq!(single_hz, Some(1500.0));
            }
            other => panic!("expected Tune, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tune_without_a_callsign_is_refused() {
        let snapshot = WsStatus {
            mycall: None,
            ..published()
        };
        let (mut ws, mut events, _push) = serve(snapshot).await;
        let reply = ask(&mut ws, serde_json::json!({"type":"tune","id":3})).await;
        assert_eq!(
            reply,
            serde_json::json!({"type":"error","message":"No callsign is set; set MYCALL before TUNE","id":3})
        );
        no_event(&mut events).await;
    }

    #[tokio::test]
    async fn tune_seconds_out_of_range_is_refused() {
        let (mut ws, mut events, _push) = serve(published()).await;
        for (id, seconds) in [(10, 0.0), (11, -1.0), (12, 31.0), (13, 1e12)] {
            let reply = ask(
                &mut ws,
                serde_json::json!({"type":"tune","seconds":seconds,"id":id}),
            )
            .await;
            assert_eq!(
                reply,
                serde_json::json!({"type":"error","message":"TUNE seconds must be greater than 0 and at most 30","id":id})
            );
        }
        no_event(&mut events).await;
    }

    #[tokio::test]
    async fn tune_single_hz_out_of_range_is_refused() {
        let (mut ws, mut events, _push) = serve(published()).await;
        for (id, hz) in [(20, 299), (21, 3001)] {
            let reply = ask(
                &mut ws,
                serde_json::json!({"type":"tune","seconds":5,"single_hz":hz,"id":id}),
            )
            .await;
            assert_eq!(
                reply,
                serde_json::json!({"type":"error","message":"TUNE single_hz must be between 300 and 3000 Hz","id":id})
            );
        }
        no_event(&mut events).await;
    }

    #[tokio::test]
    async fn tune_is_forwarded_unchecked_without_daemon_data() {
        let (mut ws, mut events, _push) = serve(WsStatus::default()).await;
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"tune","seconds":500,"id":4}),
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":4}));
        assert!(matches!(
            next_event(&mut events).await,
            HostEvent::Tune { seconds: Some(s), .. } if s == 500.0
        ));
    }

    #[test]
    fn set_speed_level_parses_integer_and_auto() {
        let parse = |json: &str| serde_json::from_str::<WsRequest>(json).map(|r| r.message);
        assert!(matches!(
            parse(r#"{"type":"set_speed_level","level":3}"#),
            Ok(WsClientMessage::SetSpeedLevel {
                level: SpeedLevelSetting::Level(3)
            })
        ));
        assert!(matches!(
            parse(r#"{"type":"set_speed_level","level":"auto"}"#),
            Ok(WsClientMessage::SetSpeedLevel {
                level: SpeedLevelSetting::Auto(AutoKeyword::Auto)
            })
        ));
        assert!(parse(r#"{"type":"set_speed_level"}"#).is_err());
        assert!(parse(r#"{"type":"set_speed_level","level":"fast"}"#).is_err());
        assert!(parse(r#"{"type":"set_speed_level","level":-1}"#).is_err());
    }

    #[tokio::test]
    async fn set_speed_level_becomes_a_host_event() {
        let (mut ws, mut events, _push) = serve(published()).await;
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"set_speed_level","level":3,"id":7}),
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":7}));
        assert!(matches!(
            next_event(&mut events).await,
            HostEvent::SetSpeedLevel { level: Some(3), .. }
        ));
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"set_speed_level","level":"auto","id":9}),
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":9}));
        assert!(matches!(
            next_event(&mut events).await,
            HostEvent::SetSpeedLevel { level: None, .. }
        ));
    }

    #[tokio::test]
    async fn set_speed_level_outside_the_ladder_is_refused() {
        let (mut ws, mut events, _push) = serve(published()).await;
        for level in [9, 0] {
            let reply = ask(
                &mut ws,
                serde_json::json!({"type":"set_speed_level","level":level,"id":8}),
            )
            .await;
            let message =
                format!("Speed level {level} is not available on this profile (levels 1-8)");
            assert_eq!(
                reply,
                serde_json::json!({"type":"error","message":message,"id":8})
            );
        }
        no_event(&mut events).await;
    }

    #[tokio::test]
    async fn set_speed_level_is_forwarded_unchecked_without_daemon_data() {
        let (mut ws, mut events, _push) = serve(WsStatus::default()).await;
        let reply = ask(
            &mut ws,
            serde_json::json!({"type":"set_speed_level","level":9,"id":1}),
        )
        .await;
        assert_eq!(reply, serde_json::json!({"type":"ack","id":1}));
        assert!(matches!(
            next_event(&mut events).await,
            HostEvent::SetSpeedLevel { level: Some(9), .. }
        ));
    }
}
