//! COP-283: the in-process workloads `coppa-bench efficiency` measures.
//!
//! Every workload builds its input outside the measured window, drives the
//! public library entry point the daemon and the FFI use, and checks the
//! result after the window closes: a decode must return the transmitted
//! payload on its first LDPC pass, a receiver fed idle noise must deliver
//! nothing, and an AFSK stream must deliver each of its eight known frames.
//! A wrong count fails the workload with an error naming it.
//!
//! Timing rules (the benchmark log records them with the output):
//!
//! - Per-frame operations and engine construction run one warm call, then
//!   [`FRAME_REPS`] measured repetitions. The fastest CPU sample (fastest
//!   wall sample without a CPU clock) is reported with its own counters; the
//!   allocation gate uses the largest event count of all repetitions.
//! - Steady-state receivers are warmed with [`WARM_S`] seconds of fixture
//!   audio and then measured over a fixed [`WINDOW_S`]-second window, pushed
//!   in [`BLOCK`]-sample blocks at 48 kHz (the daemon's block size).
//! - Idle audio is seeded Gaussian noise at -26 dBFS RMS.

use coppa_codec::afsk;
use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_ml::BusyGate;
use coppa_protocol::modem::speed_levels::max_payload_for_level;
use coppa_protocol::modem::{CoppaTransceiver, FloorStream, StreamingReceiver};
use coppa_protocol::AIR_PROTOCOL_VERSION;
use std::time::Instant;

use super::alloc::{AllocStats, Scope};
use super::measure::{thread_cpu_ns, HostContext};

/// Sample rate of every workload's audio.
pub const RATE: usize = 48_000;
/// Samples per streaming push (20 ms at 48 kHz, as the daemon feeds).
pub const BLOCK: usize = 960;
/// Measured repetitions of a per-frame operation, after one warm call.
pub const FRAME_REPS: usize = 15;
/// Seconds of fixture audio pushed before a steady-state window.
pub const WARM_S: usize = 10;
/// Seconds in a steady-state window.
pub const WINDOW_S: usize = 10;
/// RMS level of idle noise, in dBFS.
pub const IDLE_DBFS: f32 = -26.0;
/// Seed of every idle noise fixture.
pub const NOISE_SEED: u64 = 0x0C0F_F283;
/// Seed of the level 6 eight-codeword decode fixture's AWGN (20 dB).
pub const L6_AWGN_SEED: u64 = 99;

/// One measured window.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    /// Thread CPU time, or `None` without a thread CPU clock.
    pub cpu_ns: Option<u64>,
    /// Monotonic wall time.
    pub wall_ns: u64,
    /// Allocator counters for the window.
    pub alloc: AllocStats,
    /// Host context sampled just before the window.
    pub start: HostContext,
    /// Host context sampled just after the window.
    pub end: HostContext,
}

/// One workload's result.
#[derive(Debug, Clone)]
pub struct Measurement {
    /// Workload ID.
    pub id: &'static str,
    /// Audio processed or produced per window, in seconds; `None` for construction.
    pub audio_s: Option<f64>,
    /// Frames encoded or decoded per window; 0 for idle windows.
    pub frames: u64,
    /// `(delivered, expected)` frames for a receiver; `None` for other rows.
    pub decoded: Option<(u64, u64)>,
    /// The reported sample: the fastest CPU (or wall) sample.
    pub best: Sample,
    /// Largest allocation event count over all measured windows (the gate's input).
    pub max_events: u64,
    /// Measured windows.
    pub reps: usize,
}

/// What a workload's check found in one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    audio_samples: usize,
    frames: u64,
    decoded: Option<(u64, u64)>,
}

