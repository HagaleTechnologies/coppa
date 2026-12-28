//! COP-136: `coppa-bench compare hardware` against a scripted VARA-style
//! station pair. No sound card, simulator or coppad is involved: the pair
//! forwards A's data bytes to B per a script, so each outcome and each
//! refusal can be produced on demand.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use coppa_bench::compare::blackbox::score;
use coppa_bench::compare::grid::{Cell, Channel, SEED_BASE};
use coppa_bench::compare::hardware::{run_trial, Stations, CSV_COLUMNS, CSV_HEADER};

/// What the pair does with A's data bytes in a session.
#[derive(Debug, Clone)]
enum Script {
    /// Forward every byte to B.
    DeliverAll,
    /// Forward the first k bytes, then nothing.
    StallAfter(usize),
    /// Forward every byte, with byte k flipped.
    FlipByte(usize),
    /// Forward the first k bytes, then report DISCONNECTED on B.
    DisconnectAfter(usize),
    /// Answer CONNECT with WRONG.
    RefuseDial,
    /// Write these bytes on each new B data connection, then forward all.
    StaleBytes(Vec<u8>),
}

struct Shared {
    script: Mutex<Script>,
    /// Every command line, as "A: CONNECT N0AAA N0BBB".
    log: Mutex<Vec<String>>,
    /// B's newest command and data connections.
    b: Mutex<Option<(TcpStream, TcpStream)>>,
    /// Bumped by every ABORT; a forwarder stops when it changes.
    generation: AtomicU64,
    versions: [String; 2],
}

/// Two scripted VARA-style stations on four loopback ports.
struct Pair {
    a_cmd: SocketAddr,
    a_data: SocketAddr,
    b_cmd: SocketAddr,
    b_data: SocketAddr,
    shared: Arc<Shared>,
}

impl Pair {
    fn start(script: Script) -> Self {
        Self::with_versions(script, "VERSION Coppa 0.20.0", "VERSION Coppa 0.20.0")
    }

    fn with_versions(script: Script, version_a: &str, version_b: &str) -> Self {
        let shared = Arc::new(Shared {
            script: Mutex::new(script),
            log: Mutex::new(Vec::new()),
            b: Mutex::new(None),
            generation: AtomicU64::new(0),
            versions: [version_a.to_string(), version_b.to_string()],
        });
        let mut addrs = Vec::new();
        for station in ['A', 'B'] {
            let cmd = TcpListener::bind("127.0.0.1:0").unwrap();
            let data = TcpListener::bind("127.0.0.1:0").unwrap();
            addrs.push(cmd.local_addr().unwrap());
            addrs.push(data.local_addr().unwrap());
            let shared = Arc::clone(&shared);
            thread::spawn(move || accept_loop(station, &cmd, &data, &shared));
        }
        Self {
            a_cmd: addrs[0],
            a_data: addrs[1],
            b_cmd: addrs[2],
            b_data: addrs[3],
            shared,
        }
    }

    fn stations(&self) -> Stations {
        Stations {
            a_command: self.a_cmd.to_string(),
            a_data: self.a_data.to_string(),
            b_command: self.b_cmd.to_string(),
            b_data: self.b_data.to_string(),
        }
    }

    fn set_script(&self, script: Script) {
        *self.shared.script.lock().unwrap() = script;
    }

    fn log(&self) -> Vec<String> {
        self.shared.log.lock().unwrap().clone()
    }

    fn count(&self, line: &str) -> usize {
        self.log().iter().filter(|l| l.as_str() == line).count()
    }
}

fn accept_loop(station: char, cmd: &TcpListener, data: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let Ok((command, _)) = cmd.accept() else {
            return;
        };
        let Ok((data_stream, _)) = data.accept() else {
            return;
        };
        if station == 'B' {
            if let Script::StaleBytes(stale) = &*shared.script.lock().unwrap() {
                let _ = (&data_stream).write_all(stale);
            }
            *shared.b.lock().unwrap() = Some((
                command.try_clone().unwrap(),
                data_stream.try_clone().unwrap(),
            ));
        }
        let shared = Arc::clone(shared);
        thread::spawn(move || serve(station, command, data_stream, &shared));
    }
}

fn read_line(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let mut one = [0u8; 1];
    loop {
        match stream.read(&mut one) {
            Ok(0) | Err(_) => return None,
            Ok(_) if one[0] == b'\r' => return Some(String::from_utf8_lossy(&bytes).into()),
            Ok(_) => bytes.push(one[0]),
        }
    }
}

