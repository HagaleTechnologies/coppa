//! COP-136: `coppa-bench compare hardware`, one grid cell through an external
//! channel simulator.
//!
//! The harness attaches to two coppad stations that are already running and
//! whose audio runs through a hardware channel simulator the operator has set
//! by hand. It talks only to their VARA-style TCP ports, sends the same seeded
//! payload as the library and black-box trials of the same cell, scores it the
//! same way, and appends one row per trial to `<out-dir>/hardware.csv`.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};

use super::blackbox::tnc::{self, vara, Host};
use super::blackbox::{guard, score};
use super::grid::{Cell, Channel, SIZES, SNRS_DB};

/// The hardware CSV header (COP-136 Design section 3).
pub const CSV_HEADER: &str = "setup,simulator,noise_bandwidth_hz,mode,version_reply,channel,snr_db,size_bytes,trial,seed,cap_s,outcome,connect_s,delivered_bytes,exact,transfer_s,net_bytes_per_min,drops,wall_s,payload_crc32,started_unix_s";
/// The number of fields in [`CSV_HEADER`] and in every hardware CSV row.
pub const CSV_COLUMNS: usize = 21;

/// The CSV file name inside the out-dir.
pub const CSV_FILE: &str = "hardware.csv";

/// How long the harness waits for each station's `OK` to `ABORT`.
const ABORT_WAIT: Duration = Duration::from_secs(5);
/// B's data port counts as drained after this long with no byte.
const DRAIN_QUIET: Duration = Duration::from_millis(200);
/// The longest drain of B's data port before a dial.
const DRAIN_MAX: Duration = Duration::from_secs(5);

/// Flags of `coppa-bench compare hardware`.
#[derive(Debug, Clone, clap::Args)]
pub struct HardwareArgs {
    /// Setup file describing the simulator and both stations (example:
    /// tools/compare/hardware-setup.example.toml)
    #[arg(long)]
    pub setup: PathBuf,
    /// Station A's VARA-style command port, HOST:PORT. Station A dials
    #[arg(long)]
    pub station_a: String,
    /// Station A's data port, HOST:PORT. Default: the command port + 1
    #[arg(long, value_name = "A_DATA")]
    pub station_a_data: Option<String>,
    /// Station B's VARA-style command port, HOST:PORT. Station B listens
    #[arg(long)]
    pub station_b: String,
    /// Station B's data port, HOST:PORT. Default: the command port + 1
    #[arg(long, value_name = "B_DATA")]
    pub station_b_data: Option<String>,
    /// The channel the simulator is set to now (wgn, mpg, mpp)
    #[arg(long, value_parser = parse_channel)]
    pub channel: Channel,
    /// The SNR in dB the simulator is set to now (30, 25, 20, 15, 10, 5, 0)
    #[arg(long, value_parser = parse_snr)]
    pub snr: i32,
    /// Transfer size in bytes (2048, 16384)
    #[arg(long, value_parser = parse_size)]
    pub size: usize,
    /// Trials for this cell, counting the ones already recorded
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=65_536))]
    pub trials: u32,
    /// Seed of trial 0 of cell 0 (decimal or 0x-prefixed hex)
    #[arg(long, default_value = "0x17000000", value_parser = super::blackbox::parse_seed)]
    pub seed_base: u64,
    /// Quiet seconds between trials, after both sessions are aborted
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(0..=600))]
    pub settle_s: u64,
    /// Where hardware.csv and the setup copy go. Default: results/compare in
    /// the repository
    #[arg(long)]
    pub out_dir: Option<PathBuf>,
}

fn parse_channel(s: &str) -> Result<Channel, String> {
    Channel::parse(s).ok_or_else(|| format!("unknown channel '{s}' (expected wgn, mpg or mpp)"))
}

fn parse_snr(s: &str) -> Result<i32, String> {
    let v: i32 = s
        .trim()
        .parse()
        .map_err(|_| format!("invalid SNR '{s}' (expected one of {SNRS_DB:?})"))?;
    if SNRS_DB.contains(&v) {
        Ok(v)
    } else {
        Err(format!("SNR {v} dB is off the grid {SNRS_DB:?}"))
    }
}

fn parse_size(s: &str) -> Result<usize, String> {
    let v: usize = s
        .trim()
        .parse()
        .map_err(|_| format!("invalid size '{s}' (expected one of {SIZES:?})"))?;
    if SIZES.contains(&v) {
        Ok(v)
    } else {
        Err(format!("size {v} is off the grid {SIZES:?}"))
    }
}

