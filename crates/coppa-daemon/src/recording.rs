//! COP-278: records what coppad's receiver hears as a 16-bit mono WAV plus a
//! JSON-lines decode log with the same name (`coppa-rx-<UTC>-<seq>.wav` and
//! `.jsonl`), so a failed contact can be replayed with `coppa rx`.
//!
//! The loop-side [`Recorder`] never blocks: it hands audio and log events to
//! a writer on a plain `std::thread` named `coppad-recorder` through an
//! unbounded channel, with an atomic budget on queued audio samples. Audio
//! offered while the budget is used up is dropped from the recording only
//! and zero-filled by the writer, with a `gap` line. Log events are always
//! admitted.
//!
//! The writer starts a new pair at a session end or after
//! `max_file_minutes` of audio (both on the next chunk that follows fully
//! decoded audio), or at once when the pair would pass its byte cap of
//! `max_total_mb / 2`. Before opening a pair it deletes the oldest closed
//! pairs, by sequence, so the directory's recordings stay within
//! `max_total_mb`. It deletes only regular files whose whole name matches
//! the recording pattern.
//!
//! An I/O error after startup stops the writer; the loop-side `Recorder`
//! logs one warning the next time it is called and then does nothing.

use crate::config::RecordingConfig;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Every recording file name starts with this.
pub const FILE_PREFIX: &str = "coppa-rx-";
/// The decode log's `log_format`, bumped on an incompatible change.
pub const LOG_FORMAT: u32 = 1;
/// Audio samples the writer may have queued before `audio` drops chunks
/// (10 s at 48 kHz).
pub const QUEUE_LIMIT_SAMPLES: usize = 480_000;
/// The WAV header is rewritten after this many samples (one second), so a
/// crash loses at most that much.
pub const FLUSH_EVERY_SAMPLES: u64 = 48_000;
/// Audio is written in pieces of at most this many samples, with the byte
/// cap checked before every piece.
pub const PIECE_SAMPLES: usize = 48_000;
/// Bytes of a pair's cap held back for its `end` line.
pub const END_LINE_RESERVE: u64 = 256;
/// A minute or session-end roll that finds no chunk following fully decoded
/// audio for this many samples (60 s) rolls anyway.
pub const MINUTE_ROLL_GRACE_SAMPLES: u64 = 60 * 48_000;
/// How long dropping a [`Recorder`] waits for the writer to close the pair.
pub const DROP_WAIT: Duration = Duration::from_millis(500);
/// Bytes of a 16-bit mono PCM WAV header as hound writes it.
const WAV_HEADER_BYTES: u64 = 44;

/// Which half of a recording pair a file name names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingFileKind {
    /// The `.wav` audio.
    Wav,
    /// The `.jsonl` decode log.
    Jsonl,
}

/// Parse a recording file name, `coppa-rx-YYYYMMDDTHHMMSSZ-NNNNNN.wav` or
/// `.jsonl` (6 or more sequence digits), into its sequence number and kind.
/// Any other name, including one with a path separator, is `None`.
pub fn parse_recording_name(name: &str) -> Option<(u64, RecordingFileKind)> {
    let rest = name.strip_prefix(FILE_PREFIX)?;
    let (stem, kind) = match rest.strip_suffix(".wav") {
        Some(stem) => (stem, RecordingFileKind::Wav),
        None => (rest.strip_suffix(".jsonl")?, RecordingFileKind::Jsonl),
    };
    let bytes = stem.as_bytes();
    // YYYYMMDD T HHMMSS Z -
    if bytes.len() < 17 + 6 {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    if !digits(0..8) || bytes[8] != b'T' || !digits(9..15) || bytes[15] != b'Z' {
        return None;
    }
    if bytes[16] != b'-' {
        return None;
    }
    let seq = &stem[17..];
    if seq.len() < 6 || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((seq.parse().ok()?, kind))
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a
/// proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A Unix time as the file-name stamp (`20261222T171500Z`) and the log's
/// `started_utc` (`2026-12-22T17:15:00Z`).
fn utc_stamps(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = (secs / 3_600, secs % 3_600 / 60, secs % 60);
    (
        format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z"),
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z"),
    )
}

/// What the decode log's `start` line records about this coppad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingHeader {
    /// coppad's version.
    pub coppad_version: String,
    /// The commit coppad was built from.
    pub git_sha: String,
    /// `[engine] profile`, the name `coppa rx --profile` takes.
    pub profile: String,
    /// `hf` or `vhf`.
    pub band: String,
    /// `long` or `short`.
    pub cp_mode: String,
    /// The WAV's sample rate (the engine rate).
    pub sample_rate: u32,
}

/// A decode-log event. `at`/`at_end` are absolute stream positions in
/// samples (the count of samples passed to [`Recorder::audio`], dropped ones
/// included); the writer logs them relative to the open pair's first sample.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordEvent {
    /// A decoded OFDM frame.
    Frame {
        at: u64,
        level: u8,
        snr_db: f32,
        cfo_hz: f32,
        payload_len: usize,
        payload_crc32: Option<u32>,
        decompress_error: bool,
    },
    /// A frame whose header decoded but whose full decode failed.
    FrameFailed {
        at: u64,
        level: u8,
        seq: u8,
        codewords: u8,
        payload_len: u16,
        kind: &'static str,
        snr_db: Option<f32>,
        cfo_hz: f32,
    },
    /// A floor-waveform PDU; only where decoding finished is known.
    FloorFrame {
        at_end: u64,
        payload_len: usize,
        payload_crc32: u32,
    },
    /// This station keyed PTT.
    TxOn { at: u64 },
    /// This station unkeyed PTT.
    TxOff { at: u64 },
    /// The input ring dropped `dropped` samples before coppad read them.
    RingOverflow { at: u64, dropped: u64 },
    /// The receiver switched band or CP mode.
    Receiver {
        at: u64,
        band: &'static str,
        cp_mode: &'static str,
    },
}

/// Why a pair ended (the `end` line's `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollReason {
    /// A connected session ended.
    SessionEnd,
    /// The pair holds `max_file_minutes` of audio.
    MaxMinutes,
    /// The pair reached its byte cap.
    MaxSize,
    /// coppad is shutting down.
    Shutdown,
}

impl RollReason {
    fn as_str(self) -> &'static str {
        match self {
            RollReason::SessionEnd => "session_end",
            RollReason::MaxMinutes => "max_minutes",
            RollReason::MaxSize => "max_size",
            RollReason::Shutdown => "shutdown",
        }
    }
}

/// One decode-log line as written.
#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Line<'a> {
    Start {
        log_format: u32,
        coppad_version: &'a str,
        git_sha: &'a str,
        profile: &'a str,
        band: &'a str,
        cp_mode: &'a str,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        started_utc: &'a str,
        wav: &'a str,
        seq: u64,
        tx_audio: &'static str,
    },
    Frame {
        sample: i64,
        level: u8,
        snr_db: f64,
        cfo_hz: f64,
        payload_len: usize,
        payload_crc32: Option<String>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        decompress_error: bool,
    },
    FrameFailed {
        sample: i64,
        level: u8,
        seq: u8,
        codewords: u8,
        payload_len: u16,
        kind: &'static str,
        snr_db: Option<f64>,
        cfo_hz: f64,
    },
    FloorFrame {
        sample_end: i64,
        payload_len: usize,
        payload_crc32: String,
    },
    TxOn {
        sample: i64,
    },
    TxOff {
        sample: i64,
    },
    RingOverflow {
        sample: i64,
        dropped: u64,
    },
    Gap {
        sample: i64,
        samples: u64,
        reason: &'static str,
    },
    Receiver {
        sample: i64,
        band: &'static str,
        cp_mode: &'static str,
    },
    End {
        sample: u64,
        reason: &'static str,
    },
}