fn serve(station: char, mut command: TcpStream, data: TcpStream, shared: &Arc<Shared>) {
    while let Some(line) = read_line(&mut command) {
        shared
            .log
            .lock()
            .unwrap()
            .push(format!("{station}: {line}"));
        let word = line.split_whitespace().next().unwrap_or("");
        let reply = match word {
            "VERSION" => format!("{}\r", shared.versions[usize::from(station == 'B')]),
            "MYCALL" | "LISTEN" => "OK\r".to_string(),
            "ABORT" => {
                shared.generation.fetch_add(1, Ordering::SeqCst);
                "OK\rDISCONNECTED\r".to_string()
            }
            "CONNECT" if station == 'A' => {
                let script = shared.script.lock().unwrap().clone();
                if matches!(script, Script::RefuseDial) {
                    "WRONG\r".to_string()
                } else {
                    let (b_cmd, b_data) = shared
                        .b
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|(c, d)| (c.try_clone().unwrap(), d.try_clone().unwrap()))
                        .expect("B connected before the dial");
                    let _ = (&b_cmd).write_all(b"CONNECTED N0AAA N0BBB 2300\r");
                    let a_data = data.try_clone().unwrap();
                    let shared = Arc::clone(shared);
                    thread::spawn(move || forward(a_data, b_data, b_cmd, &script, &shared));
                    "OK\rCONNECTED N0AAA N0BBB 2300\r".to_string()
                }
            }
            _ => "WRONG\r".to_string(),
        };
        if command.write_all(reply.as_bytes()).is_err() {
            return;
        }
    }
}

/// Carry A's data bytes to B per the script until ABORT or A closes.
fn forward(
    mut a_data: TcpStream,
    mut b_data: TcpStream,
    mut b_cmd: TcpStream,
    script: &Script,
    shared: &Arc<Shared>,
) {
    let generation = shared.generation.load(Ordering::SeqCst);
    a_data
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut seen = 0usize;
    let mut bytes = [0u8; 1024];
    while shared.generation.load(Ordering::SeqCst) == generation {
        let n = match a_data.read(&mut bytes) {
            Ok(0) => return,
            Ok(n) => n,
            Err(_) => continue,
        };
        let mut chunk = bytes[..n].to_vec();
        let start = seen;
        seen += n;
        let keep = match *script {
            Script::StallAfter(k) | Script::DisconnectAfter(k) => k.saturating_sub(start).min(n),
            _ => n,
        };
        if let Script::FlipByte(k) = *script {
            if (start..seen).contains(&k) {
                chunk[k - start] ^= 0xff;
            }
        }
        if keep > 0 && b_data.write_all(&chunk[..keep]).is_err() {
            return;
        }
        if let Script::DisconnectAfter(k) = *script {
            if start < k && seen >= k {
                let _ = b_cmd.write_all(b"DISCONNECTED\r");
            }
        }
    }
}

/// A temporary out-dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coppa-compare-hardware-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SETUP: &str = r#"name = "ionos-1"
simulator = "scripted pair"
noise_bandwidth_hz = 3000
mode = "HF_STANDARD"
call_a = "N0AAA"
call_b = "N0BBB"
station_a = "test A"
station_b = "test B"
level_calibration = "none"
notes = ""
"#;

/// The setup file, written with CRLF endings as a Windows operator might.
fn setup_file(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("setup.toml");
    std::fs::write(&path, SETUP.replace('\n', "\r\n")).unwrap();
    path
}

const MPG_20_2K: Cell = Cell {
    channel: Channel::Mpg,
    snr_db: 20,
    size_bytes: 2048,
};