/// One hardware-simulator bench, described once (COP-136 Design section 2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    /// Slug naming this bench in every row and in the setup copy's file name.
    pub name: String,
    /// Simulator model and firmware.
    pub simulator: String,
    /// The simulator's noise bandwidth setting in Hz.
    pub noise_bandwidth_hz: u32,
    /// The `[engine] profile` both coppads run.
    pub mode: String,
    /// Station A's MYCALL.
    pub call_a: String,
    /// Station B's MYCALL.
    pub call_b: String,
    /// Station A's host, operating system and sound card.
    pub station_a: String,
    /// Station B's host, operating system and sound card.
    pub station_b: String,
    /// How the TX level into each simulator port was set.
    pub level_calibration: String,
    /// Free text; may be empty.
    pub notes: String,
}

impl Setup {
    /// Read, parse and validate a setup file. Returns the setup and its text
    /// with CRLF line endings normalized to LF, the bytes the harness copies.
    ///
    /// # Errors
    ///
    /// The file cannot be read, has a missing or unknown key, a value with a
    /// comma, CR or LF, an empty required value, or a name that is not a slug.
    pub fn load(path: &Path) -> Result<(Setup, String)> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let text = normalize(&raw);
        let setup: Setup =
            toml::from_str(&text).map_err(|e| anyhow!("{}: {}", path.display(), e.message()))?;
        setup
            .validate()
            .map_err(|e| anyhow!("{}: {e}", path.display()))?;
        Ok((setup, text))
    }

    fn fields(&self) -> [(&'static str, &str); 9] {
        [
            ("name", &self.name),
            ("simulator", &self.simulator),
            ("mode", &self.mode),
            ("call_a", &self.call_a),
            ("call_b", &self.call_b),
            ("station_a", &self.station_a),
            ("station_b", &self.station_b),
            ("level_calibration", &self.level_calibration),
            ("notes", &self.notes),
        ]
    }

    fn validate(&self) -> std::result::Result<(), String> {
        let slug = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        if self.name.is_empty()
            || self.name.len() > 32
            || !self.name.chars().all(|c| slug(c) || c == '-')
            || !self.name.starts_with(slug)
        {
            return Err("`name` must be 1 to 32 characters of a-z, 0-9 and '-', starting with a letter or digit".to_string());
        }
        for (key, value) in self.fields() {
            if value.contains([',', '\r', '\n']) {
                return Err(format!("`{key}` must not contain a comma, CR or LF"));
            }
            if key != "notes" && value.trim().is_empty() {
                return Err(format!("`{key}` must not be empty"));
            }
        }
        for (key, call) in [("call_a", &self.call_a), ("call_b", &self.call_b)] {
            coppa_protocol::mac::Callsign::new(call)
                .map_err(|e| format!("`{key}` is not a callsign coppad accepts: {e}"))?;
        }
        if !(1..=24_000).contains(&self.noise_bandwidth_hz) {
            return Err("`noise_bandwidth_hz` must be 1 to 24000".to_string());
        }
        Ok(())
    }
}

/// CRLF and lone CR to LF, as `.gitattributes` pins `results/compare/**`.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The four VARA-style ports of the two stations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stations {
    /// Station A's command port; A dials.
    pub a_command: String,
    /// Station A's data port.
    pub a_data: String,
    /// Station B's command port; B listens.
    pub b_command: String,
    /// Station B's data port.
    pub b_data: String,
}

impl Stations {
    /// The stations a `compare hardware` invocation names.
    ///
    /// # Errors
    ///
    /// A data port is omitted and its command address has no numeric port
    /// below 65535.
    pub fn from_args(args: &HardwareArgs) -> Result<Self> {
        let data = |command: &str, data: &Option<String>| match data {
            Some(d) => Ok(d.clone()),
            None => next_port(command),
        };
        Ok(Self {
            a_command: args.station_a.clone(),
            a_data: data(&args.station_a, &args.station_a_data)?,
            b_command: args.station_b.clone(),
            b_data: data(&args.station_b, &args.station_b_data)?,
        })
    }
}

/// `HOST:PORT` to `HOST:PORT+1`, the VARA-style data port convention.
fn next_port(command: &str) -> Result<String> {
    let (host, port) = command
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("{command}: expected HOST:PORT"))?;
    let port: u16 = port
        .parse()
        .map_err(|_| anyhow!("{command}: expected HOST:PORT"))?;
    let data = port
        .checked_add(1)
        .ok_or_else(|| anyhow!("{command}: no data port above 65535; pass it explicitly"))?;
    Ok(format!("{host}:{data}"))
}