fn round_to(value: f32, steps_per_unit: f64) -> f64 {
    (f64::from(value) * steps_per_unit).round() / steps_per_unit
}

fn crc_hex(crc: u32) -> String {
    format!("{crc:08x}")
}

impl RecordEvent {
    fn line(&self, first: u64) -> Line<'static> {
        let rel = |at: u64| at as i64 - first as i64;
        match *self {
            RecordEvent::Frame {
                at,
                level,
                snr_db,
                cfo_hz,
                payload_len,
                payload_crc32,
                decompress_error,
            } => Line::Frame {
                sample: rel(at),
                level,
                snr_db: round_to(snr_db, 10.0),
                cfo_hz: round_to(cfo_hz, 100.0),
                payload_len,
                payload_crc32: if decompress_error {
                    None
                } else {
                    payload_crc32.map(crc_hex)
                },
                decompress_error,
            },
            RecordEvent::FrameFailed {
                at,
                level,
                seq,
                codewords,
                payload_len,
                kind,
                snr_db,
                cfo_hz,
            } => Line::FrameFailed {
                sample: rel(at),
                level,
                seq,
                codewords,
                payload_len,
                kind,
                snr_db: snr_db.map(|s| round_to(s, 10.0)),
                cfo_hz: round_to(cfo_hz, 100.0),
            },
            RecordEvent::FloorFrame {
                at_end,
                payload_len,
                payload_crc32,
            } => Line::FloorFrame {
                sample_end: rel(at_end),
                payload_len,
                payload_crc32: crc_hex(payload_crc32),
            },
            RecordEvent::TxOn { at } => Line::TxOn { sample: rel(at) },
            RecordEvent::TxOff { at } => Line::TxOff { sample: rel(at) },
            RecordEvent::RingOverflow { at, dropped } => Line::RingOverflow {
                sample: rel(at),
                dropped,
            },
            RecordEvent::Receiver { at, band, cp_mode } => Line::Receiver {
                sample: rel(at),
                band,
                cp_mode,
            },
        }
    }
}

/// Loop-to-writer messages.
enum Msg {
    Audio {
        samples: Vec<f32>,
        gap_before: u64,
        decoded_before: bool,
    },
    /// Dropped samples no later chunk carried, forwarded before the open
    /// pair ends.
    Gap(u64),
    Event(RecordEvent),
    Roll(RollReason),
    Sync(Sender<()>),
    Finish(Sender<()>),
}

/// State shared by the loop side and the writer.
#[derive(Debug, Default)]
struct Shared {
    queued: AtomicUsize,
    stopped: AtomicBool,
    failure: Mutex<Option<(PathBuf, String)>>,
    /// Test-only writer hold: while `true` the writer waits before each
    /// message.
    hold: Mutex<bool>,
    hold_changed: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A cloneable handle to a running recorder's writer.
#[derive(Clone, Debug)]
pub struct RecordingControl {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
}

impl RecordingControl {
    /// Wait until the writer has handled everything sent before this call
    /// (both files are then on disk as far as written). `false` when the
    /// recorder has stopped or `timeout` passed first.
    pub fn sync(&self, timeout: Duration) -> bool {
        if self.is_stopped() {
            return false;
        }
        let (ack, done) = mpsc::channel();
        if self.tx.send(Msg::Sync(ack)).is_err() {
            return false;
        }
        done.recv_timeout(timeout).is_ok()
    }

    /// Whether the writer stopped on an I/O error.
    pub fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }
}

/// Test-only knobs for [`Recorder::start_inner`].
#[derive(Debug, Clone, Copy)]
struct Options {
    queue_limit: usize,
    hold: bool,
    write_fault: bool,
}

/// The loop side of the recorder: owned by the event loop, never blocks.
pub struct Recorder {
    tx: Option<Sender<Msg>>,
    shared: Arc<Shared>,
    position: u64,
    gap: u64,
    queue_limit: usize,
    warned: bool,
    thread: Option<JoinHandle<()>>,
    first_file: PathBuf,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder")
            .field("first_file", &self.first_file)
            .field("position", &self.position)
            .field("queued_samples", &self.queued_samples())
            .field("stopped", &self.is_stopped())
            .finish_non_exhaustive()
    }
}

impl Recorder {
    /// Create the directory if it is missing (mode 700 on Unix), prune
    /// recordings left by an earlier run, open the first pair (mode 600) with
    /// its WAV header and `start` line, and start the `coppad-recorder`
    /// writer. Runs on the caller's thread; an error names the directory:
    /// `[recording] directory "<dir>": <error>`.
    pub fn start(config: &RecordingConfig, header: RecordingHeader) -> anyhow::Result<Self> {
        Self::start_inner(
            config,
            header,
            Options {
                queue_limit: QUEUE_LIMIT_SAMPLES,
                hold: false,
                write_fault: false,
            },
        )
    }

    /// Test-only: a recorder whose writer is held (it waits before each
    /// message until [`Recorder::release_hold`]) and whose queue budget is
    /// `queue_limit` samples.
    #[cfg(test)]
    pub(crate) fn start_held(
        config: &RecordingConfig,
        header: RecordingHeader,
        queue_limit: usize,
    ) -> anyhow::Result<Self> {
        Self::start_inner(
            config,
            header,
            Options {
                queue_limit,
                hold: true,
                write_fault: false,
            },
        )
    }

    /// Test-only: a recorder whose WAV writes fail with
    /// [`io::ErrorKind::StorageFull`] once past the 44-byte header.
    #[cfg(test)]
    pub(crate) fn start_with_write_fault(
        config: &RecordingConfig,
        header: RecordingHeader,
    ) -> anyhow::Result<Self> {
        Self::start_inner(
            config,
            header,
            Options {
                queue_limit: QUEUE_LIMIT_SAMPLES,
                hold: false,
                write_fault: true,
            },
        )
    }

    /// Test-only: let a writer started by [`Recorder::start_held`] run.
    #[cfg(test)]
    pub(crate) fn release_hold(&self) {
        *lock(&self.shared.hold) = false;
        self.shared.hold_changed.notify_all();
    }

