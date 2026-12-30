//! COP-368: the connected-session speed-level benchmark (COP-305 plan,
//! Phase 4).
//!
//! [`run_session`] simulates one stop-and-wait connected-session transfer from
//! station A to station B the way coppad runs it, on a simulated clock: a real
//! [`ArqTx`] at A and [`ArqRx`] at B, coppad's session timers, and, for the
//! adaptive arm, the shared [`SessionRateControl`]. The air between the two
//! stations is a [`SegmentLink`]: a fake link in the unit tests below, and
//! [`CableLink`] (a real [`CoppaCore`] per station and one
//! [`PersistentChannel`] per direction) in the `closed_loop_arq` session arm.
//!
//! What the simulator models, mirroring `crates/coppa-daemon/src/event_loop.rs`:
//!
//! - Timing (P6): one switch gap (`turnaround_ms + ptt_pre_delay_ms`) between
//!   one station's key-up end and the other's key-up start, the ARQ
//!   turnaround (`turnaround_ms + ptt_pre_delay_ms + ptt_tail_delay_ms`), a
//!   segment's `last_sent` at its key-up start, and the retransmit poll on a
//!   0.5 s grid from session time 0.
//! - The sender (P14): coppad's chunk cut against the 8-codeword budget, the
//!   fewest codewords that hold the frame, the COP-111 segment floor, the
//!   COP-305 level application, retry level and level-1 ACK budget, and the
//!   COP-68 fade hold with its 180 s no-evidence bound and re-grant.
//! - The receiver (P5, P8, P9): B keys each ACK and keepalive at level 2, one
//!   codeword, and a keepalive after 30 s with nothing heard and nothing keyed.
//!   A full decode at A, or a header-only decode during the capture, is peer
//!   evidence.
//! - Air (P10): no collisions. A key-up due while the other station is keyed,
//!   or inside the switch gap after it, waits for the gap to end and is
//!   counted in [`SessionRun::deferred_keyups`].
//!
//! What it omits (COP-368 plan, Out of scope; `docs/LIMITATIONS.md`): the
//! low-rate floor, HF_NARROW, RS(12,6), station IDs, A's keepalives, windowed
//! ARQ and air collisions. The five private daemon constants, the 0.5 s poll
//! and the fade-hold level rule are copied here, each with a comment naming
//! its source; nothing ties them to `event_loop.rs`.
//!
//! CI runs the fake-link tests in this module. The 630-transfer acceptance
//! run happens only in the release example
//! (`COPPA_CL_SESSION=1 cargo run -p coppa-bench --release --example
//! closed_loop_arq`).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use coppa_channel::persistent::{PersistentChannel, SnrProfile};
use coppa_channel::watterson::{WattersonConfig, WattersonPreset};
use coppa_codec::ofdm::CoppaProfile;
use coppa_daemon::config::DaemonConfig;
use coppa_engine::{CoppaCore, HF_MAX_SPEED_LEVEL, HF_STANDARD};
use coppa_ml::session_rate::SessionRateControl;
use coppa_protocol::arq::{
    rto_floor, ArqConfig, ArqRx, ArqTx, DEFAULT_MAX_RETRANSMIT, DEFAULT_RTO_SECS,
};
use coppa_protocol::mac::MacPdu;
use coppa_protocol::modem::airtime::frame_airtime_s;
use coppa_protocol::modem::speed_levels::{max_multi_payload_for_level, max_payload_for_level};
use coppa_protocol::session::DEFAULT_KEEPALIVE_SECS;
use coppa_protocol::transport::TRANSPORT_HEADER_SIZE;

// copy of event_loop.rs RATE_LOOP_RAISE_DWELL
const RAISE_DWELL: u8 = 1;
// copy of event_loop.rs SESSION_ARQ_WINDOW
const ARQ_WINDOW: u8 = 1;
// copy of event_loop.rs SESSION_ACK_PROCESSING_ALLOWANCE (seconds)
const ACK_PROCESSING_ALLOWANCE_S: f64 = 1.0;
// copy of event_loop.rs SESSION_FALLBACK_NO_EVIDENCE (seconds)
const FADE_NO_EVIDENCE_S: f64 = 180.0;
// copy of event_loop.rs SESSION_FALLBACK_ATTEMPT_GRANT
const FADE_ATTEMPT_GRANT: u8 = 10;
// copy of event_loop.rs's 500 ms session retransmit poll interval
const POLL_S: f64 = 0.5;

/// Bytes of MAC and transport header in front of every session data chunk.
pub const FRAME_HEADER_LEN: usize = MacPdu::HEADER_SIZE + TRANSPORT_HEADER_SIZE;

/// First byte of every simulated frame. Never the compression escape `0xFE`.
const FRAME_MARKER: u8 = 0x10;

/// Sample rate of every profile the bench drives (48 kHz).
const SAMPLE_RATE: f32 = 48_000.0;

/// Channel time runs this far ahead of session time, so the first data frame
/// at session time 0 gets the same lead-in as every later frame.
pub const PRE_ROLL_S: f64 = 0.35;

/// Noise tail captured after each frame.
const TAIL_S: f64 = 0.25;

/// Samples per `push_samples` call, as `floor_sweep` feeds its receiver.
const RX_CHUNK: usize = 4_800;

/// The ticket's acceptance seeds, run once.
pub const ACCEPTANCE_SEEDS: [u64; 10] = [
    0x3050_0000,
    0x3050_0001,
    0x3050_0002,
    0x3050_0003,
    0x3050_0004,
    0x3050_0005,
    0x3050_0006,
    0x3050_0007,
    0x3050_0008,
    0x3050_0009,
];

/// Development seeds for debugging (`COPPA_CL_SESSION_DEV=1`).
pub const DEV_SEEDS: [u64; 5] = [0, 1, 2, 3, 4];

/// coppad's fade-hold level search: the most robust level at or below
/// `current` whose `codewords` budget holds `encoded_len` bytes, else
/// `current`.
// copy of event_loop.rs fittest_level_with_codewords
fn fittest_level_with_codewords(encoded_len: usize, current: u8, codewords: u8) -> u8 {
    (1..=current)
        .find(|&l| {
            max_multi_payload_for_level(l, codewords).is_some_and(|budget| budget >= encoded_len)
        })
        .unwrap_or(current)
}

fn budget(level: u8, codewords: u8) -> usize {
    max_multi_payload_for_level(level, codewords).unwrap_or(0)
}

/// What one data frame from A did on the air.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DataOutcome {
    /// Seconds the frame occupied the air.
    pub airtime_s: f64,
    /// Whether B decoded it.
    pub decoded: bool,
    /// B's recommended level for A's next frame, carried on B's ACK. `None`
    /// models a peer that sends no recommendation.
    pub recommended: Option<u8>,
}

/// What one frame from B (an ACK or a keepalive) did on the air.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverseOutcome {
    /// Seconds the frame occupied the air.
    pub airtime_s: f64,
    /// Whether A decoded it.
    pub decoded: bool,
    /// Whether A decoded a protected header whose payload then failed.
    pub header_only: bool,
}

/// The air between station A (data) and station B (ACKs and keepalives).
///
/// Calls in each direction come in increasing `start_s`, so an
/// implementation may panic otherwise.
pub trait SegmentLink {
    /// A data frame from A, keyed at session time `start_s`.
    fn data(&mut self, start_s: f64, level: u8, codewords: u8, frame: &[u8]) -> DataOutcome;
    /// A one-codeword frame from B, keyed at session time `start_s`.
    fn reverse(&mut self, start_s: f64, level: u8, frame: &[u8]) -> ReverseOutcome;
    /// Frames decoded from an earlier capture of the same direction. A real
    /// link reports them; they should stay 0.
    fn late_decodes(&self) -> u32 {
        0
    }
}

/// One benchmark arm: what station A's speed level does during a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SessionArm {
    /// `[session] adaptive_speed_level = true`, starting at `start`.
    Adaptive {
        /// Level of the first segment.
        start: u8,
    },
    /// A pinned at this level.
    Fixed(u8),
}

impl SessionArm {
    /// Column label: `Adaptive` or `L<n>`.
    pub fn label(self) -> String {
        match self {
            Self::Adaptive { .. } => "Adaptive".to_string(),
            Self::Fixed(level) => format!("L{level}"),
        }
    }

    fn start_level(self) -> u8 {
        match self {
            Self::Adaptive { start } => start,
            Self::Fixed(level) => level,
        }
    }
}