/// The cap of a trial: 600 s for 2 KB and 1800 s for 16 KB, as the
/// black-box self-test uses.
#[must_use]
pub fn cap_for(size_bytes: usize) -> Duration {
    Duration::from_secs(if size_bytes == 2048 { 600 } else { 1800 })
}

/// "MPG, 20 dB, 2 KB".
#[must_use]
pub fn cell_label(cell: Cell) -> String {
    format!(
        "{}, {} dB, {} KB",
        cell.channel.name().to_uppercase(),
        cell.snr_db,
        cell.size_bytes / 1024
    )
}

/// What one trial measured.
#[derive(Debug, Clone, PartialEq)]
pub struct TrialRecord {
    /// The grid cell.
    pub cell: Cell,
    /// Trial number within the cell.
    pub trial: u32,
    /// The trial's seed.
    pub seed: u64,
    /// The cap in seconds.
    pub cap_s: u64,
    /// `complete`, `cap`, `drop` or `no_connect`.
    pub outcome: &'static str,
    /// Seconds from the start to `CONNECTED`, or `None` when the dial failed.
    pub connect_s: Option<f64>,
    /// Payload bytes received in order before the first wrong byte.
    pub delivered_bytes: usize,
    /// Whether the received bytes equal the payload.
    pub exact: bool,
    /// Seconds from the payload write to the end of the transfer.
    pub transfer_s: f64,
    /// `delivered_bytes` per minute of `transfer_s`.
    pub net_bytes_per_min: f64,
    /// 1 for a `drop`, else 0.
    pub drops: usize,
    /// Seconds from the start to the end of the transfer.
    pub wall_s: f64,
    /// `score::payload_crc32` of the trial payload.
    pub payload_crc32: String,
    /// The trial's start in Unix seconds.
    pub started_unix_s: u64,
}

impl TrialRecord {
    /// The trial's CSV line, LF-terminated, in [`CSV_HEADER`] order.
    #[must_use]
    pub fn csv_line(&self, setup: &Setup, version_reply: &str) -> String {
        let connect = self
            .connect_s
            .map(|s| format!("{s:.3}"))
            .unwrap_or_default();
        format!(
            "{},{},{},{},{},{},{},{},{},0x{:x},{},{},{},{},{},{:.3},{:.3},{},{:.3},{},{}\n",
            setup.name,
            setup.simulator,
            setup.noise_bandwidth_hz,
            setup.mode,
            version_reply,
            self.cell.channel.name(),
            self.cell.snr_db,
            self.cell.size_bytes,
            self.trial,
            self.seed,
            self.cap_s,
            self.outcome,
            connect,
            self.delivered_bytes,
            self.exact,
            self.transfer_s,
            self.net_bytes_per_min,
            self.drops,
            self.wall_s,
            self.payload_crc32,
            self.started_unix_s,
        )
    }

    /// The progress line printed after the trial.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut out = format!(
            "trial {} (seed 0x{:x}): {}, {} bytes",
            self.trial, self.seed, self.outcome, self.delivered_bytes
        );
        if let Some(connect) = self.connect_s {
            let _ = write!(out, ", connect {connect:.1} s");
        }
        let _ = write!(out, ", wall {:.1} s", self.wall_s);
        out
    }
}

/// Connect to one station's command and data ports. Dropping the host resets
/// the data connection, so the station frees that data-port slot even though
/// it never writes to it. coppad before 0.22.0 kept the slot of every cleanly
/// closed data connection on a station that only sends, and dropped new ones
/// once its 16 slots were taken (fixed by COP-337). The reset stays so the
/// harness also works against those stations.
fn attach(command: &str, data: &str) -> Result<Host> {
    let host = Host::connect(command, data)?;
    host.reset_data_on_drop()?;
    Ok(host)
}

/// Discard whatever B's data port holds until it has been quiet for 200 ms,
/// at most 5 s, so a previous session's late bytes are never scored.
fn drain(host: &mut Host) -> Result<usize> {
    let start = Instant::now();
    let mut quiet_since = Instant::now();
    let mut discarded = 0;
    let mut bytes = [0u8; 4096];
    while start.elapsed() < DRAIN_MAX && quiet_since.elapsed() < DRAIN_QUIET {
        let n = host.receive_data(&mut bytes)?;
        if n > 0 {
            discarded += n;
            quiet_since = Instant::now();
        }
    }
    Ok(discarded)
}

/// Send `ABORT` and wait up to 5 s for its `OK`.
fn abort(host: &mut Host) -> Result<()> {
    host.command("ABORT")?;
    host.wait_for("OK", ABORT_WAIT)?;
    Ok(())
}

