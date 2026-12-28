//! Measure unmodified daemon and TNC processes over the real-time ALSA cable.

use super::tnc::{self, Host};
use super::{
    cable::Cable, native::NativeFormat, profile::Profile, relay::io::Relay, station::Station,
};
use crate::efficiency::measure::{opt, parse_last_cpu, HostContext};
use crate::efficiency::workloads::{idle_noise, NOISE_SEED};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CASES: [&str; 3] = ["coppad-idle", "coppad-session", "tnc-idle"];
const IDLE_WARM: Duration = Duration::from_secs(5);
const IDLE_WINDOW: Duration = Duration::from_secs(20);

struct Scratch(PathBuf);

impl Scratch {
    fn create() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path =
            std::env::temp_dir().join(format!("coppa-efficiency-{}-{stamp}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// The start tick distinguishes two tasks that had the same TID at different times.
type TaskKey = (u32, u64);

#[derive(Debug)]
struct Stat {
    name: String,
    start_tick: u64,
    cpu: Option<u32>,
    user_ticks: Option<u64>,
    kernel_ticks: Option<u64>,
}

fn parse_stat(text: &str) -> Option<Stat> {
    let (_, rest) = text.split_once('(')?;
    let (name, fields) = rest.rsplit_once(')')?;
    let fields: Vec<_> = fields.split_ascii_whitespace().collect();
    Some(Stat {
        name: name.to_owned(),
        start_tick: fields.get(19)?.parse().ok()?,
        cpu: parse_last_cpu(text),
        user_ticks: fields.get(11).and_then(|s| s.parse().ok()),
        kernel_ticks: fields.get(12).and_then(|s| s.parse().ok()),
    })
}

#[derive(Default)]
struct Task {
    name: String,
    cpu: Option<u32>,
    runtime_ns: Option<u64>,
    switches: Option<u64>,
}

struct Snapshot {
    process: Stat,
    tasks: BTreeMap<TaskKey, Task>,
    unread_tasks: usize,
}

fn voluntary_switches(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))?
        .trim()
        .parse()
        .ok()
}

impl Snapshot {
    fn read(pid: u32) -> Result<Self> {
        let path = PathBuf::from(format!("/proc/{pid}"));
        let process = parse_stat(&fs::read_to_string(path.join("stat"))?)
            .context("malformed process stat")?;
        let mut tasks = BTreeMap::new();
        let mut unread_tasks = 0;
        for entry in fs::read_dir(path.join("task"))? {
            let entry = entry?;
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
                continue;
            };
            let dir = entry.path();
            let read_stat = || {
                fs::read_to_string(dir.join("stat"))
                    .ok()
                    .and_then(|s| parse_stat(&s))
            };
            let Some(stat) = read_stat() else {
                unread_tasks += 1;
                continue;
            };
            let runtime_ns = fs::read_to_string(dir.join("schedstat"))
                .ok()
                .and_then(|s| s.split_ascii_whitespace().next()?.parse().ok());
            let switches = fs::read_to_string(dir.join("status"))
                .ok()
                .and_then(|s| voluntary_switches(&s));
            if read_stat().is_none_or(|end| end.start_tick != stat.start_tick) {
                unread_tasks += 1;
                continue;
            }
            tasks.insert(
                (tid, stat.start_tick),
                Task {
                    name: stat.name,
                    cpu: stat.cpu,
                    runtime_ns,
                    switches,
                },
            );
        }
        Ok(Self {
            process,
            tasks,
            unread_tasks,
        })
    }
}

fn delta(start: Option<u64>, end: Option<u64>) -> Option<u64> {
    end?.checked_sub(start?)
}

struct TaskDelta<'a> {
    tid: u32,
    name: &'a str,
    runtime_ns: Option<u64>,
    switches: Option<u64>,
}

fn task_deltas<'a>(start: &Snapshot, end: &'a Snapshot) -> Vec<TaskDelta<'a>> {
    end.tasks
        .iter()
        .filter_map(|(key, task)| {
            let before = start.tasks.get(key)?;
            Some(TaskDelta {
                tid: key.0,
                name: &task.name,
                runtime_ns: delta(before.runtime_ns, task.runtime_ns),
                switches: delta(before.switches, task.switches),
            })
        })
        .collect()
}

