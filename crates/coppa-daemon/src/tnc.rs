//! TNC (Terminal Node Controller) daemon mode.
//! Wires AFSK 1200 or G3RUH 9600 modem <-> CPAL audio <-> KISS TCP server <-> PTT control.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use anyhow::Result;
use tokio::sync::mpsc;

use coppa_audio::AudioRingProducer;
use coppa_host::kiss::KissChannelParams;
use coppa_radio::{NullPtt, PttControl, PttState, VoxPtt};

mod channel_access;
use channel_access::{Access, AccessParams, ChannelAccess};

use crate::audio_output::{
    discard_settled, OutputFeedback, PendingOutput, PlayoutFailure, PlayoutState, PlayoutWatch,
    DISCARD_SETTLE_TIMEOUT, PROGRESS_TICK,
};

/// PTT tail held after a TNC frame's last sample has played.
const TNC_TAIL: Duration = Duration::from_millis(50);

/// Modulated frames held behind the active one. Host frames wait for the
/// channel in [`HostTx`] and enter this queue only when the transmitter is
/// idle, so the queue behind the active frame holds digipeater repeats and
/// the frame `HostTx` has just released. `run_tnc` stops receiving host
/// frames while `HostTx` holds one, so a client sending faster than the
/// channel allows is backpressured by the KISS server's bounded channel.
const MAX_QUEUED_FRAMES: usize = 1;

/// Longest host frame the TNC will modulate, counted as FCS-free AX.25
/// bytes. The count covers the whole frame, so a two-address type-1 UI
/// frame sent over KISS carries at most 1008 information bytes; IL2P's 1023
/// figures are the codec's own limits. The AGWPE listener applies its own
/// separate 1024-byte body limit, which counts the one-byte port prefix of
/// raw `K`, so AGWPE frames reach this check at no more than 1023 bytes.
/// Longer frames are dropped before PTT with one warning, so one bad frame
/// cannot key the rig for minutes (COP-317). Digipeater repeats are held to
/// the same limit in `Digipeater::on_air_frame` (COP-331). The KISS
/// server's own 64 KiB disconnect threshold stays as it is: the OFDM
/// datagram port shares that decoder and has its own per-level limit.
const MAX_HOST_FRAME_LEN: usize = 1024;

/// Longest key-down, playback and PTT tail included. A frame still playing
/// this long after PTT keyed is cut mid-frame, PTT release attempted and the
/// rest dropped, with or without an output device; a frame that finishes
/// playing at the limit releases PTT with no tail time left (COP-317). A
/// refused release is retried like any other (COP-319). A legal
/// 1024-byte frame at 1200 baud keys for about 7.2 s at TXDELAY 30, and
/// every frame passes a 1024-byte check (host frames in `HostTx::accept`,
/// repeats in `Digipeater::on_air_frame`), so the limit cuts a frame only
/// when its playback runs slower than real time.
const MAX_KEY_DOWN: Duration = Duration::from_secs(30);

/// Where the active TNC transmission is.
#[derive(Debug)]
enum TncPhase {
    /// Waiting for the frame's last sample to play. `deadline` is the
    /// key-down limit: the tail entered on completion is clipped to it, so
    /// a frame that finishes at the limit releases PTT without one.
    Playing {
        watch: PlayoutWatch,
        deadline: Instant,
    },
    /// No playback feedback (no output device): nominal duration, capped at
    /// [`MAX_KEY_DOWN`]. `cut` marks a nominal duration beyond the cap.
    /// `deadline` is the key-down limit the tail is clipped to.
    Nominal {
        until: Instant,
        cut: bool,
        deadline: Instant,
    },
    /// Last sample played; holding PTT for the tail.
    Tail(Instant),
    /// Cancelled with PTT released (or its release retrying): holding the
    /// next frame until every
    /// cancelled sample below `through` is dropped (including the final
    /// sink's buffered tail) or `until` passes, so the stale tail cannot
    /// play at the start of the next keyed frame.
    Discarding { through: u64, until: Instant },
}

/// TNC transmit state: one keyed frame at a time, later frames queued
/// behind it (at most `MAX_QUEUED_FRAMES`; host frames first wait for the
/// channel in `HostTx`, which hands one over only while
/// [`is_idle`](Self::is_idle)), every sample retained
/// until the audio-out ring accepts it, and PTT released after the frame's
/// last sample is predicted to have played plus the 50 ms tail, the whole
/// key-down never exceeding `MAX_KEY_DOWN`.
/// Advanced from `run_tnc`'s select loop so receive forwarding and shutdown
/// stay serviceable while TX is backpressured.
pub struct TncTx {
    frames: VecDeque<Vec<f32>>,
    pending: PendingOutput,
    active: Option<TncPhase>,
    feedback: Option<Arc<OutputFeedback>>,
    sample_rate: u32,
    /// A PTT release was refused and the transmitter may still be keyed
    /// (COP-319). `poll` retries the release on every call until the
    /// backend accepts it, and no frame keys meanwhile. It carries no frame
    /// count: [`pending_frames`](Self::pending_frames) leaves it out.
    release_pending: bool,
}

impl TncTx {
    /// `feedback` is the output worker's playback progress; `None` when no
    /// output device is wired.
    pub fn new(feedback: Option<Arc<OutputFeedback>>, sample_rate: u32) -> Self {
        Self {
            frames: VecDeque::new(),
            pending: PendingOutput::default(),
            active: None,
            feedback,
            sample_rate: sample_rate.max(1),
            release_pending: false,
        }
    }

    /// Queue a modulated frame for transmission. Callers check
    /// [`has_room`](Self::has_room) first; `submit` itself does not drop.
    pub fn submit(&mut self, samples: Vec<f32>) {
        if !samples.is_empty() {
            self.frames.push_back(samples);
        }
    }

    /// True while another frame may be queued behind the active one.
    pub fn has_room(&self) -> bool {
        self.frames.len() < MAX_QUEUED_FRAMES
    }

    /// True while a frame is keyed or queued, or a refused PTT release
    /// awaits its retry: `run_tnc`'s 5 ms tick runs while this holds, and
    /// host frames and digipeater repeats wait for it to clear.
    pub fn is_busy(&self) -> bool {
        self.active.is_some() || !self.frames.is_empty() || self.release_pending
    }

    /// True when nothing is keyed or queued: a host frame may test the
    /// channel and key.
    pub fn is_idle(&self) -> bool {
        !self.is_busy()
    }

    /// Frames keyed or queued: the transmitter's share of an AGWPE `y`
    /// reply. The active frame counts until `poll` clears it, which is after
    /// its PTT tail (clipped to `MAX_KEY_DOWN`), or, for a cancelled
    /// frame, after its discard settles.
    pub fn pending_frames(&self) -> usize {
        self.frames.len() + usize::from(self.active.is_some())
    }

    // Repeats must start immediately after carrier sense, never wait behind a
    // client frame whose playout could outlast the pending repeat deadline.
    fn can_repeat(&self) -> bool {
        self.has_room() && !self.is_busy()
    }

    /// Advance TX: move retained samples into `out`, retry a refused PTT
    /// release, start the next frame, and complete or cancel the active one.
    pub fn poll(&mut self, now: Instant, out: &mut AudioRingProducer, ptt: &mut dyn PttControl) {
        self.pending.flush(out);
        if self.release_pending {
            self.release_ptt(ptt);
        }
        match self.active.as_mut() {
            None => {
                // The rig may still be keyed: no frame keys until a release
                // is accepted.
                if self.release_pending {
                    return;
                }
                let Some(frame) = self.frames.pop_front() else {
                    return;
                };
                // A refused key-down drops the frame before any sample
                // reaches the output, so nothing plays into an unkeyed rig.
                // No release follows: a `T 1` whose reply was lost may still
                // have keyed the rig, which the rigctld backend's own release
                // on drop covers at exit (docs/LIMITATIONS.md).
                if let Err(e) = ptt.set_ptt(PttState::Tx) {
                    tracing::error!(error = %e, "PTT key-down failed. Frame dropped without playback");
                    return;
                }
                // The key-down limit spans playback and the tail that follows
                // it, so a frame that finishes at the limit has no tail left.
                let deadline = now + MAX_KEY_DOWN;
                self.active = Some(match self.feedback {
                    Some(_) => {
                        let target = self.pending.push(&frame);
                        if let Some(feedback) = &self.feedback {
                            feedback.finish_through(target);
                        }
                        self.pending.flush(out);
                        TncPhase::Playing {
                            watch: PlayoutWatch::new(target, now, Some(MAX_KEY_DOWN)),
                            deadline,
                        }
                    }
                    None => {
                        // Nothing drains the ring without an output device,
                        // so don't queue samples that could never play.
                        let ms = frame.len() as u64 * 1000 / self.sample_rate as u64;
                        let nominal = Duration::from_millis(ms);
                        TncPhase::Nominal {
                            until: now + nominal.min(MAX_KEY_DOWN),
                            cut: nominal > MAX_KEY_DOWN,
                            deadline,
                        }
                    }
                });
            }
            Some(TncPhase::Playing { watch, deadline }) => {
                let (played, failed) = match self.feedback.as_ref() {
                    Some(fb) => (fb.played(), fb.is_failed()),
                    None => (0, true),
                };
                match watch.poll(played, failed, now) {
                    PlayoutState::Pending => {}
                    PlayoutState::Played => {
                        let deadline = *deadline;
                        self.enter_tail(now, deadline, ptt);
                    }
                    PlayoutState::Failed(why) => {
                        let discarded = self.pending.clear();
                        let through = self.pending.submitted();
                        if let Some(fb) = self.feedback.as_ref() {
                            fb.discard_through(through);
                        }
                        if why == PlayoutFailure::Watchdog {
                            tracing::error!(
                                limit_s = MAX_KEY_DOWN.as_secs(),
                                discarded,
                                "TNC key-down reached the 30 s limit; rest of frame dropped"
                            );
                        } else {
                            tracing::warn!(
                                reason = %why,
                                discarded,
                                "TNC transmission cancelled; samples discarded"
                            );
                        }
                        self.release_ptt(ptt);
                        let settled = self
                            .feedback
                            .as_ref()
                            .is_none_or(|fb| discard_settled(fb, through));
                        self.active = (!settled).then(|| TncPhase::Discarding {
                            through,
                            until: now + DISCARD_SETTLE_TIMEOUT,
                        });
                    }
                }
            }
            Some(TncPhase::Nominal {
                until,
                cut,
                deadline,
            }) => {
                if now >= *until {
                    if *cut {
                        tracing::error!(
                            limit_s = MAX_KEY_DOWN.as_secs(),
                            "TNC key-down reached the 30 s limit; rest of frame dropped"
                        );
                        self.release_ptt(ptt);
                        self.active = None;
                    } else {
                        let deadline = *deadline;
                        self.enter_tail(now, deadline, ptt);
                    }
                }
            }
            Some(TncPhase::Tail(until)) => {
                if now >= *until {
                    self.release_ptt(ptt);
                    self.active = None;
                }
            }
            Some(TncPhase::Discarding { through, until }) => {
                let settled = self
                    .feedback
                    .as_ref()
                    .is_none_or(|fb| discard_settled(fb, *through));
                if !settled && now >= *until {
                    // The output worker still holds new audio back until
                    // the sink confirms the drop.
                    tracing::warn!("TNC: cancelled audio not yet dropped by the output");
                }
                if settled || now >= *until {
                    self.active = None;
                }
            }
        }
    }

    /// Enter the tail after the active frame finished playing, clipped to
    /// the key-down `deadline`: a frame that finishes at the deadline has
    /// no tail time left, so PTT is released at once instead.
    fn enter_tail(&mut self, now: Instant, deadline: Instant, ptt: &mut dyn PttControl) {
        let until = (now + TNC_TAIL).min(deadline);
        if until > now {
            self.active = Some(TncPhase::Tail(until));
        } else {
            self.release_ptt(ptt);
            self.active = None;
        }
    }

    /// Release PTT after a keyed frame. The first refusal is logged at
    /// ERROR and sets `release_pending`, so `poll` retries on every 5 ms
    /// tick; later refusals in the same episode stay quiet, since the tick
    /// would repeat the line 200 times a second. An accepted retry logs
    /// once at INFO and clears the flag (COP-319).
    fn release_ptt(&mut self, ptt: &mut dyn PttControl) {
        match ptt.set_ptt(PttState::Rx) {
            Ok(()) => {
                if std::mem::take(&mut self.release_pending) {
                    tracing::info!("PTT release succeeded");
                }
            }
            Err(e) => {
                if !self.release_pending {
                    self.release_pending = true;
                    tracing::error!(error = %e, "PTT release failed. Transmitter may still be keyed");
                }
            }
        }
    }
}

// Cancels listeners on setup errors as well as normal shutdown. Listener-owned
// AGW client tasks are cancelled when their JoinSet is dropped.
struct ListenerTask(tokio::task::JoinHandle<Result<(), coppa_host::HostError>>);
impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Physical layer used by the KISS TNC. Both modes run at 48 kHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TncBaud {
    Afsk1200,
    G3ruh9600,
}

impl TncBaud {
    fn modem_name(self) -> &'static str {
        match self {
            Self::Afsk1200 => "afsk_1200",
            Self::G3ruh9600 => "g3ruh_9600",
        }
    }

    /// The port the AGWPE `G` and `g` replies describe (COP-164).
    fn agw_port_info(self) -> coppa_host::agw::AgwPortInfo {
        match self {
            Self::Afsk1200 => coppa_host::agw::AgwPortInfo::afsk_1200(),
            Self::G3ruh9600 => coppa_host::agw::AgwPortInfo::g3ruh_9600(),
        }
    }
}

enum TncDemodulator {
    Afsk(Box<coppa_codec::afsk::Demodulator>),
    G3ruh(Box<coppa_codec::g3ruh::Demodulator>),
}

impl TncDemodulator {
    fn new(baud: TncBaud) -> Self {
        match baud {
            TncBaud::Afsk1200 => Self::Afsk(Box::new(coppa_codec::afsk::Demodulator::new())),
            TncBaud::G3ruh9600 => Self::G3ruh(Box::default()),
        }
    }

    fn process(&mut self, samples: &[f32]) {
        match self {
            Self::Afsk(demod) => demod.process(samples),
            Self::G3ruh(demod) => demod.process(samples),
        }
    }

    fn carrier_detected(&self) -> bool {
        match self {
            Self::Afsk(demod) => demod.carrier_detected(),
            Self::G3ruh(demod) => demod.carrier_detected(),
        }
    }

    fn take_frames(&mut self) -> Vec<Vec<u8>> {
        match self {
            Self::Afsk(demod) => demod.take_frames(),
            Self::G3ruh(demod) => demod.take_frames(),
        }
    }
}

fn format_address(address: &coppa_protocol::ax25::Ax25Address) -> String {
    if address.ssid == 0 {
        address.callsign.clone()
    } else {
        format!("{}-{}", address.callsign, address.ssid)
    }
}

/// `(src, dest)` of an on-air frame, formatted as [`format_address`] does;
/// an address that does not decode is empty.
fn route(frame: &[u8]) -> (String, String) {
    use coppa_protocol::ax25::Ax25Address;
    let address = |bytes: Option<&[u8]>| {
        bytes
            .and_then(Ax25Address::from_bytes)
            .map(|a| format_address(&a))
            .unwrap_or_default()
    };
    (address(frame.get(7..14)), address(frame.get(..7)))
}

const DEDUPE_WINDOW: Duration = Duration::from_secs(30);
const BUSY_WAIT: Duration = Duration::from_secs(5);

struct Digipeater {
    alias: (String, u8),
    seen: VecDeque<(Vec<u8>, Instant)>,
}

impl Digipeater {
    fn new(alias: (String, u8)) -> Self {
        Self {
            alias,
            seen: VecDeque::new(),
        }
    }

    /// The marked repeat of a frame heard on air (FCS included), or `None`.
    /// A repeat longer than [`MAX_HOST_FRAME_LEN`] FCS-free bytes is dropped
    /// here with one warning naming its length and the limit, before it is
    /// parked or encoded, so PTT never keys for it (COP-331).
    fn on_air_frame(&mut self, now: Instant, frame: &[u8]) -> Option<Vec<u8>> {
        let marked = self.mark(now, frame)?;
        let bytes = marked.len().saturating_sub(2);
        if bytes > MAX_HOST_FRAME_LEN {
            let (src, dest) = route(&marked);
            tracing::warn!(
                bytes,
                max_bytes = MAX_HOST_FRAME_LEN,
                "TNC digipeater frame {src}>{dest} is longer than 1024 bytes; not repeated"
            );
            return None;
        }
        Some(marked)
    }

    fn mark(&mut self, now: Instant, frame: &[u8]) -> Option<Vec<u8>> {
        self.seen
            .retain(|(_, at)| now.duration_since(*at) < DEDUPE_WINDOW);
        // Only UI traffic is deduplicated. Connected-mode senders retransmit
        // byte-identical SABM, I and S frames after a loss; dropping those
        // retries would end a session on a single lost frame.
        if !coppa_protocol::ax25::is_ui(frame) {
            return coppa_protocol::ax25::digipeat(frame, &self.alias.0, self.alias.1);
        }
        let key = coppa_protocol::ax25::dedupe_key(frame);
        if self.seen.iter().any(|(old, _)| *old == key) {
            tracing::debug!("digipeat duplicate dropped");
            return None;
        }
        let marked = coppa_protocol::ax25::digipeat(frame, &self.alias.0, self.alias.1)?;
        if self.seen.len() == 64 {
            self.seen.pop_front();
        }
        self.seen.push_back((key, now));
        Some(marked)
    }

    fn submit(&self, frame: Vec<u8>, tx: &mut TncTx, mode: TxMode, baud: TncBaud) {
        use coppa_protocol::ax25::Ax25Address;
        let (src, dest) = route(&frame);
        let alias = Ax25Address {
            callsign: self.alias.0.clone(),
            ssid: self.alias.1,
        };
        // Repeat in the configured transmit mode, like a client frame, but
        // with the fixed lead-in: KISS TXDELAY does not change digipeater
        // timing.
        if let Some(audio) = mode.encode(&air_to_kiss(frame), baud, LeadIn::Fixed) {
            tracing::info!("Digipeated {src}>{dest} via {}", format_address(&alias));
            tx.submit(audio);
        }
    }
}

#[derive(Default)]
struct PendingRepeat(Option<(Vec<u8>, Instant)>);

impl PendingRepeat {
    fn park(&mut self, frame: Vec<u8>, now: Instant) {
        self.0 = Some((frame, now + BUSY_WAIT));
    }

    fn poll(&mut self, now: Instant, channel_busy: bool, has_room: bool) -> Option<Vec<u8>> {
        let (_, deadline) = self.0.as_ref()?;
        if now >= *deadline {
            self.0 = None;
            tracing::debug!("digipeat frame dropped: channel busy for 5s");
            return None;
        }
        if channel_busy || !has_room {
            return None;
        }
        self.0.take().map(|(frame, _)| frame)
    }
}

/// Configuration for TNC daemon mode.
pub struct TncConfig {
    pub baud: TncBaud,
    /// Opt-in exact callsign and SSID alias for automatic repeats.
    pub digipeat_alias: Option<(String, u8)>,
    pub kiss_port: u16,
    /// Optional connectionless AGWPE listener.
    pub agw_port: Option<u16>,
    /// Address the KISS TCP server binds to. Defaults to "127.0.0.1" (loopback only).
    pub bind_address: String,
    pub rig_address: Option<String>,
    pub vox_mode: bool,
    /// Preferred hardware rate; modem audio remains at 48 kHz.
    pub sample_rate: u32,
    /// Audio device name substring (case-insensitive) for both input and
    /// output; `None` uses the default devices.
    pub audio_device: Option<String>,
    /// Exact input device identity, overriding `audio_device` for this direction.
    pub input_device_id: Option<String>,
    /// Exact output device identity, overriding `audio_device` for this direction.
    pub output_device_id: Option<String>,
    // Channel selection is consumed only by the optional CPAL audio backend.
    #[cfg_attr(not(feature = "cpal-backend"), allow(dead_code))]
    pub input_channel: u16,
    #[cfg_attr(not(feature = "cpal-backend"), allow(dead_code))]
    pub output_channel: u16,
}

impl Default for TncConfig {
    fn default() -> Self {
        Self {
            baud: TncBaud::Afsk1200,
            digipeat_alias: None,
            kiss_port: 8001,
            agw_port: None,
            bind_address: "127.0.0.1".to_string(),
            rig_address: None,
            vox_mode: false,
            sample_rate: 48000,
            audio_device: None,
            input_device_id: None,
            output_device_id: None,
            input_channel: 0,
            output_channel: 0,
        }
    }
}