/// The part of a trial between the drain and the aborts.
struct Transfer {
    outcome: &'static str,
    connect_s: Option<f64>,
    delivered_bytes: usize,
    exact: bool,
    transfer_s: f64,
}

fn transfer(
    host_a: &mut Host,
    host_b: &mut Host,
    calls: (&str, &str),
    payload: &[u8],
    cap: Duration,
    start: Instant,
) -> Result<Transfer> {
    let mut result = Transfer {
        outcome: "no_connect",
        connect_s: None,
        delivered_bytes: 0,
        exact: false,
        transfer_s: 0.0,
    };
    vara::listen(host_b, calls.1).context("station B refused LISTEN")?;
    // A refused MYCALL is a setup error, not a measured no_connect.
    host_a.command(&format!("MYCALL {}", calls.0))?;
    host_a
        .wait_for("OK", Duration::from_secs(5))
        .context("station A refused MYCALL")?;
    if vara::dial(host_a, calls.0, calls.1).is_err() {
        return Ok(result);
    }
    result.connect_s = Some(start.elapsed().as_secs_f64());
    result.outcome = "cap";
    let write_time = Instant::now();
    host_a.send_data(payload)?;
    let deadline = write_time + cap;
    let mut received = Vec::new();
    let mut answerer_connected = false;
    let mut bytes = [0u8; 4096];
    while Instant::now() < deadline && received.len() < payload.len() {
        let n = match host_b.receive_data(&mut bytes) {
            Ok(n) => n,
            Err(_) => {
                result.outcome = "drop";
                break;
            }
        };
        received.extend_from_slice(&bytes[..n]);
        if received.len() >= payload.len() {
            break;
        }
        // Either station's session ending ends the trial: B's data
        // connection stays open when B reports DISCONNECTED.
        if tnc::session_ended(host_a, host_b, &mut answerer_connected)? {
            result.outcome = "drop";
            break;
        }
    }
    result.delivered_bytes = score::stream_delivered(&received, payload);
    result.transfer_s = write_time.elapsed().as_secs_f64();
    result.exact = received == payload;
    if result.exact {
        result.outcome = "complete";
    }
    Ok(result)
}

/// Run one trial against two attached stations: fresh connections, a drain
/// of B's data port, `LISTEN` on B, a dial from A, the seeded payload from A
/// to B until it is complete, a session ends or `cap` passes, and then
/// `ABORT` to both stations on every path.
///
/// # Errors
///
/// Only a harness-side I/O failure, such as a station that cannot be
/// reached; a failed dial is a `no_connect` record.
pub fn run_trial(
    stations: &Stations,
    calls: (&str, &str),
    cell: Cell,
    trial: u32,
    seed: u64,
    cap: Duration,
) -> Result<TrialRecord> {
    let payload = score::trial_payload(seed, cell.size_bytes);
    let started_unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut host_a = attach(&stations.a_command, &stations.a_data)
        .with_context(|| format!("station A {}", stations.a_command))?;
    let mut host_b = attach(&stations.b_command, &stations.b_data)
        .with_context(|| format!("station B {}", stations.b_command))?;
    let mut start = Instant::now();
    let result = drain(&mut host_b).and_then(|discarded| {
        if discarded > 0 {
            eprintln!("compare hardware: discarded {discarded} bytes on station B's data port before the dial");
        }
        // Timed from LISTEN, as the black-box trials are, so the drain
        // does not count toward connect_s or wall_s.
        start = Instant::now();
        transfer(&mut host_a, &mut host_b, calls, &payload, cap, start)
    });
    let wall_s = start.elapsed().as_secs_f64();
    // On every path, so neither session outlives the trial.
    for (name, host) in [("A", &mut host_a), ("B", &mut host_b)] {
        if let Err(e) = abort(host) {
            eprintln!("compare hardware: warning: station {name}: ABORT: {e:#}");
        }
    }
    let t = result?;
    let net_bytes_per_min = if t.transfer_s > 0.0 {
        t.delivered_bytes as f64 * 60.0 / t.transfer_s
    } else {
        0.0
    };
    Ok(TrialRecord {
        cell,
        trial,
        seed,
        cap_s: cap.as_secs(),
        outcome: t.outcome,
        connect_s: t.connect_s,
        delivered_bytes: t.delivered_bytes,
        exact: t.exact,
        transfer_s: t.transfer_s,
        net_bytes_per_min,
        drops: usize::from(t.outcome == "drop"),
        wall_s,
        payload_crc32: score::payload_crc32(&payload),
        started_unix_s,
    })
}