#[derive(Default)]
struct Observations {
    seen: BTreeSet<TaskKey>,
    max_unread: usize,
    frequencies: BTreeSet<u64>,
    governors: BTreeSet<String>,
}

impl Observations {
    fn record(&mut self, snapshot: &Snapshot) {
        self.seen.extend(snapshot.tasks.keys());
        self.max_unread = self.max_unread.max(snapshot.unread_tasks);
        let cpus: BTreeSet<_> = snapshot
            .tasks
            .values()
            .filter_map(|task| task.cpu)
            .collect();
        for cpu in cpus {
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq");
            if let Ok(khz) = fs::read_to_string(format!("{path}/scaling_cur_freq")) {
                if let Ok(value) = khz.trim().parse() {
                    self.frequencies.insert(value);
                }
            }
            if let Ok(governor) = fs::read_to_string(format!("{path}/scaling_governor")) {
                self.governors.insert(governor.trim().to_string());
            }
        }
    }
}

struct StationSample {
    pid: u32,
    start: Snapshot,
    observed: Observations,
}

impl StationSample {
    fn start(pid: u32) -> Result<Self> {
        let start = Snapshot::read(pid)?;
        let mut observed = Observations::default();
        observed.record(&start);
        Ok(Self {
            pid,
            start,
            observed,
        })
    }

    fn sample(&mut self) -> Result<()> {
        self.observed.record(&Snapshot::read(self.pid)?);
        Ok(())
    }

    fn report(
        mut self,
        end: &Snapshot,
        window: &WindowReport<'_>,
        side: char,
        out: &mut impl Write,
    ) -> Result<()> {
        ensure!(
            self.start.process.start_tick == end.process.start_tick,
            "process PID was replaced"
        );
        self.observed.record(end);
        let tasks = task_deltas(&self.start, end);
        let kernel = delta(self.start.process.kernel_ticks, end.process.kernel_ticks);
        let user = delta(self.start.process.user_ticks, end.process.user_ticks);
        let ms_per_tick = 1000.0 / rustix::param::clock_ticks_per_second() as f64;
        let cpu_ms = user
            .zip(kernel)
            .map(|(u, k)| (u as f64 + k as f64) * ms_per_tick);
        let kernel_ms = kernel.map(|k| k as f64 * ms_per_tick);
        let switch_tasks = tasks.iter().filter(|t| t.switches.is_some()).count();
        let switches =
            (switch_tasks > 0).then(|| tasks.iter().filter_map(|t| t.switches).sum::<u64>());
        let governor = (!self.observed.governors.is_empty()).then(|| {
            self.observed
                .governors
                .into_iter()
                .collect::<Vec<_>>()
                .join(",")
        });
        let case = window.case;
        writeln!(
            out,
            "{case} station={side} wall_s={:.3} audio_s={:.3} cpu_ms={} cpu_ms_per_audio_s={} \
             kernel_ms={} voluntary_switches={} voluntary_switches_per_wall_s={} \
             threads_matched={} threads_seen={} threads_unread_max={} switch_threads={} \
             delivered_bytes={} allocs=na bytes=na peak_bytes=na \
             freq_min_khz={} freq_max_khz={} governor={} load1_start={} load1_end={} \
             cgroup_throttled_delta={}",
            window.wall_s,
            window.audio_s,
            decimal(cpu_ms),
            decimal(cpu_ms.map(|ms| ms / window.audio_s)),
            decimal(kernel_ms),
            opt(switches),
            decimal(switches.map(|n| n as f64 / window.wall_s)),
            tasks.len(),
            self.observed.seen.len(),
            self.observed.max_unread,
            switch_tasks,
            window.delivered,
            opt(self.observed.frequencies.first()),
            opt(self.observed.frequencies.last()),
            opt(governor),
            decimal(window.host_start.load1),
            decimal(window.host_end.load1),
            opt(delta(
                window.host_start.throttled,
                window.host_end.throttled
            )),
        )?;
        for task in tasks {
            let name = task.name.split_whitespace().collect::<Vec<_>>().join("_");
            writeln!(
                out,
                "{case} station={side} tid={} name={name} cpu_ms={} voluntary_switches={}",
                task.tid,
                decimal(task.runtime_ns.map(|ns| ns as f64 / 1e6)),
                opt(task.switches)
            )?;
        }
        Ok(())
    }
}