/// Session parameters, from coppad's defaults (P14).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSimConfig {
    /// Bytes A sends.
    pub transfer_bytes: usize,
    /// Session seconds after which a run stops.
    pub cap_s: f64,
    /// Gap between one station's key-up end and the other's key-up start.
    pub switch_gap_s: f64,
    /// coppad's ARQ turnaround (rto floor and segment floor).
    pub arq_turnaround_s: f64,
    /// `[session] max_codewords_per_frame`.
    pub max_codewords: u8,
    /// B's engine level, for its ACKs and keepalives.
    pub reverse_level: u8,
    /// Seconds without activity before B keys a keepalive.
    pub keepalive_s: f64,
}

impl Default for SessionSimConfig {
    fn default() -> Self {
        let daemon = DaemonConfig::default();
        let radio = &daemon.radio;
        Self {
            transfer_bytes: 20_000,
            cap_s: 1_800.0,
            switch_gap_s: (radio.turnaround_ms + radio.ptt_pre_delay_ms) as f64 / 1000.0,
            arq_turnaround_s: (radio.turnaround_ms
                + radio.ptt_pre_delay_ms
                + radio.ptt_tail_delay_ms) as f64
                / 1000.0,
            max_codewords: daemon.session.max_codewords_per_frame,
            reverse_level: HF_STANDARD.speed_level,
            keepalive_s: DEFAULT_KEEPALIVE_SECS as f64,
        }
    }
}

/// One key-up by station A.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyUp {
    /// Session time of the key-up start.
    pub t_s: f64,
    /// ARQ sequence number.
    pub seq: u8,
    /// Speed level.
    pub level: u8,
    /// Codeword count.
    pub codewords: u8,
    /// Whether it was a retransmission.
    pub retransmission: bool,
}

/// One simulated transfer.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRun {
    /// Bytes B delivered in order.
    pub delivered_bytes: usize,
    /// Session seconds from A's first key-up to the end of the run.
    pub elapsed_s: f64,
    /// B held every byte before the cap.
    pub completed: bool,
    /// The COP-68 fade hold failed the link.
    pub failed: bool,
    /// Times a segment spent its retransmission budget.
    pub fade_hold_entries: u32,
    /// Every data key-up by A.
    pub keyups: Vec<KeyUp>,
    /// Retransmissions keyed by A.
    pub retransmissions: u32,
    /// Keepalives keyed by B.
    pub keepalives: u32,
    /// ACKs B keyed that A did not decode.
    pub acks_lost: u32,
    /// Key-ups that waited for the other station's key-up and switch gap.
    pub deferred_keyups: u32,
}

#[derive(Debug, Clone, Copy)]
struct FadeHold {
    level: u8,
    entered_at: f64,
}

/// The header image every simulated frame starts with: `FRAME_MARKER`, then
/// zeros, with `seq` at byte 14.
fn header_image(seq: u8) -> [u8; FRAME_HEADER_LEN] {
    let mut h = [0u8; FRAME_HEADER_LEN];
    h[0] = FRAME_MARKER;
    h[MacPdu::HEADER_SIZE] = seq;
    h
}

fn data_frame(seq: u8, chunk: &[u8]) -> Vec<u8> {
    let mut f = header_image(seq).to_vec();
    f.extend_from_slice(chunk);
    f
}

fn ack_frame(ack_num: u8, suggestion: Option<u8>) -> Vec<u8> {
    let mut f = header_image(ack_num).to_vec();
    f.push(suggestion.unwrap_or(0));
    f
}

fn keepalive_frame() -> Vec<u8> {
    header_image(0)[..MacPdu::HEADER_SIZE].to_vec()
}

/// The transfer bytes for `seed`: the COP-305 daemon test's `xorshift32`
/// recurrence, seeded with `(seed as u32) | 1`. Incompressible, and the same
/// for every arm and channel of a seed.
pub fn transfer_payload(seed: u64, n: usize) -> Vec<u8> {
    let mut x = (seed as u32) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

struct Sim<'a, L: SegmentLink> {
    cfg: &'a SessionSimConfig,
    payload: &'a [u8],
    link: &'a mut L,
    profile: CoppaProfile,
    base: Instant,
    tx: ArqTx,
    rx: ArqRx,
    rate: Option<SessionRateControl>,
    /// A's engine level.
    level: u8,
    tx_level: u8,
    tx_codewords: u8,
    frame: Vec<u8>,
    last_key_start: f64,
    deferral_counted: bool,
    fade: Option<FadeHold>,
    last_evidence: f64,
    b_last_activity: f64,
    air_free_at: f64,
    now: f64,
    offset: usize,
    end: Option<f64>,
    run: SessionRun,
}