    fn start_inner(
        config: &RecordingConfig,
        header: RecordingHeader,
        options: Options,
    ) -> anyhow::Result<Self> {
        let dir = PathBuf::from(&config.directory);
        let named = |error: &dyn std::fmt::Display| {
            anyhow::anyhow!("[recording] directory \"{}\": {error}", dir.display())
        };
        if fs::symlink_metadata(&dir).is_err() {
            create_dir(&dir).map_err(|e| named(&e))?;
        }
        let max_total = config.max_total_mb.saturating_mul(1_000_000);
        let cap = max_total / 2;
        let sample_rate = u64::from(header.sample_rate.max(1));
        let shared = Arc::new(Shared {
            hold: Mutex::new(options.hold),
            ..Shared::default()
        });
        let mut writer = Writer {
            dir: dir.clone(),
            max_total,
            cap,
            minute_limit: u64::from(config.max_file_minutes.max(1)) * 60 * sample_rate,
            header,
            next_seq: 1,
            pair: None,
            written: 0,
            pending: None,
            write_fault: options.write_fault,
            shared: Arc::clone(&shared),
        };
        let (max_seq, _) = scan(&dir).map_err(|f| named(&f.error))?;
        writer.next_seq = max_seq.saturating_add(1);
        writer.open_next().map_err(|f| named(&f.error))?;
        let first_file = writer.pair.as_ref().map(|p| p.wav_path.clone());
        let first_file = first_file.unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("coppad-recorder".to_string())
            .spawn(move || writer.run(rx))
            .map_err(|e| named(&e))?;
        Ok(Self {
            tx: Some(tx),
            shared,
            position: 0,
            gap: 0,
            queue_limit: options.queue_limit,
            warned: false,
            thread: Some(thread),
            first_file,
        })
    }

    /// `false` once the writer has stopped; the first call that sees it
    /// logs the one warning and drops the channel.
    fn live(&mut self) -> bool {
        if self.tx.is_none() {
            return false;
        }
        if !self.shared.stopped.load(Ordering::Acquire) {
            return true;
        }
        self.tx = None;
        self.shared.queued.store(0, Ordering::Release);
        if !self.warned {
            self.warned = true;
            if let Some((path, error)) = lock(&self.shared.failure).clone() {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "Recording stopped; coppad keeps running without it. Restart coppad to record again"
                );
            }
        }
        false
    }

    /// Offer the next `samples` the receiver is fed. `decoded_before` says
    /// whether all audio before this chunk has been decoded (a safe roll
    /// point). Never blocks: with the queue budget used up the chunk is
    /// dropped from the recording and zero-filled later with a `gap` line.
    pub fn audio(&mut self, samples: &[f32], decoded_before: bool) {
        self.position += samples.len() as u64;
        if samples.is_empty() || !self.live() {
            return;
        }
        let n = samples.len();
        let queued = self.shared.queued.load(Ordering::Acquire);
        if queued > 0 && queued + n > self.queue_limit {
            self.gap += n as u64;
            return;
        }
        self.shared.queued.fetch_add(n, Ordering::AcqRel);
        let msg = Msg::Audio {
            samples: samples.to_vec(),
            gap_before: std::mem::take(&mut self.gap),
            decoded_before,
        };
        self.send(msg);
    }

    /// Log a decode event. Always admitted.
    pub fn event(&mut self, event: RecordEvent) {
        if self.live() {
            self.send(Msg::Event(event));
        }
    }

    /// End the open pair. `SessionEnd` and `MaxMinutes` wait for the next
    /// chunk that follows fully decoded audio (or 60 s of audio); `MaxSize`
    /// and `Shutdown` roll at once.
    pub fn request_roll(&mut self, reason: RollReason) {
        if self.live() {
            self.forward_gap();
            self.send(Msg::Roll(reason));
        }
    }

    /// Hand the writer any dropped samples not yet carried by an accepted
    /// chunk, so the open pair zero-fills and logs them before it ends.
    fn forward_gap(&mut self) {
        if self.gap > 0 {
            let gap = std::mem::take(&mut self.gap);
            self.send(Msg::Gap(gap));
        }
    }

    fn send(&mut self, msg: Msg) {
        if let Some(tx) = &self.tx {
            // A send fails only once the writer has exited; `live` reports
            // that on the next call.
            let _ = tx.send(msg);
        }
    }

    /// Samples passed to [`Self::audio`] so far, dropped ones included.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Whether the writer stopped on an I/O error.
    pub fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }

    /// Audio samples queued for the writer (0 once stopped).
    pub fn queued_samples(&self) -> usize {
        if self.is_stopped() {
            0
        } else {
            self.shared.queued.load(Ordering::Acquire)
        }
    }

    /// The first pair's WAV path.
    pub fn first_file(&self) -> &Path {
        &self.first_file
    }

    /// A handle for waiting on the writer.
    pub fn control(&self) -> RecordingControl {
        let tx = match &self.tx {
            Some(tx) => tx.clone(),
            // Stopped: a dead channel, so `sync` reports false.
            None => mpsc::channel().0,
        };
        RecordingControl {
            tx,
            shared: Arc::clone(&self.shared),
        }
    }

    /// Close the open pair (`end` line with `shutdown`, WAV finalized) and
    /// stop the writer, waiting at most `timeout`. `true` when it finished in
    /// time.
    pub fn finish(mut self, timeout: Duration) -> bool {
        self.shutdown(timeout)
    }

    fn shutdown(&mut self, timeout: Duration) -> bool {
        self.forward_gap();
        let Some(tx) = self.tx.take() else {
            return false;
        };
        let (ack, done) = mpsc::channel();
        if tx.send(Msg::Finish(ack)).is_err() {
            return false;
        }
        drop(tx);
        // Keep the shared hold from deadlocking a held test writer.
        *lock(&self.shared.hold) = false;
        self.shared.hold_changed.notify_all();
        let finished = done.recv_timeout(timeout).is_ok();
        if finished {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
        finished
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shutdown(DROP_WAIT);
    }
}

fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn create_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// An I/O error and the path it happened on.
#[derive(Debug)]
struct Fail {
    path: PathBuf,
    error: io::Error,
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> Fail + '_ {
    move |error| Fail {
        path: path.to_path_buf(),
        error,
    }
}

fn hound_io(error: hound::Error) -> io::Error {
    match error {
        hound::Error::IoError(e) => e,
        other => io::Error::other(other.to_string()),
    }
}

/// Recording files in `dir` by sequence: the highest sequence of any
/// matching name, and each sequence's regular files with their sizes.
type Pairs = std::collections::BTreeMap<u64, Vec<(PathBuf, u64)>>;

fn scan(dir: &Path) -> Result<(u64, Pairs), Fail> {
    let mut max_seq = 0;
    let mut pairs = Pairs::new();
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        let entry = entry.map_err(at(dir))?;
        let name = entry.file_name();
        let Some((seq, _)) = name.to_str().and_then(parse_recording_name) else {
            continue;
        };
        max_seq = max_seq.max(seq);
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(at(&path)(e)),
        };
        if meta.file_type().is_file() {
            pairs.entry(seq).or_default().push((path, meta.len()));
        }
    }
    Ok((max_seq, pairs))
}

/// The WAV file under hound: a `File`, plus the test-only write fault that
/// fails every write past the header.
struct WavSink {
    file: File,
    pos: u64,
    write_fault: bool,
}

impl Write for WavSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.write_fault && self.pos + buf.len() as u64 > WAV_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "No space left on device (injected write fault)",
            ));
        }
        let n = self.file.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for WavSink {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = self.file.seek(pos)?;
        Ok(self.pos)
    }
}

/// The open WAV/JSONL pair.
struct Pair {
    wav_path: PathBuf,
    log_path: PathBuf,
    wav: hound::WavWriter<WavSink>,
    log: File,
    /// Absolute stream position of the pair's first sample.
    first: u64,
    samples: u64,
    log_bytes: u64,
    since_flush: u64,
}

impl Pair {
    fn bytes(&self) -> u64 {
        WAV_HEADER_BYTES + 2 * self.samples + self.log_bytes
    }