/// Connect to one station and read its `VERSION` reply.
fn station_version(name: &str, command: &str, data: &str) -> Result<String> {
    let mut host = attach(command, data)
        .map_err(|e| anyhow!("station {name} {command}: {e:#}; no trial recorded"))?;
    let reply = vara::version(&mut host)
        .map_err(|e| anyhow!("station {name} {command}: {e:#}; no trial recorded"))?;
    if reply.contains(',') {
        bail!("station {name} {command}: the VERSION reply {reply:?} contains a comma, which the CSV cannot hold; no trial recorded");
    }
    Ok(reply)
}

/// Check an existing hardware CSV and return its rows.
fn read_rows(path: &Path) -> Result<Vec<Vec<String>>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut lines = text.lines();
    if lines.next() != Some(CSV_HEADER) {
        bail!("{}: not a hardware CSV header", path.display());
    }
    lines
        .enumerate()
        .map(|(i, row)| {
            let fields: Vec<String> = row.split(',').map(str::to_string).collect();
            if fields.len() == CSV_COLUMNS {
                Ok(fields)
            } else {
                Err(anyhow!(
                    "{}: row {} does not have {CSV_COLUMNS} fields",
                    path.display(),
                    i + 2
                ))
            }
        })
        .collect()
}

/// Trials of `cell` that `setup` already recorded, each checked against this
/// run's seed and version reply.
fn recorded_trials(
    rows: &[Vec<String>],
    csv: &Path,
    setup: &Setup,
    cell: Cell,
    seed_base: u64,
    version_reply: &str,
) -> Result<Vec<u32>> {
    let mut trials = Vec::new();
    let name = setup.name.as_str();
    let bandwidth = setup.noise_bandwidth_hz.to_string();
    for fields in rows.iter().filter(|fields| fields[0] == name) {
        // Every row of a setup describes one bench and one coppad version,
        // whatever its cell, so a setup's rows can be read together.
        let row_label = format!("{}, {} dB, {} B", fields[5], fields[6], fields[7]);
        if (fields[1].as_str(), fields[2].as_str(), fields[3].as_str())
            != (
                setup.simulator.as_str(),
                bandwidth.as_str(),
                setup.mode.as_str(),
            )
        {
            bail!(
                "{}: setup {name} is already recorded with simulator {}, {} Hz, {} (row {} of {row_label}); give the changed setup a new name",
                csv.display(),
                fields[1],
                fields[2],
                fields[3],
                fields[8]
            );
        }
        if fields[4] != version_reply {
            let label = Channel::parse(&fields[5])
                .zip(fields[6].parse().ok())
                .zip(fields[7].parse().ok())
                .map_or(row_label, |((channel, snr_db), size_bytes)| {
                    cell_label(Cell {
                        channel,
                        snr_db,
                        size_bytes,
                    })
                });
            bail!(
                "{}: trial {} of {label} in setup {name} was recorded with {}, but the stations answer {version_reply}; record the new version under a new setup name",
                csv.display(),
                fields[8],
                fields[4]
            );
        }
        if Channel::parse(&fields[5]) != Some(cell.channel)
            || fields[6].parse::<i32>().ok() != Some(cell.snr_db)
            || fields[7].parse::<usize>().ok() != Some(cell.size_bytes)
        {
            continue;
        }
        let label = cell_label(cell);
        let trial: u32 = fields[8].parse().map_err(|_| {
            anyhow!(
                "{}: trial {:?} of {label} in setup {name} is not a number",
                csv.display(),
                fields[8]
            )
        })?;
        let seed = cell
            .seed(seed_base, trial as usize)
            .ok_or_else(|| anyhow!("trial {trial} is beyond the cell's seed range"))?;
        if fields[9] != format!("0x{seed:x}") {
            bail!(
                "{}: trial {trial} of {label} in setup {name} was recorded with seed {}, but this run's seed is 0x{seed:x}; pass the --seed-base that recorded it",
                csv.display(),
                fields[9]
            );
        }
        trials.push(trial);
    }
    Ok(trials)
}