impl<L: SegmentLink> Sim<'_, L> {
    fn at(&self, t: f64) -> Instant {
        self.base + Duration::from_secs_f64(t)
    }

    fn engaged(&self) -> bool {
        self.rate
            .as_ref()
            .is_some_and(SessionRateControl::is_engaged)
    }

    /// coppad's `set_session_segment_floor` for a plain OFDM frame with no ID.
    fn set_segment_floor(&mut self, data_s: f64, codewords: u8) {
        let engaged = self.engaged();
        if codewords <= 1 && !engaged {
            self.tx.set_segment_floor(Duration::ZERO);
            return;
        }
        let ack_level = if engaged { 1 } else { self.level };
        let ack_s = frame_airtime_s(ack_level, &self.profile).expect("valid wire level");
        self.tx.set_segment_floor(Duration::from_secs_f64(
            data_s + 2.0 * self.cfg.arq_turnaround_s + ack_s + ACK_PROCESSING_ALLOWANCE_S,
        ));
    }

    /// Peer evidence at A (`note_peer_evidence`).
    fn note_evidence(&mut self, t: f64) {
        self.last_evidence = self.last_evidence.max(t);
        if self.fade.is_some() && self.tx.in_flight() > 0 {
            let seq = self.tx.send_base();
            let grant = self
                .tx
                .transmit_count(seq)
                .unwrap_or(0)
                .saturating_add(FADE_ATTEMPT_GRANT);
            self.tx.set_max_retransmit(grant);
        }
    }

    /// B's reaction to one data key-up, and A's to B's ACK.
    fn after_data(&mut self, seq: u8, start: f64, outcome: DataOutcome) {
        let data_end = start + outcome.airtime_s;
        self.air_free_at = data_end + self.cfg.switch_gap_s;
        self.now = data_end;
        if !outcome.decoded {
            return;
        }
        self.b_last_activity = self.b_last_activity.max(data_end);
        let chunk = self.frame[FRAME_HEADER_LEN..].to_vec();
        for (_, bytes) in self.rx.receive(seq, chunk) {
            let at = self.run.delivered_bytes;
            assert_eq!(
                bytes.as_slice(),
                &self.payload[at..at + bytes.len()],
                "B delivered bytes that A did not send"
            );
            self.run.delivered_bytes += bytes.len();
        }
        if self.run.delivered_bytes >= self.payload.len() {
            self.run.completed = true;
            self.end = Some(data_end);
            return;
        }
        let ack_start = self.air_free_at;
        let (ack_num, bitmap) = self.rx.ack_info();
        let ack = ack_frame(ack_num, outcome.recommended);
        let out = self.link.reverse(ack_start, self.cfg.reverse_level, &ack);
        let ack_end = ack_start + out.airtime_s;
        self.b_last_activity = ack_end;
        self.air_free_at = ack_end + self.cfg.switch_gap_s;
        self.now = ack_end;
        if out.decoded || out.header_only {
            self.note_evidence(ack_end);
        }
        if !out.decoded {
            self.run.acks_lost += 1;
            return;
        }
        let at = self.at(ack_end);
        let newly = self.tx.process_ack(ack_num, bitmap, at);
        if newly.contains(&seq) {
            if let Some(rate) = self.rate.as_mut() {
                rate.on_ack(outcome.recommended);
            }
        }
        if self.tx.in_flight() == 0 && self.fade.take().is_some() {
            self.tx.set_max_retransmit(DEFAULT_MAX_RETRANSMIT);
        }
    }

    fn first_send(&mut self, start: f64) {
        if self.fade.is_none() {
            if let Some(new) = self.rate.as_ref().and_then(SessionRateControl::level) {
                if new < self.level {
                    self.tx.raise_rto_floor(rto_floor(
                        ARQ_WINDOW,
                        new,
                        new,
                        Duration::from_secs_f64(self.cfg.arq_turnaround_s),
                        &self.profile,
                    ));
                }
                self.level = new;
            }
        }
        let level = self.level;
        let max_cw = self.cfg.max_codewords;
        let remaining = self.payload.len() - self.offset;
        let take = remaining.min(budget(level, max_cw).saturating_sub(FRAME_HEADER_LEN));
        assert!(
            take > 0,
            "level {level} carries no data at {max_cw} codewords"
        );
        let frame_len = take + FRAME_HEADER_LEN;
        // The fewest codewords whose budget holds the frame.
        let per_codeword = max_payload_for_level(level).expect("valid wire level");
        let codewords = u8::try_from(frame_len.div_ceil(per_codeword).max(1))
            .expect("the cut fits the maximum codeword count");
        debug_assert!(codewords <= max_cw && budget(level, codewords) >= frame_len);
        let seq = self.tx.next_seq();
        self.frame = data_frame(seq, &self.payload[self.offset..self.offset + take]);
        let outcome = self.link.data(start, level, codewords, &self.frame);
        self.run.keyups.push(KeyUp {
            t_s: start,
            seq,
            level,
            codewords,
            retransmission: false,
        });
        let at = self.at(start);
        self.tx
            .send(self.frame.clone(), at)
            .expect("stop-and-wait sends only into an empty window");
        self.tx_level = level;
        self.tx_codewords = codewords;
        self.set_segment_floor(outcome.airtime_s, codewords);
        self.offset += take;
        self.last_key_start = start;
        self.deferral_counted = false;
        self.after_data(seq, start, outcome);
    }

    fn retransmit(&mut self, t: f64, seq: u8) {
        if self.fade.is_none() {
            if let Some(rate) = self.rate.as_mut() {
                rate.on_timeout();
            }
        }
        let codewords = self.tx_codewords;
        let frame_len = self.frame.len();
        let level = match (self.fade, self.rate.as_ref()) {
            (Some(fade), _) => fade.level,
            (None, Some(rate)) => {
                rate.retry_level(self.tx_level, |l| budget(l, codewords) >= frame_len)
            }
            (None, None) => self.tx_level,
        };
        let frame = std::mem::take(&mut self.frame);
        let outcome = self.link.data(t, level, codewords, &frame);
        self.frame = frame;
        self.run.keyups.push(KeyUp {
            t_s: t,
            seq,
            level,
            codewords,
            retransmission: true,
        });
        self.run.retransmissions += 1;
        self.set_segment_floor(outcome.airtime_s, codewords);
        let at = self.at(t);
        self.tx
            .mark_retransmitted(seq, at)
            .expect("the expired segment is in flight");
        if self.tx.is_failed(seq) && self.fade.is_none() {
            let fade_level = fittest_level_with_codewords(frame_len, self.tx_level, codewords);
            let grant = self
                .tx
                .transmit_count(seq)
                .unwrap_or(0)
                .saturating_add(FADE_ATTEMPT_GRANT);
            self.tx.set_max_retransmit(grant);
            self.fade = Some(FadeHold {
                level: fade_level,
                entered_at: t,
            });
            self.run.fade_hold_entries += 1;
        }
        self.last_key_start = t;
        self.deferral_counted = false;
        self.after_data(seq, t, outcome);
    }

    /// B's keepalives due before `t`.
    fn keepalives_before(&mut self, t: f64) {
        loop {
            let due = self.b_last_activity + self.cfg.keepalive_s;
            let start = due.max(self.air_free_at);
            if start >= t || start >= self.cfg.cap_s {
                return;
            }
            if start > due {
                self.run.deferred_keyups += 1;
            }
            let out = self
                .link
                .reverse(start, self.cfg.reverse_level, &keepalive_frame());
            let end = start + out.airtime_s;
            self.run.keepalives += 1;
            self.b_last_activity = end;
            self.air_free_at = end + self.cfg.switch_gap_s;
            if out.decoded || out.header_only {
                self.note_evidence(end);
            }
        }
    }

    fn tick(&mut self) {
        let k = (self.now / POLL_S).floor() + 1.0;
        let t = k * POLL_S;
        self.keepalives_before(t);
        self.now = t;
        if t >= self.cfg.cap_s {
            self.end = Some(self.cfg.cap_s);
            return;
        }
        if let Some(fade) = self.fade {
            if self.tx.in_flight() > 0
                && t >= fade.entered_at.max(self.last_evidence) + FADE_NO_EVIDENCE_S
            {
                self.run.failed = true;
                self.end = Some(t);
                return;
            }
        }
        if t >= self.air_free_at {
            let at = self.at(t);
            if let Some(&seq) = self.tx.get_retransmits(at).first() {
                self.retransmit(t, seq);
            }
        } else if self.tx.in_flight() > 0
            && !self.deferral_counted
            && t - self.last_key_start >= self.tx.rto().as_secs_f64()
        {
            self.run.deferred_keyups += 1;
            self.deferral_counted = true;
        }
    }
}

/// Simulate one stop-and-wait transfer of `payload` from A to B over `link`.
///
/// The run ends when B holds every byte (elapsed is the end of that data
/// frame), when the COP-68 fade hold fails the link (elapsed is that poll
/// tick), or at `cfg.cap_s` (no key-up starts at or after it).
pub fn run_session(
    arm: SessionArm,
    payload: &[u8],
    cfg: &SessionSimConfig,
    link: &mut impl SegmentLink,
) -> SessionRun {
    let profile = CoppaProfile::hf_standard();
    let start_level = arm.start_level();
    let tx = ArqTx::new(ArqConfig {
        window_size: ARQ_WINDOW,
        max_retransmit: DEFAULT_MAX_RETRANSMIT,
        initial_rto: Duration::from_secs_f64(DEFAULT_RTO_SECS),
        speed_level: start_level,
        ack_speed_level: start_level,
        turnaround: Duration::from_secs_f64(cfg.arq_turnaround_s),
        profile: profile.clone(),
    })
    .expect("window 1 is valid");
    let rate = match arm {
        SessionArm::Adaptive { start } => Some(
            SessionRateControl::new((1..=HF_MAX_SPEED_LEVEL).collect(), RAISE_DWELL, start)
                .expect("the HF ladder is ascending"),
        ),
        SessionArm::Fixed(_) => None,
    };
    let mut sim = Sim {
        cfg,
        payload,
        link,
        profile,
        base: Instant::now(),
        tx,
        rx: ArqRx::new(ARQ_WINDOW),
        rate,
        level: start_level,
        tx_level: start_level,
        tx_codewords: 1,
        frame: Vec::new(),
        last_key_start: 0.0,
        deferral_counted: false,
        fade: None,
        last_evidence: 0.0,
        b_last_activity: 0.0,
        air_free_at: 0.0,
        now: 0.0,
        offset: 0,
        end: None,
        run: SessionRun {
            delivered_bytes: 0,
            elapsed_s: 0.0,
            completed: payload.is_empty(),
            failed: false,
            fade_hold_entries: 0,
            keyups: Vec::new(),
            retransmissions: 0,
            keepalives: 0,
            acks_lost: 0,
            deferred_keyups: 0,
        },
    };
    if payload.is_empty() {
        return sim.run;
    }
    while sim.end.is_none() {
        if sim.offset < payload.len() && sim.tx.can_send() {
            let start = sim.now.max(sim.air_free_at);
            if start >= cfg.cap_s {
                sim.end = Some(cfg.cap_s);
                break;
            }
            sim.first_send(start);
            continue;
        }
        if sim.tx.in_flight() == 0 {
            // Everything sent and acknowledged without B completing cannot
            // happen; stop rather than spin.
            sim.end = Some(sim.now);
            break;
        }
        sim.tick();
    }
    let mut run = sim.run;
    run.elapsed_s = sim.end.unwrap_or(sim.now);
    run
}

/// The seven channels of the acceptance set. SNRs refer to the clean floor
/// waveform's power ([`floor_reference_power`], P1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SessionChannel {
    /// AWGN, 30 dB.
    Awgn30,
    /// AWGN, 20 dB.
    Awgn20,
    /// AWGN, 15 dB.
    Awgn15,
    /// AWGN, 30 dB stepping to 15 dB at session time 60 s.
    AwgnStep30To15At60,
    /// Watterson Good, 24 dB.
    Good24,
    /// Watterson Moderate, 24 dB.
    Moderate24,
    /// Watterson Poor, 24 dB.
    Poor24,
}

impl SessionChannel {
    /// Every channel, in table order.
    pub const ALL: [SessionChannel; 7] = [
        Self::Awgn30,
        Self::Awgn20,
        Self::Awgn15,
        Self::AwgnStep30To15At60,
        Self::Good24,
        Self::Moderate24,
        Self::Poor24,
    ];