/// The lead-in before a modulated frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeadIn {
    /// The modulators' own lead-in: 36 HDLC flags (240 ms at 1200 baud,
    /// 30 ms at 9600 baud) or 29 IL2P bytes. Digipeater repeats use it.
    Fixed,
    /// This many HDLC flags, or IL2P `0x55` bytes, from KISS TXDELAY.
    Bytes(usize),
}

/// Lead-in flags (or IL2P bytes) for a KISS TXDELAY in 10 ms units:
/// `max(1, round(tx_delay × 10 ms × baud / 8))`. TXDELAY 30 is 45 flags at
/// 1200 baud and 360 flags at 9600 baud, both 300 ms.
fn lead_in_bytes(tx_delay: u8, baud: TncBaud) -> usize {
    let bit_rate: usize = match baud {
        TncBaud::Afsk1200 => 1200,
        TncBaud::G3ruh9600 => 9600,
    };
    ((usize::from(tx_delay) * 10 * bit_rate + 4000) / 8000).max(1)
}

/// Modulate a KISS data payload for the air.
///
/// KISS frames carry no FCS: the TNC adds it on transmit and checks and
/// strips it on receive (see [`air_to_kiss`]).
fn kiss_to_air(payload: &[u8], baud: TncBaud, lead_in: LeadIn) -> Vec<f32> {
    frame_to_air(&coppa_codec::afsk::append_fcs(payload), baud, lead_in)
}

/// Modulate an AX.25 frame that already carries its FCS.
fn frame_to_air(frame: &[u8], baud: TncBaud, lead_in: LeadIn) -> Vec<f32> {
    match (baud, lead_in) {
        (TncBaud::Afsk1200, LeadIn::Fixed) => coppa_codec::afsk::modulate(frame),
        (TncBaud::Afsk1200, LeadIn::Bytes(n)) => {
            coppa_codec::afsk::modulate_with_preamble(frame, n)
        }
        (TncBaud::G3ruh9600, LeadIn::Fixed) => coppa_codec::g3ruh::modulate(frame),
        (TncBaud::G3ruh9600, LeadIn::Bytes(n)) => {
            coppa_codec::g3ruh::modulate_with_preamble(frame, n)
        }
    }
}

fn kiss_to_air_with_fx25(payload: &[u8], lead_in: LeadIn) -> Result<Vec<f32>> {
    let frame = coppa_codec::afsk::append_fcs(payload);
    let audio = match lead_in {
        LeadIn::Fixed => coppa_codec::afsk::modulate_fx25(&frame),
        LeadIn::Bytes(n) => coppa_codec::afsk::modulate_fx25_with_preamble(&frame, n),
    };
    match audio {
        Ok(audio) => Ok(audio),
        Err(coppa_codec::afsk::Fx25Error::FrameTooLong) => {
            tracing::warn!("TNC frame exceeds FX.25 capacity; transmitting plain AX.25");
            Ok(kiss_to_air(payload, TncBaud::Afsk1200, lead_in))
        }
        Err(error) => Err(error.into()),
    }
}

/// Audio for a KISS payload on the TX path, or `None` when the payload
/// cannot be encoded. A KISS client can send arbitrary bytes (an empty
/// data frame is not a valid AX.25 frame), so a client-input encoding
/// error is logged and the frame is dropped; it never stops the TNC.
fn tnc_tx_audio(payload: &[u8], fx25: bool, baud: TncBaud, lead_in: LeadIn) -> Option<Vec<f32>> {
    // FX.25 is AFSK-only; run_tnc_mode refuses it at 9600 baud.
    if !fx25 || baud != TncBaud::Afsk1200 {
        return Some(kiss_to_air(payload, baud, lead_in));
    }
    match kiss_to_air_with_fx25(payload, lead_in) {
        Ok(audio) => Some(audio),
        Err(error) => {
            tracing::warn!(%error, "Dropping KISS frame that cannot be transmitted");
            None
        }
    }
}

/// Turn a decoded on-air frame into a KISS data payload.
///
/// KISS frames carry no FCS: the TNC adds it on transmit (see
/// [`kiss_to_air`]) and checks and strips it on receive. The demodulator
/// only emits frames whose FCS verified, so this only drops the 2 FCS bytes.
fn air_to_kiss(mut frame: Vec<u8>) -> Vec<u8> {
    frame.truncate(frame.len().saturating_sub(2));
    frame
}

/// Host (KISS and AGWPE) frames on their way to [`TncTx`]: modulated with
/// the KISS TXDELAY lead-in, then held in a [`ChannelAccess`] stage until
/// the channel is clear and a p-persistence draw succeeds (COP-276).
struct HostTx {
    access: ChannelAccess,
    params: Arc<KissChannelParams>,
    mode: TxMode,
    baud: TncBaud,
}

impl HostTx {
    fn new(
        params: Arc<KissChannelParams>,
        mode: TxMode,
        baud: TncBaud,
        draw: Box<dyn FnMut() -> u8 + Send>,
    ) -> Self {
        Self {
            access: ChannelAccess::new(draw),
            params,
            mode,
            baud,
        }
    }

    /// True while another host frame may be taken.
    fn has_room(&self) -> bool {
        self.access.has_room()
    }

    /// True while a host frame waits for the channel.
    fn is_waiting(&self) -> bool {
        self.access.is_waiting()
    }

    /// Frames waiting for the channel: this stage's share of an AGWPE `y`
    /// reply.
    fn pending_frames(&self) -> usize {
        self.access.pending_frames()
    }

    /// Modulate a host frame with the current TXDELAY and hold it for
    /// channel access. AX.25, FX.25 or IL2P at the configured baud; a frame
    /// that cannot be encoded is dropped with a warning (see TxMode::encode).
    /// A frame longer than [`MAX_HOST_FRAME_LEN`] is dropped before PTT with
    /// one warning that names its length and the limit, and the stage stays
    /// free for the next frame (COP-317).
    fn accept(&mut self, ax25: &[u8], now: Instant) {
        if ax25.len() > MAX_HOST_FRAME_LEN {
            tracing::warn!(
                bytes = ax25.len(),
                max_bytes = MAX_HOST_FRAME_LEN,
                "TNC host frame is longer than 1024 bytes; dropped before PTT"
            );
            return;
        }
        let lead_in = LeadIn::Bytes(lead_in_bytes(self.params.tx_delay(), self.baud));
        if let Some(audio) = self.mode.encode(ax25, self.baud, lead_in) {
            self.access.accept(audio, now);
        }
    }

    /// Test the channel for the waiting frame and, when it may key, hand it
    /// to `tnc_tx`, which keys PTT in the same call.
    fn service(
        &mut self,
        now: Instant,
        channel_busy: bool,
        tnc_tx: &mut TncTx,
        out: &mut AudioRingProducer,
        ptt: &mut dyn PttControl,
    ) {
        let params = AccessParams::from_kiss(&self.params);
        match self
            .access
            .poll(now, channel_busy, tnc_tx.is_idle(), params)
        {
            Access::Key(audio) => {
                tnc_tx.submit(audio);
                tnc_tx.poll(now, out, ptt);
            }
            Access::Wait | Access::Dropped => {}
        }
    }
}

// KISS and AGWPE frames enter the same channel-access stage; callers take a
// frame only while `host.has_room()`.
fn submit_host_frame(
    host: &mut HostTx,
    tnc_tx: &mut TncTx,
    ax25: &[u8],
    now: Instant,
    channel_busy: bool,
    out: &mut AudioRingProducer,
    ptt: &mut dyn PttControl,
) {
    host.accept(ax25, now);
    host.service(now, channel_busy, tnc_tx, out, ptt);
}

// Both host adapters see exactly the same FCS-free receiver output
// (PacketReceiver already strips AX.25/FX.25 FCS; IL2P carries none).
fn forward_received(
    payload: Vec<u8>,
    kiss: &tokio::sync::broadcast::Sender<Vec<u8>>,
    agw: Option<&tokio::sync::broadcast::Sender<Vec<u8>>>,
) {
    if let Some(sender) = agw {
        let _ = sender.send(payload.clone());
    }
    let _ = kiss.send(payload);
}

/// Run the TNC daemon.
///
/// Wires together:
/// - KISS TCP server (accepts AX.25 frames from host apps)
/// - Selected demodulator (decodes audio → AX.25 frames)
/// - Selected modulator (encodes AX.25 frames → audio)
/// - PTT control (keys the radio during TX)
/// - CPAL audio I/O (optional, enabled with `cpal-backend` feature)
pub async fn run_tnc(config: TncConfig) -> Result<()> {
    run_tnc_mode(config, TxMode::Ax25).await
}

/// Run the TNC with maximum-FEC IL2P transmission and automatic AX.25/IL2P RX.
///
/// Returns the same audio, KISS binding and rig setup errors as [`run_tnc`].
pub async fn run_tnc_with_il2p(config: TncConfig) -> Result<()> {
    run_tnc_mode(config, TxMode::Il2p).await
}

/// Run the TNC with FX.25 transmit and automatic AX.25/FX.25 receive.
/// Frames exceeding the stuffed FX.25 capacity fall back to ordinary AX.25.
// Library API for `coppa tnc --fx25`; the coppad binary compiles this module
// privately and only starts the plain TNC, so it would flag this as dead code.
#[allow(dead_code)]
pub async fn run_tnc_with_fx25(config: TncConfig) -> Result<()> {
    run_tnc_mode(config, TxMode::Fx25).await
}

#[derive(Debug, Clone, Copy)]
enum TxMode {
    Ax25,
    Fx25,
    Il2p,
}
impl TxMode {
    /// FX.25 and IL2P are AFSK formats; run_tnc_mode refuses them at 9600 baud.
    fn encode(self, frame: &[u8], baud: TncBaud, lead_in: LeadIn) -> Option<Vec<f32>> {
        match self {
            Self::Ax25 => Some(kiss_to_air(frame, baud, lead_in)),
            Self::Fx25 => tnc_tx_audio(frame, true, baud, lead_in),
            Self::Il2p => match match lead_in {
                LeadIn::Fixed => coppa_codec::il2p::modulate(frame),
                LeadIn::Bytes(n) => coppa_codec::il2p::modulate_with_lead_in(frame, n),
            } {
                Ok(audio) => Some(audio),
                Err(error) => {
                    tracing::warn!(%error, "TNC frame cannot be encoded as IL2P; dropping frame");
                    None
                }
            },
        }
    }
}

/// AX.25 at the configured baud, plus automatic IL2P receive at 1200 baud
/// (IL2P is an AFSK format). Yields FCS-free KISS payloads.
struct PacketReceiver {
    ax25: TncDemodulator,
    il2p: Option<coppa_codec::il2p::Demodulator>,
}
impl Default for PacketReceiver {
    fn default() -> Self {
        Self::new(TncBaud::Afsk1200)
    }
}
impl PacketReceiver {
    fn new(baud: TncBaud) -> Self {
        Self {
            ax25: TncDemodulator::new(baud),
            il2p: (baud == TncBaud::Afsk1200).then(Default::default),
        }
    }
    /// COP-299: either packet receiver can sense a carrier.
    fn carrier_detected(&self) -> bool {
        self.ax25.carrier_detected() || self.il2p.as_ref().is_some_and(|d| d.carrier_detected())
    }

    fn process(&mut self, audio: &[f32]) -> Vec<Vec<u8>> {
        self.ax25.process(audio);
        let mut frames: Vec<_> = self
            .ax25
            .take_frames()
            .into_iter()
            .map(air_to_kiss)
            .collect();
        if let Some(il2p) = &mut self.il2p {
            il2p.process(audio);
            frames.extend(il2p.take_frames());
        }
        frames
    }
}

/// One input block of the demod worker, combining packet carrier detection
/// with the spectral detector for host frames and digipeater repeats.
struct ReceiveChain {
    receiver: PacketReceiver,
    gate: coppa_ml::busy_gate::BusyGate,
}
impl ReceiveChain {
    fn new(baud: TncBaud) -> Self {
        Self {
            receiver: PacketReceiver::new(baud),
            gate: coppa_ml::busy_gate::BusyGate::new(48_000.0),
        }
    }
    fn process(&mut self, block: &[f32]) -> Vec<Vec<u8>> {
        let frames = self.receiver.process(block);
        self.gate.observe(block);
        frames
    }
    fn channel_busy(&self) -> bool {
        self.receiver.carrier_detected() || self.gate.current()
    }
}