    fn write_line(&mut self, line: &[u8]) -> Result<(), Fail> {
        self.log.write_all(line).map_err(at(&self.log_path))?;
        self.log.flush().map_err(at(&self.log_path))?;
        self.log_bytes += line.len() as u64;
        Ok(())
    }

    fn close(mut self, reason: RollReason) -> Result<(), Fail> {
        let end = encode(&Line::End {
            sample: self.samples,
            reason: reason.as_str(),
        });
        self.write_line(&end)?;
        let Pair { wav, wav_path, .. } = self;
        wav.finalize().map_err(hound_io).map_err(at(&wav_path))
    }
}

fn encode(line: &Line<'_>) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(line).expect("a decode-log line always serializes");
    bytes.push(b'\n');
    bytes
}

/// The `coppad-recorder` thread's state.
struct Writer {
    dir: PathBuf,
    max_total: u64,
    cap: u64,
    minute_limit: u64,
    header: RecordingHeader,
    next_seq: u64,
    pair: Option<Pair>,
    /// Absolute stream position of the next WAV sample.
    written: u64,
    /// A session-end or minute roll waiting for a safe chunk, and the stream
    /// position it was requested at.
    pending: Option<(RollReason, u64)>,
    write_fault: bool,
    shared: Arc<Shared>,
}

impl Writer {
    fn run(mut self, rx: Receiver<Msg>) {
        while let Ok(msg) = rx.recv() {
            self.wait_while_held();
            let result = match msg {
                Msg::Audio {
                    samples,
                    gap_before,
                    decoded_before,
                } => self.on_audio(&samples, gap_before, decoded_before),
                Msg::Gap(samples) => self.write_gap(samples),
                Msg::Event(event) => {
                    // A later pair's `start` line names the receiver as it
                    // is when that pair opens, not as coppad started.
                    if let RecordEvent::Receiver { band, cp_mode, .. } = &event {
                        self.header.band = (*band).to_string();
                        self.header.cp_mode = (*cp_mode).to_string();
                    }
                    self.write_event(|first| event.line(first))
                }
                Msg::Roll(reason) => self.on_roll(reason),
                Msg::Sync(ack) => self.flush().map(|()| {
                    let _ = ack.send(());
                }),
                Msg::Finish(ack) => match self.close(RollReason::Shutdown) {
                    Ok(()) => {
                        let _ = ack.send(());
                        return;
                    }
                    Err(fail) => Err(fail),
                },
            };
            if let Err(fail) = result {
                self.fail(fail);
                return;
            }
        }
        // Every sender gone without `Finish`: close the pair if we can.
        if let Err(fail) = self.close(RollReason::Shutdown) {
            self.fail(fail);
        }
    }

    /// Rewrite the WAV header for the samples written so far and flush both
    /// files (the log is already flushed after every line).
    fn flush(&mut self) -> Result<(), Fail> {
        let pair = self.pair();
        pair.since_flush = 0;
        pair.wav
            .flush()
            .map_err(hound_io)
            .map_err(at(&pair.wav_path))?;
        pair.log.flush().map_err(at(&pair.log_path))
    }