    /// Row label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Awgn30 => "AWGN 30 dB",
            Self::Awgn20 => "AWGN 20 dB",
            Self::Awgn15 => "AWGN 15 dB",
            Self::AwgnStep30To15At60 => "AWGN 30 to 15 dB at 60 s",
            Self::Good24 => "Watterson Good 24 dB",
            Self::Moderate24 => "Watterson Moderate 24 dB",
            Self::Poor24 => "Watterson Poor 24 dB",
        }
    }

    /// Whether the channel fades (Decision D8's goodput clause).
    pub fn is_watterson(self) -> bool {
        matches!(self, Self::Good24 | Self::Moderate24 | Self::Poor24)
    }

    fn index(self) -> u64 {
        Self::ALL.iter().position(|&c| c == self).unwrap_or(0) as u64
    }

    /// The Watterson configuration, or `None` for AWGN.
    pub fn fading(self) -> Option<WattersonConfig> {
        match self {
            Self::Good24 => Some(WattersonPreset::Good.config()),
            Self::Moderate24 => Some(WattersonPreset::Moderate.config()),
            Self::Poor24 => Some(WattersonPreset::Poor.config()),
            _ => None,
        }
    }

    /// The SNR schedule in channel time, which runs `offset_s` ahead of
    /// session time.
    pub fn snr(self, offset_s: f64) -> SnrProfile {
        match self {
            Self::Awgn30 => SnrProfile::constant(30.0),
            Self::Awgn20 => SnrProfile::constant(20.0),
            Self::Awgn15 => SnrProfile::constant(15.0),
            Self::AwgnStep30To15At60 => SnrProfile::from_points(vec![
                (0.0, 30.0),
                (60.0 + offset_s, 30.0),
                (60.001 + offset_s, 15.0),
            ])
            .expect("strictly increasing breakpoints"),
            Self::Good24 | Self::Moderate24 | Self::Poor24 => SnrProfile::constant(24.0),
        }
    }
}

/// The arms: adaptive from HF_STANDARD's level, then fixed levels 1 to 8.
pub fn arms() -> Vec<SessionArm> {
    std::iter::once(SessionArm::Adaptive {
        start: HF_STANDARD.speed_level,
    })
    .chain((1..=HF_MAX_SPEED_LEVEL).map(SessionArm::Fixed))
    .collect()
}

/// Clean active power of the production floor waveform, the SNR reference
/// of the paired daemon tests (`crates/coppa-engine/tests/floor_session.rs`).
pub fn floor_reference_power() -> f32 {
    static POWER: OnceLock<f32> = OnceLock::new();
    *POWER.get_or_init(|| {
        let core = CoppaCore::new();
        let clean = core
            .floor()
            .encode(b"connect bar reference")
            .expect("the floor encodes its reference frame");
        clean.iter().map(|x| x * x).sum::<f32>() / clean.len() as f32
    })
}

/// Advance `ch` with silence until its clock reads `target` samples.
fn advance_channel_to(ch: &mut PersistentChannel, target: u64) {
    const STEP: u64 = 48_000;
    let mut clock = ch.clock_samples();
    assert!(clock <= target, "channel clock {clock} is past {target}");
    let silence = vec![0.0f32; STEP as usize];
    while clock < target {
        let n = (target - clock).min(STEP) as usize;
        let _ = ch.process(&silence[..n]);
        clock += n as u64;
    }
}

fn seconds_to_samples(s: f64) -> u64 {
    (s * f64::from(SAMPLE_RATE)).round() as u64
}

/// The real link (P2 to P4): one encoding [`CoppaCore`], one persistent
/// receiving core per station, and one [`PersistentChannel`] per direction,
/// each advanced on its own to the start of every frame on absolute session
/// time.
pub struct CableLink {
    tx: CoppaCore,
    rx_b: CoppaCore,
    rx_a: CoppaCore,
    ab: PersistentChannel,
    ba: PersistentChannel,
    sent_ab: HashSet<Vec<u8>>,
    sent_ba: HashSet<Vec<u8>>,
    late_decodes: u32,
}

impl CableLink {
    /// The link for `channel` and `seed`. Every arm of a (channel, seed) pair
    /// gets the same `seed_base`, so it meets the same channel (P3).
    pub fn new(channel: SessionChannel, seed: u64) -> Self {
        let (ab, ba) = Self::channels(channel, seed);
        Self {
            tx: CoppaCore::from_profile(&HF_STANDARD),
            rx_b: CoppaCore::from_profile(&HF_STANDARD),
            rx_a: CoppaCore::from_profile(&HF_STANDARD),
            ab,
            ba,
            sent_ab: HashSet::new(),
            sent_ba: HashSet::new(),
            late_decodes: 0,
        }
    }

    fn channels(channel: SessionChannel, seed: u64) -> (PersistentChannel, PersistentChannel) {
        let seed_base = seed.wrapping_add(channel.index() << 32);
        let fading = channel.fading();
        let make = |direction| {
            PersistentChannel::new(
                SAMPLE_RATE,
                fading.as_ref(),
                Some(channel.snr(PRE_ROLL_S)),
                floor_reference_power(),
                seed_base,
                direction,
            )
        };
        (make(0), make(1))
    }

    /// Lead-in, frame and tail through `ch` for a frame at session `start_s`.
    fn capture(ch: &mut PersistentChannel, start_s: f64, samples: &[f32]) -> Vec<f32> {
        let frame_at = seconds_to_samples(start_s + PRE_ROLL_S);
        let clock = ch.clock_samples();
        assert!(
            clock <= frame_at,
            "a frame at session {start_s:.4} s starts before the channel clock"
        );
        let lead_from = frame_at
            .saturating_sub(seconds_to_samples(PRE_ROLL_S))
            .max(clock);
        advance_channel_to(ch, lead_from);
        let mut out = ch.process(&vec![0.0f32; (frame_at - lead_from) as usize]);
        out.extend(ch.process(samples));
        out.extend(ch.process(&vec![0.0f32; seconds_to_samples(TAIL_S) as usize]));
        out
    }

    /// Feed `capture` to `rx` and classify what it delivered against `frame`.
    /// Returns whether `frame` decoded, its recommendation, and the late
    /// decodes found.
    fn receive(
        rx: &mut CoppaCore,
        capture: &[f32],
        frame: &[u8],
        earlier: &HashSet<Vec<u8>>,
    ) -> (bool, Option<u8>, u32) {
        let mut decoded = false;
        let mut recommended = None;
        let mut late = 0;
        for chunk in capture.chunks(RX_CHUNK) {
            for got in rx.push_samples(chunk) {
                let Ok(payload) = got.payload else { continue };
                if payload == frame {
                    decoded = true;
                    recommended = Some(got.recommended_level);
                } else if earlier.contains(&payload) {
                    late += 1;
                } else {
                    panic!(
                        "receiver delivered a {}-byte payload no station sent",
                        payload.len()
                    );
                }
            }
        }
        (decoded, recommended, late)
    }
}

impl SegmentLink for CableLink {
    fn data(&mut self, start_s: f64, level: u8, codewords: u8, frame: &[u8]) -> DataOutcome {
        let samples = self
            .tx
            .encode_bytes_with_level_and_codewords(frame, level, codewords)
            .expect("the simulator cuts frames that fit their budget");
        let capture = Self::capture(&mut self.ab, start_s, &samples);
        let (decoded, recommended, late) =
            Self::receive(&mut self.rx_b, &capture, frame, &self.sent_ab);
        self.late_decodes += late;
        self.sent_ab.insert(frame.to_vec());
        DataOutcome {
            airtime_s: samples.len() as f64 / f64::from(SAMPLE_RATE),
            decoded,
            recommended,
        }
    }

    fn reverse(&mut self, start_s: f64, level: u8, frame: &[u8]) -> ReverseOutcome {
        let samples = self
            .tx
            .encode_bytes_with_level_and_codewords(frame, level, 1)
            .expect("ACKs and keepalives fit one codeword");
        let capture = Self::capture(&mut self.ba, start_s, &samples);
        let headers_before = self.rx_a.header_only_decodes();
        let (decoded, _, late) = Self::receive(&mut self.rx_a, &capture, frame, &self.sent_ba);
        let header_only = self.rx_a.header_only_decodes() > headers_before;
        self.late_decodes += late;
        self.sent_ba.insert(frame.to_vec());
        ReverseOutcome {
            airtime_s: samples.len() as f64 / f64::from(SAMPLE_RATE),
            decoded,
            header_only,
        }
    }

    fn late_decodes(&self) -> u32 {
        self.late_decodes
    }
}

/// One transfer of the matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferResult {
    /// Channel.
    pub channel: SessionChannel,
    /// Arm.
    pub arm: SessionArm,
    /// Seed.
    pub seed: u64,
    /// The simulated transfer.
    pub run: SessionRun,
    /// The link's late decodes (should be 0).
    pub late_decodes: u32,
}