/// `coppa-bench compare hardware`: record the pending trials of one cell.
///
/// Every refusal happens before the first trial and before any file is
/// written.
///
/// # Errors
///
/// A refusal (bad setup, unreachable or mismatched stations, a foreign
/// modem inside the repository, a changed setup under a recorded name, a
/// foreign CSV, a recorded row with another seed or version) or an I/O error.
pub fn run(args: &HardwareArgs) -> Result<()> {
    let (setup, text) = Setup::load(&args.setup)?;
    let out_dir = args.out_dir.clone().unwrap_or_else(super::default_out_dir);
    let csv = out_dir.join(CSV_FILE);
    let rows = read_rows(&csv)?;
    let copy = out_dir.join(format!("hardware-setup-{}.toml", setup.name));
    let copy_exists = match std::fs::read_to_string(&copy) {
        Ok(recorded) => {
            if normalize(&recorded) != text {
                bail!(
                    "setup {} is already recorded in {} with different contents; give the changed setup a new name",
                    setup.name,
                    copy.display()
                );
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("reading {}", copy.display())),
    };
    eprintln!(
        "compare hardware: setup {}: {}, {} Hz noise bandwidth, {}",
        setup.name, setup.simulator, setup.noise_bandwidth_hz, setup.mode
    );
    let stations = Stations::from_args(args)?;
    let port = |addr: &str| addr.rsplit_once(':').map_or(addr, |(_, p)| p).to_string();
    let reply_a = station_version("A", &stations.a_command, &stations.a_data)?;
    eprintln!(
        "compare hardware: station A {}/{}: {reply_a}",
        stations.a_command,
        port(&stations.a_data)
    );
    let reply_b = station_version("B", &stations.b_command, &stations.b_data)?;
    eprintln!(
        "compare hardware: station B {}/{}: {reply_b}",
        stations.b_command,
        port(&stations.b_data)
    );
    if reply_a != reply_b {
        bail!("the stations answer different versions (A: {reply_a}, B: {reply_b}); no trial recorded");
    }
    guard::check(&out_dir, "vara", Some(&reply_a))?;
    let cell = Cell {
        channel: args.channel,
        snr_db: args.snr,
        size_bytes: args.size,
    };
    let label = cell_label(cell);
    let recorded = recorded_trials(&rows, &csv, &setup, cell, args.seed_base, &reply_a)?;
    let pending: Vec<u32> = (0..args.trials).filter(|t| !recorded.contains(t)).collect();
    let done = args.trials as usize - pending.len();
    if pending.is_empty() {
        eprintln!(
            "compare hardware: cell {label}: {} trials, {done} recorded, 0 to run",
            args.trials
        );
        return Ok(());
    }
    eprintln!(
        "compare hardware: cell {label}: {} trials, {done} recorded, {} to run. The simulator must be set to {} at {} dB now.",
        args.trials,
        pending.len(),
        cell.channel.name().to_uppercase(),
        cell.snr_db
    );
    std::fs::create_dir_all(&out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    if !copy_exists {
        std::fs::write(&copy, &text).with_context(|| format!("writing {}", copy.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&csv)
        .with_context(|| format!("opening {}", csv.display()))?;
    if file.metadata()?.len() == 0 {
        file.write_all(format!("{CSV_HEADER}\n").as_bytes())?;
        file.sync_all()?;
    }
    let cap = cap_for(cell.size_bytes);
    let calls = (setup.call_a.as_str(), setup.call_b.as_str());
    for (i, &trial) in pending.iter().enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(args.settle_s));
        }
        let seed = cell
            .seed(args.seed_base, trial as usize)
            .ok_or_else(|| anyhow!("trial {trial} is beyond the cell's seed range"))?;
        let record = run_trial(&stations, calls, cell, trial, seed, cap)?;
        file.write_all(record.csv_line(&setup, &reply_a).as_bytes())
            .with_context(|| format!("writing {}", csv.display()))?;
        file.sync_all()?;
        eprintln!("compare hardware: {}", record.summary());
    }
    eprintln!(
        "compare hardware: wrote {} rows to {}",
        pending.len(),
        csv.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_setup(tag: &str, body: &str) -> (PathBuf, impl Drop) {
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir =
            std::env::temp_dir().join(format!("coppa-hardware-unit-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("setup.toml");
        std::fs::write(&path, body).unwrap();
        (path, Remove(dir))
    }

    const VALID: &str = r#"name = "ionos-1"
simulator = "Teensy IONOS HF rev 2.03"
noise_bandwidth_hz = 3000
mode = "HF_STANDARD"
call_a = "N0AAA"
call_b = "N0BBB"
station_a = "laptop A"
station_b = "laptop B"
level_calibration = "TUNE 20"
notes = ""
"#;

    #[test]
    fn cap_follows_the_size() {
        assert_eq!(cap_for(2048), Duration::from_secs(600));
        assert_eq!(cap_for(16384), Duration::from_secs(1800));
        for size in SIZES {
            assert!(cap_for(size) >= Duration::from_secs(600));
        }
    }

    #[test]
    fn setup_missing_key_is_named() {
        let body = VALID.replace("noise_bandwidth_hz = 3000\n", "");
        let (path, _dir) = write_setup("missing", &body);
        let error = Setup::load(&path).unwrap_err().to_string();
        assert!(
            error.contains("missing field `noise_bandwidth_hz`"),
            "{error}"
        );
        assert!(error.starts_with(&path.display().to_string()), "{error}");
    }

    #[test]
    fn setup_unknown_key_is_refused() {
        let body = format!("{VALID}antenna = \"dipole\"\n");
        let (path, _dir) = write_setup("unknown", &body);
        let error = Setup::load(&path).unwrap_err().to_string();
        assert!(error.contains("unknown field `antenna`"), "{error}");
    }

    #[test]
    fn setup_field_with_a_comma_is_refused() {
        let body = VALID.replace("Teensy IONOS HF rev 2.03", "Teensy, IONOS");
        let (path, _dir) = write_setup("comma", &body);
        let error = Setup::load(&path).unwrap_err().to_string();
        assert!(
            error.contains("`simulator` must not contain a comma, CR or LF"),
            "{error}"
        );
        let body = VALID.replace("notes = \"\"", "notes = \"\"\"one\ntwo\"\"\"");
        let (path, _dir) = write_setup("newline", &body);
        let error = Setup::load(&path).unwrap_err().to_string();
        assert!(
            error.contains("`notes` must not contain a comma, CR or LF"),
            "{error}"
        );
        let body = VALID.replace("call_a = \"N0AAA\"", "call_a = \"\"");
        let (path, _dir) = write_setup("empty", &body);
        let error = Setup::load(&path).unwrap_err().to_string();
        assert!(error.contains("`call_a` must not be empty"), "{error}");
    }

    #[test]
    fn setup_callsign_coppad_refuses_is_refused() {
        for bad in ["N0AAA_TEST", "N0AAAAAAA", " N0AAA"] {
            let body = VALID.replace("call_b = \"N0BBB\"", &format!("call_b = {bad:?}"));
            let (path, _dir) = write_setup("call", &body);
            let error = Setup::load(&path).unwrap_err().to_string();
            assert!(
                error.contains("`call_b` is not a callsign coppad accepts"),
                "{bad:?}: {error}"
            );
        }
    }

    #[test]
    fn setup_name_must_be_a_slug() {
        for bad in [
            "Ionos",
            "-ionos",
            "",
            "ionos 1",
            "a23456789012345678901234567890123",
        ] {
            let body = VALID.replace("\"ionos-1\"", &format!("{bad:?}"));
            let (path, _dir) = write_setup("slug", &body);
            let error = Setup::load(&path).unwrap_err().to_string();
            assert!(
                error.contains("`name` must be 1 to 32 characters of a-z, 0-9 and '-', starting with a letter or digit"),
                "{bad:?}: {error}"
            );
        }
        for good in ["ionos-1", "1", "a2345678901234567890123456789012"] {
            let body = VALID.replace("\"ionos-1\"", &format!("{good:?}"));
            let (path, _dir) = write_setup("slug-ok", &body);
            assert_eq!(Setup::load(&path).unwrap().0.name, good);
        }
    }

    #[test]
    fn setup_text_is_normalized_to_lf() {
        let (path, _dir) = write_setup("crlf", &VALID.replace('\n', "\r\n"));
        let (setup, text) = Setup::load(&path).unwrap();
        assert_eq!(text, VALID);
        assert_eq!(setup.noise_bandwidth_hz, 3000);
    }

    #[test]
    fn shipped_setup_example_parses() {
        let path = super::super::repo_root().join("tools/compare/hardware-setup.example.toml");
        let (setup, text) = Setup::load(&path).unwrap();
        assert_eq!(setup.name, "ionos-1");
        assert_eq!(setup.noise_bandwidth_hz, 3000);
        assert_eq!(setup.mode, "HF_STANDARD");
        assert!(!text.contains('\r'));
    }

    #[test]
    fn csv_header_has_csv_columns_fields() {
        assert_eq!(CSV_HEADER.split(',').count(), CSV_COLUMNS);
        assert!(CSV_HEADER.starts_with("setup,simulator,"));
        assert!(CSV_HEADER.ends_with(",payload_crc32,started_unix_s"));
    }

    #[test]
    fn row_round_trips_its_fields() {
        let setup: Setup = toml::from_str(VALID).unwrap();
        let cell = Cell {
            channel: Channel::Mpg,
            snr_db: 20,
            size_bytes: 2048,
        };
        let seed = cell.seed(super::super::grid::SEED_BASE, 1).unwrap();
        let record = TrialRecord {
            cell,
            trial: 1,
            seed,
            cap_s: 600,
            outcome: "complete",
            connect_s: Some(7.1),
            delivered_bytes: 2048,
            exact: true,
            transfer_s: 91.3,
            net_bytes_per_min: 2048.0 * 60.0 / 91.3,
            drops: 0,
            wall_s: 98.4,
            payload_crc32: score::payload_crc32(&score::trial_payload(seed, 2048)),
            started_unix_s: 1_798_380_000,
        };
        let line = record.csv_line(&setup, "VERSION Coppa 0.20.0");
        assert!(line.ends_with('\n'));
        let fields: Vec<_> = line.trim_end().split(',').collect();
        assert_eq!(fields.len(), CSV_COLUMNS);
        let header: Vec<_> = CSV_HEADER.split(',').collect();
        let get = |name: &str| fields[header.iter().position(|h| *h == name).unwrap()];
        assert_eq!(get("setup"), "ionos-1");
        assert_eq!(get("simulator"), "Teensy IONOS HF rev 2.03");
        assert_eq!(get("noise_bandwidth_hz"), "3000");
        assert_eq!(get("mode"), "HF_STANDARD");
        assert_eq!(get("version_reply"), "VERSION Coppa 0.20.0");
        assert_eq!(get("channel"), "mpg");
        assert_eq!(get("snr_db"), "20");
        assert_eq!(get("size_bytes"), "2048");
        assert_eq!(get("trial"), "1");
        assert_eq!(get("seed"), "0x17120001");
        assert_eq!(get("cap_s"), "600");
        assert_eq!(get("outcome"), "complete");
        assert_eq!(get("connect_s"), "7.100");
        assert_eq!(get("delivered_bytes"), "2048");
        assert_eq!(get("exact"), "true");
        assert_eq!(get("transfer_s"), "91.300");
        assert_eq!(get("net_bytes_per_min"), "1345.893");
        assert_eq!(get("drops"), "0");
        assert_eq!(get("wall_s"), "98.400");
        assert_eq!(get("payload_crc32"), "0xd67f050a");
        assert_eq!(get("started_unix_s"), "1798380000");
        let no_connect = TrialRecord {
            connect_s: None,
            outcome: "no_connect",
            ..record
        };
        let line = no_connect.csv_line(&setup, "VERSION Coppa 0.20.0");
        let fields: Vec<_> = line.trim_end().split(',').collect();
        assert_eq!(fields.len(), CSV_COLUMNS);
        assert_eq!(fields[12], "");
    }

    #[test]
    fn data_port_defaults_to_the_command_port_plus_one() {
        assert_eq!(next_port("127.0.0.1:8300").unwrap(), "127.0.0.1:8301");
        assert_eq!(next_port("[::1]:8310").unwrap(), "[::1]:8311");
        assert!(next_port("127.0.0.1:65535").is_err());
        assert!(next_port("localhost").is_err());
    }

    /// coppad's VARA-style server on two loopback ports, with its events
    /// drained. Returns the command and data addresses.
    fn vara_server() -> (String, String) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let command = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let data = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send((
                    command.local_addr().unwrap().to_string(),
                    data.local_addr().unwrap().to_string(),
                ))
                .unwrap();
                let mut server = coppa_host::vara::VaraServer::new(0, 0);
                let mut events = server.take_event_rx().unwrap();
                tokio::spawn(async move { while events.recv().await.is_some() {} });
                let _ = server.run_with_listeners(command, data).await;
            });
        });
        rx.recv().unwrap()
    }

    /// Codex review on PR #368: the server holds 16 data connections, and it
    /// keeps a cleanly closed one until it writes to it, which it never does
    /// on the sending station. Every connection the harness opens must give
    /// its slot back, or a cell with more than 15 trials, or a resumed cell,
    /// finds station A's data port full.
    #[test]
    fn closed_connections_free_their_data_port_slots() {
        let (command, data) = vara_server();
        // Twice the server's 16 data-port slots.
        for i in 0..32 {
            station_version("A", &command, &data)
                .unwrap_or_else(|e| panic!("connection {i}: {e:#}"));
        }
        // A full data port closes a new connection at once; an accepted one
        // stays open with nothing to read.
        let mut host = Host::connect(&command, &data).unwrap();
        let mut bytes = [0u8; 16];
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            match host.receive_data(&mut bytes) {
                Ok(0) => {}
                other => panic!("the data port refused connection 33: {other:?}"),
            }
        }
    }
}