    fn wait_while_held(&self) {
        let mut held = lock(&self.shared.hold);
        while *held {
            held = self
                .shared
                .hold_changed
                .wait(held)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Record the error and stop; the loop side logs it.
    fn fail(&mut self, fail: Fail) {
        *lock(&self.shared.failure) = Some((fail.path, fail.error.to_string()));
        self.shared.queued.store(0, Ordering::Release);
        self.shared.stopped.store(true, Ordering::Release);
        // Best effort: hound's drop rewrites the header without reporting.
        self.pair = None;
    }

    fn pair(&mut self) -> &mut Pair {
        self.pair
            .as_mut()
            .expect("the writer always has an open pair")
    }

    fn on_audio(
        &mut self,
        samples: &[f32],
        gap_before: u64,
        decoded_before: bool,
    ) -> Result<(), Fail> {
        let n = samples.len();
        let _ = self
            .shared
            .queued
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |q| {
                Some(q.saturating_sub(n))
            });
        // The dropped audio came before this chunk, so its zeros belong to
        // the open pair, ahead of any roll this chunk triggers.
        self.write_gap(gap_before)?;
        let in_pair = self.pair().samples;
        let mut due = None;
        if let Some((reason, since)) = self.pending {
            if in_pair == 0 {
                self.pending = None;
            } else if decoded_before || self.written - since >= MINUTE_ROLL_GRACE_SAMPLES {
                due = Some(reason);
            }
        }
        if due.is_none()
            && in_pair >= self.minute_limit
            && (decoded_before || in_pair >= self.minute_limit + MINUTE_ROLL_GRACE_SAMPLES)
        {
            due = Some(RollReason::MaxMinutes);
        }
        if let Some(reason) = due {
            self.pending = None;
            self.roll(reason)?;
        }
        self.write_samples(samples)
    }

    /// Log a `gap` line at the current position and zero-fill `samples`
    /// dropped samples. Nothing for 0.
    fn write_gap(&mut self, samples: u64) -> Result<(), Fail> {
        if samples == 0 {
            return Ok(());
        }
        let start = self.written;
        self.write_event(|first| Line::Gap {
            sample: start as i64 - first as i64,
            samples,
            reason: "queue_full",
        })?;
        let zeros = vec![0.0; PIECE_SAMPLES.min(samples as usize)];
        let mut left = samples;
        while left > 0 {
            let n = (left as usize).min(zeros.len());
            self.write_samples(&zeros[..n])?;
            left -= n as u64;
        }
        Ok(())
    }

    fn on_roll(&mut self, reason: RollReason) -> Result<(), Fail> {
        match reason {
            RollReason::SessionEnd | RollReason::MaxMinutes => {
                let since = self.pending.map_or(self.written, |(_, since)| since);
                let reason = match self.pending {
                    Some((RollReason::SessionEnd, _)) => RollReason::SessionEnd,
                    _ => reason,
                };
                self.pending = Some((reason, since));
                Ok(())
            }
            RollReason::MaxSize | RollReason::Shutdown => {
                self.pending = None;
                self.roll(reason)
            }
        }
    }

    /// Room left in the open pair, in bytes, before its `end` reserve.
    fn room(&mut self) -> u64 {
        let limit = self.cap.saturating_sub(END_LINE_RESERVE);
        limit.saturating_sub(self.pair().bytes())
    }

    fn write_samples(&mut self, samples: &[f32]) -> Result<(), Fail> {
        let mut rest = samples;
        while !rest.is_empty() {
            let fit = (self.room() / 2) as usize;
            if fit == 0 {
                self.roll(RollReason::MaxSize)?;
                if self.room() < 2 {
                    // A cap too small for any audio: write anyway.
                    return self.write_piece(rest);
                }
                continue;
            }
            let n = rest.len().min(PIECE_SAMPLES).min(fit);
            self.write_piece(&rest[..n])?;
            rest = &rest[n..];
        }
        Ok(())
    }

    fn write_piece(&mut self, piece: &[f32]) -> Result<(), Fail> {
        let pair = self.pair.as_mut().expect("open pair");
        let mut out = pair.wav.get_i16_writer(piece.len() as u32);
        for &s in piece {
            out.write_sample((s * 32768.0).round().clamp(-32768.0, 32767.0) as i16);
        }
        out.flush().map_err(hound_io).map_err(at(&pair.wav_path))?;
        pair.samples += piece.len() as u64;
        pair.since_flush += piece.len() as u64;
        self.written += piece.len() as u64;
        if pair.since_flush >= FLUSH_EVERY_SAMPLES {
            pair.since_flush = 0;
            pair.wav
                .flush()
                .map_err(hound_io)
                .map_err(at(&pair.wav_path))?;
        }
        Ok(())
    }

    /// Write one log line built against the open pair's first sample,
    /// rolling first when it would take the pair past its cap.
    fn write_event(&mut self, make: impl Fn(u64) -> Line<'static>) -> Result<(), Fail> {
        let mut line = encode(&make(self.pair().first));
        if line.len() as u64 > self.room() && self.pair().bytes() > WAV_HEADER_BYTES {
            self.roll(RollReason::MaxSize)?;
            line = encode(&make(self.pair().first));
        }
        self.pair().write_line(&line)
    }

    fn close(&mut self, reason: RollReason) -> Result<(), Fail> {
        match self.pair.take() {
            Some(pair) => pair.close(reason),
            None => Ok(()),
        }
    }

    fn roll(&mut self, reason: RollReason) -> Result<(), Fail> {
        self.close(reason)?;
        self.open_next()
    }

    /// Prune the oldest closed pairs so they plus one full pair fit in
    /// `max_total`, then open the next pair at the current stream position.
    fn open_next(&mut self) -> Result<(), Fail> {
        let (max_seq, pairs) = scan(&self.dir)?;
        self.next_seq = self.next_seq.max(max_seq.saturating_add(1));
        let mut closed: u64 = pairs.values().flatten().map(|(_, len)| len).sum();
        for files in pairs.values() {
            if closed + self.cap <= self.max_total {
                break;
            }
            for (path, len) in files {
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(at(path)(e)),
                }
                closed = closed.saturating_sub(*len);
            }
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let (stamp, started_utc) = utc_stamps(now);
        let base = format!("{FILE_PREFIX}{stamp}-{seq:06}");
        let wav_name = format!("{base}.wav");
        let wav_path = self.dir.join(&wav_name);
        let log_path = self.dir.join(format!("{base}.jsonl"));
        let file = create_file(&wav_path).map_err(at(&wav_path))?;
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: self.header.sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let sink = WavSink {
            file,
            pos: 0,
            write_fault: self.write_fault,
        };
        let mut wav = hound::WavWriter::new(sink, spec)
            .map_err(hound_io)
            .map_err(at(&wav_path))?;
        wav.flush().map_err(hound_io).map_err(at(&wav_path))?;
        let log = create_file(&log_path).map_err(at(&log_path))?;
        let mut pair = Pair {
            wav_path,
            log_path,
            wav,
            log,
            first: self.written,
            samples: 0,
            log_bytes: 0,
            since_flush: 0,
        };
        let h = &self.header;
        let start = encode(&Line::Start {
            log_format: LOG_FORMAT,
            coppad_version: &h.coppad_version,
            git_sha: &h.git_sha,
            profile: &h.profile,
            band: &h.band,
            cp_mode: &h.cp_mode,
            sample_rate: h.sample_rate,
            channels: 1,
            bits_per_sample: 16,
            started_utc: &started_utc,
            wav: &wav_name,
            seq,
            tx_audio: "marked",
        });
        pair.write_line(&start)?;
        self.pair = Some(pair);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicU32;

    const WAIT: Duration = Duration::from_secs(20);

    /// A per-test directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("coppa-recording-{}-{tag}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn header() -> RecordingHeader {
        RecordingHeader {
            coppad_version: "0.18.0".to_string(),
            git_sha: "eb4f0aed5be6".to_string(),
            profile: "HF_STANDARD".to_string(),
            band: "hf".to_string(),
            cp_mode: "long".to_string(),
            sample_rate: 48_000,
        }
    }

    fn config(dir: &Path, max_total_mb: u64, max_file_minutes: u32) -> RecordingConfig {
        RecordingConfig {
            enabled: true,
            directory: dir.to_string_lossy().into_owned(),
            max_total_mb,
            max_file_minutes,
        }
    }

    /// Recording files by sequence: (WAV path, log path), when present.
    fn pairs(dir: &Path) -> BTreeMap<u64, (Option<PathBuf>, Option<PathBuf>)> {
        let mut pairs: BTreeMap<u64, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if !entry.file_type().unwrap().is_file() {
                continue;
            }
            if let Some((seq, kind)) = parse_recording_name(&name) {
                let slot = pairs.entry(seq).or_default();
                match kind {
                    RecordingFileKind::Wav => slot.0 = Some(entry.path()),
                    RecordingFileKind::Jsonl => slot.1 = Some(entry.path()),
                }
            }
        }
        pairs
    }

    fn pair_bytes(pair: &(Option<PathBuf>, Option<PathBuf>)) -> u64 {
        [&pair.0, &pair.1]
            .into_iter()
            .flatten()
            .map(|p| fs::metadata(p).unwrap().len())
            .sum()
    }