/// Run every (channel, arm, seed) transfer over `threads` scoped workers.
/// Results come back sorted by (channel, arm, seed) in the order of the
/// inputs, so the output does not depend on scheduling.
pub fn run_matrix<L: SegmentLink>(
    channels: &[SessionChannel],
    arms: &[SessionArm],
    seeds: &[u64],
    cfg: &SessionSimConfig,
    threads: usize,
    make_link: impl Fn(SessionChannel, u64) -> L + Sync,
) -> Vec<TransferResult> {
    // Job `i` is (channel, arm, seed) in row-major order, so the result
    // slots come back sorted by (channel, arm, seed). Built by index rather
    // than nested pushes and sorted by slot rather than by `sort`: LLVM 22's
    // scalar evolution overflows rustc's stack on the nested-loop form under
    // the release profile's fat LTO.
    let per_channel = arms.len() * seeds.len();
    let total = channels.len() * per_channel;
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<TransferResult>>> = Mutex::new(vec![None; total]);
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    break;
                }
                let channel = channels[i / per_channel];
                let arm = arms[(i % per_channel) / seeds.len()];
                let seed = seeds[i % seeds.len()];
                let payload = transfer_payload(seed, cfg.transfer_bytes);
                let mut link = make_link(channel, seed);
                let run = run_session(arm, &payload, cfg, &mut link);
                let result = TransferResult {
                    channel,
                    arm,
                    seed,
                    run,
                    late_decodes: link.late_decodes(),
                };
                slots.lock().expect("no worker panics holding the lock")[i] = Some(result);
            });
        }
    });
    let slots = slots.into_inner().expect("workers finished");
    let mut out = Vec::with_capacity(total);
    for slot in slots {
        out.push(slot.expect("every job ran"));
    }
    out
}

/// One arm's totals over its seeds on one channel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArmTotals {
    /// Bytes B received, summed over seeds.
    pub delivered_bytes: u64,
    /// Session seconds, summed over seeds.
    pub elapsed_s: f64,
    /// Runs in which B held every byte before the cap.
    pub completed: u32,
    /// Runs the fade hold failed.
    pub failed: u32,
    /// Fade-hold entries, summed over seeds.
    pub fade_hold_entries: u32,
    /// Runs.
    pub runs: u32,
    /// Data key-ups by A, retransmissions included.
    pub data_keyups: u64,
    /// Retransmissions by A.
    pub retransmissions: u64,
    /// Keepalives by B.
    pub keepalives: u64,
    /// ACKs A missed.
    pub acks_lost: u64,
    /// Key-ups that waited for the other station.
    pub deferred_keyups: u64,
    /// Late decodes on the link.
    pub late_decodes: u64,
}

impl ArmTotals {
    /// Pooled goodput: bytes received over seconds elapsed, summed over seeds.
    pub fn goodput_bps(&self) -> f64 {
        if self.elapsed_s > 0.0 {
            self.delivered_bytes as f64 / self.elapsed_s
        } else {
            0.0
        }
    }

    fn add(&mut self, r: &TransferResult) {
        self.delivered_bytes += r.run.delivered_bytes as u64;
        self.elapsed_s += r.run.elapsed_s;
        self.completed += u32::from(r.run.completed);
        self.failed += u32::from(r.run.failed);
        self.fade_hold_entries += r.run.fade_hold_entries;
        self.runs += 1;
        self.data_keyups += r.run.keyups.len() as u64;
        self.retransmissions += u64::from(r.run.retransmissions);
        self.keepalives += u64::from(r.run.keepalives);
        self.acks_lost += u64::from(r.run.acks_lost);
        self.deferred_keyups += u64::from(r.run.deferred_keyups);
        self.late_decodes += u64::from(r.late_decodes);
    }
}

/// Every arm's totals on one channel.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelSummary {
    /// Channel.
    pub channel: SessionChannel,
    /// Arms in run order, with their totals.
    pub arms: Vec<(SessionArm, ArmTotals)>,
}

impl ChannelSummary {
    fn arm(&self, arm: SessionArm) -> Option<&ArmTotals> {
        self.arms.iter().find(|(a, _)| *a == arm).map(|(_, t)| t)
    }

    fn adaptive(&self) -> Option<&ArmTotals> {
        self.arms
            .iter()
            .find(|(a, _)| matches!(a, SessionArm::Adaptive { .. }))
            .map(|(_, t)| t)
    }

    /// The fixed arm with the highest pooled goodput (first on a tie).
    fn best_fixed(&self) -> Option<(u8, &ArmTotals)> {
        let mut best: Option<(u8, &ArmTotals)> = None;
        for (arm, totals) in &self.arms {
            if let SessionArm::Fixed(level) = arm {
                if best.is_none_or(|(_, b)| totals.goodput_bps() > b.goodput_bps()) {
                    best = Some((*level, totals));
                }
            }
        }
        best
    }
}

/// Totals per channel and arm, in the order the results first name them.
pub fn summarize(results: &[TransferResult]) -> Vec<ChannelSummary> {
    let mut out: Vec<ChannelSummary> = Vec::new();
    for r in results {
        let pos = match out.iter().position(|s| s.channel == r.channel) {
            Some(p) => p,
            None => {
                out.push(ChannelSummary {
                    channel: r.channel,
                    arms: Vec::new(),
                });
                out.len() - 1
            }
        };
        let summary = &mut out[pos];
        let arm_pos = match summary.arms.iter().position(|(a, _)| *a == r.arm) {
            Some(p) => p,
            None => {
                summary.arms.push((r.arm, ArmTotals::default()));
                summary.arms.len() - 1
            }
        };
        summary.arms[arm_pos].1.add(r);
    }
    out
}

/// Decision D8's result.
#[derive(Debug, Clone, PartialEq)]
pub struct D8Outcome {
    /// Every clause held.
    pub pass: bool,
    /// One line per clause, goodput clauses first.
    pub lines: Vec<String>,
    /// Watterson channels where adaptive and fixed level 2 both delivered 0
    /// bytes, which pass the goodput clause vacuously.
    pub vacuous: Vec<SessionChannel>,
}

const D8_REFERENCE: SessionArm = SessionArm::Fixed(2);

/// Decision D8 of the COP-305 plan, applied literally: PASS when pooled
/// adaptive goodput is at least pooled fixed-level-2 goodput on every
/// Watterson channel, and adaptive completes at least as many transfers as
/// fixed level 2 on every channel. Best fixed does not gate.
pub fn decision_d8(summaries: &[ChannelSummary]) -> D8Outcome {
    let mut pass = true;
    let mut goodput_lines = Vec::new();
    let mut complete_lines = Vec::new();
    let mut vacuous = Vec::new();
    for s in summaries {
        let label = s.channel.label();
        let (Some(a), Some(l2)) = (s.adaptive(), s.arm(D8_REFERENCE)) else {
            pass = false;
            complete_lines.push(format!(
                "D8 missing  {label}: the adaptive or fixed L2 arm did not run -> FAIL"
            ));
            continue;
        };
        if s.channel.is_watterson() {
            let (ga, g2) = (a.goodput_bps(), l2.goodput_bps());
            let line = if a.delivered_bytes == 0 && l2.delivered_bytes == 0 {
                vacuous.push(s.channel);
                format!(
                    "D8 goodput  {label}: adaptive {ga:.1} B/s, fixed L2 {g2:.1} B/s -> ok (vacuous: both delivered 0 bytes)"
                )
            } else if ga >= g2 {
                format!("D8 goodput  {label}: adaptive {ga:.1} B/s, fixed L2 {g2:.1} B/s -> ok")
            } else {
                pass = false;
                format!("D8 goodput  {label}: adaptive {ga:.1} B/s, fixed L2 {g2:.1} B/s -> FAIL")
            };
            goodput_lines.push(line);
        }
        let ok = a.completed >= l2.completed;
        pass &= ok;
        complete_lines.push(format!(
            "D8 complete {label}: adaptive {}/{}, fixed L2 {}/{} -> {}",
            a.completed,
            a.runs,
            l2.completed,
            l2.runs,
            if ok { "ok" } else { "FAIL" }
        ));
    }
    goodput_lines.extend(complete_lines);
    D8Outcome {
        pass,
        lines: goodput_lines,
        vacuous,
    }
}

/// The verdict line `format_report` ends with.
pub fn d8_verdict_line(d8: &D8Outcome, decisional: bool) -> String {
    let verdict = if d8.pass {
        "D8 verdict: PASS -> [session] adaptive_speed_level default true"
    } else {
        "D8 verdict: FAIL -> [session] adaptive_speed_level default false"
    };
    if decisional {
        verdict.to_string()
    } else {
        format!("screening only, not decisional: {verdict}")
    }
}