fn decimal(value: Option<f64>) -> String {
    opt(value.map(|n| format!("{n:.3}")))
}

struct WindowReport<'a> {
    case: &'a str,
    wall_s: f64,
    audio_s: f64,
    delivered: usize,
    host_start: HostContext,
    host_end: HostContext,
}

fn kiss_listener(pid: u32) -> Result<SocketAddrV4> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let inodes: BTreeSet<_> = fs::read_dir(proc.join("fd"))?
        .filter_map(|entry| fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|link| {
            link.to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse::<u64>()
                .ok()
        })
        .collect();
    let table = fs::read_to_string(proc.join("net/tcp"))?;
    let mut ports = table.lines().skip(1).filter_map(|row| {
        let fields: Vec<_> = row.split_ascii_whitespace().collect();
        let address = fields.get(1)?.strip_prefix("0100007F:")?;
        let inode = fields.get(9)?.parse().ok()?;
        if *fields.get(3)? == "0A" && inodes.contains(&inode) {
            u16::from_str_radix(address, 16).ok()
        } else {
            None
        }
    });
    let port = ports
        .next()
        .context("no child-owned IPv4 loopback KISS listener")?;
    ensure!(
        ports.next().is_none(),
        "more than one child-owned loopback listener"
    );
    Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

fn wait_audio(station: &mut Station, tnc: bool, relay: &Relay) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        station.check_running()?;
        ensure!(!relay.is_dead(), "cable relay stopped during startup");
        let log = station.log()?;
        if log.contains("Audio input started")
            && log.contains("Audio output started")
            && (!tnc || log.contains("TNC ready."))
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("audio startup timed out: {}", station.log()?)
}

enum HostConnection {
    Vara(Host),
    Kiss(TcpStream),
}

impl HostConnection {
    fn assert_idle(&mut self) -> Result<()> {
        let mut bytes = [0; 4096];
        match self {
            Self::Vara(host) => ensure!(
                host.receive_data(&mut bytes)? == 0,
                "unexpected idle VARA data"
            ),
            Self::Kiss(stream) => match stream.read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
                Ok(0) => bail!("idle KISS connection closed"),
                Ok(n) => bail!("unexpected idle KISS data ({n} bytes)"),
            },
        }
        Ok(())
    }
}

struct Participant {
    station: Station,
    host: HostConnection,
    side: char,
}

impl Participant {
    fn vara(profile: &Profile, cable: &Cable, relay: &Relay, side: char) -> Result<Self> {
        let mut station = Station::launch(
            profile,
            &cable.dir.join(format!("station-{side}")),
            &cable.station_home(side)?,
            side,
        )?;
        wait_audio(&mut station, false, relay)?;
        let host = Host::connect(&station.command_addr, &station.data_addr)?;
        Ok(Self {
            station,
            host: HostConnection::Vara(host),
            side,
        })
    }

    fn kiss(binary: &Path, cable: &Cable, relay: &Relay) -> Result<Self> {
        let mut command = Command::new(binary);
        command.env("RUST_LOG", "info");
        command.args([
            "tnc",
            "--port",
            "0",
            "--device",
            "coppa-cmp-A",
            "--bind-address",
            "127.0.0.1",
        ]);
        let mut station = Station::spawn(
            command,
            &cable.dir.join("station-A"),
            &cable.station_home('A')?,
        )?;
        wait_audio(&mut station, true, relay)?;
        let host = TcpStream::connect(kiss_listener(station.pid())?)?;
        host.set_nonblocking(true)?;
        Ok(Self {
            station,
            host: HostConnection::Kiss(host),
            side: 'A',
        })
    }
}

fn ticks(relay: &Relay) -> [u64; 2] {
    std::array::from_fn(|i| relay.counts.capture_ticks[i].load(Ordering::Relaxed))
}