async fn run_tnc_mode(config: TncConfig, mode: TxMode) -> Result<()> {
    if matches!(mode, TxMode::Fx25) && config.baud != TncBaud::Afsk1200 {
        anyhow::bail!(
            "FX.25 is only supported at 1200 baud (AFSK); remove --fx25 or use --baud 1200"
        );
    }
    if matches!(mode, TxMode::Il2p) && config.baud != TncBaud::Afsk1200 {
        anyhow::bail!(
            "IL2P is only supported at 1200 baud (AFSK); remove --il2p or use --baud 1200"
        );
    }
    #[cfg(not(feature = "cpal-backend"))]
    for (key, value) in [
        ("audio_device", config.audio_device.as_deref()),
        ("input_device_id", config.input_device_id.as_deref()),
        ("output_device_id", config.output_device_id.as_deref()),
    ] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            anyhow::bail!(
                "TNC {key} = {value:?} requires the cpal-backend feature to select an audio device"
            );
        }
    }
    tracing::info!(
        kiss_port = config.kiss_port,
        preferred_hardware_rate = config.sample_rate,
        engine_rate = 48_000,
        modem = config.baud.modem_name(),
        "TNC mode"
    );
    tracing::info!(
        "TNC channel access: wait for a clear channel, then p-persistence (KISS defaults TXDELAY {}, persistence {}, slot time {})",
        KissChannelParams::DEFAULT_TX_DELAY,
        KissChannelParams::DEFAULT_PERSISTENCE,
        KissChannelParams::DEFAULT_SLOT_TIME
    );

    // -------------------------------------------------------------------------
    // 1. KISS server
    // -------------------------------------------------------------------------
    let mut kiss_server =
        coppa_host::kiss::KissServer::with_bind_addr(config.kiss_port, config.bind_address.clone());
    let tx_receiver = kiss_server
        .take_tx_receiver()
        .expect("take_tx_receiver called twice");
    let rx_sender = kiss_server.rx_sender();
    // KISS TXDELAY, persistence, slot time and full duplex for host frames.
    let kiss_params = kiss_server.channel_params();

    let kiss_addr = format!("{}:{}", config.bind_address, config.kiss_port);
    let kiss_listener = tokio::net::TcpListener::bind(&kiss_addr)
        .await
        .with_context(|| format!("Cannot bind KISS listener at {kiss_addr} (--port)"))?;
    let pending = Arc::new(AtomicUsize::new(0));
    let mut agw_receiver = None;
    let mut agw_sender = None;
    let mut agw_task = None;
    if let Some(port) = config.agw_port {
        let addr = format!("{}:{port}", config.bind_address);
        let listener = tokio::net::TcpListener::bind(&addr)
            .await
            .with_context(|| format!("Cannot bind AGWPE listener at {addr} (--agw-port)"))?;
        let mut server =
            coppa_host::agw::AgwServer::with_bind_addr(port, config.bind_address.clone())
                .with_pending_frames(pending.clone())
                .with_port_info(config.baud.agw_port_info());
        agw_receiver = server.take_tx_receiver();
        agw_sender = Some(server.rx_sender());
        agw_task = Some(ListenerTask(tokio::spawn(async move {
            server.run_with_listener(listener).await
        })));
        tracing::info!(%addr, "AGWPE server listening");
    }
    let mut kiss_task = ListenerTask(tokio::spawn(async move {
        kiss_server.run_with_listener(kiss_listener).await
    }));
    tracing::info!(port = config.kiss_port, "KISS server listening");

    // -------------------------------------------------------------------------
    // 2. PTT
    // -------------------------------------------------------------------------
    let mut ptt: Box<dyn PttControl> = if config.vox_mode {
        tracing::info!("PTT: VOX mode");
        Box::new(VoxPtt::new())
    } else if let Some(ref addr) = config.rig_address {
        tracing::info!(%addr, "PTT: rigctld");
        match coppa_radio::rigctld::RigctldClient::connect(addr) {
            Ok(client) => Box::new(client),
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "Failed to connect to rigctld, falling back to NullPtt"
                );
                Box::new(NullPtt::new())
            }
        }
    } else {
        tracing::info!("PTT: null (no PTT configured)");
        Box::new(NullPtt::new())
    };
    // COP-31: every backend assumes RX at construction; make the rig match,
    // so a restart un-keys a transmitter an earlier run left keyed.
    if let Err(e) = ptt.set_ptt(PttState::Rx) {
        tracing::warn!(error = %e, "Could not release PTT at startup");
    }

    // -------------------------------------------------------------------------
    // 3. Audio ring buffers
    // -------------------------------------------------------------------------
    let (audio_in_prod, audio_in_cons) = coppa_audio::audio_ring(65536);
    let (mut audio_out_prod, audio_out_cons) = coppa_audio::audio_ring(65536);
    #[cfg(feature = "cpal-backend")]
    let output_feedback = Some(Arc::new(OutputFeedback::default()));
    #[cfg(not(feature = "cpal-backend"))]
    let output_feedback: Option<Arc<OutputFeedback>> = None;
    let mut tnc_tx = TncTx::new(output_feedback.clone(), 48_000);
    let mut host = HostTx::new(kiss_params, mode, config.baud, Box::new(rand::random::<u8>));

    // -------------------------------------------------------------------------
    // 4. Shutdown flag
    // -------------------------------------------------------------------------
    let shutdown = Arc::new(AtomicBool::new(false));
    let (audio_loss_tx, mut audio_loss_rx) = mpsc::channel::<AudioLoss>(AUDIO_LOSS_SLOTS);

    // -------------------------------------------------------------------------
    // 5. Demod thread
    // -------------------------------------------------------------------------
    let (demod_tx, mut demod_rx) = mpsc::channel::<Vec<u8>>(64);
    let demod_shutdown = shutdown.clone();
    let channel_busy = Arc::new(AtomicBool::new(false));
    let worker_busy = channel_busy.clone();
    let mut digipeater = config.digipeat_alias.clone().map(Digipeater::new);
    let mut pending_repeat = PendingRepeat::default();
    if let Some(digi) = &digipeater {
        let alias = coppa_protocol::ax25::Ax25Address {
            callsign: digi.alias.0.clone(),
            ssid: digi.alias.1,
        };
        tracing::info!(
            "Digipeat enabled alias={} dedupe_window=30s busy_wait=5s",
            format_address(&alias)
        );
    }

    let baud = config.baud;
    let demod_worker = tokio::task::spawn_blocking(move || {
        run_demod_worker(
            audio_in_cons,
            demod_tx,
            &demod_shutdown,
            baud,
            worker_busy.as_ref(),
        )
    });

    // -------------------------------------------------------------------------
    // 6. CPAL audio I/O (optional)
    // -------------------------------------------------------------------------
    #[cfg(feature = "cpal-backend")]
    {
        use coppa_audio::{AudioSink, AudioSource};

        let engine_rate = 48_000;
        let preferred_rate = config.sample_rate;
        let buf_size = 8192usize;
        let resolve_input = || match coppa_audio::resolve_input_device(
            config
                .audio_device
                .as_deref()
                .filter(|_| config.input_device_id.is_none()),
            config.input_device_id.as_deref(),
        ) {
            Ok(device) => Ok(device),
            Err(error)
                if config.input_device_id.is_none()
                    && matches!(
                        error.downcast_ref::<coppa_audio::DeviceSelectionError>(),
                        Some(coppa_audio::DeviceSelectionError::MissingName { .. })
                    ) =>
            {
                tracing::warn!(device = ?config.audio_device, "No input device matching, using default");
                Ok(None)
            }
            Err(error) => Err(anyhow::anyhow!(
                "TNC input audio device selection failed: {error}"
            )),
        };
        let resolve_output = || match coppa_audio::resolve_output_device(
            config
                .audio_device
                .as_deref()
                .filter(|_| config.output_device_id.is_none()),
            config.output_device_id.as_deref(),
        ) {
            Ok(device) => Ok(device),
            Err(error)
                if config.output_device_id.is_none()
                    && matches!(
                        error.downcast_ref::<coppa_audio::DeviceSelectionError>(),
                        Some(coppa_audio::DeviceSelectionError::MissingName { .. })
                    ) =>
            {
                tracing::warn!(device = ?config.audio_device, "No output device matching, using default");
                Ok(None)
            }
            Err(error) => Err(anyhow::anyhow!(
                "TNC output audio device selection failed: {error}"
            )),
        };
        // Check both selectors before either stream opens.
        let input_default = resolve_input()?.is_none();
        let output_default = resolve_output()?.is_none();

        // Input: CPAL mic → audio_in ring buffer
        let mut mic_prod = audio_in_prod;
        let input_shutdown = shutdown.clone();
        let input_name = config.audio_device.clone();
        let input_id = config.input_device_id.clone();
        let input_channel = config.input_channel;
        let (input_open_tx, input_open_rx) = tokio::sync::oneshot::channel();
        let input_loss_tx = audio_loss_tx.clone();
        let input_worker = tokio::task::spawn_blocking(move || {
            let device = coppa_audio::resolve_input_device(
                input_name
                    .as_deref()
                    .filter(|_| input_id.is_none() && !input_default),
                input_id.as_deref(),
            );
            let opened = device.and_then(|device| {
                let mut source = coppa_audio::LiveSource::new(
                    device,
                    engine_rate,
                    preferred_rate,
                    buf_size,
                    input_channel,
                )?;
                source.start()?;
                Ok(source)
            });
            let mut source = match opened {
                Ok(source) => {
                    let _ = input_open_tx.send(Ok((
                        source.device_name().to_string(),
                        source.hardware_rate(),
                    )));
                    source
                }
                Err(error) => {
                    let _ = input_open_tx.send(Err(error));
                    return;
                }
            };
            // A lost capture device ends the pump and reports to the main loop.
            run_tnc_input_worker(&mut source, &mut mic_prod, &input_shutdown, &input_loss_tx);
        });
        let (input_name, input_hardware_rate) = input_open_rx
            .await
            .context("TNC audio input worker stopped during startup")??;
        tracing::info!(device = ?input_name, input_hardware_rate, engine_rate, "Audio input started");

        // Output: audio_out ring buffer → CPAL speaker. The sink lives on
        // its worker thread, and the worker retains each chunk until the sink
        // accepts all of it, reporting playback progress back to `tnc_tx`.
        let output_shutdown = shutdown.clone();
        let feedback = output_feedback
            .clone()
            .expect("cpal-backend always wires output feedback");
        let output_name = config.audio_device.clone();
        let output_id = config.output_device_id.clone();
        let output_channel = config.output_channel;
        let (output_open_tx, output_open_rx) = tokio::sync::oneshot::channel();
        let output_loss_tx = audio_loss_tx.clone();
        tokio::task::spawn_blocking(move || {
            let sink_result = coppa_audio::resolve_output_device(
                output_name
                    .as_deref()
                    .filter(|_| output_id.is_none() && !output_default),
                output_id.as_deref(),
            )
            .and_then(|device| {
                let mut sink = coppa_audio::LiveSink::new(
                    device,
                    engine_rate,
                    preferred_rate,
                    buf_size,
                    output_channel,
                )?;
                sink.start()?;
                Ok(sink)
            });
            let sink = match sink_result {
                Ok(sink) => sink,
                Err(e) => {
                    let _ = output_open_tx.send(Err(e));
                    feedback.fail();
                    return;
                }
            };
            let _ = output_open_tx.send(Ok((sink.device_name().to_string(), sink.hardware_rate())));
            // `run` logs an output failure; the reporter then tells the main loop.
            crate::audio_output::OutputWorker::new(1024, engine_rate, feedback).run(
                audio_out_cons,
                sink,
                |sink| sink.playback_progress(),
                output_shutdown,
                output_loss_reporter(output_loss_tx),
            );
        });
        let output_opened = output_open_rx
            .await
            .context("TNC audio output worker stopped during startup")
            .and_then(|opened| opened);
        let (output_name, output_hardware_rate) = match output_opened {
            Ok(opened) => opened,
            Err(error) => {
                // COP-64 review: input is already capturing; stop it and the
                // demodulator, or the runtime waits on them forever.
                stop_started_workers(&shutdown, vec![input_worker, demod_worker]).await;
                return Err(error);
            }
        };
        tracing::info!(device = ?output_name, output_hardware_rate, engine_rate, "Audio output started");
    }

    // Without cpal-backend nothing moves audio: say so at startup, and
    // suppress the unused variable warnings.
    #[cfg(not(feature = "cpal-backend"))]
    {
        tracing::warn!(
            "Audio: none (built without the cpal-backend feature; nothing will be sent or received)"
        );
        let _ = audio_in_prod;
        let _ = audio_out_cons;
        let _ = &audio_loss_tx;
        drop(demod_worker);
    }

    // -------------------------------------------------------------------------
    // 7. Main event loop
    // -------------------------------------------------------------------------
    let mut tx_receiver = tx_receiver;
    let mut tx_tick = tokio::time::interval(PROGRESS_TICK);
    tx_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // COP-31/COP-320: SIGTERM and SIGHUP shut down like Ctrl-C. The
    // platform-specific future keeps the select arm available on Windows.
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let terminate = async move {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = sigterm.recv() => "SIGTERM",
                _ = sighup.recv() => "SIGHUP",
            }
        }
        #[cfg(not(unix))]
        std::future::pending::<&'static str>().await
    };
    tokio::pin!(terminate);

    tracing::info!("TNC ready.");

    loop {
        tokio::select! {
            result = &mut kiss_task.0 => {
                shut_down_tnc(&shutdown, &tnc_tx, ptt.as_mut());
                result.context("KISS listener task failed")??;
                anyhow::bail!("KISS listener stopped unexpectedly");
            }
            result = async {
                match &mut agw_task {
                    Some(task) => (&mut task.0).await,
                    None => std::future::pending().await,
                }
            } => {
                shut_down_tnc(&shutdown, &tnc_tx, ptt.as_mut());
                result.context("AGWPE listener task failed")??;
                anyhow::bail!("AGWPE listener stopped unexpectedly");
            }
            Some(loss) = audio_loss_rx.recv() => {
                return Err(stop_on_audio_loss(loss, &shutdown, &tnc_tx, ptt.as_mut()));
            }
            // RX path: demod thread produced a frame → forward to KISS clients
            Some(frame) = demod_rx.recv() => {
                // RX frames are FCS-free KISS payloads for both host adapters;
                // digipeating checks and marks the on-air form, so restore the FCS.
                forward_received(frame.clone(), &rx_sender, agw_sender.as_ref());
                if let Some(digi) = &mut digipeater {
                    let now = Instant::now();
                    if let Some(marked) = digi.on_air_frame(now, &coppa_codec::afsk::append_fcs(&frame)) {
                        pending_repeat.park(marked, now);
                        if let Some(ready) = pending_repeat.poll(now, channel_busy.load(Ordering::Acquire), tnc_tx.can_repeat()) {
                            digi.submit(ready, &mut tnc_tx, mode, config.baud);
                            tnc_tx.poll(now, &mut audio_out_prod, ptt.as_mut());
                        }
                    }
                }
            }

            // TX path: KISS client sent a frame → modulate it and hold it
            // in `host` until the channel is clear and a persistence draw
            // succeeds; `tnc_tx` then keys PTT, paces it out and unkeys
            // after it played. Not polled while a host frame waits, so later
            // frames wait in the KISS server's bounded channel.
            Some(ax25_data) = tx_receiver.recv(), if host.has_room() => {
                submit_host_frame(&mut host, &mut tnc_tx, &ax25_data, Instant::now(), channel_busy.load(Ordering::Acquire), &mut audio_out_prod, ptt.as_mut());
            }

            Some(ax25_data) = async {
                match &mut agw_receiver {
                    Some(receiver) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            }, if host.has_room() => {
                submit_host_frame(&mut host, &mut tnc_tx, &ax25_data, Instant::now(), channel_busy.load(Ordering::Acquire), &mut audio_out_prod, ptt.as_mut());
            }

            _ = tx_tick.tick(), if tnc_tx.is_busy() || pending_repeat.0.is_some() || host.is_waiting() => {
                let now = Instant::now();
                let busy = channel_busy.load(Ordering::Acquire);
                if let Some(ready) = pending_repeat.poll(now, busy, tnc_tx.can_repeat()) {
                    if let Some(digi) = &digipeater { digi.submit(ready, &mut tnc_tx, mode, config.baud); }
                }
                host.service(now, busy, &mut tnc_tx, &mut audio_out_prod, ptt.as_mut());
                tnc_tx.poll(now, &mut audio_out_prod, ptt.as_mut());
            }

            // Ctrl-C: graceful shutdown
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("TNC shutting down");
                shut_down_tnc(&shutdown, &tnc_tx, ptt.as_mut());
                break;
            }

            // SIGTERM or SIGHUP: the same graceful shutdown (COP-31/COP-320)
            signal_name = &mut terminate => {
                tracing::info!("TNC shutting down ({signal_name})");
                shut_down_tnc(&shutdown, &tnc_tx, ptt.as_mut());
                break;
            }
        }
        pending.store(
            tnc_tx.pending_frames() + host.pending_frames(),
            Ordering::Release,
        );
    }
    pending.store(0, Ordering::Release);
    kiss_task.0.abort();
    let _ = (&mut kiss_task.0).await;
    if let Some(mut task) = agw_task {
        task.0.abort();
        let _ = (&mut task.0).await;
    }

    Ok(())
}

/// Input silence (no samples at all) after which the busy flag reads clear.
/// With no input the channel cannot be sensed, so a busy reading taken
/// before the input stalled must not hold host frames until their 60 s drop.
const STALLED_INPUT_CLEAR: Duration = Duration::from_millis(500);

/// The demodulation worker: decode the input ring until shutdown, the
/// input side is gone, or the main loop stops taking frames. The busy flag
/// reads clear while the input is stalled and after the worker stops.
fn run_demod_worker(
    mut audio_in: coppa_audio::AudioRingConsumer,
    demod_tx: mpsc::Sender<Vec<u8>>,
    shutdown: &AtomicBool,
    baud: TncBaud,
    channel_busy: &AtomicBool,
) {
    // Host frames and digipeater repeats wait on both detectors (COP-299).
    let mut chain = ReceiveChain::new(baud);
    let mut buf = vec![0.0f32; 1024];
    let mut last_input = Instant::now();
    'read: loop {
        if shutdown.load(Ordering::Acquire) || audio_in.is_abandoned() {
            break;
        }
        let n = audio_in.read(&mut buf);
        if n > 0 {
            last_input = Instant::now();
            let frames = chain.process(&buf[..n]);
            channel_busy.store(chain.channel_busy(), Ordering::Release);
            for frame in frames {
                // Best-effort send; if the main loop is gone, stop.
                if demod_tx.blocking_send(frame).is_err() {
                    break 'read;
                }
            }
        } else {
            if last_input.elapsed() >= STALLED_INPUT_CLEAR {
                channel_busy.store(false, Ordering::Release);
            }
            audio_in.wait_for_data(std::time::Duration::from_millis(100));
        }
    }
    channel_busy.store(false, Ordering::Release);
}

/// COP-64 review (Codex P1 on #173): a startup error after audio workers
/// have started must stop them before `run_tnc` returns. The input worker
/// and the demodulator hold the two ends of the input ring, so neither ever
/// sees the other abandoned; only the shutdown flag ends them.
#[cfg_attr(not(any(feature = "cpal-backend", test)), allow(dead_code))]
async fn stop_started_workers(shutdown: &AtomicBool, workers: Vec<tokio::task::JoinHandle<()>>) {
    shutdown.store(true, Ordering::Release);
    for worker in workers {
        let _ = worker.await;
    }
}

/// Stop the TNC: tell the audio threads to stop and, if a frame is keyed or
/// queued or a refused release awaits its retry, make one release attempt.
/// A refusal is logged at ERROR before the TNC exits, even when the running
/// TNC already logged one; the rigctld backend's release on drop follows
/// (COP-319). Shared by `run_tnc`'s Ctrl-C, SIGTERM and SIGHUP shutdown
/// branches (COP-320) and the audio-loss arm (COP-330) so they cannot drift.
fn shut_down_tnc(shutdown: &AtomicBool, tnc_tx: &TncTx, ptt: &mut dyn PttControl) {
    shutdown.store(true, Ordering::Release);
    if tnc_tx.is_busy() {
        if let Err(e) = ptt.set_ptt(PttState::Rx) {
            tracing::error!(
                phase = "shutdown",
                error = %e,
                "PTT release failed. Transmitter may still be keyed"
            );
        }
    }
}

/// A terminal audio failure reported by either worker after startup.
#[derive(Debug)]
struct AudioLoss {
    direction: coppa_audio::Direction,
    reason: String,
}

const AUDIO_LOSS_SLOTS: usize = 2;

#[cfg_attr(not(any(feature = "cpal-backend", test)), allow(dead_code))]
fn report_audio_loss(
    loss_tx: &mpsc::Sender<AudioLoss>,
    direction: coppa_audio::Direction,
    error: &anyhow::Error,
) {
    let _ = loss_tx.try_send(AudioLoss {
        direction,
        reason: format!("{error:#}"),
    });
}

#[cfg_attr(not(any(feature = "cpal-backend", test)), allow(dead_code))]
fn run_tnc_input_worker<S: coppa_audio::AudioSource + ?Sized>(
    source: &mut S,
    producer: &mut AudioRingProducer,
    shutdown: &AtomicBool,
    loss_tx: &mpsc::Sender<AudioLoss>,
) -> crate::audio_input::WorkerStop {
    let stop = crate::audio_input::pump_input(source, producer, shutdown);
    if let crate::audio_input::WorkerStop::Failed(error) = &stop {
        report_audio_loss(loss_tx, coppa_audio::Direction::Input, error);
    }
    stop
}

#[cfg_attr(not(any(feature = "cpal-backend", test)), allow(dead_code))]
fn output_loss_reporter(loss_tx: mpsc::Sender<AudioLoss>) -> impl FnOnce(&anyhow::Error) {
    move |error| report_audio_loss(&loss_tx, coppa_audio::Direction::Output, error)
}