/// Run the built binary against `pair` for MPG, 20 dB, 2 KB.
fn run_cell(pair: &Pair, setup: &Path, out_dir: &Path, extra: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_coppa-bench"));
    command.args([
        "compare",
        "hardware",
        "--setup",
        setup.to_str().unwrap(),
        "--station-a",
        &pair.a_cmd.to_string(),
        "--station-a-data",
        &pair.a_data.to_string(),
        "--station-b",
        &pair.b_cmd.to_string(),
        "--station-b-data",
        &pair.b_data.to_string(),
        "--channel",
        "mpg",
        "--snr",
        "20",
        "--size",
        "2048",
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    if !extra.contains(&"--settle-s") {
        command.args(["--settle-s", "0"]);
    }
    command.args(extra);
    command.output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn rows(out_dir: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(out_dir.join("hardware.csv")).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some(CSV_HEADER));
    lines
        .map(|l| l.split(',').map(str::to_string).collect())
        .collect()
}

/// Every file under `dir` with its bytes, for "unchanged" checks.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    out.sort();
    out
}

fn trial(pair: &Pair, cell: Cell, cap: Duration) -> coppa_bench::compare::hardware::TrialRecord {
    let seed = cell.seed(SEED_BASE, 0).unwrap();
    run_trial(&pair.stations(), ("N0AAA", "N0BBB"), cell, 0, seed, cap).unwrap()
}

#[test]
fn two_trials_complete_against_a_scripted_pair() {
    let pair = Pair::start(Script::DeliverAll);
    let dir = TempDir::new("complete");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = run_cell(&pair, &setup, &out, &["--trials", "2"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let rows = rows(&out);
    assert_eq!(rows.len(), 2);
    for (t, row) in rows.iter().enumerate() {
        assert_eq!(row.len(), CSV_COLUMNS);
        let seed = MPG_20_2K.seed(SEED_BASE, t).unwrap();
        let payload = score::trial_payload(seed, 2048);
        assert_eq!(row[0], "ionos-1");
        assert_eq!(row[4], "VERSION Coppa 0.20.0");
        assert_eq!(row[5], "mpg");
        assert_eq!(row[6], "20");
        assert_eq!(row[7], "2048");
        assert_eq!(row[8], t.to_string());
        assert_eq!(row[9], format!("0x{seed:x}"));
        assert_eq!(row[10], "600");
        assert_eq!(row[11], "complete");
        assert_eq!(row[13], "2048");
        assert_eq!(row[14], "true");
        assert_eq!(row[17], "0");
        assert_eq!(row[19], score::payload_crc32(&payload));
        assert!(row[20].parse::<u64>().unwrap() > 1_700_000_000);
    }
    assert_eq!(rows[0][9], "0x17120000");
    let copy = std::fs::read(out.join("hardware-setup-ionos-1.toml")).unwrap();
    assert_eq!(copy, SETUP.as_bytes(), "the setup copy is LF-normalized");
    let log = stderr(&output);
    assert!(
        log.contains("cell MPG, 20 dB, 2 KB: 2 trials, 0 recorded, 2 to run"),
        "{log}"
    );
    assert!(log.contains("wrote 2 rows to"), "{log}");
}

#[test]
fn answerer_disconnect_records_drop() {
    let pair = Pair::start(Script::DisconnectAfter(1000));
    let record = trial(&pair, MPG_20_2K, Duration::from_secs(20));
    assert_eq!(record.outcome, "drop");
    assert_eq!(record.drops, 1);
    assert_eq!(record.delivered_bytes, 1000);
    assert!(!record.exact);
    assert!(record.connect_s.is_some());
    assert!(record.wall_s < 15.0, "the drop ended the trial early");
}

#[test]
fn stalled_transfer_records_cap() {
    let pair = Pair::start(Script::StallAfter(500));
    let record = trial(&pair, MPG_20_2K, Duration::from_secs(1));
    assert_eq!(record.outcome, "cap");
    assert_eq!(record.delivered_bytes, 500);
    assert_eq!(record.cap_s, 1);
    assert_eq!(record.drops, 0);
    assert!(record.transfer_s >= 1.0);
}

#[test]
fn refused_dial_records_no_connect() {
    let pair = Pair::start(Script::RefuseDial);
    let record = trial(&pair, MPG_20_2K, Duration::from_secs(1));
    assert_eq!(record.outcome, "no_connect");
    assert_eq!(record.delivered_bytes, 0);
    assert!(record.connect_s.is_none());
    assert_eq!(record.transfer_s, 0.0);
    assert_eq!(record.net_bytes_per_min, 0.0);
    let seed = MPG_20_2K.seed(SEED_BASE, 0).unwrap();
    assert_eq!(
        record.payload_crc32,
        score::payload_crc32(&score::trial_payload(seed, 2048)),
        "a no_connect row still names its payload"
    );
}

#[test]
fn corrupt_byte_counts_only_the_prefix() {
    let pair = Pair::start(Script::FlipByte(700));
    let record = trial(&pair, MPG_20_2K, Duration::from_secs(5));
    assert_eq!(record.delivered_bytes, 700);
    assert!(!record.exact);
    assert_ne!(record.outcome, "complete");
    assert_eq!(record.outcome, "cap");
}

#[test]
fn abort_goes_to_both_stations_after_every_trial() {
    let pair = Pair::start(Script::DeliverAll);
    let scripts = [
        Script::DeliverAll,
        Script::RefuseDial,
        Script::StallAfter(100),
        Script::DisconnectAfter(100),
    ];
    for (i, script) in scripts.into_iter().enumerate() {
        pair.set_script(script.clone());
        let record = trial(&pair, MPG_20_2K, Duration::from_secs(1));
        let log = pair.log();
        for station in ["A", "B"] {
            let last = log
                .iter()
                .rev()
                .find(|l| l.starts_with(station))
                .unwrap_or_else(|| panic!("{script:?}: station {station} saw no command"));
            assert_eq!(
                last,
                &format!("{station}: ABORT"),
                "{script:?} ({})",
                record.outcome
            );
        }
        assert_eq!(pair.count("A: ABORT"), i + 1);
        assert_eq!(pair.count("B: ABORT"), i + 1);
    }
    // The settle gap follows the aborts in the binary too.
    let dir = TempDir::new("abort");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    pair.set_script(Script::DeliverAll);
    let start = std::time::Instant::now();
    let output = run_cell(&pair, &setup, &out, &["--trials", "2", "--settle-s", "1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(start.elapsed() >= Duration::from_secs(1), "no settle gap");
    assert_eq!(pair.count("A: ABORT"), 6);
    assert_eq!(pair.count("B: ABORT"), 6);
}

#[test]
fn stale_bytes_before_the_dial_are_not_scored() {
    let pair = Pair::start(Script::StaleBytes(vec![0x55; 300]));
    let record = trial(&pair, MPG_20_2K, Duration::from_secs(5));
    assert_eq!(record.outcome, "complete");
    assert_eq!(record.delivered_bytes, 2048);
    assert!(record.exact);
}

#[test]
fn unreachable_station_exits_1_and_writes_nothing() {
    let pair = Pair::start(Script::DeliverAll);
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let dir = TempDir::new("unreachable");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_coppa-bench"))
        .args([
            "compare",
            "hardware",
            "--setup",
            setup.to_str().unwrap(),
            "--station-a",
            &pair.a_cmd.to_string(),
            "--station-a-data",
            &pair.a_data.to_string(),
            "--station-b",
            &closed.to_string(),
            "--channel",
            "wgn",
            "--snr",
            "30",
            "--size",
            "2048",
            "--out-dir",
            out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let log = stderr(&output);
    assert!(log.contains(&format!("station B {closed}")), "{log}");
    assert!(log.contains("no trial recorded"), "{log}");
    assert!(!out.exists());
}

#[test]
fn different_versions_exit_1_and_write_nothing() {
    let pair = Pair::with_versions(
        Script::DeliverAll,
        "VERSION Coppa 0.20.0",
        "VERSION Coppa 0.19.0",
    );
    let dir = TempDir::new("versions");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = run_cell(&pair, &setup, &out, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let log = stderr(&output);
    assert!(log.contains("the stations answer different versions (A: VERSION Coppa 0.20.0, B: VERSION Coppa 0.19.0)"), "{log}");
    assert!(!out.exists());
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 0);
}

#[test]
fn foreign_version_cannot_write_inside_the_repo() {
    let pair = Pair::with_versions(
        Script::DeliverAll,
        "VERSION FooModem 2.1",
        "VERSION FooModem 2.1",
    );
    let dir = TempDir::new("foreign");
    let setup = setup_file(&dir);
    let out = coppa_bench::compare::repo_root()
        .join("results")
        .join(format!("compare-hardware-test-{}", std::process::id()));
    assert!(!out.exists());
    let output = run_cell(&pair, &setup, &out, &[]);
    let exists = out.exists();
    let _ = std::fs::remove_dir_all(&out);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("not coppa"), "{}", stderr(&output));
    assert!(!exists, "the refused run created {}", out.display());
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 0);
}

#[test]
fn changed_setup_under_a_recorded_name_exits_1() {
    let pair = Pair::start(Script::DeliverAll);
    let dir = TempDir::new("changed");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(
        out.join("hardware-setup-ionos-1.toml"),
        SETUP.replace("scripted pair", "another simulator"),
    )
    .unwrap();
    let before = snapshot(&out);
    let output = run_cell(&pair, &setup, &out, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("setup ionos-1 is already recorded in"),
        "{}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("give the changed setup a new name"));
    assert_eq!(snapshot(&out), before);
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 0);

    // With the copy gone, the recorded rows still name the bench.
    std::fs::remove_file(out.join("hardware-setup-ionos-1.toml")).unwrap();
    let output = run_cell(&pair, &setup, &out, &["--trials", "1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    std::fs::remove_file(out.join("hardware-setup-ionos-1.toml")).unwrap();
    std::fs::write(&setup, SETUP.replace("scripted pair", "another simulator")).unwrap();
    let before = snapshot(&out);
    let output = run_cell(&pair, &setup, &out, &["--trials", "2"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains(
            "setup ionos-1 is already recorded with simulator scripted pair, 3000 Hz, HF_STANDARD"
        ),
        "{}",
        stderr(&output)
    );
    assert_eq!(snapshot(&out), before);
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 1);
}

#[test]
fn foreign_csv_header_exits_1() {
    let pair = Pair::start(Script::DeliverAll);
    let dir = TempDir::new("header");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("hardware.csv"), "modem,adapter,version_reply\n").unwrap();
    let before = snapshot(&out);
    let output = run_cell(&pair, &setup, &out, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("hardware.csv: not a hardware CSV header"),
        "{}",
        stderr(&output)
    );
    assert_eq!(snapshot(&out), before);
}

#[test]
fn more_trials_extend_the_recorded_ones() {
    let pair = Pair::start(Script::DeliverAll);
    let dir = TempDir::new("extend");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = run_cell(&pair, &setup, &out, &["--trials", "1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let first = rows(&out);
    assert_eq!(first.len(), 1);
    let output = run_cell(&pair, &setup, &out, &["--trials", "3"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("3 trials, 1 recorded, 2 to run"));
    let all = rows(&out);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], first[0], "the recorded row is kept as written");
    let trials: Vec<_> = all.iter().map(|r| r[8].as_str()).collect();
    assert_eq!(trials, ["0", "1", "2"]);
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 3);
    let output = run_cell(&pair, &setup, &out, &["--trials", "3"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("cell MPG, 20 dB, 2 KB: 3 trials, 3 recorded, 0 to run"),
        "{}",
        stderr(&output)
    );
    assert_eq!(rows(&out).len(), 3);
    assert_eq!(
        pair.count("A: CONNECT N0AAA N0BBB"),
        3,
        "a recorded cell dials nothing"
    );
}

#[test]
fn recorded_cell_with_another_version_exits_1() {
    let old = Pair::with_versions(
        Script::DeliverAll,
        "VERSION Coppa 0.19.0",
        "VERSION Coppa 0.19.0",
    );
    let dir = TempDir::new("version-change");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = run_cell(&old, &setup, &out, &["--trials", "1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let before = snapshot(&out);
    let new = Pair::start(Script::DeliverAll);
    let output = run_cell(&new, &setup, &out, &["--trials", "2"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("trial 0 of MPG, 20 dB, 2 KB in setup ionos-1 was recorded with VERSION Coppa 0.19.0, but the stations answer VERSION Coppa 0.20.0; record the new version under a new setup name"),
        "{}",
        stderr(&output)
    );
    assert_eq!(snapshot(&out), before);
    assert_eq!(new.count("A: CONNECT N0AAA N0BBB"), 0);

    // A row of another cell of the same setup is refused the same way.
    let csv = out.join("hardware.csv");
    let text = std::fs::read_to_string(&csv).unwrap();
    std::fs::write(&csv, text.replace(",mpg,20,2048,", ",mpg,25,2048,")).unwrap();
    let before = snapshot(&out);
    let output = run_cell(&new, &setup, &out, &["--trials", "2"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains(
            "trial 0 of MPG, 25 dB, 2 KB in setup ionos-1 was recorded with VERSION Coppa 0.19.0"
        ),
        "{}",
        stderr(&output)
    );
    assert_eq!(snapshot(&out), before);
    assert_eq!(new.count("A: CONNECT N0AAA N0BBB"), 0);
}

#[test]
fn recorded_seed_mismatch_exits_1() {
    let pair = Pair::start(Script::DeliverAll);
    let dir = TempDir::new("seed");
    let setup = setup_file(&dir);
    let out = dir.path().join("out");
    let output = run_cell(&pair, &setup, &out, &["--trials", "1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let before = snapshot(&out);
    let output = run_cell(
        &pair,
        &setup,
        &out,
        &["--trials", "2", "--seed-base", "0x10"],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("was recorded with seed 0x17120000"),
        "{}",
        stderr(&output)
    );
    assert_eq!(snapshot(&out), before);
    assert_eq!(pair.count("A: CONNECT N0AAA N0BBB"), 1);
}