fn ratio(num: f64, den: f64) -> String {
    if den > 0.0 {
        format!("{:.3}", num / den)
    } else {
        "n/a".to_string()
    }
}

/// The report: one plain-text block per channel, the goodput, completions
/// and fade-hold matrices in Markdown, then Decision D8's lines and verdict.
pub fn format_report(summaries: &[ChannelSummary], d8: &D8Outcome, decisional: bool) -> String {
    let mut out = String::new();
    if !decisional {
        let _ = writeln!(out, "screening only, not decisional");
        let _ = writeln!(out);
    }
    for s in summaries {
        let _ = writeln!(out, "== {} ==", s.channel.label());
        let _ = writeln!(
            out,
            "{:<9} {:>9} {:>10} {:>9} {:>9} {:>6} {:>5} {:>7} {:>7} {:>6} {:>6} {:>5}",
            "arm",
            "bytes",
            "elapsed_s",
            "B/s",
            "completed",
            "failed",
            "fade",
            "keyups",
            "retx",
            "kalive",
            "acklost",
            "late"
        );
        for (arm, t) in &s.arms {
            let completed = format!("{}/{}", t.completed, t.runs);
            let _ = writeln!(
                out,
                "{:<9} {:>9} {:>10.2} {:>9.1} {:>9} {:>6} {:>5} {:>7} {:>7} {:>6} {:>6} {:>5}",
                arm.label(),
                t.delivered_bytes,
                t.elapsed_s,
                t.goodput_bps(),
                completed,
                t.failed,
                t.fade_hold_entries,
                t.data_keyups,
                t.retransmissions,
                t.keepalives,
                t.acks_lost,
                t.late_decodes
            );
        }
        let _ = writeln!(out);
    }
    let arm_order: Vec<SessionArm> = summaries
        .first()
        .map(|s| s.arms.iter().map(|(a, _)| *a).collect())
        .unwrap_or_default();
    let header: Vec<String> = arm_order.iter().map(|a| a.label()).collect();
    let align = |n: usize| vec!["---:"; n].join("|");

    let _ = writeln!(out, "Pooled goodput (B/s):");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Channel | {} | Best fixed | Adaptive / best | Adaptive / L2 |",
        header.join(" | ")
    );
    let _ = writeln!(out, "|---|{}|---|---:|---:|", align(header.len()));
    for s in summaries {
        let cells: Vec<String> = arm_order
            .iter()
            .map(|&a| {
                s.arm(a)
                    .map_or("-".to_string(), |t| format!("{:.1}", t.goodput_bps()))
            })
            .collect();
        let adaptive = s.adaptive().map_or(0.0, ArmTotals::goodput_bps);
        let (best_label, best_bps) = s.best_fixed().map_or(("-".to_string(), 0.0), |(l, t)| {
            (format!("L{l}"), t.goodput_bps())
        });
        let l2 = s.arm(D8_REFERENCE).map_or(0.0, ArmTotals::goodput_bps);
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            s.channel.label(),
            cells.join(" | "),
            best_label,
            ratio(adaptive, best_bps),
            ratio(adaptive, l2)
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "Completed transfers:");
    let _ = writeln!(out);
    let _ = writeln!(out, "| Channel | {} |", header.join(" | "));
    let _ = writeln!(out, "|---|{}|", align(header.len()));
    for s in summaries {
        let cells: Vec<String> = arm_order
            .iter()
            .map(|&a| {
                s.arm(a)
                    .map_or("-".to_string(), |t| format!("{}/{}", t.completed, t.runs))
            })
            .collect();
        let _ = writeln!(out, "| {} | {} |", s.channel.label(), cells.join(" | "));
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "Fade-hold entries:");
    let _ = writeln!(out);
    let _ = writeln!(out, "| Channel | {} |", header.join(" | "));
    let _ = writeln!(out, "|---|{}|", align(header.len()));
    for s in summaries {
        let cells: Vec<String> = arm_order
            .iter()
            .map(|&a| {
                s.arm(a)
                    .map_or("-".to_string(), |t| t.fade_hold_entries.to_string())
            })
            .collect();
        let _ = writeln!(out, "| {} | {} |", s.channel.label(), cells.join(" | "));
    }
    let _ = writeln!(out);

    for line in &d8.lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "{}", d8_verdict_line(d8, decisional));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use coppa_protocol::modem::airtime::multi_frame_airtime_s;

    /// A test link. Data decodes when its level is at most the threshold in
    /// force at the frame's start; reverse frames decode by a flag.
    struct FakeLink {
        thresholds: Vec<(f64, u8)>,
        drop_every: Option<usize>,
        drop_first: bool,
        recommend: Option<fn(u8) -> u8>,
        recommend_threshold: bool,
        reverse_decodes: bool,
        data_keyups: usize,
        profile: CoppaProfile,
        last_data: f64,
        last_reverse: f64,
    }

    impl FakeLink {
        fn new(threshold: u8, recommend: Option<fn(u8) -> u8>) -> Self {
            Self {
                thresholds: vec![(0.0, threshold)],
                drop_every: None,
                drop_first: false,
                recommend,
                recommend_threshold: false,
                reverse_decodes: true,
                data_keyups: 0,
                profile: CoppaProfile::hf_standard(),
                last_data: f64::NEG_INFINITY,
                last_reverse: f64::NEG_INFINITY,
            }
        }

        fn threshold_at(&self, t: f64) -> u8 {
            self.thresholds
                .iter()
                .rev()
                .find(|(from, _)| t >= *from)
                .map_or(0, |(_, l)| *l)
        }
    }

    impl SegmentLink for FakeLink {
        fn data(&mut self, start_s: f64, level: u8, codewords: u8, _frame: &[u8]) -> DataOutcome {
            assert!(start_s > self.last_data, "data calls must increase in time");
            self.last_data = start_s;
            self.data_keyups += 1;
            let dropped = self.drop_every.is_some_and(|n| self.data_keyups % n == 0)
                || (self.drop_first && self.data_keyups == 1);
            let threshold = self.threshold_at(start_s);
            DataOutcome {
                airtime_s: multi_frame_airtime_s(level, codewords, &self.profile).unwrap(),
                decoded: !dropped && level <= threshold,
                recommended: if self.recommend_threshold {
                    Some(threshold)
                } else {
                    self.recommend.map(|f| f(level))
                },
            }
        }

        fn reverse(&mut self, start_s: f64, level: u8, _frame: &[u8]) -> ReverseOutcome {
            assert!(
                start_s > self.last_reverse,
                "reverse calls must increase in time"
            );
            self.last_reverse = start_s;
            ReverseOutcome {
                airtime_s: multi_frame_airtime_s(level, 1, &self.profile).unwrap(),
                decoded: self.reverse_decodes,
                header_only: false,
            }
        }
    }

    fn cfg_bytes(n: usize) -> SessionSimConfig {
        SessionSimConfig {
            transfer_bytes: n,
            ..SessionSimConfig::default()
        }
    }

    fn run(arm: SessionArm, cfg: &SessionSimConfig, link: &mut FakeLink) -> SessionRun {
        let payload = transfer_payload(1, cfg.transfer_bytes);
        run_session(arm, &payload, cfg, link)
    }

    fn within(actual: f64, expected: f64, pct: f64) -> bool {
        ((actual - expected) / expected).abs() <= pct / 100.0
    }

    fn levels(run: &SessionRun) -> Vec<u8> {
        run.keyups.iter().map(|k| k.level).collect()
    }

    #[test]
    fn cop305_sim_matches_the_paired_daemon_on_a_clean_channel() {
        let cfg = SessionSimConfig::default();
        let rec: fn(u8) -> u8 = |l| if l <= 4 { 8 } else { 7 };

        let fixed = run(SessionArm::Fixed(2), &cfg, &mut FakeLink::new(8, Some(rec)));
        let adaptive = run(
            SessionArm::Adaptive { start: 2 },
            &cfg,
            &mut FakeLink::new(8, Some(rec)),
        );
        println!(
            "COP-368 simulator, clean link, 20,000 bytes: fixed level 2 {:.2} s ({} key-ups), \
             adaptive {:.2} s ({} key-ups, levels {:?}); paired daemon 258.48 s and 88.16 s",
            fixed.elapsed_s,
            fixed.keyups.len(),
            adaptive.elapsed_s,
            adaptive.keyups.len(),
            levels(&adaptive)
        );

        assert!(fixed.completed && adaptive.completed);
        assert_eq!(fixed.keyups.len(), 22);
        assert!(fixed.keyups.iter().all(|k| k.level == 2));
        assert!(
            within(fixed.elapsed_s, 258.48, 0.5),
            "fixed {}",
            fixed.elapsed_s
        );
        assert_eq!(
            levels(&adaptive),
            vec![2, 3, 4, 5, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7]
        );
        assert_eq!(adaptive.keyups.last().unwrap().codewords, 4);
        assert!(
            within(adaptive.elapsed_s, 88.16, 0.5),
            "adaptive {}",
            adaptive.elapsed_s
        );
        for r in [&fixed, &adaptive] {
            assert_eq!(r.retransmissions, 0);
            assert_eq!(r.keepalives, 0);
            assert_eq!(r.fade_hold_entries, 0);
            assert_eq!(r.deferred_keyups, 0);
            assert_eq!(r.delivered_bytes, 20_000);
        }
    }

    #[test]
    fn cop305_sim_adaptive_climbs_to_the_threshold() {
        let cfg = SessionSimConfig::default();
        let mut link = FakeLink::new(6, Some(|_| 6));
        let r = run(SessionArm::Adaptive { start: 2 }, &cfg, &mut link);
        let lv = levels(&r);
        assert!(lv.windows(2).all(|w| w[0] <= w[1]), "{lv:?}");
        assert_eq!(lv[4], 6, "{lv:?}");
        assert!(lv.iter().all(|&l| l <= 6));
        assert_eq!(r.retransmissions, 0);
        assert!(r.completed);
    }

    #[test]
    fn cop305_sim_step_down_avoids_fade_hold() {
        let cfg = cfg_bytes(4_000);
        // Threshold 8 before 4.7 s, 4 from then on; the link recommends the
        // threshold in force.
        let link = || {
            let mut l = FakeLink::new(8, None);
            l.thresholds = vec![(0.0, 8), (4.7, 4)];
            l.recommend_threshold = true;
            l
        };
        let adaptive = run(SessionArm::Adaptive { start: 6 }, &cfg, &mut link());
        let first_two: Vec<u8> = adaptive
            .keyups
            .iter()
            .filter(|k| k.seq <= 1)
            .map(|k| k.level)
            .collect();
        assert_eq!(first_two, vec![6, 7, 7, 7, 4], "{:?}", adaptive.keyups);
        assert!((adaptive.keyups[1].t_s - 4.985).abs() < 1e-3);
        assert_eq!(adaptive.fade_hold_entries, 0);
        assert!(adaptive.completed);

        let fixed = run(SessionArm::Fixed(6), &cfg, &mut link());
        assert!(fixed.fade_hold_entries >= 1, "{fixed:?}");
        // A segment's seventh and later transmissions go out in fade hold,
        // all at level 2 (`fittest` of a 936-byte frame at 8 codewords).
        let mut per_seq: std::collections::HashMap<u8, u32> = std::collections::HashMap::new();
        for k in &fixed.keyups {
            let n = per_seq.entry(k.seq).or_default();
            *n += 1;
            if *n > 6 {
                assert_eq!(k.level, 2, "{k:?}");
            } else {
                assert_eq!(k.level, 6, "{k:?}");
            }
        }
        assert!(fixed
            .keyups
            .iter()
            .any(|k| k.retransmission && k.level == 2));
    }

    #[test]
    fn cop305_sim_fixed_arm_never_changes_level() {
        let cfg = SessionSimConfig::default();
        let mut link = FakeLink::new(8, Some(|_| 8));
        link.drop_every = Some(3);
        let r = run(SessionArm::Fixed(4), &cfg, &mut link);
        assert!(r.keyups.iter().all(|k| k.level == 4));
        assert!(r.retransmissions >= 1);
        assert_eq!(r.fade_hold_entries, 0);
        assert!(r.completed);
    }

    #[test]
    fn cop305_sim_legacy_link_keeps_the_start_level() {
        let cfg = SessionSimConfig::default();
        let link = || {
            let mut l = FakeLink::new(8, None);
            l.drop_every = Some(3);
            l
        };
        let adaptive = run(SessionArm::Adaptive { start: 2 }, &cfg, &mut link());
        let fixed = run(SessionArm::Fixed(2), &cfg, &mut link());
        assert_eq!(adaptive, fixed);
        assert!(adaptive.retransmissions >= 1);
    }

    #[test]
    fn cop305_sim_time_accounting() {
        let cfg = cfg_bytes(1_000);
        let profile = CoppaProfile::hf_standard();
        let cw8 = multi_frame_airtime_s(2, 8, &profile).unwrap();
        let cw1 = multi_frame_airtime_s(2, 1, &profile).unwrap();
        let gap = cfg.switch_gap_s;

        let clean = run(
            SessionArm::Fixed(2),
            &cfg,
            &mut FakeLink::new(8, Some(|_| 8)),
        );
        assert_eq!(clean.keyups.len(), 2);
        assert_eq!(clean.keyups[0].codewords, 8);
        assert_eq!(clean.keyups[1].codewords, 1);
        let expected = cw8 + gap + cw1 + gap + cw1;
        assert!((expected - 13.3063).abs() < 1e-3);
        assert!(
            (clean.elapsed_s - expected).abs() < 1e-3,
            "{}",
            clean.elapsed_s
        );

        let mut lossy = FakeLink::new(8, Some(|_| 8));
        lossy.drop_first = true;
        let r = run(SessionArm::Fixed(2), &cfg, &mut lossy);
        let floor = cw8 + 2.0 * cfg.arq_turnaround_s + cw1 + 1.0;
        assert!((floor - 13.3413).abs() < 1e-3);
        let retx = (floor / 0.5).ceil() * 0.5;
        assert_eq!(r.keyups[1].t_s, retx);
        assert!((retx - 13.5).abs() < 1e-9);
        assert!(r.keyups[1].retransmission);
        let expected = retx + cw8 + gap + cw1 + gap + cw1;
        assert!((r.elapsed_s - expected).abs() < 1e-3, "{}", r.elapsed_s);
        assert!((r.elapsed_s - 26.8063).abs() < 1e-3);
    }

    #[test]
    fn cop305_sim_fade_hold_fails_without_evidence() {
        let cfg = SessionSimConfig::default();
        let mut link = FakeLink::new(0, Some(|_| 8));
        link.reverse_decodes = false;
        let r = run(SessionArm::Fixed(2), &cfg, &mut link);
        assert_eq!(r.fade_hold_entries, 1);
        // The sixth transmission of segment 0 enters fade hold, at level 2.
        let entry = &r.keyups[5];
        assert_eq!(entry.seq, 0);
        assert!(r.keyups.iter().skip(6).all(|k| k.level == 2));
        assert!(r.failed && !r.completed);
        assert_eq!(r.delivered_bytes, 0);
        // The first poll tick at or after entry + 180 s that A is not keyed
        // through (the poll does not run during a key-up).
        let air = multi_frame_airtime_s(2, 8, &CoppaProfile::hf_standard()).unwrap();
        let mut expected = ((entry.t_s + 180.0) / 0.5).ceil() * 0.5;
        while r
            .keyups
            .iter()
            .any(|k| k.t_s < expected && expected < k.t_s + air)
        {
            expected += 0.5;
        }
        assert!(
            (r.elapsed_s - expected).abs() < 1e-9,
            "{} vs {expected}",
            r.elapsed_s
        );
    }

    #[test]
    fn cop305_sim_keepalives_hold_a_one_way_link() {
        let cfg = SessionSimConfig {
            cap_s: 900.0,
            ..SessionSimConfig::default()
        };
        let mut link = FakeLink::new(0, Some(|_| 8));
        link.reverse_decodes = true;
        let r = run(SessionArm::Fixed(2), &cfg, &mut link);
        assert!(!r.failed && !r.completed);
        assert_eq!(r.elapsed_s, 900.0);
        assert_eq!(r.fade_hold_entries, 1);
        assert!(r.keepalives >= 20, "{}", r.keepalives);
    }

    fn totals(delivered: u64, elapsed: f64, completed: u32) -> ArmTotals {
        ArmTotals {
            delivered_bytes: delivered,
            elapsed_s: elapsed,
            completed,
            runs: 10,
            ..ArmTotals::default()
        }
    }

    fn summary(channel: SessionChannel, adaptive: ArmTotals, l2: ArmTotals) -> ChannelSummary {
        ChannelSummary {
            channel,
            arms: vec![
                (SessionArm::Adaptive { start: 2 }, adaptive),
                (SessionArm::Fixed(2), l2),
                // A much better fixed level, which must not gate.
                (SessionArm::Fixed(8), totals(200_000, 100.0, 10)),
            ],
        }
    }

    fn all_equal() -> Vec<ChannelSummary> {
        SessionChannel::ALL
            .iter()
            .map(|&c| summary(c, totals(100_000, 1_000.0, 5), totals(100_000, 1_000.0, 5)))
            .collect()
    }

    #[test]
    fn cop368_d8_passes_when_adaptive_matches_level_2() {
        let d8 = decision_d8(&all_equal());
        assert!(d8.pass, "{:?}", d8.lines);
        assert!(d8.vacuous.is_empty());
        assert_eq!(d8.lines.len(), 3 + 7);
        assert!(d8.lines.iter().all(|l| l.ends_with("ok")));
    }

    #[test]
    fn cop368_d8_fails_on_watterson_goodput() {
        let mut s = all_equal();
        s[5] = summary(
            SessionChannel::Moderate24,
            totals(50_000, 1_000.0, 5),
            totals(100_000, 1_000.0, 5),
        );
        let d8 = decision_d8(&s);
        assert!(!d8.pass);
        let failing: Vec<&String> = d8.lines.iter().filter(|l| l.contains("FAIL")).collect();
        assert_eq!(failing.len(), 1);
        assert!(failing[0].contains("goodput") && failing[0].contains("Watterson Moderate"));
        // AWGN goodput does not gate.
        let mut s = all_equal();
        s[0] = summary(
            SessionChannel::Awgn30,
            totals(50_000, 1_000.0, 5),
            totals(100_000, 1_000.0, 5),
        );
        assert!(decision_d8(&s).pass);
    }

    #[test]
    fn cop368_d8_fails_on_fewer_completions() {
        let mut s = all_equal();
        s[2] = summary(
            SessionChannel::Awgn15,
            totals(100_000, 1_000.0, 4),
            totals(100_000, 1_000.0, 5),
        );
        let d8 = decision_d8(&s);
        assert!(!d8.pass);
        let failing: Vec<&String> = d8.lines.iter().filter(|l| l.contains("FAIL")).collect();
        assert_eq!(failing.len(), 1);
        assert!(failing[0].contains("complete") && failing[0].contains("AWGN 15 dB"));
    }

    #[test]
    fn cop368_d8_marks_a_tie_at_zero_as_vacuous() {
        let mut s = all_equal();
        s[6] = summary(
            SessionChannel::Poor24,
            totals(0, 1_800.0, 0),
            totals(0, 1_800.0, 0),
        );
        let d8 = decision_d8(&s);
        assert!(d8.pass, "{:?}", d8.lines);
        assert_eq!(d8.vacuous, vec![SessionChannel::Poor24]);
        assert!(d8
            .lines
            .iter()
            .any(|l| l.contains("Watterson Poor") && l.contains("vacuous")));
    }

    #[test]
    fn cop368_cable_link_delivers_a_clean_exchange() {
        let mut link = CableLink::new(SessionChannel::Awgn30, 0x3068_0001);
        let frame = data_frame(0, &transfer_payload(7, 60));
        let d = link.data(0.0, 2, 1, &frame);
        assert!(d.decoded);
        let rec = d
            .recommended
            .expect("a decoded frame carries a recommendation");
        assert!((1..=9).contains(&rec));
        let encoded = link
            .tx
            .encode_bytes_with_level_and_codewords(&frame, 2, 1)
            .unwrap();
        assert_eq!(d.airtime_s, encoded.len() as f64 / 48_000.0);

        let ack = ack_frame(1, Some(rec));
        let r = link.reverse(2.0, 2, &ack);
        assert!(r.decoded);
        let encoded = link
            .tx
            .encode_bytes_with_level_and_codewords(&ack, 2, 1)
            .unwrap();
        assert_eq!(r.airtime_s, encoded.len() as f64 / 48_000.0);
        assert_eq!(link.late_decodes(), 0);
    }

    #[test]
    fn cop368_cable_channel_depends_only_on_session_time() {
        for channel in [SessionChannel::Awgn20, SessionChannel::Good24] {
            let (mut one, _) = CableLink::channels(channel, 0x3068_0002);
            let (mut four, _) = CableLink::channels(channel, 0x3068_0002);
            advance_channel_to(&mut one, seconds_to_samples(3.0));
            for s in [0.75, 1.5, 2.25, 3.0] {
                advance_channel_to(&mut four, seconds_to_samples(s));
            }
            let silence = vec![0.0f32; seconds_to_samples(0.5) as usize];
            let a = one.process(&silence);
            let b = four.process(&silence);
            assert_eq!(a.len(), b.len());
            assert!(
                a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()),
                "{channel:?}"
            );
        }
    }

    #[test]
    fn cop368_acceptance_set_is_the_tickets() {
        let expected: Vec<u64> = (0x3050_0000..=0x3050_0009).collect();
        assert_eq!(ACCEPTANCE_SEEDS.to_vec(), expected);
        let labels: Vec<&str> = SessionChannel::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            vec![
                "AWGN 30 dB",
                "AWGN 20 dB",
                "AWGN 15 dB",
                "AWGN 30 to 15 dB at 60 s",
                "Watterson Good 24 dB",
                "Watterson Moderate 24 dB",
                "Watterson Poor 24 dB",
            ]
        );
        let watterson: Vec<bool> = SessionChannel::ALL
            .iter()
            .map(|c| c.is_watterson())
            .collect();
        assert_eq!(
            watterson,
            vec![false, false, false, false, true, true, true]
        );
        // The step sits at session time 60 s once the pre-roll is applied.
        let step = SessionChannel::AwgnStep30To15At60.snr(PRE_ROLL_S);
        assert_eq!(step.at(60.0 + PRE_ROLL_S - 0.01), 30.0);
        assert_eq!(step.at(60.01 + PRE_ROLL_S), 15.0);
        let mut expected_arms = vec![SessionArm::Adaptive { start: 2 }];
        expected_arms.extend((1..=8).map(SessionArm::Fixed));
        assert_eq!(arms(), expected_arms);
        let cfg = SessionSimConfig::default();
        assert_eq!(cfg.transfer_bytes, 20_000);
        assert_eq!(cfg.cap_s, 1_800.0);
        assert!((cfg.switch_gap_s - 0.55).abs() < 1e-12);
        assert!((cfg.arq_turnaround_s - 0.75).abs() < 1e-12);
        assert_eq!(cfg.max_codewords, 8);
        assert_eq!(cfg.reverse_level, 2);
    }

    fn fake_for(channel: SessionChannel, seed: u64) -> FakeLink {
        let mut l = FakeLink::new(
            if channel == SessionChannel::Awgn30 {
                8
            } else {
                5
            },
            Some(|l| l + 1),
        );
        l.drop_every = Some(3 + (seed as usize % 3));
        l
    }

    #[test]
    fn cop368_runner_results_do_not_depend_on_thread_count() {
        let channels = [SessionChannel::Awgn30, SessionChannel::Good24];
        let arms = [
            SessionArm::Adaptive { start: 2 },
            SessionArm::Fixed(2),
            SessionArm::Fixed(6),
        ];
        let seeds = [11, 12];
        let cfg = cfg_bytes(6_000);
        let one = run_matrix(&channels, &arms, &seeds, &cfg, 1, fake_for);
        let four = run_matrix(&channels, &arms, &seeds, &cfg, 4, fake_for);
        assert_eq!(one.len(), 12);
        assert_eq!(one, four);
        assert_eq!(one[0].channel, SessionChannel::Awgn30);
        assert_eq!(one[0].arm, arms[0]);
        assert_eq!(one[11].seed, 12);
    }

    #[test]
    fn cop368_report_lists_every_channel_and_arm() {
        let cfg = cfg_bytes(2_000);
        let results = run_matrix(&SessionChannel::ALL, &arms(), &[1], &cfg, 4, fake_for);
        let summaries = summarize(&results);
        assert_eq!(summaries.len(), 7);
        let d8 = decision_d8(&summaries);
        let report = format_report(&summaries, &d8, true);
        for c in SessionChannel::ALL {
            assert!(report.contains(c.label()), "{}", c.label());
        }
        for a in arms() {
            assert!(report.contains(&format!("| {} ", a.label())));
        }
        assert!(report.contains("Pooled goodput (B/s):"));
        assert!(report.contains("Completed transfers:"));
        assert!(report.contains("Fade-hold entries:"));
        assert!(report.contains("D8 verdict: "));
        assert!(!report.contains("screening only"));
        let screening = format_report(&summaries, &d8, false);
        assert!(screening.contains("screening only, not decisional: D8 verdict:"));
    }
}