fn stop_on_audio_loss(
    loss: AudioLoss,
    shutdown: &AtomicBool,
    tnc_tx: &TncTx,
    ptt: &mut dyn PttControl,
) -> anyhow::Error {
    let direction = loss.direction.label();
    tracing::error!(
        direction = %direction,
        error = %loss.reason,
        "Audio device lost; stopping the TNC so its supervisor can restart it"
    );
    shut_down_tnc(shutdown, tnc_tx, ptt);
    anyhow::anyhow!(loss.reason).context(format!("audio {direction} device lost"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_output::test_support::{sim_progress, SimSink};
    use crate::audio_output::{OutputWorker, STALL_TIMEOUT};
    use channel_access::MAX_CHANNEL_WAIT;
    use coppa_radio::PttState;
    use std::sync::Mutex;

    #[test]
    fn default_baud_is_afsk_1200() {
        assert_eq!(TncConfig::default().baud, TncBaud::Afsk1200);
    }

    /// COP-164: the AGWPE `G` and `g` replies follow `--baud`.
    #[test]
    fn agw_port_info_follows_the_baud() {
        use coppa_host::agw::AgwPortInfo;
        assert_eq!(
            TncBaud::G3ruh9600.agw_port_info(),
            AgwPortInfo::g3ruh_9600()
        );
        assert_eq!(TncBaud::Afsk1200.agw_port_info(), AgwPortInfo::afsk_1200());
    }

    #[test]
    fn kiss_to_air_9600_is_baseband() {
        let samples = kiss_to_air(b"COP-116", TncBaud::G3ruh9600, LeadIn::Fixed);
        assert_eq!(samples.len() % 5, 0);
        assert!(samples.iter().all(|s| (s.abs() - 0.5).abs() < 1e-6));
        assert!(kiss_to_air(b"COP-116", TncBaud::Afsk1200, LeadIn::Fixed)
            .iter()
            .any(|s| (s.abs() - 0.5).abs() > 0.01));
    }

    #[test]
    fn tnc_round_trips_9600() {
        let payload = b"COP-116 daemon round trip";
        let mut demod = TncDemodulator::new(TncBaud::G3ruh9600);
        demod.process(&kiss_to_air(payload, TncBaud::G3ruh9600, LeadIn::Fixed));
        let frames: Vec<_> = demod.take_frames().into_iter().map(air_to_kiss).collect();
        assert_eq!(frames, vec![payload.to_vec()]);
    }

    #[test]
    fn demod_worker_selects_by_baud() {
        for baud in [TncBaud::Afsk1200, TncBaud::G3ruh9600] {
            let audio = kiss_to_air(b"modem selection", baud, LeadIn::Fixed);
            for selected in [TncBaud::Afsk1200, TncBaud::G3ruh9600] {
                let mut demod = TncDemodulator::new(selected);
                for chunk in audio.chunks(1024) {
                    demod.process(chunk);
                }
                let frames = demod.take_frames();
                if selected == baud {
                    assert_eq!(frames.len(), 1);
                } else {
                    assert!(frames.is_empty());
                }
            }
        }
    }

    #[cfg(not(feature = "cpal-backend"))]
    #[tokio::test]
    async fn explicit_audio_id_requires_a_cpal_build_before_tnc_starts() {
        let config = TncConfig {
            input_device_id: Some("alsa:radio".into()),
            ..TncConfig::default()
        };
        let error = run_tnc(config).await.unwrap_err().to_string();
        assert!(
            error.contains("input_device_id") && error.contains("cpal-backend"),
            "{error}"
        );
    }

    /// A started input that never delivers audio (a quiet band).
    struct QuietSource;

    impl coppa_audio::AudioSource for QuietSource {
        fn read(&mut self, _buf: &mut [f32]) -> Result<usize> {
            Ok(0)
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn repeat_frame() -> Vec<u8> {
        use coppa_protocol::ax25::{Ax25Address, Ax25Frame};
        Ax25Frame {
            dest: Ax25Address {
                callsign: "APRS".into(),
                ssid: 0,
            },
            src: Ax25Address {
                callsign: "W1AW".into(),
                ssid: 0,
            },
            digipeaters: vec![Ax25Address {
                callsign: "N0CALL".into(),
                ssid: 2,
            }],
            info: b"hello".to_vec(),
        }
        .to_bytes()
    }

    #[test]
    fn default_config_leaves_digipeating_off() {
        assert!(TncConfig::default().digipeat_alias.is_none());
    }

    #[test]
    fn digipeated_frame_round_trips_through_the_modem() {
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let marked = digi.on_air_frame(Instant::now(), &repeat_frame()).unwrap();
        assert_ne!(marked, repeat_frame());
        let mut demod = coppa_codec::afsk::Demodulator::new();
        let mut samples = coppa_codec::afsk::modulate(&marked);
        samples.extend(vec![0.0; 4800]);
        demod.process(&samples);
        assert_eq!(demod.take_frames(), vec![marked]);
    }

    #[test]
    fn il2p_is_refused_at_9600_and_9600_rx_is_fcs_free() {
        let config = TncConfig {
            baud: TncBaud::G3ruh9600,
            ..Default::default()
        };
        let error = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(run_tnc_with_il2p(config))
            .unwrap_err();
        assert!(error.to_string().contains("only supported at 1200 baud"));
        let mut rx = PacketReceiver::new(TncBaud::G3ruh9600);
        assert!(rx.il2p.is_none());
        let mut audio = TxMode::Ax25
            .encode(b"COP-115 9600", TncBaud::G3ruh9600, LeadIn::Fixed)
            .unwrap();
        audio.extend(vec![0.0; 4800]);
        assert_eq!(rx.process(&audio), vec![b"COP-115 9600".to_vec()]);
    }

    #[test]
    fn fcs_free_rx_frame_is_digipeated_in_il2p_mode() {
        // PacketReceiver yields FCS-free KISS payloads; the RX path restores
        // the FCS before digipeating and the repeat uses the TX mode.
        let kiss = air_to_kiss(repeat_frame());
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let marked = digi
            .on_air_frame(Instant::now(), &coppa_codec::afsk::append_fcs(&kiss))
            .unwrap();
        let mut rx = PacketReceiver::default();
        let mut audio = TxMode::Il2p
            .encode(
                &air_to_kiss(marked.clone()),
                TncBaud::Afsk1200,
                LeadIn::Fixed,
            )
            .unwrap();
        audio.extend(vec![0.0; 4800]);
        assert_eq!(rx.process(&audio), vec![air_to_kiss(marked)]);
    }

    #[test]
    fn digipeated_frame_uses_the_configured_baud() {
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let marked = digi.on_air_frame(Instant::now(), &repeat_frame()).unwrap();
        let mut demod = TncDemodulator::new(TncBaud::G3ruh9600);
        let mut samples = frame_to_air(&marked, TncBaud::G3ruh9600, LeadIn::Fixed);
        samples.extend(vec![0.0; 4800]);
        demod.process(&samples);
        assert_eq!(demod.take_frames(), vec![marked]);
    }

    #[test]
    fn repeat_suppressed_within_dedupe_window() {
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let now = Instant::now();
        let frame = repeat_frame();
        let marked = digi.on_air_frame(now, &frame).unwrap();
        assert!(digi
            .on_air_frame(now + Duration::from_secs(1), &marked)
            .is_none());
        assert!(digi
            .on_air_frame(now + Duration::from_secs(29), &frame)
            .is_none());
        assert!(digi
            .on_air_frame(now + Duration::from_secs(30), &frame)
            .is_some());
        assert!(digi.seen.len() <= 64);
    }

    #[test]
    fn connected_mode_retries_are_not_deduplicated() {
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let now = Instant::now();
        // SABM through N0CALL-2: control byte follows the 21-byte address field.
        let mut sabm = repeat_frame()[..21].to_vec();
        sabm.push(0x3F);
        // The digipeater trusts the demodulator's FCS check and recomputes FCS.
        sabm.extend_from_slice(&[0, 0]);
        assert!(!coppa_protocol::ax25::is_ui(&sabm));
        let marked = digi.on_air_frame(now, &sabm).unwrap();
        assert!(
            digi.on_air_frame(now + Duration::from_secs(3), &sabm)
                .is_some(),
            "a retried SABM must be repeated again"
        );
        assert!(
            digi.on_air_frame(now + Duration::from_secs(4), &marked)
                .is_none(),
            "our own repeat is already marked used"
        );
        assert!(digi.seen.is_empty());
    }

    #[test]
    fn pending_repeat_waits_for_clear_and_expires() {
        let now = Instant::now();
        let mut pending = PendingRepeat::default();
        pending.park(vec![1], now);
        assert!(pending.poll(now, true, true).is_none());
        assert!(pending.poll(now, false, false).is_none());
        assert_eq!(
            pending.poll(now + Duration::from_secs(1), false, true),
            Some(vec![1])
        );
        assert!(pending.poll(now, false, true).is_none());
        let mut tx = TncTx::new(None, 48_000);
        let (mut out, _consumer) = coppa_audio::audio_ring(16);
        let mut ptt = NullPtt::new();
        tx.submit(vec![0.0; 48_000]);
        tx.poll(now, &mut out, &mut ptt);
        assert!(tx.has_room(), "the normal queue accepts a client frame");
        assert!(
            !tx.can_repeat(),
            "a repeat must wait for actual transmitter idle"
        );
        pending.park(vec![9], now);
        assert!(pending.poll(now, false, tx.can_repeat()).is_none());
        tx.poll(now + Duration::from_secs(1), &mut out, &mut ptt);
        tx.poll(now + Duration::from_secs(2), &mut out, &mut ptt);
        assert_eq!(
            pending.poll(now + Duration::from_secs(2), false, tx.can_repeat()),
            Some(vec![9])
        );
        pending.park(vec![2], now);
        pending.park(vec![3], now);
        assert_eq!(pending.poll(now, false, true), Some(vec![3]));
        pending.park(vec![4], now);
        assert!(pending
            .poll(now + Duration::from_secs(5), false, true)
            .is_none());
        assert!(pending.0.is_none());
    }

    #[test]
    fn demod_worker_publishes_channel_busy() {
        let (mut producer, consumer) = coppa_audio::audio_ring(262144);
        let (tx, _rx) = mpsc::channel(64);
        let shutdown = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let worker_busy = busy.clone();
        let worker = std::thread::spawn(move || {
            run_demod_worker(
                consumer,
                tx,
                &worker_shutdown,
                TncBaud::Afsk1200,
                &worker_busy,
            );
        });
        // Calibrate on silence, then feed a full AFSK frame.
        let mut samples = vec![0.0; 48000];
        samples.extend(coppa_codec::afsk::modulate(&repeat_frame()));
        assert_eq!(producer.write(&samples), samples.len());
        let until = Instant::now() + Duration::from_secs(10);
        while !busy.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        let observed = busy.load(Ordering::Acquire);
        shutdown.store(true, Ordering::Release);
        worker.join().unwrap();
        assert!(observed, "AFSK carrier must publish busy");
    }

    /// A busy reading taken before the input stalled does not stick: with no
    /// input the flag reads clear again, so host frames are not held until
    /// their 60 s drop.
    #[test]
    fn demod_worker_clears_busy_when_input_stops() {
        let (mut producer, consumer) = coppa_audio::audio_ring(262144);
        let (tx, _rx) = mpsc::channel(64);
        let shutdown = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let worker_busy = busy.clone();
        let worker = std::thread::spawn(move || {
            run_demod_worker(
                consumer,
                tx,
                &worker_shutdown,
                TncBaud::Afsk1200,
                &worker_busy,
            );
        });
        // Calibrate on silence, then a long carrier with no trailing silence,
        // so the detector's last reading is busy when the input stops.
        let mut samples = vec![0.0; 48000];
        samples.extend(coppa_codec::afsk::modulate_with_preamble(
            &repeat_frame(),
            300,
        ));
        assert_eq!(producer.write(&samples), samples.len());
        let until = Instant::now() + Duration::from_secs(10);
        while !busy.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            busy.load(Ordering::Acquire),
            "AFSK carrier must publish busy"
        );
        let until = Instant::now() + Duration::from_secs(10);
        while busy.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let cleared = !busy.load(Ordering::Acquire);
        shutdown.store(true, Ordering::Release);
        worker.join().unwrap();
        assert!(cleared, "a stalled input must not leave the flag busy");
        assert!(!busy.load(Ordering::Acquire));
    }

    /// COP-64 review (Codex P1 on #173): when input capture has started but
    /// the output then fails to open, the input worker holds the audio ring's
    /// producer and the demodulator its consumer, so neither sees the other
    /// abandoned, and on quiet input the demodulator never reaches a failed
    /// send. Only the shutdown flag stops them; without it the CLI's runtime
    /// waits on both forever instead of exiting with the startup error.
    #[tokio::test]
    async fn a_startup_error_stops_the_already_started_audio_workers() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let (producer, consumer) = coppa_audio::audio_ring(4096);
        let (demod_tx, _demod_rx) = mpsc::channel::<Vec<u8>>(1);
        let demod_shutdown = shutdown.clone();
        let demod = tokio::task::spawn_blocking(move || {
            run_demod_worker(
                consumer,
                demod_tx,
                &demod_shutdown,
                TncBaud::Afsk1200,
                &AtomicBool::new(false),
            )
        });
        let input_shutdown = shutdown.clone();
        let input = tokio::task::spawn_blocking(move || {
            let mut producer = producer;
            let _ =
                crate::audio_input::pump_input(&mut QuietSource, &mut producer, &input_shutdown);
        });
        tokio::time::timeout(
            Duration::from_secs(10),
            stop_started_workers(&shutdown, vec![input, demod]),
        )
        .await
        .expect("the started workers must stop on a startup error");
    }

    #[tokio::test]
    async fn agw_bind_failures_precede_audio_setup() {
        assert_eq!(TncConfig::default().agw_port, None);
        let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = held.local_addr().unwrap().port();
        for agw in [false, true] {
            let config = TncConfig {
                kiss_port: if agw { 0 } else { port },
                agw_port: agw.then_some(port),
                ..Default::default()
            };
            let error = run_tnc(config).await.unwrap_err();
            let text = format!("{error:#}");
            assert!(
                text.contains(if agw {
                    "Cannot bind AGWPE"
                } else {
                    "Cannot bind KISS"
                }),
                "{text}"
            );
            assert!(error.chain().any(|e| e
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)));
        }
    }

    #[tokio::test]
    async fn agw_tcp_audio_round_trip() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, TcpStream},
        };
        fn request(kind: u8, body: &[u8]) -> Vec<u8> {
            let mut h = vec![0; 36];
            h[4] = kind;
            h[6] = 240;
            h[8..14].copy_from_slice(b"N0CALL");
            h[18..22].copy_from_slice(b"APRS");
            h[28..32].copy_from_slice(&(body.len() as u32).to_le_bytes());
            h.extend(body);
            h
        }
        async fn read(s: &mut TcpStream) -> Vec<u8> {
            tokio::time::timeout(Duration::from_secs(5), async {
                let mut h = vec![0; 36];
                s.read_exact(&mut h).await.unwrap();
                let n = u32::from_le_bytes(h[28..32].try_into().unwrap()) as usize;
                let mut b = vec![0; n];
                s.read_exact(&mut b).await.unwrap();
                h.extend(b);
                h
            })
            .await
            .unwrap()
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = coppa_host::agw::AgwServer::new(0);
        let mut tx = server.take_tx_receiver().unwrap();
        let rx = server.rx_sender();
        let task = tokio::spawn(async move { server.run_with_listener(listener).await.unwrap() });
        let mut a = TcpStream::connect(addr).await.unwrap();
        let mut b = TcpStream::connect(addr).await.unwrap();
        let mut c = TcpStream::connect(addr).await.unwrap();
        a.write_all(&request(b'X', &[])).await.unwrap();
        assert_eq!(&read(&mut a).await[36..], &[1]);
        for (client, kind) in [(&mut b, b'k'), (&mut c, b'm')] {
            client
                .write_all(&[request(kind, &[]), request(b'R', &[])].concat())
                .await
                .unwrap();
            assert_eq!(read(client).await[4], b'R');
        }
        let (kiss, mut kiss_rx) = tokio::sync::broadcast::channel(4);
        for info in [b"hello\0world".to_vec(), vec![0x42; 256]] {
            a.write_all(&request(b'M', &info)).await.unwrap();
            let frame = tokio::time::timeout(Duration::from_secs(5), tx.recv())
                .await
                .unwrap()
                .unwrap();
            let mut expected = vec![
                130, 160, 164, 166, 64, 64, 96, 156, 96, 134, 130, 152, 152, 97, 3, 240,
            ];
            expected.extend(&info);
            assert_eq!(frame, expected);
            let mut h = Harness::new();
            h.tx.submit(kiss_to_air(&frame, TncBaud::Afsk1200, LeadIn::Fixed));
            h.run_until_idle(1024);
            assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
            let mut demod = coppa_codec::afsk::Demodulator::new();
            demod.process(&h.sink.captured);
            let frames = demod.take_frames();
            assert_eq!(frames.len(), 1);
            let decoded = air_to_kiss(frames[0].clone());
            assert_eq!(decoded, expected);
            forward_received(air_to_kiss(frames[0].clone()), &kiss, Some(&rx));
            assert_eq!(kiss_rx.recv().await.unwrap(), decoded);
            let raw = read(&mut b).await;
            assert_eq!(raw[4], b'K');
            assert_eq!(&raw[36..], [vec![0], expected].concat());
            let monitor = read(&mut c).await;
            assert_eq!(monitor[4], b'U');
            assert!(monitor[36..].windows(info.len()).any(|w| w == info));
        }
        task.abort();
        let _ = task.await;
    }

    /// COP-137 phase 3: KISS and AGWPE asking for the same port fail on the
    /// AGWPE bind, before audio setup, and the KISS listener already bound
    /// is released.
    #[tokio::test]
    async fn same_port_for_kiss_and_agw_fails_and_releases_kiss() {
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let error = run_tnc(TncConfig {
            kiss_port: port,
            agw_port: Some(port),
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("Cannot bind AGWPE"),
            "{error:#}"
        );
        assert!(error.chain().any(|e| e
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)));
        tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("the KISS listener must be released on the AGWPE bind error");
    }

    fn agw_request(kind: u8, pid: u8, body: &[u8]) -> Vec<u8> {
        let mut h = vec![0; 36];
        h[4] = kind;
        h[6] = pid;
        h[8..14].copy_from_slice(b"N0CALL");
        h[18..22].copy_from_slice(b"APRS");
        h[28..32].copy_from_slice(&(body.len() as u32).to_le_bytes());
        h.extend(body);
        h
    }

    async fn agw_read(s: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut h = vec![0; 36];
            s.read_exact(&mut h).await.unwrap();
            let n = u32::from_le_bytes(h[28..32].try_into().unwrap()) as usize;
            let mut b = vec![0; n];
            s.read_exact(&mut b).await.unwrap();
            h.extend(b);
            h
        })
        .await
        .unwrap()
    }

    async fn agw_barrier(s: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncWriteExt;
        s.write_all(&agw_request(b'R', 0, &[])).await.unwrap();
        assert_eq!(agw_read(s).await[4], b'R');
    }

    async fn agw_server(
        pending: Arc<AtomicUsize>,
    ) -> (
        std::net::SocketAddr,
        mpsc::Receiver<Vec<u8>>,
        tokio::sync::broadcast::Sender<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut server = coppa_host::agw::AgwServer::new(0).with_pending_frames(pending);
        let tx = server.take_tx_receiver().unwrap();
        let rx = server.rx_sender();
        let task = tokio::spawn(async move { server.run_with_listener(listener).await.unwrap() });
        (addr, tx, rx, task)
    }

    fn demodulate(samples: &[f32]) -> Vec<Vec<u8>> {
        let mut demod = coppa_codec::afsk::Demodulator::new();
        demod.process(samples);
        demod.take_frames().into_iter().map(air_to_kiss).collect()
    }

    /// COP-137 phase 4: a raw non-UI `K` frame (SABM) goes through the
    /// production submit path, the simulated audio sink and the demodulator
    /// unchanged; it reaches a raw subscriber and no monitor record is made.
    /// A maximum-info `M` frame matches `coppa-protocol`'s AX.25 encoder.
    #[tokio::test]
    async fn agw_raw_non_ui_and_max_info_round_trip_through_audio() {
        use tokio::io::AsyncWriteExt;
        let (addr, mut tx, rx, task) = agw_server(Arc::default()).await;
        let mut a = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut raw = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut mon = tokio::net::TcpStream::connect(addr).await.unwrap();
        for (client, kind) in [(&mut raw, b'k'), (&mut mon, b'm')] {
            client.write_all(&agw_request(kind, 0, &[])).await.unwrap();
            agw_barrier(client).await;
        }
        // SABM from N0CALL-2 to N0CALL-1: control 3F, no PID, no info.
        let sabm = vec![
            156, 96, 134, 130, 152, 152, 0xe2, 156, 96, 134, 130, 152, 152, 0x65, 0x3f,
        ];
        let mut body = vec![0];
        body.extend(&sabm);
        a.write_all(&agw_request(b'K', 0, &body)).await.unwrap();
        let max_info = max_info_ax25_frame();
        let max_info = &max_info[..max_info.len() - 2];
        a.write_all(&agw_request(b'M', 0xf0, &max_info[16..]))
            .await
            .unwrap();
        let mut h = Harness::new();
        let mut sent = Vec::new();
        for _ in 0..2 {
            let frame = tokio::time::timeout(Duration::from_secs(5), tx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(h.host.has_room());
            h.submit(&frame);
            sent.push(frame);
        }
        assert_eq!(sent, vec![sabm.clone(), max_info.to_vec()]);
        h.run_until_idle(1024);
        assert_eq!(
            *h.ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
        let (kiss, mut kiss_rx) = tokio::sync::broadcast::channel(4);
        let mut demod = coppa_codec::afsk::Demodulator::new();
        demod.process(&h.sink.captured);
        let frames = demod.take_frames();
        assert_eq!(frames.len(), 2);
        for on_air in frames {
            forward_received(air_to_kiss(on_air), &kiss, Some(&rx));
        }
        assert_eq!(kiss_rx.recv().await.unwrap(), sabm);
        assert_eq!(kiss_rx.recv().await.unwrap(), max_info);
        for expected in [&sabm[..], max_info] {
            let record = agw_read(&mut raw).await;
            assert_eq!(record[4], b'K');
            assert_eq!(&record[36..], [&[0][..], expected].concat());
        }
        // The SABM makes no monitor record: the first one is the UI frame.
        let record = agw_read(&mut mon).await;
        assert_eq!(record[4], b'U');
        assert!(record[36..].starts_with(b" 1:Fm N0CALL To APRS <UI pid=F0 Len=256 "));
        agw_barrier(&mut mon).await;
        task.abort();
        let _ = task.await;
    }

    /// COP-137 phase 4: the `y` count includes the active frame through its
    /// PTT tail and returns to zero once the tail completes.
    #[tokio::test]
    async fn agw_pending_count_tracks_the_active_frame_through_its_tail() {
        use tokio::io::AsyncWriteExt;
        let pending = Arc::new(AtomicUsize::new(0));
        let (addr, _tx, _rx, task) = agw_server(pending.clone()).await;
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        // `run_tnc` publishes `pending_frames()` after every loop step.
        let publish = |count: usize| pending.store(count, Ordering::Release);
        async fn ask(c: &mut tokio::net::TcpStream) -> u32 {
            c.write_all(&agw_request(b'y', 0, &[])).await.unwrap();
            let reply = agw_read(c).await;
            assert_eq!(reply[4], b'y');
            u32::from_le_bytes(reply[36..40].try_into().unwrap())
        }
        let mut h = Harness::new();
        h.submit(b"first");
        assert!(h.host.has_room());
        h.submit(b"second");
        assert!(!h.host.has_room());
        publish(h.tx.pending_frames() + h.host.pending_frames());
        assert_eq!(ask(&mut c).await, 2);
        // Run to the second frame's tail: every sample played, PTT still keyed.
        let mut ticks = 0;
        while !(h.host.has_room()
            && h.tx.frames.is_empty()
            && matches!(h.tx.active, Some(TncPhase::Tail(_))))
        {
            h.tick(4096);
            ticks += 1;
            assert!(ticks < 200_000, "never reached the second tail");
        }
        assert_eq!(h.ptt.0.lock().unwrap().last(), Some(&PttState::Tx));
        assert_eq!(h.ptt.0.lock().unwrap().len(), 3);
        publish(h.tx.pending_frames() + h.host.pending_frames());
        assert_eq!(ask(&mut c).await, 1);
        h.run_until_idle(4096);
        assert_eq!(
            *h.ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
        publish(h.tx.pending_frames() + h.host.pending_frames());
        assert_eq!(ask(&mut c).await, 0);
        task.abort();
        let _ = task.await;
    }

    /// COP-137 phase 4: KISS and AGWPE clients submitting at the same time
    /// share the single modulation backlog (never more than one frame queued
    /// behind the active one) and every frame from both is transmitted.
    #[tokio::test]
    async fn simultaneous_kiss_and_agw_share_the_backlog() {
        use tokio::io::AsyncWriteExt;
        let (agw_addr, mut agw_rx, _rx, agw_task) = agw_server(Arc::default()).await;
        let kiss_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let kiss_addr = kiss_listener.local_addr().unwrap();
        let mut kiss_server = coppa_host::kiss::KissServer::new(0);
        let mut kiss_rx = kiss_server.take_tx_receiver().unwrap();
        let kiss_task = tokio::spawn(async move {
            let _ = kiss_server.run_with_listener(kiss_listener).await;
        });
        let mut agw = tokio::net::TcpStream::connect(agw_addr).await.unwrap();
        let mut kiss = tokio::net::TcpStream::connect(kiss_addr).await.unwrap();
        let kiss_frames: Vec<Vec<u8>> = (0..3)
            .map(|i| format!("kiss frame {i}").into_bytes())
            .collect();
        let agw_frames: Vec<Vec<u8>> = (0..3)
            .map(|i| format!("agw frame {i}").into_bytes())
            .collect();
        let kiss_bytes: Vec<u8> = kiss_frames
            .iter()
            .flat_map(|f| coppa_host::kiss::kiss_encode_data(f))
            .collect();
        let agw_bytes: Vec<u8> = agw_frames
            .iter()
            .flat_map(|f| agw_request(b'K', 0, &[&[0][..], f].concat()))
            .collect();
        let (k, a) = tokio::join!(kiss.write_all(&kiss_bytes), agw.write_all(&agw_bytes));
        k.unwrap();
        a.unwrap();

        let mut h = Harness::new();
        let mut submitted = Vec::new();
        let mut held_back = false;
        tokio::time::timeout(Duration::from_secs(60), async {
            while submitted.len() < 6 {
                if !h.host.has_room() {
                    held_back = true;
                    h.tick(4096);
                    continue;
                }
                tokio::select! {
                    Some(f) = kiss_rx.recv() => {
                        h.submit(&f);
                        submitted.push(f);
                    }
                    Some(f) = agw_rx.recv() => {
                        h.submit(&f);
                        submitted.push(f);
                    }
                }
                assert!(h.tx.frames.len() <= MAX_QUEUED_FRAMES);
            }
        })
        .await
        .expect("both sources must make progress");
        assert!(held_back, "the backlog never filled");
        h.run_until_idle(4096);
        let decoded = demodulate(&h.sink.captured);
        assert_eq!(decoded, submitted, "transmitted in submission order");
        for f in kiss_frames.iter().chain(&agw_frames) {
            assert_eq!(decoded.iter().filter(|d| *d == f).count(), 1, "{f:?}");
        }
        assert_eq!(h.ptt.0.lock().unwrap().len(), 12);
        agw_task.abort();
        kiss_task.abort();
        let _ = agw_task.await;
        let _ = kiss_task.await;
    }

    /// PTT controller recording every attempted state change. It refuses
    /// as many key-downs and releases as [`refuse`](Self::refuse) asks,
    /// with rigctld's refusal text, and accepts the rest.
    #[derive(Default, Clone)]
    struct RecordingPtt(Arc<Mutex<Vec<PttState>>>, Arc<Mutex<PttRefusals>>);

    /// Attempts [`RecordingPtt`] still refuses, per direction.
    #[derive(Default)]
    struct PttRefusals {
        tx: usize,
        rx: usize,
    }

    impl RecordingPtt {
        /// Refuse the next `tx` key-downs and the next `rx` releases.
        fn refuse(&self, tx: usize, rx: usize) {
            *self.1.lock().unwrap() = PttRefusals { tx, rx };
        }

        /// Every PTT state set so far, accepted or refused.
        fn attempts(&self) -> Vec<PttState> {
            self.0.lock().unwrap().clone()
        }
    }

    impl PttControl for RecordingPtt {
        fn set_ptt(&mut self, state: PttState) -> Result<()> {
            self.0.lock().unwrap().push(state);
            let mut refusals = self.1.lock().unwrap();
            let left = match state {
                PttState::Tx => &mut refusals.tx,
                PttState::Rx => &mut refusals.rx,
            };
            if *left > 0 {
                *left -= 1;
                anyhow::bail!("rigctld set_ptt failed: RPRT -5");
            }
            Ok(())
        }
        fn get_ptt(&mut self) -> Result<PttState> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .last()
                .copied()
                .unwrap_or(PttState::Rx))
        }
    }

    /// Channel-busy input for the harness, read once per tick with the
    /// tick's time.
    type BusyAt = Box<dyn FnMut(Instant) -> bool>;

    struct Harness {
        tx: TncTx,
        host: HostTx,
        out: AudioRingProducer,
        outer: coppa_audio::AudioRingConsumer,
        worker: OutputWorker,
        sink: SimSink,
        feedback: Arc<OutputFeedback>,
        ptt: RecordingPtt,
        now: Instant,
        busy: BusyAt,
        /// Harness time at which PTT first went to `Tx`.
        first_tx: Option<Instant>,
    }

    impl Harness {
        /// Host frames key at the first channel test (persistence 255) with
        /// the 36-flag lead-in older versions used (TXDELAY 24).
        fn new() -> Self {
            let params = Arc::new(KissChannelParams::default());
            params.set_tx_delay(24);
            params.set_persistence(255);
            Self::with_host(params, Box::new(|| 0))
        }

        fn with_host(params: Arc<KissChannelParams>, draw: Box<dyn FnMut() -> u8 + Send>) -> Self {
            Self::with_mode(params, TxMode::Ax25, TncBaud::Afsk1200, draw)
        }

        fn with_mode(
            params: Arc<KissChannelParams>,
            mode: TxMode,
            baud: TncBaud,
            draw: Box<dyn FnMut() -> u8 + Send>,
        ) -> Self {
            // Production capacities: 65,536-sample TNC ring, 8,192 sink ring.
            let (out, outer) = coppa_audio::audio_ring(65536);
            let feedback = Arc::new(OutputFeedback::default());
            Self {
                tx: TncTx::new(Some(feedback.clone()), 48_000),
                host: HostTx::new(params, mode, baud, draw),
                out,
                outer,
                worker: OutputWorker::new(1024, 48_000, feedback.clone()),
                sink: SimSink::new(8192),
                feedback,
                ptt: RecordingPtt::default(),
                now: Instant::now(),
                busy: Box::new(|_| false),
                first_tx: None,
            }
        }

        fn note_ptt(&mut self) {
            if self.first_tx.is_none() && self.ptt.0.lock().unwrap().contains(&PttState::Tx) {
                self.first_tx = Some(self.now);
            }
        }

        /// A host frame arrives now, as `run_tnc`'s KISS and AGWPE arms
        /// hand it over.
        fn submit(&mut self, ax25: &[u8]) {
            let busy = (self.busy)(self.now);
            submit_host_frame(
                &mut self.host,
                &mut self.tx,
                ax25,
                self.now,
                busy,
                &mut self.out,
                &mut self.ptt,
            );
            self.note_ptt();
        }

        /// One 5 ms tick, in `run_tnc`'s order: host channel access, TNC
        /// poll, then worker forwarding and a device callback.
        fn tick(&mut self, callback: usize) {
            self.now += PROGRESS_TICK;
            let busy = (self.busy)(self.now);
            self.host
                .service(self.now, busy, &mut self.tx, &mut self.out, &mut self.ptt);
            self.tx.poll(self.now, &mut self.out, &mut self.ptt);
            self.note_ptt();
            for _ in 0..8 {
                self.worker
                    .step(&mut self.outer, &mut self.sink, sim_progress)
                    .unwrap();
            }
            self.sink.callback(callback);
        }

        fn run_until_idle(&mut self, callback: usize) {
            self.tx.poll(self.now, &mut self.out, &mut self.ptt);
            let mut ticks = 0;
            while self.tx.is_busy() || self.host.is_waiting() {
                self.tick(callback);
                ticks += 1;
                assert!(ticks < 200_000, "TNC TX never completed");
            }
        }
    }

    // -----------------------------------------------------------------
    // COP-276: channel access for host frames
    // -----------------------------------------------------------------

    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};

    fn kiss_params(tx_delay: u8, persistence: u8) -> Arc<KissChannelParams> {
        let params = Arc::new(KissChannelParams::default());
        params.set_tx_delay(tx_delay);
        params.set_persistence(persistence);
        params
    }

    fn seeded(seed: u64) -> Box<dyn FnMut() -> u8 + Send> {
        let mut rng = StdRng::seed_from_u64(seed);
        Box::new(move || rng.random::<u8>())
    }

    /// Tick until PTT first keys; panics after `limit` of harness time.
    fn tick_until_keyed(h: &mut Harness, limit: Duration) -> Instant {
        let until = h.now + limit;
        while h.first_tx.is_none() {
            assert!(h.now < until, "PTT never keyed");
            h.tick(1024);
        }
        h.first_tx.unwrap()
    }

    /// Ticket scenario 1: a frame that arrives 100 ms into an 800 ms packet
    /// does not key until the busy input reads clear.
    #[test]
    fn host_frame_waits_for_a_busy_channel() {
        let clear_after = Duration::from_millis(800);
        let cases = std::iter::once((255u8, 0u64)).chain((0..32).map(|seed| (63, seed)));
        for (persistence, seed) in cases {
            let mut h = Harness::with_host(kiss_params(24, persistence), seeded(seed));
            let t0 = h.now;
            h.busy = Box::new(move |now| now < t0 + clear_after);
            while h.now < t0 + Duration::from_millis(100) {
                h.tick(1024);
            }
            h.submit(b"COP-276 busy channel");
            assert!(h.ptt.0.lock().unwrap().is_empty());
            let keyed = tick_until_keyed(&mut h, Duration::from_secs(30));
            assert!(
                keyed >= t0 + clear_after,
                "persistence {persistence} seed {seed} keyed at {:?}",
                keyed - t0
            );
            if persistence == 255 {
                assert_eq!(keyed, t0 + clear_after);
            }
            h.run_until_idle(1024);
            assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        }
    }

    fn carrier_ui(info: usize) -> Vec<u8> {
        use coppa_protocol::ax25::{Ax25Address, Ax25Frame};
        Ax25Frame {
            dest: Ax25Address {
                callsign: "APRS".into(),
                ssid: 0,
            },
            src: Ax25Address {
                callsign: "W1AW".into(),
                ssid: 0,
            },
            digipeaters: Vec::new(),
            info: vec![b'x'; info],
        }
        .to_bytes()
    }

    fn worker_reads_early_busy(baud: TncBaud, packet: &[f32]) {
        let (mut producer, consumer) = coppa_audio::audio_ring(262144);
        let (tx, _rx) = mpsc::channel(64);
        let shutdown = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let worker_busy = busy.clone();
        let worker = std::thread::spawn(move || {
            run_demod_worker(consumer, tx, &worker_shutdown, baud, &worker_busy);
        });
        let mut samples = vec![0.0; 48_000];
        samples.extend_from_slice(packet);
        assert_eq!(producer.write(&samples), samples.len());
        let until = Instant::now() + Duration::from_secs(10);
        while !busy.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        let observed = busy.load(Ordering::Acquire);
        shutdown.store(true, Ordering::Release);
        worker.join().unwrap();
        assert!(observed, "packet lead-in must publish busy");
    }

    #[test]
    fn demod_worker_reads_busy_within_100_ms_of_an_afsk_packet() {
        let packet = coppa_codec::afsk::modulate(&carrier_ui(64));
        worker_reads_early_busy(TncBaud::Afsk1200, &packet[..4_800]);
    }

    #[test]
    fn demod_worker_reads_busy_before_a_63_ms_g3ruh_packet_ends() {
        let packet = coppa_codec::g3ruh::modulate(&carrier_ui(20));
        assert!((60..=66).contains(&(packet.len() / 48)));
        worker_reads_early_busy(TncBaud::G3ruh9600, &packet[..packet.len() - 80]);
    }

    #[test]
    fn receive_chain_flags_short_g3ruh_packets_from_their_lead_in() {
        for info in [20, 80] {
            let packet = coppa_codec::g3ruh::modulate(&carrier_ui(info));
            let mut audio = vec![0.0; 48_000];
            audio.extend(&packet);
            audio.extend(vec![0.0; 24_000]);
            let mut chain = ReceiveChain::new(TncBaud::G3ruh9600);
            let mut gate = coppa_ml::busy_gate::BusyGate::new(48_000.0);
            for (i, block) in audio.chunks(1024).enumerate() {
                chain.process(block);
                gate.observe(block);
                let end = (i + 1) * 1024;
                if end <= 48_000 {
                    assert!(!chain.channel_busy());
                }
                if end > 48_480 && end < 48_000 + packet.len() {
                    assert!(chain.channel_busy());
                }
                assert!(
                    !gate.current(),
                    "short packet must not trip the spectral gate"
                );
            }
        }
    }

    fn white_noise(rng: &mut StdRng, out: &mut [f32]) {
        for sample in out {
            let u1 = (1.0 - rng.random::<f32>()).max(1e-10);
            let theta = rng.random_range(0.0..std::f32::consts::TAU);
            *sample = 0.1 * (-2.0 * u1.ln()).sqrt() * theta.cos();
        }
    }
    fn noise_busy_percent(baud: TncBaud) -> f64 {
        let mut rng = StdRng::seed_from_u64(299);
        let mut chain = ReceiveChain::new(baud);
        let mut busy_samples = 0usize;
        let mut remaining = 600 * 48_000;
        while remaining > 0 {
            let len = remaining.min(1024);
            let mut block = vec![0.0; len];
            white_noise(&mut rng, &mut block);
            chain.process(&block);
            if chain.channel_busy() {
                busy_samples += len;
            }
            remaining -= len;
        }
        100.0 * busy_samples as f64 / (600.0 * 48_000.0)
    }
    #[test]
    fn receive_chain_reads_busy_under_1_percent_of_10_minutes_of_white_noise_at_1200_baud() {
        let percent = noise_busy_percent(TncBaud::Afsk1200);
        println!("1200 busy_percent={percent:.4}");
        assert!(percent < 1.0);
    }
    #[test]
    fn receive_chain_reads_busy_under_1_percent_of_10_minutes_of_white_noise_at_9600_baud() {
        let percent = noise_busy_percent(TncBaud::G3ruh9600);
        println!("9600 busy_percent={percent:.4}");
        assert!(percent < 1.0);
    }

    #[test]
    fn host_frame_queued_100_ms_into_a_heard_packet_waits_for_its_end() {
        let packet = coppa_codec::afsk::modulate(&carrier_ui(64));
        for (persistence, seed, offset) in (0..8)
            .map(|i| (255, 0, i * 128))
            .chain((0..32).map(|seed| (63, seed, 0)))
        {
            let mut audio = vec![0.0f32; 48_000 + offset];
            audio.extend(&packet);
            audio.extend(vec![0.0; 72_000]);
            let mut h = Harness::with_host(kiss_params(24, persistence), seeded(seed));
            let t0 = h.now;
            let readings = Arc::new(Mutex::new(Vec::<(Instant, bool, bool)>::new()));
            let log = readings.clone();
            let mut chain = ReceiveChain::new(TncBaud::Afsk1200);
            let mut gate = coppa_ml::busy_gate::BusyGate::new(48_000.0);
            let mut fed = 0usize;
            h.busy = Box::new(move |now| {
                let due = ((now - t0).as_secs_f64() * 48_000.0) as usize;
                while fed + 1024 <= due.min(audio.len()) {
                    let block = &audio[fed..fed + 1024];
                    chain.process(block);
                    gate.observe(block);
                    fed += 1024;
                }
                let busy = chain.channel_busy();
                log.lock().unwrap().push((now, busy, gate.current()));
                busy
            });
            let arrive = t0
                + Duration::from_secs_f64((48_000 + offset) as f64 / 48_000.0)
                + Duration::from_millis(100);
            while h.now < arrive {
                h.tick(1024);
            }
            h.submit(b"COP-299 early host frame");
            let at_arrival = readings.lock().unwrap().last().copied().unwrap();
            assert!(at_arrival.1 && !at_arrival.2, "offset={offset} seed={seed}");
            let keyed = tick_until_keyed(&mut h, Duration::from_secs(5));
            let packet_end =
                t0 + Duration::from_secs_f64((48_000 + offset + packet.len()) as f64 / 48_000.0);
            assert!(keyed > packet_end, "offset={offset} seed={seed}");
            if persistence == 255 {
                let first_clear = readings
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(at, busy, _)| *at >= arrive && !busy)
                    .unwrap()
                    .0;
                assert_eq!(keyed, first_clear);
            }
        }
    }

    /// Ticket scenario 1 against the real detector: 1 s of silence, an
    /// 800 ms AFSK packet, 1.5 s of silence, fed to a `BusyGate` in 1024-sample
    /// blocks in step with the harness clock.
    #[test]
    fn host_frame_waits_for_the_busy_gate_on_a_real_packet() {
        use coppa_protocol::ax25::{Ax25Address, Ax25Frame};
        let ui = Ax25Frame {
            dest: Ax25Address {
                callsign: "APRS".into(),
                ssid: 0,
            },
            src: Ax25Address {
                callsign: "W1AW".into(),
                ssid: 0,
            },
            digipeaters: Vec::new(),
            info: vec![b'x'; 64],
        };
        let packet = coppa_codec::afsk::modulate(&ui.to_bytes());
        let packet_ms = packet.len() as f64 / 48.0;
        assert!((packet_ms - 800.8).abs() < 1.0, "packet is {packet_ms} ms");
        let mut audio = vec![0.0f32; 48_000];
        audio.extend(&packet);
        audio.extend(vec![0.0f32; 72_000]);

        let mut h = Harness::with_host(kiss_params(24, 255), seeded(0));
        let t0 = h.now;
        let readings = Arc::new(Mutex::new(Vec::<(Instant, bool)>::new()));
        let log = readings.clone();
        let mut gate = coppa_ml::busy_gate::BusyGate::new(48_000.0);
        let mut fed = 0usize;
        h.busy = Box::new(move |now| {
            let due = ((now - t0).as_secs_f64() * 48_000.0) as usize;
            while fed + 1024 <= due.min(audio.len()) {
                gate.observe(&audio[fed..fed + 1024]);
                fed += 1024;
            }
            let busy = gate.current();
            log.lock().unwrap().push((now, busy));
            busy
        });
        let arrive = t0 + Duration::from_millis(1300);
        while h.now < arrive {
            h.tick(1024);
        }
        h.submit(b"COP-276 real packet");
        assert_eq!(
            readings.lock().unwrap().last(),
            Some(&(arrive, true)),
            "the gate must read busy when the frame arrives"
        );
        let keyed = tick_until_keyed(&mut h, Duration::from_secs(5));
        let readings = readings.lock().unwrap();
        let first_clear = readings
            .iter()
            .find(|(at, busy)| *at >= arrive && !busy)
            .map(|(at, _)| *at)
            .expect("the gate reads clear after the packet");
        assert!(first_clear > t0 + Duration::from_millis(1800));
        assert_eq!(keyed, first_clear, "keyed at the first clear tick");
    }

    /// Ticket scenario 2: persistence 0 and slot time 10 test the channel
    /// every 100 ms and key in the first slot whose draw is 0.
    #[test]
    fn persistence_and_slot_time_set_when_the_tnc_keys() {
        let k = {
            let mut rng = StdRng::seed_from_u64(14);
            (0..)
                .position(|_| rng.random::<u8>() == 0)
                .expect("a zero draw")
        };
        assert!(k < 50, "seed 14 first draws 0 at {k}");
        let draws = Arc::new(Mutex::new(Vec::<u8>::new()));
        let record = draws.clone();
        let mut rng = StdRng::seed_from_u64(14);
        let params = kiss_params(24, 0);
        params.set_slot_time(10);
        let mut h = Harness::with_host(
            params,
            Box::new(move || {
                let value = rng.random::<u8>();
                record.lock().unwrap().push(value);
                value
            }),
        );
        let t0 = h.now;
        let mut draw_times = Vec::new();
        let mut seen = 0;
        let mut note = |h: &Harness, draw_times: &mut Vec<Duration>| {
            let taken = draws.lock().unwrap().len();
            for _ in seen..taken {
                draw_times.push(h.now - t0);
            }
            seen = taken;
        };
        h.submit(b"COP-276 persistence");
        note(&h, &mut draw_times);
        while h.first_tx.is_none() {
            assert!(h.now < t0 + Duration::from_secs(10), "never keyed");
            h.tick(1024);
            note(&h, &mut draw_times);
        }
        let expected: Vec<_> = (0..=k as u64)
            .map(|i| Duration::from_millis(100 * i))
            .collect();
        assert_eq!(draw_times, expected);
        assert_eq!(draws.lock().unwrap().len(), k + 1);
        assert_eq!(draws.lock().unwrap()[k], 0);
        assert_eq!(h.first_tx, Some(t0 + Duration::from_millis(100 * k as u64)));
    }

    #[test]
    fn lead_in_bytes_follow_txdelay() {
        for (tx_delay, flags) in [(0, 1), (1, 2), (24, 36), (30, 45), (50, 75)] {
            assert_eq!(
                lead_in_bytes(tx_delay, TncBaud::Afsk1200),
                flags,
                "{tx_delay}"
            );
        }
        for (tx_delay, flags) in [(3, 36), (30, 360), (50, 600)] {
            assert_eq!(
                lead_in_bytes(tx_delay, TncBaud::G3ruh9600),
                flags,
                "{tx_delay}"
            );
        }
    }

    /// Ticket scenario 3: a KISS host's TXDELAY 30 gives 300 ms from PTT on
    /// to the first frame bit, at 1200 and at 9600 baud.
    #[tokio::test]
    async fn txdelay_30_sets_a_300_ms_lead_in() {
        use tokio::io::AsyncWriteExt;
        for (baud, flags, flag_ms) in [
            (TncBaud::Afsk1200, 45usize, 8000.0 / 1200.0),
            (TncBaud::G3ruh9600, 360, 8000.0 / 9600.0),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut server = coppa_host::kiss::KissServer::new(0);
            let params = server.channel_params();
            let mut frames = server.take_tx_receiver().unwrap();
            let task = tokio::spawn(async move {
                let _ = server.run_with_listener(listener).await;
            });
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let payload = b"N0CALL>APRS:TXDELAY 30".to_vec();
            let mut wire = vec![0xC0, 0x01, 0x1E, 0xC0];
            wire.extend(coppa_host::kiss::kiss_encode_data(&payload));
            client.write_all(&wire).await.unwrap();
            let frame = tokio::time::timeout(Duration::from_secs(5), frames.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(frame, payload);
            assert_eq!(params.tx_delay(), 30);
            params.set_persistence(255);

            let mut h = Harness::with_mode(params, TxMode::Ax25, baud, seeded(0));
            assert_eq!(h.outer.available(), 0);
            h.submit(&frame);
            // PTT keys in the poll that pushes the frame's first sample.
            assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx]);
            assert!(h.outer.available() > 0);
            h.run_until_idle(1024);

            let on_air = coppa_codec::afsk::append_fcs(&frame);
            let (expected, bare) = match baud {
                TncBaud::Afsk1200 => (
                    coppa_codec::afsk::modulate_with_preamble(&on_air, flags),
                    coppa_codec::afsk::modulate_with_preamble(&on_air, 0),
                ),
                TncBaud::G3ruh9600 => (
                    coppa_codec::g3ruh::modulate_with_preamble(&on_air, flags),
                    coppa_codec::g3ruh::modulate_with_preamble(&on_air, 0),
                ),
            };
            assert_eq!(h.sink.captured, expected);
            let lead_in = h.sink.captured.len() - bare.len();
            assert_eq!(lead_in, 14_400);
            let lead_in_ms = lead_in as f64 / 48.0;
            assert!((lead_in_ms - 300.0).abs() <= flag_ms, "{lead_in_ms} ms");
            task.abort();
            let _ = task.await;
        }
    }

    /// Ticket scenario 4: a channel that never clears drops the frame at 60 s
    /// with one warning, and PTT never keys.
    #[test]
    fn stuck_channel_drops_the_frame_after_60_s_with_one_warning() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::with_host(kiss_params(50, 63), seeded(1));
        h.busy = Box::new(|_| true);
        let t0 = h.now;
        h.submit(b"COP-276 stuck");
        while h.now < t0 + MAX_CHANNEL_WAIT - PROGRESS_TICK {
            h.tick(1024);
        }
        assert_eq!(h.now, t0 + Duration::from_millis(59_995));
        assert!(h.host.is_waiting());
        assert_eq!(h.host.pending_frames(), 1);
        h.tick(1024);
        assert_eq!(h.now, t0 + MAX_CHANNEL_WAIT);
        assert!(h.host.has_room());
        assert_eq!(h.host.pending_frames(), 0);
        h.tick(1024);
        assert!(h.ptt.0.lock().unwrap().is_empty());
        assert!(h.first_tx.is_none());
        let contents = capture.contents();
        let warnings: Vec<_> = contents.lines().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{contents}");
        assert!(warnings[0].contains("TNC dropped a host frame after waiting 60 s for the channel"));
    }

    // -----------------------------------------------------------------
    // COP-317: oversize host frames and the 30 s key-down cap
    // -----------------------------------------------------------------

    /// Ticket scenario 1: a 60,000-byte host frame is dropped before PTT
    /// with one warning that names the length and the limit, and the stage
    /// is free for the next frame.
    #[test]
    fn oversize_host_frame_is_dropped_before_ptt_with_one_warning() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::new();
        let payload = vec![0x7eu8; 60_000];
        h.submit(&payload);
        assert!(h.ptt.0.lock().unwrap().is_empty(), "PTT never keyed");
        assert!(h.host.has_room(), "the stage is free for the next frame");
        assert!(!h.host.is_waiting());
        assert_eq!(h.host.pending_frames(), 0);
        assert_eq!(h.outer.available(), 0, "nothing was modulated");
        let contents = capture.contents();
        let warnings: Vec<_> = contents.lines().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{contents}");
        assert!(warnings[0].contains("bytes=60000"), "{contents}");
        assert!(warnings[0].contains("max_bytes=1024"), "{contents}");
    }

    /// The limit is exactly 1024 bytes: 1025 never keys PTT, 1024 keys and
    /// completes.
    #[test]
    fn host_frame_limit_is_1024_bytes() {
        let mut h = Harness::new();
        let over = vec![0x7du8; 1025];
        h.submit(&over);
        assert!(h.ptt.0.lock().unwrap().is_empty());
        assert!(h.host.has_room());
        let at_limit = vec![0x7cu8; 1024];
        h.submit(&at_limit);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx]);
        h.run_until_idle(1024);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
    }

    /// A standard 330-byte AX.25 UI frame (8 digipeaters, 256-byte info
    /// field, FCS included) is keyed and played whole, with no warning.
    #[test]
    fn largest_standard_ui_frame_is_keyed_and_played_whole() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        use coppa_protocol::ax25::{Ax25Address, Ax25Frame, MAX_INFO_LEN};
        let address = |callsign: &str| Ax25Address {
            callsign: callsign.to_string(),
            ssid: 0,
        };
        let frame = Ax25Frame {
            dest: address("APRS"),
            src: address("N0CALL"),
            digipeaters: (1..=8).map(|i| address(&format!("W{i}AW"))).collect(),
            info: (0..MAX_INFO_LEN).map(|i| b'0' + (i % 10) as u8).collect(),
        }
        .to_bytes();
        assert_eq!(frame.len(), 330);
        let payload = &frame[..frame.len() - 2];
        let mut h = Harness::new();
        h.submit(payload);
        h.run_until_idle(1024);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert_eq!(demodulate(&h.sink.captured), vec![payload.to_vec()]);
        let contents = capture.contents();
        assert!(
            contents
                .lines()
                .all(|l| !(l.contains("WARN") || l.contains("ERROR"))),
            "{contents}"
        );
    }

    /// Ticket scenario 3, with feedback: a frame still playing 30 s after
    /// PTT keyed is cut; PTT releases, the retained samples are cleared and
    /// one ERROR names the limit. A following frame keys and plays.
    #[test]
    fn key_down_is_cut_at_30_s_with_one_error() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::new();
        let t0 = h.now;
        h.tx.submit(vec![0.5f32; 40 * 48_000]);
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx]);
        // The output plays 240 samples per 5 ms tick: real time.
        while h.now < t0 + Duration::from_secs(30) - PROGRESS_TICK {
            h.tick(240);
        }
        assert_eq!(h.now, t0 + Duration::from_millis(29_995));
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx]);
        h.tick(240);
        assert_eq!(h.now, t0 + Duration::from_secs(30));
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert!(h.tx.pending.is_empty(), "retained samples were cleared");
        let contents = capture.contents();
        let errors: Vec<_> = contents.lines().filter(|l| l.contains("ERROR")).collect();
        assert_eq!(errors.len(), 1, "{contents}");
        assert!(errors[0].contains("30 s limit"), "{contents}");
        assert!(contents.lines().all(|l| !l.contains("WARN")), "{contents}");
        // The next frame keys and plays.
        h.tx.submit(coppa_codec::afsk::modulate(b"COP-317 next"));
        h.run_until_idle(240);
        assert_eq!(
            *h.ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
    }

    /// Ticket scenario 3, without an output device: a nominal key-down
    /// longer than 30 s is cut at 30 s with the same ERROR; a 1 s frame
    /// still keys for its nominal time plus the 50 ms tail.
    #[test]
    fn nominal_key_down_is_cut_at_30_s() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let (mut out, _outer) = coppa_audio::audio_ring(65536);
        let mut tx = TncTx::new(None, 48_000);
        let mut ptt = RecordingPtt::default();
        let mut now = Instant::now();
        tx.submit(vec![0.5f32; 40 * 48_000]);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx]);
        now += Duration::from_secs(30) - Duration::from_millis(1);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx]);
        now += Duration::from_millis(1);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert!(!tx.is_busy());
        let contents = capture.contents();
        let errors: Vec<_> = contents.lines().filter(|l| l.contains("ERROR")).collect();
        assert_eq!(errors.len(), 1, "{contents}");
        assert!(errors[0].contains("30 s limit"), "{contents}");
        // A 1 s frame keys for its nominal 1 s plus the 50 ms tail.
        tx.submit(vec![0.25f32; 48_000]);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(
            *ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx]
        );
        now += Duration::from_secs(1);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(
            *ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx]
        );
        now += TNC_TAIL;
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(
            *ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
        assert!(!tx.is_busy());
    }

    /// A frame whose playback completes exactly at the 30 s deadline is not
    /// cut: the tail after completion is clipped to the key-down limit, so
    /// PTT releases at the deadline itself, with no ERROR or WARN logged.
    #[test]
    fn key_down_completing_at_the_30_s_limit_releases_ptt_with_no_tail() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::new();
        let t0 = h.now;
        // Real-time playback (240 samples per 5 ms tick) finishes this frame
        // just before the deadline, and the worker publishes progress one
        // tick behind the sink, so the poll at exactly 30 s is the first to
        // observe completion.
        h.tx.submit(vec![0.5f32; 30 * 48_000 - 2 * 240]);
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx]);
        while h.now < t0 + MAX_KEY_DOWN {
            h.tick(240);
        }
        assert_eq!(h.now, t0 + MAX_KEY_DOWN);
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert!(!h.tx.is_busy());
        let contents = capture.contents();
        assert!(
            contents
                .lines()
                .all(|l| !(l.contains("WARN") || l.contains("ERROR"))),
            "{contents}"
        );
    }

    /// Without an output device, a frame whose nominal duration equals the
    /// 30 s limit completes at the deadline: the tail is clipped to the
    /// limit, so PTT releases at 30 s itself, with no ERROR or WARN logged.
    #[test]
    fn nominal_key_down_completing_at_the_30_s_limit_releases_ptt_with_no_tail() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let (mut out, _outer) = coppa_audio::audio_ring(65536);
        let mut tx = TncTx::new(None, 48_000);
        let mut ptt = RecordingPtt::default();
        let mut now = Instant::now();
        // 1,440,000 samples at 48 kHz is a nominal 30 s: exactly the limit.
        tx.submit(vec![0.5f32; 30 * 48_000]);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx]);
        now += MAX_KEY_DOWN - Duration::from_millis(1);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx]);
        now += Duration::from_millis(1);
        tx.poll(now, &mut out, &mut ptt);
        assert_eq!(*ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert!(!tx.is_busy());
        let contents = capture.contents();
        assert!(
            contents
                .lines()
                .all(|l| !(l.contains("WARN") || l.contains("ERROR"))),
            "{contents}"
        );
    }

    // -----------------------------------------------------------------
    // COP-319: refused PTT releases and key-downs
    // -----------------------------------------------------------------

    const RELEASE_FAILED: &str = "PTT release failed. Transmitter may still be keyed";
    const RELEASE_RECOVERED: &str = "PTT release succeeded";
    const REFUSAL: &str = "error=rigctld set_ptt failed: RPRT -5";

    /// Lines of `capture` at `level` that contain `text`.
    fn logged(capture: &LogCapture, level: &str, text: &str) -> Vec<String> {
        capture
            .contents()
            .lines()
            .filter(|l| l.contains(level) && l.contains(text))
            .map(str::to_owned)
            .collect()
    }

    /// Tick until `ptt` has seen `n` attempts; panics after 10,000 ticks.
    fn tick_until_attempts(h: &mut Harness, n: usize) {
        let mut ticks = 0;
        while h.ptt.attempts().len() < n {
            h.tick(1024);
            ticks += 1;
            assert!(ticks < 10_000, "PTT never reached {n} attempts");
        }
    }

    /// Ticket scenario 1: the release after the 50 ms tail is refused. One
    /// ERROR names the backend error and warns the rig may still be keyed;
    /// the TNC stays busy and retries once per 5 ms tick, quietly, until the
    /// release is accepted, then logs one INFO and goes idle.
    #[test]
    fn release_retries_on_each_tick_until_accepted() {
        use PttState::{Rx, Tx};
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::new();
        h.ptt.refuse(0, 2);
        h.tx.submit(coppa_codec::afsk::modulate(b"COP-319 release"));
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        assert_eq!(h.ptt.attempts(), vec![Tx]);
        let mut ticks = 0;
        let tail_end = loop {
            h.tick(1024);
            ticks += 1;
            assert!(ticks < 10_000, "the frame never finished playing");
            if let Some(TncPhase::Tail(until)) = h.tx.active {
                break until;
            }
        };
        assert_eq!(tail_end, h.now + TNC_TAIL);
        while h.now + PROGRESS_TICK < tail_end {
            h.tick(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx], "PTT held through the tail");
        }
        // The tail ends: the first release is refused and logged once.
        h.tick(1024);
        assert_eq!(h.now, tail_end);
        assert_eq!(h.ptt.attempts(), vec![Tx, Rx]);
        assert!(h.tx.is_busy(), "a pending release keeps the 5 ms tick on");
        assert!(!h.tx.is_idle());
        assert_eq!(h.tx.pending_frames() + h.host.pending_frames(), 0);
        let errors = logged(&capture, "ERROR", RELEASE_FAILED);
        assert_eq!(errors.len(), 1, "{}", capture.contents());
        assert!(errors[0].contains(REFUSAL), "{}", errors[0]);
        // The next tick retries; the second refusal adds no log line.
        let before = capture.contents();
        h.tick(1024);
        assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx]);
        assert!(h.tx.is_busy());
        assert_eq!(h.tx.pending_frames() + h.host.pending_frames(), 0);
        assert_eq!(capture.contents(), before, "a repeated refusal is quiet");
        // The third attempt is accepted: one INFO, and the TNC goes idle.
        h.tick(1024);
        assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Rx]);
        assert!(h.tx.is_idle());
        assert_eq!(logged(&capture, "INFO", RELEASE_RECOVERED).len(), 1);
        for _ in 0..20 {
            h.tick(1024);
        }
        assert_eq!(
            h.ptt.attempts(),
            vec![Tx, Rx, Rx, Rx],
            "no retry after the release was accepted"
        );
        let contents = capture.contents();
        let errors = contents.lines().filter(|l| l.contains("ERROR")).count();
        assert_eq!(errors, 1, "{contents}");
        assert_eq!(
            logged(&capture, "INFO", RELEASE_RECOVERED).len(),
            1,
            "{contents}"
        );
        assert!(contents.lines().all(|l| !l.contains("WARN")), "{contents}");
    }

    /// A refused release is retried after every release path: a cancelled
    /// frame (whose audio discard settles on its own clock meanwhile), the
    /// nominal 30 s cut, and a frame that completes at the deadline with no
    /// tail left.
    #[test]
    fn release_retries_after_cancel_cut_and_zero_tail() {
        use PttState::{Rx, Tx};
        // Cancellation: the output stalls and every release is refused.
        {
            let capture = LogCapture::default();
            let _guard = capture.install();
            let mut h = Harness::new();
            h.ptt.refuse(0, usize::MAX);
            h.tx.submit(frame(0xff));
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            let stall_by = h.now + STALL_TIMEOUT + PROGRESS_TICK;
            while h.ptt.attempts().len() < 2 {
                assert!(h.now < stall_by, "the stalled frame was never cancelled");
                h.now += PROGRESS_TICK;
                h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            }
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx]);
            assert!(matches!(h.tx.active, Some(TncPhase::Discarding { .. })));
            assert_eq!(logged(&capture, "ERROR", RELEASE_FAILED).len(), 1);
            // No output runs, so the discard is still unsettled on a retry.
            h.now += PROGRESS_TICK;
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx]);
            assert!(matches!(h.tx.active, Some(TncPhase::Discarding { .. })));
            // The output drops the cancelled audio while releases are still
            // refused: the discard settles, one retry per tick goes on.
            let settle_by = h.now + DISCARD_SETTLE_TIMEOUT + PROGRESS_TICK;
            while h.tx.active.is_some() {
                assert!(h.now < settle_by, "the discard never settled");
                let before = h.ptt.attempts().len();
                h.tick(1024);
                assert_eq!(h.ptt.attempts().len(), before + 1);
            }
            assert!(h.tx.is_busy(), "the release is still pending");
            assert_eq!(h.tx.pending_frames(), 0);
            h.ptt.refuse(0, 0);
            let before = h.ptt.attempts().len();
            h.tick(1024);
            assert_eq!(h.ptt.attempts().len(), before + 1);
            assert!(h.tx.is_idle());
            assert_eq!(logged(&capture, "ERROR", RELEASE_FAILED).len(), 1);
            assert_eq!(logged(&capture, "INFO", RELEASE_RECOVERED).len(), 1);
            // The next frame keys and plays alone.
            let next = coppa_codec::afsk::modulate(b"COP-319 after cancel");
            h.tx.submit(next.clone());
            h.run_until_idle(1024);
            assert_eq!(h.ptt.attempts()[before + 1..], [Tx, Rx]);
            assert_eq!(h.sink.captured, next);
        }
        // The nominal 30 s cut, and completion at the deadline with no tail:
        // one refusal each, then an accepted retry on the next tick.
        for (seconds, cut) in [(40, true), (30, false)] {
            let capture = LogCapture::default();
            let _guard = capture.install();
            let (mut out, _outer) = coppa_audio::audio_ring(65536);
            let mut tx = TncTx::new(None, 48_000);
            let mut ptt = RecordingPtt::default();
            ptt.refuse(0, 1);
            let mut now = Instant::now();
            tx.submit(vec![0.5f32; seconds * 48_000]);
            tx.poll(now, &mut out, &mut ptt);
            now += MAX_KEY_DOWN;
            tx.poll(now, &mut out, &mut ptt);
            assert_eq!(ptt.attempts(), vec![Tx, Rx], "{seconds} s");
            assert!(tx.is_busy(), "{seconds} s");
            assert_eq!(tx.pending_frames(), 0, "{seconds} s");
            let contents = capture.contents();
            let errors: Vec<_> = contents.lines().filter(|l| l.contains("ERROR")).collect();
            if cut {
                assert_eq!(errors.len(), 2, "{contents}");
                assert!(
                    errors[0]
                        .contains("TNC key-down reached the 30 s limit; rest of frame dropped"),
                    "{contents}"
                );
                assert!(!errors[0].contains("PTT released"), "{contents}");
            } else {
                assert_eq!(errors.len(), 1, "{contents}");
            }
            assert!(
                errors.last().unwrap().contains(RELEASE_FAILED),
                "{contents}"
            );
            assert!(errors.last().unwrap().contains(REFUSAL), "{contents}");
            now += PROGRESS_TICK;
            tx.poll(now, &mut out, &mut ptt);
            assert_eq!(ptt.attempts(), vec![Tx, Rx, Rx], "{seconds} s");
            assert!(tx.is_idle(), "{seconds} s");
            assert_eq!(logged(&capture, "INFO", RELEASE_RECOVERED).len(), 1);
        }
    }

    /// While a refused release is pending, a host frame waiting for channel
    /// access, a digipeater repeat and a queued frame all wait; once the
    /// release is accepted they key and play.
    #[test]
    fn next_frame_waits_for_ptt_release() {
        use PttState::{Rx, Tx};
        // Only the release is pending: the host frame and the repeat wait.
        {
            let mut h = Harness::new();
            h.ptt.refuse(0, 2);
            h.submit(b"COP-319 first");
            assert_eq!(h.ptt.attempts(), vec![Tx]);
            tick_until_attempts(&mut h, 2);
            assert!(h.tx.active.is_none() && h.tx.frames.is_empty());
            assert!(h.tx.is_busy());
            h.submit(b"COP-319 host");
            assert!(h.host.is_waiting(), "the host frame waits for the release");
            let mut repeat = PendingRepeat::default();
            repeat.park(b"COP-319 repeat".to_vec(), h.now);
            assert!(repeat.poll(h.now, false, h.tx.can_repeat()).is_none());
            h.tick(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx]);
            assert!(h.host.is_waiting());
            assert!(repeat.poll(h.now, false, h.tx.can_repeat()).is_none());
            assert!(repeat.0.is_some(), "the repeat stays parked in its limit");
            // Accepted: the transmitter is idle, so both may go.
            h.tick(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Rx]);
            assert!(h.tx.is_idle());
            assert_eq!(
                repeat.poll(h.now, false, h.tx.can_repeat()),
                Some(b"COP-319 repeat".to_vec())
            );
            h.run_until_idle(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Rx, Tx, Rx]);
            assert_eq!(
                demodulate(&h.sink.captured),
                vec![b"COP-319 first".to_vec(), b"COP-319 host".to_vec()]
            );
        }
        // A frame queued behind the keyed one waits too.
        {
            let mut h = Harness::new();
            h.ptt.refuse(0, 1);
            let audio = |p: &[u8]| {
                TxMode::Ax25
                    .encode(p, TncBaud::Afsk1200, LeadIn::Fixed)
                    .unwrap()
            };
            h.tx.submit(audio(b"COP-319 keyed"));
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            h.tx.submit(audio(b"COP-319 queued"));
            tick_until_attempts(&mut h, 2);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx]);
            assert!(h.tx.active.is_none());
            assert_eq!(h.tx.frames.len(), 1, "the queued frame waits");
            // The retry is accepted and the queued frame keys.
            h.tick(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Tx]);
            h.run_until_idle(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Tx, Rx]);
            assert_eq!(
                demodulate(&h.sink.captured),
                vec![b"COP-319 keyed".to_vec(), b"COP-319 queued".to_vec()]
            );
        }
        // After a cancel, the queued frame waits for the accepted release
        // and for the cancelled audio to settle, then plays alone.
        {
            let mut h = Harness::new();
            h.ptt.refuse(0, 1);
            let next = coppa_codec::afsk::modulate(b"COP-319 after cancel");
            h.tx.submit(frame(0xff));
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            h.tx.submit(next.clone());
            let stall_by = h.now + STALL_TIMEOUT + PROGRESS_TICK;
            while h.ptt.attempts().len() < 2 {
                assert!(h.now < stall_by, "the stalled frame was never cancelled");
                h.now += PROGRESS_TICK;
                h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            }
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx]);
            assert!(matches!(h.tx.active, Some(TncPhase::Discarding { .. })));
            // The retry is accepted while the discard is still unsettled.
            h.now += PROGRESS_TICK;
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx]);
            assert!(h.tx.is_busy());
            assert!(matches!(h.tx.active, Some(TncPhase::Discarding { .. })));
            assert_eq!(h.tx.frames.len(), 1, "the queued frame waits");
            h.run_until_idle(1024);
            assert_eq!(h.ptt.attempts(), vec![Tx, Rx, Rx, Tx, Rx]);
            assert_eq!(h.sink.captured, next, "only the next frame played");
        }
    }

    // COP-330: terminal audio errors end the TNC.
    const LOSS_LINE: &str = "Audio device lost; stopping the TNC so its supervisor can restart it";

    fn join_within<T>(handle: std::thread::JoinHandle<T>, limit: Duration) -> T {
        let start = Instant::now();
        while !handle.is_finished() {
            assert!(
                start.elapsed() < limit,
                "worker did not finish within {limit:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        handle.join().unwrap()
    }

    #[test]
    fn tnc_input_worker_reports_a_read_error_once() {
        let (mut producer, _consumer) = coppa_audio::audio_ring(1 << 16);
        let (loss_tx, mut loss_rx) = mpsc::channel(AUDIO_LOSS_SLOTS);
        let worker = std::thread::spawn(move || {
            run_tnc_input_worker(
                &mut crate::audio_input::test_support::FailingSource::new(3),
                &mut producer,
                &AtomicBool::new(false),
                &loss_tx,
            )
        });
        assert!(matches!(
            join_within(worker, Duration::from_secs(1)),
            crate::audio_input::WorkerStop::Failed(_)
        ));
        let loss = loss_rx.try_recv().unwrap();
        assert_eq!(loss.direction, coppa_audio::Direction::Input);
        assert!(loss.reason.contains("simulated input failure"));
        assert!(loss_rx.try_recv().is_err());
    }

    #[test]
    fn tnc_output_reporter_reports_a_sink_failure_once() {
        let (mut producer, consumer) = coppa_audio::audio_ring(16_384);
        assert_eq!(producer.write(&vec![0.5; 10_000]), 10_000);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut sink = SimSink::new(65_536);
        sink.fail_after_writes = Some(2);
        sink.stop_log = Some(log.clone());
        let (loss_tx, mut loss_rx) = mpsc::channel(AUDIO_LOSS_SLOTS);
        let worker = std::thread::spawn(move || {
            OutputWorker::new(1024, 48_000, Arc::new(OutputFeedback::default())).run(
                consumer,
                sink,
                sim_progress,
                Arc::new(AtomicBool::new(false)),
                output_loss_reporter(loss_tx),
            );
        });
        join_within(worker, Duration::from_secs(1));
        let loss = loss_rx.try_recv().unwrap();
        assert_eq!(loss.direction, coppa_audio::Direction::Output);
        assert_eq!(loss.reason, "simulated output failure");
        assert!(loss_rx.try_recv().is_err());
        assert_eq!(*log.lock().unwrap(), ["stop"]);
        drop(producer);
    }

    #[test]
    fn tnc_workers_report_nothing_when_stopped_without_a_loss() {
        let (loss_tx, mut loss_rx) = mpsc::channel(AUDIO_LOSS_SLOTS);
        let (mut producer, consumer) = coppa_audio::audio_ring(1024);
        let stop = run_tnc_input_worker(
            &mut crate::audio_input::test_support::QuietSource,
            &mut producer,
            &AtomicBool::new(true),
            &loss_tx,
        );
        assert!(matches!(stop, crate::audio_input::WorkerStop::Shutdown));
        drop(consumer);
        let stop = run_tnc_input_worker(
            &mut crate::audio_input::test_support::QuietSource,
            &mut producer,
            &AtomicBool::new(false),
            &loss_tx,
        );
        assert!(matches!(stop, crate::audio_input::WorkerStop::Abandoned));
        let (_producer, consumer) = coppa_audio::audio_ring(1024);
        OutputWorker::new(1024, 48_000, Arc::new(OutputFeedback::default())).run(
            consumer,
            SimSink::new(1024),
            sim_progress,
            Arc::new(AtomicBool::new(true)),
            output_loss_reporter(loss_tx),
        );
        assert!(loss_rx.try_recv().is_err());
    }

    fn keyed_tnc() -> (TncTx, AudioRingProducer, RecordingPtt) {
        let mut tx = TncTx::new(None, 48_000);
        let (mut producer, _consumer) = coppa_audio::audio_ring(65_536);
        let mut ptt = RecordingPtt::default();
        tx.submit(vec![0.5; 48_000]);
        tx.poll(Instant::now(), &mut producer, &mut ptt);
        (tx, producer, ptt)
    }

    #[test]
    fn audio_loss_while_keyed_releases_ptt_and_returns_the_error() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let (tx, _producer, mut ptt) = keyed_tnc();
        assert_eq!(ptt.attempts(), [PttState::Tx]);
        let shutdown = AtomicBool::new(false);
        let error = stop_on_audio_loss(
            AudioLoss {
                direction: coppa_audio::Direction::Input,
                reason: "input stream failed: gone".into(),
            },
            &shutdown,
            &tx,
            &mut ptt,
        );
        assert_eq!(error.to_string(), "audio input device lost");
        assert_eq!(
            format!("{error:#}"),
            "audio input device lost: input stream failed: gone"
        );
        assert!(shutdown.load(Ordering::Acquire));
        assert_eq!(ptt.attempts(), [PttState::Tx, PttState::Rx]);
        let lines = logged(&capture, "ERROR", LOSS_LINE);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("direction=input")
                && lines[0].contains("error=input stream failed: gone")
        );
    }

    #[test]
    fn audio_loss_while_idle_touches_no_ptt() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let shutdown = AtomicBool::new(false);
        let mut ptt = RecordingPtt::default();
        let error = stop_on_audio_loss(
            AudioLoss {
                direction: coppa_audio::Direction::Output,
                reason: "output stream failed".into(),
            },
            &shutdown,
            &TncTx::new(None, 48_000),
            &mut ptt,
        );
        assert_eq!(
            format!("{error:#}"),
            "audio output device lost: output stream failed"
        );
        assert!(shutdown.load(Ordering::Acquire));
        assert!(ptt.attempts().is_empty());
        let lines = logged(&capture, "ERROR", LOSS_LINE);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("direction=output"));
    }

    #[test]
    fn audio_loss_with_a_refused_release_still_returns_the_error() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let (tx, _producer, mut ptt) = keyed_tnc();
        ptt.refuse(0, usize::MAX);
        let error = stop_on_audio_loss(
            AudioLoss {
                direction: coppa_audio::Direction::Input,
                reason: "gone".into(),
            },
            &AtomicBool::new(false),
            &tx,
            &mut ptt,
        );
        assert_eq!(error.to_string(), "audio input device lost");
        assert_eq!(ptt.attempts(), [PttState::Tx, PttState::Rx]);
        let lines = logged(&capture, "ERROR", RELEASE_FAILED);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("phase=\"shutdown\""));
    }

    #[tokio::test]
    async fn failing_fake_devices_end_the_tnc_within_10_s() {
        let (mut producer, _consumer) = coppa_audio::audio_ring(1 << 16);
        let (loss_tx, mut loss_rx) = mpsc::channel(AUDIO_LOSS_SLOTS);
        let worker = tokio::task::spawn_blocking(move || {
            run_tnc_input_worker(
                &mut crate::audio_input::test_support::FailingSource::new(3),
                &mut producer,
                &AtomicBool::new(false),
                &loss_tx,
            )
        });
        let loss = tokio::time::timeout(Duration::from_secs(10), loss_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let (tx, _producer, mut ptt) = keyed_tnc();
        let error = stop_on_audio_loss(loss, &AtomicBool::new(false), &tx, &mut ptt);
        assert!(
            format!("{error:#}").starts_with("audio input device lost: simulated input failure")
        );
        assert_eq!(ptt.attempts(), [PttState::Tx, PttState::Rx]);
        worker.await.unwrap();

        let (mut producer, consumer) = coppa_audio::audio_ring(16_384);
        assert_eq!(producer.write(&vec![0.5; 10_000]), 10_000);
        let mut sink = SimSink::new(65_536);
        sink.fail_after_writes = Some(2);
        let (loss_tx, mut loss_rx) = mpsc::channel(AUDIO_LOSS_SLOTS);
        let worker = tokio::task::spawn_blocking(move || {
            OutputWorker::new(1024, 48_000, Arc::new(OutputFeedback::default())).run(
                consumer,
                sink,
                sim_progress,
                Arc::new(AtomicBool::new(false)),
                output_loss_reporter(loss_tx),
            );
        });
        let loss = tokio::time::timeout(Duration::from_secs(10), loss_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let error = stop_on_audio_loss(
            loss,
            &AtomicBool::new(false),
            &TncTx::new(None, 48_000),
            &mut ptt,
        );
        assert_eq!(
            format!("{error:#}"),
            "audio output device lost: simulated output failure"
        );
        worker.await.unwrap();
        drop(producer);
    }

    /// Ticket scenario 2: shutdown with a keyed frame, or with only a
    /// pending release, makes one release attempt and logs its refusal at
    /// ERROR, even after the running TNC logged one. An idle TNC makes none.
    #[test]
    fn shutdown_logs_failed_ptt_release() {
        use PttState::{Rx, Tx};
        // A keyed frame.
        {
            let capture = LogCapture::default();
            let _guard = capture.install();
            let (mut out, _outer) = coppa_audio::audio_ring(65536);
            let mut tx = TncTx::new(None, 48_000);
            let mut ptt = RecordingPtt::default();
            ptt.refuse(0, usize::MAX);
            tx.submit(vec![0.5f32; 48_000]);
            tx.poll(Instant::now(), &mut out, &mut ptt);
            let shutdown = AtomicBool::new(false);
            shut_down_tnc(&shutdown, &tx, &mut ptt);
            assert!(shutdown.load(Ordering::Acquire));
            assert_eq!(ptt.attempts(), vec![Tx, Rx], "one explicit attempt");
            let errors = logged(&capture, "ERROR", RELEASE_FAILED);
            assert_eq!(errors.len(), 1, "{}", capture.contents());
            assert!(errors[0].contains("phase=\"shutdown\""), "{}", errors[0]);
            assert!(errors[0].contains(REFUSAL), "{}", errors[0]);
        }
        // Only a pending release, already logged by the running TNC.
        {
            let capture = LogCapture::default();
            let _guard = capture.install();
            let (mut out, _outer) = coppa_audio::audio_ring(65536);
            let mut tx = TncTx::new(None, 48_000);
            let mut ptt = RecordingPtt::default();
            ptt.refuse(0, usize::MAX);
            let mut now = Instant::now();
            tx.submit(vec![0.5f32; 480]);
            tx.poll(now, &mut out, &mut ptt);
            now += Duration::from_millis(10);
            tx.poll(now, &mut out, &mut ptt);
            now += TNC_TAIL;
            tx.poll(now, &mut out, &mut ptt);
            assert_eq!(ptt.attempts(), vec![Tx, Rx]);
            assert!(tx.active.is_none() && tx.frames.is_empty() && tx.is_busy());
            let shutdown = AtomicBool::new(false);
            shut_down_tnc(&shutdown, &tx, &mut ptt);
            assert!(shutdown.load(Ordering::Acquire));
            assert_eq!(ptt.attempts(), vec![Tx, Rx, Rx]);
            let errors = logged(&capture, "ERROR", RELEASE_FAILED);
            assert_eq!(errors.len(), 2, "{}", capture.contents());
            assert!(!errors[0].contains("shutdown"), "{}", errors[0]);
            assert!(errors[1].contains("phase=\"shutdown\""), "{}", errors[1]);
        }
        // An accepted shutdown release logs nothing; an idle TNC sends none.
        {
            let capture = LogCapture::default();
            let _guard = capture.install();
            let (mut out, _outer) = coppa_audio::audio_ring(65536);
            let mut tx = TncTx::new(None, 48_000);
            let mut ptt = RecordingPtt::default();
            let shutdown = AtomicBool::new(false);
            shut_down_tnc(&shutdown, &tx, &mut ptt);
            assert!(shutdown.load(Ordering::Acquire));
            assert!(ptt.attempts().is_empty());
            tx.submit(vec![0.5f32; 48_000]);
            tx.poll(Instant::now(), &mut out, &mut ptt);
            shut_down_tnc(&shutdown, &tx, &mut ptt);
            assert_eq!(ptt.attempts(), vec![Tx, Rx]);
            let contents = capture.contents();
            assert!(contents.lines().all(|l| !l.contains("ERROR")), "{contents}");
        }
    }

    /// Ticket scenario 3: a refused key-down drops the host frame before
    /// any sample reaches the output, with one ERROR, and sends no release.
    /// The next frame keys and plays once the backend accepts it.
    #[test]
    fn failed_key_down_drops_frame_before_playback() {
        use PttState::{Rx, Tx};
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut h = Harness::new();
        h.ptt.refuse(1, 0);
        h.submit(b"COP-319 dropped");
        assert_eq!(h.ptt.attempts(), vec![Tx]);
        assert!(h.tx.is_idle(), "nothing is keyed, queued or pending");
        assert!(h.tx.pending.is_empty());
        assert_eq!(h.tx.pending.submitted(), 0, "no sample was queued");
        assert_eq!(h.outer.available(), 0, "the output ring is empty");
        assert_eq!(h.tx.pending_frames() + h.host.pending_frames(), 0);
        assert!(h.host.has_room());
        let errors = logged(
            &capture,
            "ERROR",
            "PTT key-down failed. Frame dropped without playback",
        );
        assert_eq!(errors.len(), 1, "{}", capture.contents());
        assert!(errors[0].contains(REFUSAL), "{}", errors[0]);
        for _ in 0..20 {
            h.tick(1024);
        }
        assert!(h.sink.captured.is_empty(), "the dropped frame never played");
        assert_eq!(h.ptt.attempts(), vec![Tx], "no release follows");
        // The next frame keys and plays.
        h.submit(b"COP-319 next");
        h.run_until_idle(1024);
        assert_eq!(h.ptt.attempts(), vec![Tx, Tx, Rx]);
        assert_eq!(demodulate(&h.sink.captured), vec![b"COP-319 next".to_vec()]);
        let contents = capture.contents();
        let errors = contents.lines().filter(|l| l.contains("ERROR")).count();
        assert_eq!(errors, 1, "{contents}");
    }

    #[test]
    fn full_duplex_keys_on_a_busy_channel() {
        let draws = Arc::new(AtomicUsize::new(0));
        let counter = draws.clone();
        let params = kiss_params(24, 0);
        params.set_full_duplex(true);
        let mut h = Harness::with_host(
            params.clone(),
            Box::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                0
            }),
        );
        h.busy = Box::new(|_| true);
        let t0 = h.now;
        h.submit(b"COP-276 full duplex");
        assert_eq!(h.first_tx, Some(t0));
        h.run_until_idle(1024);
        assert_eq!(draws.load(Ordering::Relaxed), 0);
        params.set_full_duplex(false);
        h.submit(b"COP-276 half duplex");
        for _ in 0..200 {
            h.tick(1024);
        }
        assert!(h.host.is_waiting());
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert_eq!(draws.load(Ordering::Relaxed), 0);
    }

    /// AGWPE frames share the KISS values and the busy wait.
    #[tokio::test]
    async fn agw_frame_waits_for_a_busy_channel_and_uses_kiss_txdelay() {
        use tokio::io::AsyncWriteExt;
        let (addr, mut tx, _rx, task) = agw_server(Arc::default()).await;
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let payload = b"agw COP-276".to_vec();
        client
            .write_all(&agw_request(b'K', 0, &[&[0][..], &payload].concat()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), tx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(frame, payload);
        let mut h = Harness::with_host(kiss_params(30, 255), seeded(0));
        let t0 = h.now;
        h.busy = Box::new(move |now| now < t0 + Duration::from_millis(800));
        while h.now < t0 + Duration::from_millis(100) {
            h.tick(1024);
        }
        h.submit(&frame);
        let keyed = tick_until_keyed(&mut h, Duration::from_secs(5));
        assert_eq!(keyed, t0 + Duration::from_millis(800));
        h.run_until_idle(1024);
        assert_eq!(
            h.sink.captured,
            coppa_codec::afsk::modulate_with_preamble(&coppa_codec::afsk::append_fcs(&frame), 45)
        );
        task.abort();
        let _ = task.await;
    }

    /// Digipeater repeats keep the modulator's fixed lead-in whatever KISS
    /// TXDELAY says.
    #[test]
    fn digipeated_frame_keeps_the_fixed_lead_in() {
        let h = Harness::with_host(kiss_params(50, 255), seeded(0));
        let mut tx = h.tx;
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let marked = digi.on_air_frame(Instant::now(), &repeat_frame()).unwrap();
        digi.submit(marked.clone(), &mut tx, TxMode::Ax25, TncBaud::Afsk1200);
        assert_eq!(tx.frames.len(), 1);
        assert_eq!(tx.frames[0], coppa_codec::afsk::modulate(&marked));
        assert_eq!(
            tx.frames[0],
            coppa_codec::afsk::modulate_with_preamble(&marked, 36)
        );
    }

    /// `repeat_frame()` (through N0CALL-2) padded to `len` FCS-free bytes,
    /// FCS appended, as `run_tnc` hands a heard frame to `on_air_frame`.
    /// `Ax25Frame::to_bytes` clamps the information field to 256 bytes, so
    /// this pads the encoded frame instead.
    fn heard_frame_of_len(len: usize) -> Vec<u8> {
        let mut kiss = air_to_kiss(repeat_frame());
        kiss.resize(len, b'x');
        coppa_codec::afsk::append_fcs(&kiss)
    }

    /// COP-331: a repeat longer than 1024 FCS-free bytes is dropped when it
    /// is heard, with one WARN naming the route, its length and the limit,
    /// and PTT never keys. A copy heard again inside the dedupe window adds
    /// no WARN; a connected-mode frame over the limit is refused with its
    /// own. A 1024-byte repeat keys as before.
    #[test]
    fn oversize_repeat_is_never_keyed() {
        let capture = LogCapture::default();
        let _guard = capture.install();
        let mut digi = Digipeater::new(("N0CALL".into(), 2));
        let mut pending = PendingRepeat::default();
        let mut tx = TncTx::new(None, 48_000);
        let (mut out, _consumer) = coppa_audio::audio_ring(65536);
        let mut ptt = RecordingPtt::default();
        let now = Instant::now();
        let heard = heard_frame_of_len(1025);
        // The calls `run_tnc`'s receive arm makes for a heard frame, then
        // its tick arm's repeat poll.
        for at in [now, now + Duration::from_secs(1)] {
            if let Some(marked) = digi.on_air_frame(at, &heard) {
                pending.park(marked, at);
                if let Some(ready) = pending.poll(at, false, tx.can_repeat()) {
                    digi.submit(ready, &mut tx, TxMode::Ax25, TncBaud::Afsk1200);
                    tx.poll(at, &mut out, &mut ptt);
                }
            }
            if let Some(ready) = pending.poll(at, false, tx.can_repeat()) {
                digi.submit(ready, &mut tx, TxMode::Ax25, TncBaud::Afsk1200);
            }
            tx.poll(at, &mut out, &mut ptt);
        }
        assert!(pending.0.is_none(), "nothing is parked");
        assert!(!tx.is_busy());
        assert!(ptt.attempts().is_empty());
        let contents = capture.contents();
        let warns = logged(&capture, "WARN", "TNC digipeater frame");
        assert_eq!(warns.len(), 1, "{contents}");
        assert!(warns[0].contains("W1AW>APRS"), "{contents}");
        assert!(warns[0].contains("bytes=1025"), "{contents}");
        assert!(warns[0].contains("max_bytes=1024"), "{contents}");
        assert!(logged(&capture, "", "Digipeated").is_empty(), "{contents}");

        // A connected-mode (I) frame over the limit: never deduplicated, so
        // it is refused with its own WARN.
        let mut i_frame = air_to_kiss(heard_frame_of_len(1025));
        i_frame[21] = 0x00;
        let i_frame = coppa_codec::afsk::append_fcs(&i_frame);
        assert!(!coppa_protocol::ax25::is_ui(&i_frame));
        assert!(digi
            .on_air_frame(now + Duration::from_secs(2), &i_frame)
            .is_none());
        let contents = capture.contents();
        assert_eq!(
            logged(&capture, "WARN", "TNC digipeater frame").len(),
            2,
            "{contents}"
        );

        // The limit is exactly 1024: such a repeat keys PTT, with no WARN.
        let at = now + Duration::from_secs(3);
        let marked = digi.on_air_frame(at, &heard_frame_of_len(1024)).unwrap();
        digi.submit(marked, &mut tx, TxMode::Ax25, TncBaud::Afsk1200);
        tx.poll(at, &mut out, &mut ptt);
        assert_eq!(ptt.attempts(), vec![PttState::Tx]);
        let contents = capture.contents();
        assert_eq!(
            logged(&capture, "WARN", "TNC digipeater frame").len(),
            2,
            "{contents}"
        );
        assert_eq!(logged(&capture, "", "Digipeated").len(), 1, "{contents}");
    }

    /// The AGWPE `y` count includes a host frame waiting for the channel.
    #[tokio::test]
    async fn agw_pending_count_includes_a_frame_waiting_for_the_channel() {
        use tokio::io::AsyncWriteExt;
        let pending = Arc::new(AtomicUsize::new(0));
        let (addr, _tx, _rx, task) = agw_server(pending.clone()).await;
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut h = Harness::new();
        h.busy = Box::new(|_| true);
        h.submit(b"waiting");
        for _ in 0..20 {
            h.tick(1024);
        }
        let count = h.tx.pending_frames() + h.host.pending_frames();
        assert_eq!(count, 1);
        pending.store(count, Ordering::Release);
        c.write_all(&agw_request(b'y', 0, &[])).await.unwrap();
        let reply = agw_read(&mut c).await;
        assert_eq!(reply[4], b'y');
        assert_eq!(u32::from_le_bytes(reply[36..40].try_into().unwrap()), 1);
        assert!(h.ptt.0.lock().unwrap().is_empty());
        task.abort();
        let _ = task.await;
    }

    /// This thread's `tracing` output (copied from `event_loop`'s tests).
    #[derive(Clone, Default)]
    struct LogCapture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl LogCapture {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            keep_tracing_in_multi_dispatch_mode();
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_writer(move || writer.clone())
                    .with_ansi(false)
                    .finish(),
            )
        }

        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    /// See `event_loop`'s tests: a second dispatcher that lives for the whole
    /// test binary keeps `tracing-core` in multi-dispatcher mode, so a scoped
    /// subscriber sees its callsites even when another test cached them.
    fn keep_tracing_in_multi_dispatch_mode() {
        static KEEP_MULTI_DISPATCH: std::sync::OnceLock<tracing::Dispatch> =
            std::sync::OnceLock::new();
        KEEP_MULTI_DISPATCH
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
    }

    fn frame(fill: u8) -> Vec<f32> {
        coppa_codec::afsk::modulate(&[fill; 256])
    }

    /// Real 256-byte AFSK frames (94,080 and 110,440 samples) exceed the
    /// 65,536-sample TNC ring; every sample must reach the final sink.
    #[test]
    fn afsk_frames_larger_than_the_ring_arrive_whole() {
        for fill in [0x00u8, 0xff] {
            let samples = frame(fill);
            assert!(samples.len() > 65_536);
            let mut h = Harness::new();
            // Delayed, partial downstream writes must not truncate either.
            h.sink.write_limits = vec![Some(300), Some(0), None, Some(7), Some(0)];
            h.tx.submit(samples.clone());
            h.run_until_idle(240);
            assert_eq!(h.sink.captured, samples, "fill {fill:#x}");
            assert_eq!(h.out.overflow_count(), 0);
            assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        }
    }

    /// The 50 ms tail starts after the last sample's predicted presentation,
    /// not when the rings empty.
    #[test]
    fn tail_follows_predicted_presentation() {
        let mut h = Harness::new();
        let samples = frame(0x00);
        h.sink.remaining = Duration::from_millis(40);
        h.tx.submit(samples.clone());
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        while h.sink.captured.len() < samples.len() {
            h.tick(4096);
        }
        // All consumed, but 40 ms of presentation remains: still keyed.
        for _ in 0..20 {
            h.tick(0);
            assert_eq!(
                h.ptt.0.lock().unwrap().len(),
                1,
                "PTT released before playback ended"
            );
        }
        h.sink.remaining = Duration::ZERO;
        let played_at = h.now + PROGRESS_TICK;
        h.run_until_idle(0);
        assert!(h.now >= played_at + TNC_TAIL);
        assert_eq!(h.sink.captured, samples);
    }

    /// Two KISS frames play in order, each keyed and completed on its own.
    #[test]
    fn queued_frames_complete_in_order() {
        let mut h = Harness::new();
        let a = frame(0x00);
        let b = coppa_codec::afsk::modulate(b"second frame");
        h.tx.submit(a.clone());
        h.tx.submit(b.clone());
        h.run_until_idle(1024);
        let mut expected = a;
        expected.extend_from_slice(&b);
        assert_eq!(h.sink.captured, expected);
        assert_eq!(
            *h.ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
    }

    /// `run_tnc`'s TX arm (submit, then poll) is only polled while
    /// `has_room`, so the TNC holds at most one modulated frame behind the
    /// active one; a faster KISS client waits in the server's bounded
    /// channel instead of growing the queue.
    #[test]
    fn backlog_behind_the_active_frame_is_bounded() {
        let mut h = Harness::new();
        let mut accepted = 0;
        for _ in 0..10 {
            if !h.tx.has_room() {
                break;
            }
            h.tx.submit(frame(0x00));
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            accepted += 1;
        }
        assert_eq!(accepted, 1 + MAX_QUEUED_FRAMES);
        assert_eq!(h.tx.frames.len(), MAX_QUEUED_FRAMES);
        // Once the active frame has played, the queued one is promoted and
        // the TNC accepts again.
        let mut ticks = 0;
        while !h.tx.has_room() {
            h.tick(4096);
            ticks += 1;
            assert!(ticks < 200_000, "queued frame never promoted");
        }
        assert!(h.tx.frames.is_empty());
        assert!(h.tx.is_busy(), "the queued frame is now the active one");
    }

    /// A stalled output cancels the frame, releases PTT and discards the
    /// retained suffix, so it cannot play later.
    #[test]
    fn stalled_output_cancels_and_discards() {
        let mut h = Harness::new();
        let samples = frame(0xff);
        h.tx.submit(samples);
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        let deadline = h.now + STALL_TIMEOUT + PROGRESS_TICK;
        while h.now < deadline {
            h.now += PROGRESS_TICK;
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        }
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        // The output never confirms the drop (no worker runs here), so the
        // TNC stays unkeyed and idle for at most the settle bound.
        let settle_by = h.now + DISCARD_SETTLE_TIMEOUT;
        while h.tx.is_busy() {
            assert!(h.now <= settle_by, "discard hold exceeded its bound");
            h.now += PROGRESS_TICK;
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        }
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        assert!(h.tx.pending.is_empty());
        assert_eq!(
            h.tx.pending.submitted(),
            65_536,
            "only ring-held samples remain counted"
        );
    }

    /// A frame cancelled with its tail already buffered in the final sink's
    /// ring must not play that tail at the start of the next frame: the sink
    /// is flushed before the next frame's audio reaches it.
    #[test]
    fn cancelled_tail_in_sink_does_not_open_next_frame() {
        let mut h = Harness::new();
        let next = coppa_codec::afsk::modulate(b"next frame");
        h.tx.submit(frame(0xff));
        h.tx.submit(next.clone());
        // The device consumes nothing until the stall fires, while the
        // worker fills the sink's 8,192-sample ring with the doomed frame.
        let deadline = h.now + STALL_TIMEOUT + PROGRESS_TICK;
        while h.now < deadline {
            h.tick(0);
        }
        assert!(h.sink.captured.is_empty());
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
        h.run_until_idle(1024);
        assert_eq!(
            h.sink.captured, next,
            "the cancelled frame's buffered tail played ahead of the next frame"
        );
        assert_eq!(
            *h.ptt.0.lock().unwrap(),
            vec![PttState::Tx, PttState::Rx, PttState::Tx, PttState::Rx]
        );
    }

    /// An APRS-style UI frame with a full 256-byte info field, as AX.25
    /// bytes with the FCS on.
    fn max_info_ax25_frame() -> Vec<u8> {
        use coppa_protocol::ax25::{Ax25Address, Ax25Frame, MAX_INFO_LEN};
        let address = |callsign: &str| Ax25Address {
            callsign: callsign.to_string(),
            ssid: 0,
        };
        Ax25Frame {
            dest: address("APRS"),
            src: address("N0CALL"),
            digipeaters: Vec::new(),
            info: (0..MAX_INFO_LEN).map(|i| b'0' + (i % 10) as u8).collect(),
        }
        .to_bytes()
    }

    /// A standard KISS payload (AX.25 without the FCS) survives the TX and
    /// RX boundary unchanged at the largest AX.25 info field.
    #[test]
    fn standard_kiss_payload_round_trips_at_max_info_len() {
        let frame = max_info_ax25_frame();
        let payload = &frame[..frame.len() - 2];
        let mut demod = coppa_codec::afsk::Demodulator::new();
        demod.process(&kiss_to_air(payload, TncBaud::Afsk1200, LeadIn::Fixed));
        let decoded: Vec<Vec<u8>> = demod.take_frames().into_iter().map(air_to_kiss).collect();
        assert_eq!(decoded, vec![payload.to_vec()]);
    }

    /// The FCS the TNC adds to a KISS payload matches `coppa-protocol`'s
    /// separate AX.25 encoder.
    #[test]
    fn on_air_frame_matches_the_ax25_encoder() {
        let frame = max_info_ax25_frame();
        let payload = &frame[..frame.len() - 2];
        assert_eq!(coppa_codec::afsk::append_fcs(payload), frame);
    }

    /// Output failure cancels immediately.
    #[test]
    fn output_failure_cancels() {
        let mut h = Harness::new();
        h.tx.submit(frame(0x00));
        h.tx.poll(h.now, &mut h.out, &mut h.ptt);
        h.feedback.fail();
        h.tick(0);
        assert!(!h.tx.is_busy());
        assert_eq!(*h.ptt.0.lock().unwrap(), vec![PttState::Tx, PttState::Rx]);
    }
    #[test]
    fn il2p_and_ax25_share_fcs_free_kiss_adapter() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/il2p");
        let binary = std::fs::read(root.join("ui-max.ax25")).unwrap();
        let mut rx = PacketReceiver::default();
        assert_eq!(
            rx.process(
                &TxMode::Il2p
                    .encode(&binary, TncBaud::Afsk1200, LeadIn::Fixed)
                    .unwrap()
            ),
            vec![binary.clone()]
        );
        assert_eq!(
            rx.process(
                &TxMode::Ax25
                    .encode(&binary, TncBaud::Afsk1200, LeadIn::Fixed)
                    .unwrap()
            ),
            vec![binary]
        );
        for name in [
            "ui-max",
            "ui-auto-inverted",
            "i",
            "s",
            "u",
            "transparent",
            "maximum",
        ] {
            let mut reader = hound::WavReader::open(root.join(format!("{name}.wav"))).unwrap();
            assert_eq!(reader.spec().sample_rate, 48000);
            let samples: Vec<_> = reader
                .samples::<i16>()
                .map(|s| s.unwrap() as f32 / 32768.0)
                .collect();
            let mut frames = Vec::new();
            for chunk in samples.chunks(1024) {
                frames.extend(rx.process(chunk));
            }
            assert_eq!(
                frames,
                vec![std::fs::read(root.join(format!("{name}.ax25"))).unwrap()],
                "{name}"
            );
        }
    }

    #[test]
    fn il2p_rejection_never_submits_or_keys_and_next_frame_plays_whole() {
        let mut h = Harness::new();
        for invalid in [vec![0; 20], {
            let mut f = std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../testdata/il2p/maximum.ax25"),
            )
            .unwrap();
            f.push(0);
            f
        }] {
            if let Some(audio) = TxMode::Il2p.encode(&invalid, TncBaud::Afsk1200, LeadIn::Fixed) {
                h.tx.submit(audio);
            }
            h.tx.poll(h.now, &mut h.out, &mut h.ptt);
            assert!(!h.tx.is_busy());
            assert!(h.ptt.0.lock().unwrap().is_empty());
        }
        let frame = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata/il2p/maximum.ax25"),
        )
        .unwrap();
        let audio = TxMode::Il2p
            .encode(&frame, TncBaud::Afsk1200, LeadIn::Fixed)
            .unwrap();
        assert!(audio.len() > 65536);
        h.tx.submit(audio.clone());
        h.run_until_idle(240);
        assert_eq!(h.sink.captured, audio);
        let mut rx = PacketReceiver::default();
        assert_eq!(rx.process(&h.sink.captured), vec![frame]);
    }

    /// Host (KISS/AGW) frames honour the IL2P TX mode, and the FCS-free
    /// receiver output reaches both adapters byte-for-byte.
    #[tokio::test]
    async fn host_frame_in_il2p_mode_round_trips_to_both_adapters() {
        let frame = il2p_ui_frame();
        let mut h = Harness::new();
        // TXDELAY 19 is the 29-byte IL2P lead-in `TxMode::encode` uses.
        let params = Arc::new(KissChannelParams::default());
        params.set_tx_delay(19);
        params.set_persistence(255);
        h.host = HostTx::new(params, TxMode::Il2p, TncBaud::Afsk1200, Box::new(|| 0));
        h.submit(&frame);
        h.run_until_idle(240);
        assert_eq!(
            h.sink.captured,
            TxMode::Il2p
                .encode(&frame, TncBaud::Afsk1200, LeadIn::Fixed)
                .unwrap()
        );
        let mut rx = PacketReceiver::default();
        let received = rx.process(&h.sink.captured);
        assert_eq!(received, vec![frame.clone()]);
        let (kiss, mut kiss_rx) = tokio::sync::broadcast::channel(4);
        let (agw, mut agw_rx) = tokio::sync::broadcast::channel(4);
        forward_received(received[0].clone(), &kiss, Some(&agw));
        assert_eq!(kiss_rx.recv().await.unwrap(), frame);
        assert_eq!(agw_rx.recv().await.unwrap(), frame);
    }

    #[test]
    fn fx25_tx_mode_is_received_alongside_il2p() {
        let mut rx = PacketReceiver::default();
        let mut audio = TxMode::Fx25
            .encode(b"COP-115+114", TncBaud::Afsk1200, LeadIn::Fixed)
            .unwrap();
        audio.extend(
            TxMode::Il2p
                .encode(&il2p_ui_frame(), TncBaud::Afsk1200, LeadIn::Fixed)
                .unwrap(),
        );
        let frames: Vec<_> = audio.chunks(1024).flat_map(|c| rx.process(c)).collect();
        assert_eq!(frames, vec![b"COP-115+114".to_vec(), il2p_ui_frame()]);
    }

    fn il2p_ui_frame() -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata/il2p/ui-max.ax25"),
        )
        .unwrap()
    }

    #[test]
    fn fx25_kiss_roundtrip_and_overflow_fallback() {
        for payload in [b"COP-114".to_vec(), vec![0xff; 200], vec![0; 400]] {
            let audio = kiss_to_air_with_fx25(&payload, LeadIn::Fixed).unwrap();
            if payload.len() >= 200 {
                assert_eq!(
                    audio,
                    kiss_to_air(&payload, TncBaud::Afsk1200, LeadIn::Fixed)
                );
            }
            let mut demod = coppa_codec::afsk::Demodulator::new();
            for chunk in audio.chunks(1024) {
                demod.process(chunk);
            }
            let frames: Vec<_> = demod.take_frames().into_iter().map(air_to_kiss).collect();
            assert_eq!(frames, vec![payload]);
        }
    }

    /// A KISS client can send `c0 00 c0`, an empty data frame: not a valid
    /// AX.25 payload, so FX.25 encoding rejects it. That is client input,
    /// not a TNC-fatal error: the frame is dropped locally and the service
    /// loop keeps running (the `?` that used to propagate this out of
    /// `run_tnc_mode` terminated the whole TNC).
    #[test]
    fn empty_kiss_frame_is_dropped_not_fatal() {
        assert!(kiss_to_air_with_fx25(&[], LeadIn::Fixed).is_err());
        assert!(
            tnc_tx_audio(&[], true, TncBaud::Afsk1200, LeadIn::Fixed).is_none(),
            "FX.25 TX drops the frame"
        );
        assert!(
            tnc_tx_audio(&[], false, TncBaud::Afsk1200, LeadIn::Fixed).is_some(),
            "plain TX keeps the pre-FX.25 behavior"
        );
        assert!(tnc_tx_audio(b"COP-114", true, TncBaud::Afsk1200, LeadIn::Fixed).is_some());
    }
    #[test]
    fn fx25_is_refused_at_9600_baud() {
        let config = TncConfig {
            baud: TncBaud::G3ruh9600,
            ..Default::default()
        };
        let error = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(run_tnc_with_fx25(config))
            .unwrap_err();
        assert!(error.to_string().contains("only supported at 1200 baud"));
        assert!(tnc_tx_audio(b"COP-114", true, TncBaud::G3ruh9600, LeadIn::Fixed).is_some());
    }

    #[test]
    fn old_tnc_config_literal_and_entrypoint_remain_compatible() {
        let config = TncConfig {
            baud: TncBaud::Afsk1200,
            digipeat_alias: None,
            agw_port: None,
            kiss_port: 8001,
            bind_address: "127.0.0.1".into(),
            rig_address: None,
            vox_mode: true,
            sample_rate: 48000,
            audio_device: None,
            input_device_id: None,
            output_device_id: None,
            input_channel: 0,
            output_channel: 0,
        };
        let future = run_tnc(config);
        drop(future);
    }
    #[test]
    fn damaged_direwolf_frame_reaches_kiss_without_fcs() {
        // Exercise exactly the service loop's FCS-removal conversion on the
        // independently generated damaged audio fixture.
        for (bytes, offset) in [
            (
                include_bytes!("../../coppa-codec/tests/fixtures/fx25/direwolf-clean.wav")
                    .as_slice(),
                20,
            ),
            (
                include_bytes!("../../coppa-codec/tests/fixtures/fx25/direwolf-damaged.wav")
                    .as_slice(),
                0,
            ),
        ] {
            let samples: Vec<_> = bytes[44..]
                .chunks_exact(2)
                .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0)
                .collect();
            let mut demod = coppa_codec::afsk::Demodulator::new();
            for chunk in samples[offset..].chunks(1024) {
                demod.process(chunk);
            }
            let frames: Vec<_> = demod.take_frames().into_iter().map(air_to_kiss).collect();
            let mut expected = vec![
                0x82, 0xa0, 0xa4, 0xa6, 0x40, 0x40, 0xe0, 0x9c, 0x60, 0x86, 0x82, 0x98, 0x98, 0xe1,
                3, 0xf0,
            ];
            expected.extend(b"coppa COP-114 FX25 fixture\n");
            assert_eq!(frames, vec![expected]);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/support/il2p_direwolf.rs"]
mod il2p_oracle;

#[cfg(test)]
#[test]
#[ignore = "requires Direwolf 1.7; set DIREWOLF to its executable"]
fn direwolf_accepts_tnc_il2p() {
    il2p_oracle::verify(|frame| {
        TxMode::Il2p
            .encode(frame, TncBaud::Afsk1200, LeadIn::Fixed)
            .unwrap()
    });
}