/// Run `f` in one measured window: host context outside, then the allocator
/// scope, then the clocks, innermost.
fn timed<T>(f: impl FnOnce() -> T) -> (T, Sample) {
    let start = HostContext::sample();
    let scope = Scope::begin().expect("efficiency windows do not nest");
    let cpu0 = thread_cpu_ns();
    let wall0 = Instant::now();
    let out = f();
    let wall_ns = u64::try_from(wall0.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let cpu1 = thread_cpu_ns();
    let alloc = scope.finish();
    let end = HostContext::sample();
    let cpu_ns = match (cpu0, cpu1) {
        (Some(a), Some(b)) => Some(b.saturating_sub(a)),
        _ => None,
    };
    (
        out,
        Sample {
            cpu_ns,
            wall_ns,
            alloc,
            start,
            end,
        },
    )
}

/// One warm call of `window`, then `reps` measured calls; every call's check must pass.
fn repeated(
    id: &'static str,
    reps: usize,
    mut window: impl FnMut() -> Result<(Outcome, Sample), String>,
) -> Result<Measurement, String> {
    window()?;
    let mut best: Option<Sample> = None;
    let mut max_events = 0;
    let mut outcome = None;
    for _ in 0..reps.max(1) {
        let (o, s) = window()?;
        max_events = max_events.max(s.alloc.events);
        outcome = Some(o);
        let faster = match (&best, s.cpu_ns) {
            (None, _) => true,
            (Some(b), Some(cpu)) => b.cpu_ns.is_none_or(|bc| cpu < bc),
            (Some(b), None) => b.cpu_ns.is_none() && s.wall_ns < b.wall_ns,
        };
        if faster {
            best = Some(s);
        }
    }
    let o = outcome.expect("at least one window");
    Ok(Measurement {
        id,
        audio_s: Some(o.audio_samples as f64 / RATE as f64),
        frames: o.frames,
        decoded: o.decoded,
        best: best.expect("at least one window"),
        max_events,
        reps: reps.max(1),
    })
}

/// A single steady-state window after a warm-up (the receivers keep growing
/// their rings for several seconds, so a fresh window would count that).
fn steady(
    id: &'static str,
    window: impl FnOnce() -> Result<(Outcome, Sample), String>,
) -> Result<Measurement, String> {
    let (o, s) = window()?;
    Ok(Measurement {
        id,
        audio_s: Some(o.audio_samples as f64 / RATE as f64),
        frames: o.frames,
        decoded: o.decoded,
        max_events: s.alloc.events,
        best: s,
        reps: 1,
    })
}

/// xorshift64* with Box-Muller Gaussian output.
struct Noise {
    state: u64,
}

impl Noise {
    fn next_unit(&mut self) -> f64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let x = self.state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((x >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn gauss(&mut self) -> f64 {
        let (u, v) = (self.next_unit(), self.next_unit());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

/// `seconds` of seeded Gaussian noise at [`IDLE_DBFS`] RMS.
pub fn idle_noise(seconds: usize, seed: u64) -> Vec<f32> {
    let rms = 10f64.powf(f64::from(IDLE_DBFS) / 20.0);
    let mut n = Noise { state: seed | 1 };
    (0..seconds * RATE)
        .map(|_| (n.gauss() * rms) as f32)
        .collect()
}

fn frame_header(
    tx: &CoppaTransceiver,
    level: u8,
    codewords: u8,
    len: usize,
    seq: u8,
) -> CoppaHeader {
    CoppaHeader {
        version: AIR_PROTOCOL_VERSION,
        phy_mode: 0,
        frame_type: CoppaFrameType::Data,
        bandwidth: tx.profile().bandwidth_id,
        fec_type: 0,
        speed_level: level,
        seq_num: seq,
        payload_len: len as u16,
        codewords,
    }
}

/// A transceiver, one frame's header and payload, and its received audio.
struct FrameFixture {
    tx: CoppaTransceiver,
    header: CoppaHeader,
    payload: Vec<u8>,
    clean: Vec<f32>,
    rx: Vec<f32>,
}

/// The maximum payload of `codewords` codewords at `level` on `profile`,
/// received clean or through seeded AWGN at `awgn = (snr_db, seed)` with the
/// clean-reference power rule the waterfall runner uses.
fn frame_fixture(
    id: &str,
    profile: CoppaProfile,
    level: u8,
    codewords: u8,
    awgn: Option<(f32, u64)>,
    seq: u8,
    salt: usize,
) -> Result<FrameFixture, String> {
    let tx = CoppaTransceiver::new(profile, AIR_PROTOCOL_VERSION);
    let len = max_payload_for_level(level)
        .ok_or_else(|| format!("efficiency: {id} has no level {level}"))?
        * usize::from(codewords);
    let header = frame_header(&tx, level, codewords, len, seq);
    let payload: Vec<u8> = (0..len).map(|i| (i * 37 + 11 + salt) as u8).collect();
    let clean = tx
        .transmit(&header, &payload)
        .map_err(|e| format!("efficiency: {id} transmit failed: {e:?}"))?;
    let rx = match awgn {
        None => clean.clone(),
        Some((snr, seed)) => coppa_channel::awgn_ref_seeded(
            &clean,
            snr,
            coppa_channel::mean_power(&clean),
            RATE as f32,
            seed,
        ),
    };
    Ok(FrameFixture {
        tx,
        header,
        payload,
        clean,
        rx,
    })
}

fn encode(
    id: &'static str,
    profile: CoppaProfile,
    level: u8,
    codewords: u8,
    reps: usize,
) -> Result<Measurement, String> {
    let f = frame_fixture(id, profile, level, codewords, None, 0, 0)?;
    let expected = f.clean.len();
    repeated(id, reps, || {
        let (audio, sample) = timed(|| f.tx.transmit(&f.header, &f.payload));
        let audio = audio.map_err(|e| format!("efficiency: {id} transmit failed: {e:?}"))?;
        if audio.len() != expected {
            return Err(format!(
                "efficiency: {id} produced {} samples, expected {expected}",
                audio.len()
            ));
        }
        Ok((
            Outcome {
                audio_samples: audio.len(),
                frames: 1,
                decoded: None,
            },
            sample,
        ))
    })
}

fn decode(
    id: &'static str,
    profile: CoppaProfile,
    level: u8,
    codewords: u8,
    awgn: Option<(f32, u64)>,
    reps: usize,
) -> Result<Measurement, String> {
    let f = frame_fixture(id, profile, level, codewords, awgn, 0, 0)?;
    repeated(id, reps, || {
        // A fresh receive each window: HARQ state is reset outside the window.
        f.tx.harq_evict(f.header.seq_num);
        let turbo_before = f.tx.turbo_attempts();
        let (result, sample) = timed(|| f.tx.receive(&f.rx));
        let delivered = match result {
            Ok((header, got, _)) => {
                let len = usize::from(header.payload_len);
                header.payload_len == f.header.payload_len
                    && header.codewords == f.header.codewords
                    && got.get(..len) == Some(&f.payload[..])
                    && f.tx.turbo_attempts() == turbo_before
            }
            Err(_) => false,
        };
        if !delivered {
            return Err(format!(
                "efficiency: {id} decoded 0/1 frames on the first pass"
            ));
        }
        Ok((
            Outcome {
                audio_samples: f.rx.len(),
                frames: 1,
                decoded: Some((1, 1)),
            },
            sample,
        ))
    })
}

fn push_blocks<T>(audio: &[f32], mut push: impl FnMut(&[f32]) -> T, mut seen: impl FnMut(T)) {
    for block in audio.chunks(BLOCK) {
        seen(push(block));
    }
}

fn stream_idle(id: &'static str, profile: CoppaProfile) -> Result<Measurement, String> {
    let noise = idle_noise(WARM_S + WINDOW_S, NOISE_SEED);
    let (warm, window) = noise.split_at(WARM_S * RATE);
    let mut rx = StreamingReceiver::new(profile, AIR_PROTOCOL_VERSION);
    let mut got = 0u64;
    push_blocks(warm, |b| rx.push_samples(b), |f| got += f.len() as u64);
    steady(id, || {
        let mut delivered = 0u64;
        let ((), sample) = timed(|| {
            push_blocks(
                window,
                |b| rx.push_samples(b),
                |f| delivered += f.len() as u64,
            );
        });
        if got + delivered != 0 {
            return Err(format!(
                "efficiency: {id} decoded {}/0 frames from idle noise",
                got + delivered
            ));
        }
        Ok((
            Outcome {
                audio_samples: window.len(),
                frames: 0,
                decoded: Some((0, 0)),
            },
            sample,
        ))
    })
}

/// `seconds` of audio: 1 s of zeroes, one frame, zeroes to the end.
fn padded(frame: &[f32], seconds: f64) -> Vec<f32> {
    let total = (seconds * RATE as f64).round() as usize;
    let mut audio = vec![0.0f32; RATE];
    audio.extend_from_slice(frame);
    audio.resize(total.max(audio.len()), 0.0);
    audio
}

fn stream_frame(
    id: &'static str,
    profile: CoppaProfile,
    level: u8,
    seconds: f64,
) -> Result<Measurement, String> {
    // Warm with one frame (seq 1), then measure a different one (seq 2), so
    // the window decodes a frame its receiver has not seen.
    let warm = frame_fixture(id, profile.clone(), level, 1, None, 1, 1)?;
    let measured = frame_fixture(id, profile.clone(), level, 1, None, 2, 2)?;
    let warm_audio = padded(&warm.clean, seconds);
    let audio = padded(&measured.clean, seconds);
    let mut rx = StreamingReceiver::new(profile, AIR_PROTOCOL_VERSION);
    let mut warm_frames = Vec::new();
    push_blocks(
        &warm_audio,
        |b| rx.push_samples(b),
        |f| warm_frames.extend(f),
    );
    if warm_frames.len() != 1 {
        return Err(format!(
            "efficiency: {id} warm-up decoded {}/1 frames",
            warm_frames.len()
        ));
    }
    steady(id, || {
        let mut frames = Vec::new();
        let ((), sample) = timed(|| {
            push_blocks(&audio, |b| rx.push_samples(b), |f| frames.extend(f));
        });
        let ok = frames.len() == 1 && {
            let len = measured.payload.len();
            frames[0].header.seq_num == measured.header.seq_num
                && frames[0].payload.get(..len) == Some(&measured.payload[..])
        };
        if !ok {
            return Err(format!(
                "efficiency: {id} decoded {}/1 frames",
                frames.len()
            ));
        }
        Ok((
            Outcome {
                audio_samples: audio.len(),
                frames: 1,
                decoded: Some((1, 1)),
            },
            sample,
        ))
    })
}

fn floor_idle(id: &'static str) -> Result<Measurement, String> {
    let noise = idle_noise(WARM_S + WINDOW_S, NOISE_SEED);
    let (warm, window) = noise.split_at(WARM_S * RATE);
    let mut floor = FloorStream::default();
    let mut got = 0u64;
    push_blocks(warm, |b| floor.push(b), |p| got += p.len() as u64);
    steady(id, || {
        let mut delivered = 0u64;
        let ((), sample) =
            timed(|| push_blocks(window, |b| floor.push(b), |p| delivered += p.len() as u64));
        if got + delivered != 0 {
            return Err(format!(
                "efficiency: {id} decoded {}/0 PDUs from idle noise",
                got + delivered
            ));
        }
        Ok((
            Outcome {
                audio_samples: window.len(),
                frames: 0,
                decoded: Some((0, 0)),
            },
            sample,
        ))
    })
}

fn busy_idle(id: &'static str) -> Result<Measurement, String> {
    let noise = idle_noise(WARM_S + WINDOW_S, NOISE_SEED);
    let (warm, window) = noise.split_at(WARM_S * RATE);
    let mut gate = BusyGate::new(RATE as f32);
    let mut busy_reports = 0u64;
    push_blocks(
        warm,
        |b| gate.observe(b),
        |r| busy_reports += u64::from(r == Some(true)),
    );
    steady(id, || {
        let ((), sample) = timed(|| {
            push_blocks(
                window,
                |b| gate.observe(b),
                |r| busy_reports += u64::from(r == Some(true)),
            );
        });
        // Idle noise must leave the gate observing a clear channel.
        if busy_reports != 0 || gate.current() {
            return Err(format!(
                "efficiency: {id} reported a busy channel on idle noise"
            ));
        }
        Ok((
            Outcome {
                audio_samples: window.len(),
                frames: 0,
                decoded: None,
            },
            sample,
        ))
    })
}

/// Eight distinct 100-byte AFSK frames, FCS appended unless `fcs` is false.
pub fn afsk_frames(fcs: bool) -> Vec<Vec<u8>> {
    (0..8u8)
        .map(|n| {
            let body: Vec<u8> = (0..98u8)
                .map(|i| i.wrapping_mul(31).wrapping_add(n * 17 + 3))
                .collect();
            if fcs {
                afsk::append_fcs(&body)
            } else {
                body
            }
        })
        .collect()
}

/// The frames modulated back to back (`gap_ms` = 0) or with `gap_ms` of
/// silence between them, plus 200 ms of leading and trailing silence.
pub fn afsk_stream(frames: &[Vec<u8>], gap_ms: usize) -> Vec<f32> {
    let pad = RATE / 5;
    let mut audio = vec![0.0f32; pad];
    for (i, frame) in frames.iter().enumerate() {
        if i > 0 {
            audio.extend(std::iter::repeat_n(0.0, gap_ms * RATE / 1000));
        }
        audio.extend(afsk::modulate(frame));
    }
    audio.extend(std::iter::repeat_n(0.0, pad));
    audio
}

/// Feed `audio` to a demodulator block by block and collect its frames.
fn afsk_receive(d: &mut afsk::Demodulator, audio: &[f32]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for block in audio.chunks(BLOCK) {
        d.process(block);
        out.extend(d.take_frames());
    }
    out
}

/// Check the delivered AFSK frames against the sent ones: every sent frame
/// exactly once, nothing else.
pub fn check_afsk(id: &str, sent: &[Vec<u8>], got: &[Vec<u8>]) -> Result<(), String> {
    let matched = sent
        .iter()
        .filter(|f| got.iter().filter(|g| g == f).count() == 1)
        .count();
    if matched != sent.len() {
        return Err(format!(
            "efficiency: {id} decoded {matched}/{} frames",
            sent.len()
        ));
    }
    if got.len() != sent.len() {
        return Err(format!(
            "efficiency: {id} delivered {} frames, expected {}",
            got.len(),
            sent.len()
        ));
    }
    Ok(())
}

/// One AFSK busy-stream window on a fresh demodulator (created outside the
/// window, so its buffer growth is part of the measured cost).
pub fn afsk_busy(
    id: &'static str,
    sent: &[Vec<u8>],
    audio: &[f32],
    reps: usize,
) -> Result<Measurement, String> {
    repeated(id, reps, || {
        let mut d = afsk::Demodulator::new();
        let (got, sample) = timed(|| afsk_receive(&mut d, audio));
        check_afsk(id, sent, &got)?;
        Ok((
            Outcome {
                audio_samples: audio.len(),
                frames: sent.len() as u64,
                decoded: Some((got.len() as u64, sent.len() as u64)),
            },
            sample,
        ))
    })
}

fn afsk_idle(id: &'static str) -> Result<Measurement, String> {
    let noise = idle_noise(WARM_S + WINDOW_S, NOISE_SEED);
    let (warm, window) = noise.split_at(WARM_S * RATE);
    let mut d = afsk::Demodulator::new();
    let warm_frames = afsk_receive(&mut d, warm);
    steady(id, || {
        let (got, sample) = timed(|| afsk_receive(&mut d, window));
        check_afsk(id, &[], &warm_frames)?;
        check_afsk(id, &[], &got)?;
        Ok((
            Outcome {
                audio_samples: window.len(),
                frames: 0,
                decoded: Some((0, 0)),
            },
            sample,
        ))
    })
}

fn afsk_tx(id: &'static str, reps: usize) -> Result<Measurement, String> {
    // FCS added before timing, as the TNC hands the modulator a full frame.
    let frame = afsk_frames(true).swap_remove(0);
    let expected = afsk::modulate(&frame).len();
    repeated(id, reps, || {
        let (audio, sample) = timed(|| afsk::modulate(&frame));
        if audio.len() != expected || audio.is_empty() {
            return Err(format!("efficiency: {id} produced {} samples", audio.len()));
        }
        Ok((
            Outcome {
                audio_samples: audio.len(),
                frames: 1,
                decoded: None,
            },
            sample,
        ))
    })
}

fn engine_construction(id: &'static str, reps: usize) -> Result<Measurement, String> {
    let mut m = repeated(id, reps, || {
        let (core, sample) = timed(coppa_engine::CoppaCore::new);
        // Dropped outside the window.
        drop(core);
        Ok((
            Outcome {
                audio_samples: 0,
                frames: 1,
                decoded: None,
            },
            sample,
        ))
    })?;
    m.audio_s = None;
    Ok(m)
}

/// One registered workload.
#[derive(Clone, Copy)]
pub struct Workload {
    /// Stable ID: the report row, the `--workload` filter and the ceiling key.
    pub id: &'static str,
    /// Runs the workload with the given per-frame repetition count.
    pub run: fn(usize) -> Result<Measurement, String>,
}

impl std::fmt::Debug for Workload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id)
    }
}

macro_rules! workload {
    ($id:literal, |$reps:ident| $body:expr) => {
        Workload {
            id: $id,
            run: |$reps: usize| {
                let _ = $reps;
                $body
            },
        }
    };
}

/// Every in-process workload, in report order.
pub const WORKLOADS: &[Workload] = &[
    workload!("hf-encode-l1", |r| encode(
        "hf-encode-l1",
        CoppaProfile::hf_standard(),
        1,
        1,
        r
    )),
    workload!("hf-encode-l4", |r| encode(
        "hf-encode-l4",
        CoppaProfile::hf_standard(),
        4,
        1,
        r
    )),
    workload!("hf-encode-l8", |r| encode(
        "hf-encode-l8",
        CoppaProfile::hf_standard(),
        8,
        1,
        r
    )),
    workload!("hf-decode-l1", |r| decode(
        "hf-decode-l1",
        CoppaProfile::hf_standard(),
        1,
        1,
        None,
        r
    )),
    workload!("hf-decode-l4", |r| decode(
        "hf-decode-l4",
        CoppaProfile::hf_standard(),
        4,
        1,
        None,
        r
    )),
    workload!("hf-decode-l8", |r| decode(
        "hf-decode-l8",
        CoppaProfile::hf_standard(),
        8,
        1,
        None,
        r
    )),
    workload!("hf-encode-l6-8cw", |r| encode(
        "hf-encode-l6-8cw",
        CoppaProfile::hf_standard(),
        6,
        8,
        r
    )),
    workload!("hf-decode-l6-8cw", |r| decode(
        "hf-decode-l6-8cw",
        CoppaProfile::hf_standard(),
        6,
        8,
        Some((20.0, L6_AWGN_SEED)),
        r
    )),
    workload!("vhf-encode-l5", |r| encode(
        "vhf-encode-l5",
        CoppaProfile::vhf_wide(),
        5,
        1,
        r
    )),
    workload!("vhf-encode-l9", |r| encode(
        "vhf-encode-l9",
        CoppaProfile::vhf_wide(),
        9,
        1,
        r
    )),
    workload!("vhf-decode-l5", |r| decode(
        "vhf-decode-l5",
        CoppaProfile::vhf_wide(),
        5,
        1,
        None,
        r
    )),
    workload!("vhf-decode-l9", |r| decode(
        "vhf-decode-l9",
        CoppaProfile::vhf_wide(),
        9,
        1,
        None,
        r
    )),
    workload!("vhf-decode-l9-8cw", |r| decode(
        "vhf-decode-l9-8cw",
        CoppaProfile::vhf_wide(),
        9,
        8,
        None,
        r
    )),
    workload!("hf-encode-l4-short-cp", |r| encode(
        "hf-encode-l4-short-cp",
        CoppaProfile::hf_standard_short_cp(),
        4,
        1,
        r
    )),
    workload!("hf-decode-l4-short-cp", |r| decode(
        "hf-decode-l4-short-cp",
        CoppaProfile::hf_standard_short_cp(),
        4,
        1,
        None,
        r
    )),
    workload!("hf-stream-idle", |r| stream_idle(
        "hf-stream-idle",
        CoppaProfile::hf_standard()
    )),
    workload!("vhf-stream-idle", |r| stream_idle(
        "vhf-stream-idle",
        CoppaProfile::vhf_wide()
    )),
    workload!("hf-stream-l4", |r| stream_frame(
        "hf-stream-l4",
        CoppaProfile::hf_standard(),
        4,
        4.8
    )),
    workload!("vhf-stream-l9", |r| stream_frame(
        "vhf-stream-l9",
        CoppaProfile::vhf_wide(),
        9,
        4.2
    )),
    workload!("floor-idle", |r| floor_idle("floor-idle")),
    workload!("busy-idle", |r| busy_idle("busy-idle")),
    workload!("afsk-rx-idle", |r| afsk_idle("afsk-rx-idle")),
    workload!("afsk-rx-gaps", |r| {
        let sent = afsk_frames(true);
        afsk_busy("afsk-rx-gaps", &sent, &afsk_stream(&sent, 200), r)
    }),
    workload!("afsk-rx-back-to-back", |r| {
        let sent = afsk_frames(true);
        afsk_busy("afsk-rx-back-to-back", &sent, &afsk_stream(&sent, 0), r)
    }),
    workload!("afsk-tx", |r| afsk_tx("afsk-tx", r)),
    workload!("engine-construction", |r| engine_construction(
        "engine-construction",
        r
    )),
];

/// The workload with this ID.
pub fn find(id: &str) -> Option<&'static Workload> {
    WORKLOADS.iter().find(|w| w.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workload_ids_are_unique() {
        for (i, w) in WORKLOADS.iter().enumerate() {
            assert!(
                WORKLOADS[..i].iter().all(|o| o.id != w.id),
                "duplicate workload {}",
                w.id
            );
            assert_eq!(find(w.id).map(|f| f.id), Some(w.id));
        }
        assert!(find("no-such-workload").is_none());
    }

    #[test]
    fn receive_fixtures_deliver_expected_frames() {
        // Every receive row checks its count and payload; these are the
        // fixtures with frames to deliver, at one repetition.
        for id in [
            "hf-decode-l4",
            "hf-decode-l6-8cw",
            "vhf-decode-l9-8cw",
            "hf-stream-l4",
            "afsk-rx-gaps",
            "afsk-rx-back-to-back",
        ] {
            let m = (find(id).unwrap().run)(1).unwrap_or_else(|e| panic!("{e}"));
            let (got, want) = m.decoded.expect("receive rows report decoded counts");
            assert_eq!(got, want, "{id}");
            assert!(want >= 1, "{id}");
            assert!(m.audio_s.unwrap() > 0.0, "{id}");
        }
        // Each AFSK stream carries all eight distinct frames, delivered once each.
        let sent = afsk_frames(true);
        for gap_ms in [0, 200] {
            let got = afsk_receive(&mut afsk::Demodulator::new(), &afsk_stream(&sent, gap_ms));
            check_afsk("afsk", &sent, &got).unwrap();
            assert_eq!(got.len(), 8);
        }
    }

    #[test]
    fn afsk_missing_fcs_fails_validation() {
        // Without an FCS the receiver filters every frame, as the follow-up's
        // 0/8 reproduced; the same verification path must refuse it by name.
        let sent = afsk_frames(false);
        let err = afsk_busy("afsk-rx-gaps", &sent, &afsk_stream(&sent, 200), 1).unwrap_err();
        assert_eq!(err, "efficiency: afsk-rx-gaps decoded 0/8 frames");
    }

    #[test]
    fn idle_noise_has_the_documented_level() {
        let noise = idle_noise(1, NOISE_SEED);
        assert_eq!(noise.len(), RATE);
        let rms =
            (noise.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / noise.len() as f64).sqrt();
        let dbfs = 20.0 * rms.log10();
        assert!((dbfs - f64::from(IDLE_DBFS)).abs() < 0.2, "{dbfs} dBFS");
        assert_eq!(noise, idle_noise(1, NOISE_SEED), "seeded");
    }
}