fn run_case(case: &str, binary: &Path, out: &mut impl Write) -> Result<()> {
    let tnc = case == "tnc-idle";
    let session = case == "coppad-session";
    let scratch = Scratch::create()?;
    let cable = Cable::create(&scratch.0)?;
    let relay = if session {
        Relay::start(
            &cable.dir,
            NativeFormat::CHANNEL,
            None,
            None,
            [1.0; 2],
            NOISE_SEED,
        )?
    } else {
        Relay::start_noisy(&cable.dir, idle_noise(30, NOISE_SEED))?
    };
    let mut stations = Vec::new();
    if tnc {
        stations.push(Participant::kiss(binary, &cable, &relay).context("station A")?);
    } else {
        let mut profile: Profile =
            toml::from_str(include_str!("../../../../../tools/compare/coppad.toml"))?;
        profile.binary = binary.to_path_buf();
        profile.args.extend(["--log-level".into(), "info".into()]);
        stations.push(Participant::vara(&profile, &cable, &relay, 'A').context("station A")?);
        if session {
            stations.push(Participant::vara(&profile, &cable, &relay, 'B').context("station B")?);
        }
    }

    if let [a, b] = stations.as_mut_slice() {
        if let (HostConnection::Vara(a), HostConnection::Vara(b)) = (&mut a.host, &mut b.host) {
            tnc::vara::listen(b, "N0BBB").context("station B listen")?;
            a.command("MYCALL N0AAA").context("station A MYCALL")?;
            a.wait_for("OK", Duration::from_secs(5))
                .context("station A MYCALL")?;
        }
    } else {
        let tick = ticks(&relay)[0];
        let warm = Instant::now() + IDLE_WARM;
        while Instant::now() < warm {
            stations[0]
                .station
                .check_running()
                .context("station A warm-up")?;
            stations[0]
                .host
                .assert_idle()
                .context("station A warm-up")?;
            ensure!(!relay.is_dead(), "cable relay stopped during warm-up");
            std::thread::sleep(Duration::from_millis(50));
        }
        ensure!(
            ticks(&relay)[0] > tick,
            "station A cable did not deliver warm-up audio"
        );
    }

    let payload = super::super::link_stack::payload(NOISE_SEED, 3000);
    let mut received = Vec::with_capacity(payload.len());
    let mut samples: Vec<_> = stations
        .iter()
        .map(|p| {
            StationSample::start(p.station.pid())
                .with_context(|| format!("station {} start counters", p.side))
        })
        .collect::<Result<_>>()?;
    let host_start = HostContext::sample();
    let ticks_start = ticks(&relay);
    let wall_start = Instant::now();
    let limit = if session {
        Duration::from_secs(120)
    } else {
        IDLE_WINDOW
    };
    if let HostConnection::Vara(host) = &mut stations[0].host {
        if session {
            host.command("CONNECT N0AAA N0BBB")
                .context("station A CONNECT")?;
        }
    }
    let mut next_sample = wall_start + Duration::from_secs(1);
    let mut sent = false;
    let mut answerer_connected = false;
    while wall_start.elapsed() < limit {
        ensure!(!relay.is_dead(), "cable relay stopped");
        for p in &mut stations {
            p.station
                .check_running()
                .with_context(|| format!("station {}", p.side))?;
        }
        if Instant::now() >= next_sample {
            for (p, counters) in stations.iter().zip(&mut samples) {
                counters
                    .sample()
                    .with_context(|| format!("station {} counters", p.side))?;
            }
            next_sample += Duration::from_secs(1);
        }
        match stations.as_mut_slice() {
            [station] => station.host.assert_idle().context("station A")?,
            [a, b] => {
                let (HostConnection::Vara(a), HostConnection::Vara(b)) = (&mut a.host, &mut b.host)
                else {
                    unreachable!()
                };
                if !sent {
                    if let Some(line) = a.poll_line().context("station A connect reply")? {
                        if line.starts_with("CONNECTED") {
                            a.send_data(&payload).context("station A send")?;
                            sent = true;
                        } else if line.starts_with("DISCONNECTED")
                            || line.starts_with("FAULT")
                            || line == "WRONG"
                        {
                            bail!("station A connection failed: {line}");
                        }
                    }
                } else {
                    let mut buf = [0; 4096];
                    let n = b.receive_data(&mut buf).context("station B receive")?;
                    received.extend_from_slice(&buf[..n]);
                    ensure!(
                        payload.starts_with(&received),
                        "station B received mismatched payload"
                    );
                    if received.len() == payload.len() {
                        break;
                    }
                    ensure!(
                        !tnc::session_ended(a, b, &mut answerer_connected)?,
                        "HF session ended before delivery"
                    );
                }
            }
            _ => unreachable!(),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    ensure!(
        !session || received == payload,
        "station B received {}/3000 bytes before the deadline",
        received.len()
    );
    let wall_s = wall_start.elapsed().as_secs_f64();
    let elapsed_ticks = ticks(&relay)[..stations.len()]
        .iter()
        .zip(ticks_start)
        .map(|(end, start)| end - start)
        .min()
        .context("no cable station")?;
    ensure!(
        !relay.is_dead() && elapsed_ticks > 0,
        "cable did not deliver audio"
    );
    let report = WindowReport {
        case,
        wall_s,
        audio_s: elapsed_ticks as f64 / 50.0,
        delivered: received.len(),
        host_start,
        host_end: HostContext::sample(),
    };
    let endpoints: Vec<_> = stations
        .iter_mut()
        .map(|p| {
            p.station
                .check_running()
                .and_then(|()| Snapshot::read(p.station.pid()).map(|end| (p.side, end)))
                .with_context(|| format!("station {} end counters", p.side))
        })
        .collect::<Result<_>>()?;
    drop(stations);
    relay.stop()?;
    for ((side, end), counters) in endpoints.iter().zip(samples) {
        counters
            .report(end, &report, *side, out)
            .with_context(|| format!("station {side} report"))?;
    }
    Ok(())
}

/// Run the selected Linux ALSA process cases and write their reports.
pub fn run(
    filter: Option<&str>,
    coppad: Option<&Path>,
    coppa: Option<&Path>,
    mut out: impl Write,
) -> Result<()> {
    let selected = match filter {
        Some(case) => std::slice::from_ref(
            CASES
                .iter()
                .find(|&&id| id == case)
                .with_context(|| format!("efficiency process: unknown workload {case}"))?,
        ),
        None => &CASES[..],
    };
    let binaries: Vec<_> = selected
        .iter()
        .map(|&case| {
            let (option, flag) = if case == "tnc-idle" {
                (coppa, "--coppa")
            } else {
                (coppad, "--coppad")
            };
            option
                .with_context(|| format!("efficiency process: {case} station A requires {flag}"))
                .and_then(|path| {
                    path.canonicalize().with_context(|| {
                        format!(
                            "efficiency process: {case} station A binary {}",
                            path.display()
                        )
                    })
                })
        })
        .collect::<Result<_>>()?;
    writeln!(
        out,
        "efficiency-process arch={} clock=proc audio=alsa-file-pcm",
        std::env::consts::ARCH
    )?;
    for (&case, binary) in selected.iter().zip(binaries) {
        run_case(case, &binary, &mut out).with_context(|| format!("efficiency process: {case}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_deltas_handle_missing_and_reused_tids() {
        let mut fields = vec!["0"; 37];
        fields[11] = "25";
        fields[12] = "4";
        fields[19] = "100";
        fields[36] = "7";
        let stat = || parse_stat(&format!("123 (audio worker (A)) {}", fields.join(" "))).unwrap();
        assert_eq!(stat().name, "audio worker (A)");
        assert_eq!(stat().cpu, Some(7));
        assert_eq!(stat().user_ticks, Some(25));
        assert_eq!(stat().kernel_ticks, Some(4));
        assert_eq!(stat().start_tick, 100);
        assert_eq!(
            voluntary_switches("nonvoluntary_ctxt_switches: 11\nvoluntary_ctxt_switches:\t35"),
            Some(35)
        );
        assert_eq!(voluntary_switches("nonvoluntary_ctxt_switches: 11"), None);

        let task = |ns, switches| Task {
            runtime_ns: ns,
            switches,
            ..Task::default()
        };
        let start = Snapshot {
            process: stat(),
            tasks: BTreeMap::from([
                ((1, 100), task(Some(100), Some(3))),
                ((2, 100), task(Some(90), Some(4))),
                ((3, 100), task(None, None)),
            ]),
            unread_tasks: 0,
        };
        let end = Snapshot {
            process: stat(),
            tasks: BTreeMap::from([
                ((1, 100), task(Some(140), Some(10))),
                ((2, 130), task(Some(200), Some(14))),
            ]),
            unread_tasks: 1,
        };
        let tasks = task_deltas(&start, &end);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].tid, 1);
        assert_eq!(tasks[0].runtime_ns, Some(40));
        assert_eq!(tasks[0].switches, Some(7));
        assert_eq!(delta(None, Some(1)), None);
        assert_eq!(delta(Some(4), Some(3)), None);
    }
}