    fn regular_bytes(dir: &Path) -> u64 {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| fs::symlink_metadata(e.unwrap().path()).unwrap())
            .filter(|m| m.file_type().is_file())
            .map(|m| m.len())
            .sum()
    }

    fn lines(path: &Path) -> Vec<serde_json::Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn wav_samples(path: &Path) -> Vec<i16> {
        hound::WavReader::open(path)
            .unwrap()
            .samples::<i16>()
            .map(Result::unwrap)
            .collect()
    }

    fn to_i16(s: f32) -> i16 {
        (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16
    }

    fn ramp(n: usize, from: usize) -> Vec<f32> {
        (from..from + n)
            .map(|i| ((i % 1000) as f32 + 1.0) / 2000.0)
            .collect()
    }

    #[test]
    fn recording_names_parse_only_this_features_pattern() {
        assert_eq!(
            parse_recording_name("coppa-rx-20261222T171500Z-000001.wav"),
            Some((1, RecordingFileKind::Wav))
        );
        assert_eq!(
            parse_recording_name("coppa-rx-20261222T171500Z-000001.jsonl"),
            Some((1, RecordingFileKind::Jsonl))
        );
        assert_eq!(
            parse_recording_name("coppa-rx-20261222T171500Z-1234567.wav"),
            Some((1_234_567, RecordingFileKind::Wav))
        );
        for name in [
            "coppa-rx-notes.wav",
            "coppa-rx-20261222T171500-000001.wav",
            "coppa-rx-20261222T171500Z-00001.wav",
            "coppa-rx-20261222T171500Z-000001.WAV",
            "coppa-rx-20261222T171500Z-000001.wav.tmp",
            "coppa-rx-20261222T171500Z-00/001.wav",
            "sub/coppa-rx-20261222T171500Z-000001.wav",
            "coppa-rx-20261222T171500Z-000001",
        ] {
            assert_eq!(parse_recording_name(name), None, "{name}");
        }
    }

    #[test]
    fn utc_stamp_formats_known_instants() {
        assert_eq!(
            utc_stamps(0),
            (
                "19700101T000000Z".to_string(),
                "1970-01-01T00:00:00Z".to_string()
            )
        );
        assert_eq!(utc_stamps(951_868_799).0, "20000229T235959Z");
        assert_eq!(utc_stamps(1_797_959_700).0, "20261222T171500Z");
        assert_eq!(utc_stamps(1_797_959_700).1, "2026-12-22T17:15:00Z");
        assert_eq!(utc_stamps(4_107_542_400).0, "21000301T000000Z");
    }

    #[test]
    fn log_starts_with_version_profile_and_sample_rate() {
        let dir = TempDir::new("start");
        let recorder = Recorder::start(&config(&dir.0, 1000, 10), header()).unwrap();
        assert!(recorder.control().sync(WAIT));
        let wav = recorder.first_file().to_path_buf();
        let wav_name = wav.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(
            parse_recording_name(&wav_name),
            Some((1, RecordingFileKind::Wav))
        );
        let log = wav.with_extension("jsonl");
        let first = &lines(&log)[0];
        assert_eq!(first["event"], "start");
        assert_eq!(first["log_format"], 1);
        assert_eq!(first["coppad_version"], "0.18.0");
        assert_eq!(first["git_sha"], "eb4f0aed5be6");
        assert_eq!(first["profile"], "HF_STANDARD");
        assert_eq!(first["band"], "hf");
        assert_eq!(first["cp_mode"], "long");
        assert_eq!(first["sample_rate"], 48_000);
        assert_eq!(first["channels"], 1);
        assert_eq!(first["bits_per_sample"], 16);
        assert_eq!(first["wav"], wav_name.as_str());
        assert_eq!(first["seq"], 1);
        assert_eq!(first["tx_audio"], "marked");
        let stamp = first["started_utc"].as_str().unwrap();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(recorder.finish(WAIT));
        let ended = lines(&log);
        assert_eq!(ended.last().unwrap()["event"], "end");
        assert_eq!(ended.last().unwrap()["reason"], "shutdown");
        assert_eq!(fs::metadata(&wav).unwrap().len(), WAV_HEADER_BYTES);
    }

    #[cfg(unix)]
    #[test]
    fn files_and_directory_are_owner_only() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let root = TempDir::new("perms");
        let missing = root.0.join("recordings");
        let recorder = Recorder::start(&config(&missing, 1000, 10), header()).unwrap();
        assert_eq!(mode(&missing), 0o700);
        let wav = recorder.first_file().to_path_buf();
        assert_eq!(mode(&wav), 0o600);
        assert_eq!(mode(&wav.with_extension("jsonl")), 0o600);
        drop(recorder);

        let existing = root.0.join("existing");
        fs::DirBuilder::new().mode(0o755).create(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
        let recorder = Recorder::start(&config(&existing, 1000, 10), header()).unwrap();
        assert_eq!(mode(&existing), 0o755);
        assert_eq!(mode(recorder.first_file()), 0o600);
    }

    #[test]
    fn header_is_flushed_every_second_of_audio() {
        let dir = TempDir::new("flush");
        let mut recorder = Recorder::start(&config(&dir.0, 1000, 10), header()).unwrap();
        for i in 0..25 {
            recorder.audio(&ramp(4_800, i * 4_800), true);
        }
        // Wait for the audio to reach the file without asking for a sync,
        // which also rewrites the header.
        let wav = recorder.first_file().to_path_buf();
        let full = WAV_HEADER_BYTES + 2 * 120_000;
        let mut polls = 0;
        while fs::metadata(&wav).unwrap().len() < full {
            assert!(polls < 2_000, "the writer never wrote 2.5 s");
            std::thread::sleep(Duration::from_millis(10));
            polls += 1;
        }
        let duration = hound::WavReader::open(&wav).unwrap().duration();
        assert!(
            (96_000..120_000).contains(&duration),
            "the header is rewritten every second of audio: {duration}"
        );
        assert!(recorder.control().sync(WAIT));
        let duration = hound::WavReader::open(&wav).unwrap().duration();
        assert_eq!(duration, 120_000, "sync rewrites the header");
        assert!(recorder.finish(WAIT));
    }

    #[test]
    fn event_offsets_are_relative_to_their_file() {
        let dir = TempDir::new("offsets");
        let mut recorder = Recorder::start(&config(&dir.0, 1000, 10), header()).unwrap();
        recorder.audio(&ramp(48_000, 0), true);
        recorder.event(RecordEvent::TxOn { at: 1_000 });
        recorder.event(RecordEvent::Frame {
            at: 5_070,
            level: 2,
            snr_db: 25.43,
            cfo_hz: 0.0213,
            payload_len: 11,
            payload_crc32: Some(0x0db3_5d7b),
            decompress_error: false,
        });
        recorder.request_roll(RollReason::SessionEnd);
        recorder.audio(&ramp(4_800, 0), true);
        assert_eq!(recorder.position(), 52_800);
        recorder.event(RecordEvent::Frame {
            at: 50_000,
            level: 1,
            snr_db: 8.0,
            cfo_hz: -0.004,
            payload_len: 0,
            payload_crc32: None,
            decompress_error: true,
        });
        recorder.event(RecordEvent::FrameFailed {
            at: 47_000,
            level: 1,
            seq: 0,
            codewords: 1,
            payload_len: 39,
            kind: "sync_failed",
            snr_db: None,
            cfo_hz: 0.01,
        });
        recorder.event(RecordEvent::FloorFrame {
            at_end: 52_000,
            payload_len: 21,
            payload_crc32: 0x5b1f_0c2a,
        });
        recorder.event(RecordEvent::RingOverflow {
            at: 52_800,
            dropped: 3_328,
        });
        recorder.event(RecordEvent::Receiver {
            at: 52_800,
            band: "hf",
            cp_mode: "short",
        });
        assert!(recorder.finish(WAIT));

        let found = pairs(&dir.0);
        assert_eq!(found.len(), 2);
        let first = fs::read_to_string(found[&1].1.as_ref().unwrap()).unwrap();
        let first: Vec<&str> = first.lines().collect();
        assert_eq!(first[1], r#"{"event":"tx_on","sample":1000}"#);
        assert_eq!(
            first[2],
            r#"{"event":"frame","sample":5070,"level":2,"snr_db":25.4,"cfo_hz":0.02,"payload_len":11,"payload_crc32":"0db35d7b"}"#
        );
        assert_eq!(
            first[3],
            r#"{"event":"end","sample":48000,"reason":"session_end"}"#
        );
        let second = fs::read_to_string(found[&2].1.as_ref().unwrap()).unwrap();
        let second: Vec<&str> = second.lines().collect();
        assert_eq!(
            &second[1..],
            [
                r#"{"event":"frame","sample":2000,"level":1,"snr_db":8.0,"cfo_hz":-0.0,"payload_len":0,"payload_crc32":null,"decompress_error":true}"#,
                r#"{"event":"frame_failed","sample":-1000,"level":1,"seq":0,"codewords":1,"payload_len":39,"kind":"sync_failed","snr_db":null,"cfo_hz":0.01}"#,
                r#"{"event":"floor_frame","sample_end":4000,"payload_len":21,"payload_crc32":"5b1f0c2a"}"#,
                r#"{"event":"ring_overflow","sample":4800,"dropped":3328}"#,
                r#"{"event":"receiver","sample":4800,"band":"hf","cp_mode":"short"}"#,
                r#"{"event":"end","sample":4800,"reason":"shutdown"}"#,
            ]
        );
    }

    /// A pair opened after a receiver change names the receiver as it is
    /// then in its `start` line, so its replay settings are right.
    #[test]
    fn a_later_pair_starts_with_the_current_receiver() {
        let dir = TempDir::new("receiver");
        let mut recorder = Recorder::start(&config(&dir.0, 1000, 10), header()).unwrap();
        recorder.audio(&ramp(4_800, 0), true);
        recorder.event(RecordEvent::Receiver {
            at: 4_800,
            band: "hf",
            cp_mode: "short",
        });
        recorder.request_roll(RollReason::SessionEnd);
        recorder.audio(&ramp(4_800, 0), true);
        assert!(recorder.finish(WAIT));

        let found = pairs(&dir.0);
        assert_eq!(found.len(), 2);
        let start_of = |seq: u64| -> serde_json::Value {
            let log = fs::read_to_string(found[&seq].1.as_ref().unwrap()).unwrap();
            serde_json::from_str(log.lines().next().unwrap()).unwrap()
        };
        assert_eq!(start_of(1)["cp_mode"], "long");
        assert_eq!(start_of(2)["cp_mode"], "short");
        assert_eq!(start_of(2)["band"], "hf");
    }

    #[test]
    fn rolls_at_max_file_minutes_on_a_safe_boundary() {
        const CHUNK: usize = 4_800;
        let dir = TempDir::new("minutes");
        let mut recorder = Recorder::start(&config(&dir.0, 1000, 1), header()).unwrap();
        let unsafe_chunks = 61 * 48_000 / CHUNK;
        for i in 0..unsafe_chunks {
            recorder.audio(&ramp(CHUNK, i * CHUNK), false);
            if i % 50 == 49 {
                // Stay inside the queue budget: a dropped chunk is a gap.
                assert!(recorder.control().sync(WAIT));
            }
        }
        assert!(recorder.control().sync(WAIT));
        assert_eq!(pairs(&dir.0).len(), 1, "no safe chunk yet, so no roll");
        recorder.audio(&ramp(CHUNK, 0), true);
        assert!(recorder.control().sync(WAIT));
        let found = pairs(&dir.0);
        assert_eq!(found.len(), 2);
        let first_wav = found[&1].0.clone().unwrap();
        assert_eq!(
            wav_samples(&first_wav).len(),
            unsafe_chunks * CHUNK,
            "the first pair holds exactly the audio before the safe chunk"
        );
        let first_log = lines(found[&1].1.as_ref().unwrap());
        let end = first_log.last().unwrap();
        assert_eq!(end["event"], "end");
        assert_eq!(end["reason"], "max_minutes");
        assert_eq!(end["sample"], (unsafe_chunks * CHUNK) as u64);

        recorder.request_roll(RollReason::SessionEnd);
        recorder.audio(&ramp(CHUNK, 0), false);
        recorder.audio(&ramp(CHUNK, 0), false);
        assert!(recorder.control().sync(WAIT));
        assert_eq!(pairs(&dir.0).len(), 2, "session end waits for a safe chunk");
        recorder.audio(&ramp(CHUNK, 0), true);
        assert!(recorder.control().sync(WAIT));
        let found = pairs(&dir.0);
        assert_eq!(found.len(), 3);
        assert_eq!(wav_samples(found[&2].0.as_ref().unwrap()).len(), 3 * CHUNK);
        let end = lines(found[&2].1.as_ref().unwrap()).pop().unwrap();
        assert_eq!(end["reason"], "session_end");
        assert_eq!(end["sample"], (3 * CHUNK) as u64);
        assert!(recorder.finish(WAIT));
    }

    #[test]
    fn size_cap_rolls_even_without_a_safe_boundary() {
        let dir = TempDir::new("cap");
        let mut recorder = Recorder::start(&config(&dir.0, 1, 10), header()).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..200 {
            recorder.audio(&ramp(4_800, i * 4_800), false);
            assert!(recorder.control().sync(WAIT));
            for (seq, pair) in pairs(&dir.0) {
                seen.insert(seq);
                assert!(pair_bytes(&pair) <= 500_000, "pair {seq} over its cap");
            }
            assert!(regular_bytes(&dir.0) <= 1_000_000);
        }
        let found = pairs(&dir.0);
        let open = *found.keys().last().unwrap();
        assert!(seen.len() >= 3, "{seen:?}");
        for (seq, pair) in &found {
            if *seq == open {
                continue;
            }
            let end = lines(pair.1.as_ref().unwrap()).pop().unwrap();
            assert_eq!(end["event"], "end");
            assert_eq!(end["reason"], "max_size", "pair {seq}");
        }
        assert!(recorder.finish(WAIT));
    }

    #[test]
    fn disk_use_stays_under_max_total_mb_and_oldest_go_first() {
        const CHUNK: usize = 48_000;
        let dir = TempDir::new("budget");
        let mut recorder = Recorder::start(&config(&dir.0, 10, 60), header()).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        let mut sent = 0;
        let mut i = 0;
        while sent < 12_500_000 {
            let at = recorder.position();
            recorder.audio(&ramp(CHUNK, i), true);
            recorder.event(RecordEvent::Frame {
                at: at + 100,
                level: 4,
                snr_db: 27.1,
                cfo_hz: 0.04,
                payload_len: 150,
                payload_crc32: Some(0x1070_9edd),
                decompress_error: false,
            });
            recorder.event(RecordEvent::TxOn { at: at + 200 });
            recorder.event(RecordEvent::TxOff { at: at + 300 });
            assert!(recorder.control().sync(WAIT));
            seen.extend(pairs(&dir.0).into_keys());
            let used = regular_bytes(&dir.0);
            assert!(used <= 10_000_000, "{used} bytes after {sent} samples");
            sent += CHUNK;
            i += 1;
        }
        let survivors: Vec<u64> = pairs(&dir.0).into_keys().collect();
        assert!(seen.len() >= 2, "{seen:?}");
        assert!(!survivors.contains(&1), "the first pair was pruned");
        let newest: Vec<u64> = seen
            .iter()
            .rev()
            .take(survivors.len())
            .rev()
            .copied()
            .collect();
        assert_eq!(survivors, newest, "the newest pairs survive");
        assert!(recorder.finish(WAIT));
    }

    #[test]
    fn pruning_deletes_only_this_features_regular_files() {
        let dir = TempDir::new("foreign");
        fs::create_dir_all(&dir.0).unwrap();
        let notes = dir.0.join("notes.txt");
        fs::write(&notes, "keep me").unwrap();
        let foreign = [
            dir.0.join("coppa-rx-notes.wav"),
            dir.0.join("coppa-rx-20200101T000000Z-000001.wav.bak"),
        ];
        for path in &foreign {
            fs::write(path, vec![0u8; 100_000]).unwrap();
        }
        #[cfg(unix)]
        let link = {
            let link = dir.0.join("coppa-rx-20200101T000000Z-000002.wav");
            std::os::unix::fs::symlink(&notes, &link).unwrap();
            link
        };
        let mut recorder = Recorder::start(&config(&dir.0, 1, 10), header()).unwrap();
        // The link exists only on Unix, so read our first sequence rather
        // than assume it.
        let first_name = recorder.first_file().file_name().unwrap();
        let (first, _) = parse_recording_name(first_name.to_str().unwrap()).unwrap();
        #[cfg(unix)]
        assert_eq!(first, 3, "the link's name advances numbering past it");
        for i in 0..150 {
            recorder.audio(&ramp(4_800, i * 4_800), true);
        }
        assert!(recorder.control().sync(WAIT));
        assert!(recorder.finish(WAIT));
        let found = pairs(&dir.0);
        assert!(*found.keys().last().unwrap() > first + 1, "{found:?}");
        assert!(
            !found.contains_key(&first),
            "our own oldest pair was pruned"
        );
        assert_eq!(fs::read_to_string(&notes).unwrap(), "keep me");
        for path in &foreign {
            assert!(path.exists(), "{}", path.display());
        }
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn startup_prunes_recordings_left_by_an_earlier_run() {
        let dir = TempDir::new("startup");
        fs::create_dir_all(&dir.0).unwrap();
        for (seq, stamp) in [
            (7, "20261222T180000Z"),
            (8, "20261222T170000Z"),
            (9, "20200101T000000Z"),
        ] {
            let base = dir.0.join(format!("coppa-rx-{stamp}-{seq:06}"));
            let wav = File::create(base.with_extension("wav")).unwrap();
            wav.set_len(3_999_000).unwrap();
            fs::write(base.with_extension("jsonl"), vec![b'x'; 1_000]).unwrap();
        }
        let recorder = Recorder::start(&config(&dir.0, 10, 10), header()).unwrap();
        let found = pairs(&dir.0);
        assert_eq!(found.keys().copied().collect::<Vec<_>>(), [9, 10]);
        let name = recorder.first_file().file_name().unwrap().to_str().unwrap();
        assert_eq!(
            parse_recording_name(name),
            Some((10, RecordingFileKind::Wav))
        );
        assert!(recorder.finish(WAIT));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn full_queue_drops_audio_zero_fills_and_marks_the_gap() {
        const CHUNK: usize = 960;
        let dir = TempDir::new("gap");
        let mut recorder =
            Recorder::start_held(&config(&dir.0, 1000, 10), header(), 4_800).unwrap();
        let mut offered = Vec::new();
        for i in 0..10 {
            let chunk = ramp(CHUNK, i * CHUNK);
            let began = std::time::Instant::now();
            recorder.audio(&chunk, true);
            assert!(began.elapsed() < Duration::from_millis(50));
            offered.push(chunk);
        }
        assert_eq!(recorder.queued_samples(), 4_800);
        recorder.release_hold();
        assert!(recorder.control().sync(WAIT));
        let last = ramp(CHUNK, 10 * CHUNK);
        recorder.audio(&last, true);
        offered.push(last);
        assert!(recorder.control().sync(WAIT));
        let wav = recorder.first_file().to_path_buf();
        assert!(recorder.finish(WAIT));

        let samples = wav_samples(&wav);
        assert_eq!(samples.len(), 11 * CHUNK);
        for (i, chunk) in offered.iter().enumerate() {
            let got = &samples[i * CHUNK..(i + 1) * CHUNK];
            if (5..10).contains(&i) {
                assert!(got.iter().all(|&s| s == 0), "chunk {i} is zero-filled");
            } else {
                let want: Vec<i16> = chunk.iter().map(|&s| to_i16(s)).collect();
                assert_eq!(got, want.as_slice(), "chunk {i}");
            }
        }
        let gaps: Vec<serde_json::Value> = lines(&wav.with_extension("jsonl"))
            .into_iter()
            .filter(|l| l["event"] == "gap")
            .collect();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0]["sample"], 4_800);
        assert_eq!(gaps[0]["samples"], 4_800);
        assert_eq!(gaps[0]["reason"], "queue_full");
    }

    #[test]
    fn a_gap_still_pending_at_shutdown_is_zero_filled_and_logged() {
        const CHUNK: usize = 960;
        let dir = TempDir::new("gap-tail");
        let mut recorder =
            Recorder::start_held(&config(&dir.0, 1000, 10), header(), 4_800).unwrap();
        // Chunks 5..10 find the queue full, and no later chunk carries
        // their gap to the writer before shutdown.
        for i in 0..10 {
            recorder.audio(&ramp(CHUNK, i * CHUNK), true);
        }
        assert_eq!(recorder.queued_samples(), 4_800);
        let wav = recorder.first_file().to_path_buf();
        assert!(recorder.finish(WAIT));

        let samples = wav_samples(&wav);
        assert_eq!(samples.len(), 10 * CHUNK);
        assert!(samples[5 * CHUNK..].iter().all(|&s| s == 0));
        let log = lines(&wav.with_extension("jsonl"));
        let gaps: Vec<&serde_json::Value> = log.iter().filter(|l| l["event"] == "gap").collect();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0]["sample"], 4_800);
        assert_eq!(gaps[0]["samples"], 4_800);
        assert_eq!(log.last().unwrap()["event"], "end");
    }

    /// Records WARN events as `message key=value` text.
    struct WarnLines(Arc<Mutex<Vec<String>>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnLines {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() != tracing::Level::WARN {
                return;
            }
            let mut visitor = WarnVisitor::default();
            event.record(&mut visitor);
            let mut line = visitor.message;
            for (key, value) in visitor.fields {
                line.push_str(&format!(" {key}={value}"));
            }
            lock(&self.0).push(line);
        }
    }

    #[derive(Default)]
    struct WarnVisitor {
        message: String,
        fields: Vec<(String, String)>,
    }

    impl tracing::field::Visit for WarnVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            } else {
                self.fields
                    .push((field.name().to_string(), format!("{value:?}")));
            }
        }
    }

    #[test]
    fn write_failure_stops_recording_and_reports_once() {
        use tracing_subscriber::layer::SubscriberExt;
        static KEEP_MULTI_DISPATCH: std::sync::OnceLock<tracing::Dispatch> =
            std::sync::OnceLock::new();
        KEEP_MULTI_DISPATCH
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
        let captured: Arc<Mutex<Vec<String>>> = Arc::default();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(WarnLines(Arc::clone(&captured))),
        );

        let dir = TempDir::new("fault");
        let mut recorder =
            Recorder::start_with_write_fault(&config(&dir.0, 1000, 10), header()).unwrap();
        let wav = recorder.first_file().to_path_buf();
        let mut polls = 0;
        while !recorder.is_stopped() {
            assert!(polls < 500, "the write fault never stopped the recorder");
            recorder.audio(&ramp(4_800, 0), true);
            std::thread::sleep(Duration::from_millis(10));
            polls += 1;
        }
        for _ in 0..10 {
            recorder.audio(&ramp(4_800, 0), true);
            recorder.event(RecordEvent::TxOn { at: 0 });
        }
        assert_eq!(recorder.queued_samples(), 0);
        assert!(!recorder.control().sync(Duration::from_millis(100)));
        let warns = lock(&captured).clone();
        let stopped: Vec<&String> = warns
            .iter()
            .filter(|l| l.starts_with("Recording stopped"))
            .collect();
        assert_eq!(stopped.len(), 1, "{warns:?}");
        assert_eq!(
            stopped[0],
            &format!(
                "Recording stopped; coppad keeps running without it. Restart coppad to record again \
                 path={} error=No space left on device (injected write fault)",
                wav.display()
            )
        );
        assert!(!recorder.finish(Duration::from_millis(100)));
    }
}
