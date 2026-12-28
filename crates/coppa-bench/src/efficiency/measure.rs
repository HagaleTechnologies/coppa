//! COP-283: clocks and host context for one measurement window.
//!
//! CPU time is the Linux thread CPU clock (`CLOCK_THREAD_CPUTIME_ID`, read
//! with `rustix`), so other threads and processes do not count. On other
//! targets [`thread_cpu_ns`] returns `None` and the report says `clock=wall`.
//!
//! Host context is sampled outside the timed region at both ends of a window:
//! the CPU the thread last ran on (field 39 of `/proc/thread-self/stat`), that
//! CPU's `scaling_cur_freq` and `scaling_governor`, the one-minute load
//! average, and the cgroup's `nr_throttled`. Every read is best effort; a
//! missing file or a malformed line becomes `None`, printed as `na`.

use std::fmt::Write as _;
use std::hint::black_box;

/// Thread CPU time in nanoseconds, or `None` where the clock is unavailable.
#[cfg(target_os = "linux")]
pub fn thread_cpu_ns() -> Option<u64> {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    let secs = u64::try_from(t.tv_sec).ok()?;
    let nanos = u64::try_from(t.tv_nsec).ok()?;
    Some(secs * 1_000_000_000 + nanos)
}

/// Thread CPU time in nanoseconds, or `None` where the clock is unavailable.
#[cfg(not(target_os = "linux"))]
pub fn thread_cpu_ns() -> Option<u64> {
    None
}

/// Steps of the fixed calibration loop.
pub const CALIBRATION_STEPS: u64 = 2_000_000;
/// Repetitions of the calibration loop; the fastest counts.
pub const CALIBRATION_REPS: usize = 15;

/// One run of the calibration loop: dependent `u64` wrapping multiply, add
/// and rotate steps whose input and result pass through `black_box`.
fn calibration_loop() -> u64 {
    let mut x = black_box(0x9E37_79B9_7F4A_7C15u64);
    for i in 0..CALIBRATION_STEPS {
        x = x
            .wrapping_mul(0x2545_F491_4F6C_DD1D)
            .wrapping_add(i)
            .rotate_left(17);
    }
    black_box(x)
}

/// Milliseconds of thread CPU for one calibration loop: the minimum positive
/// time over [`CALIBRATION_REPS`] runs, or `None` without a thread CPU clock.
pub fn calibrate_ms() -> Option<f64> {
    let mut best: Option<u64> = None;
    for _ in 0..CALIBRATION_REPS {
        let start = thread_cpu_ns()?;
        calibration_loop();
        let spent = thread_cpu_ns()?.saturating_sub(start);
        if spent > 0 {
            best = Some(best.map_or(spent, |b| b.min(spent)));
        }
    }
    best.map(|ns| ns as f64 / 1e6)
}

/// Host state at one end of a window. `None` means the source was unavailable.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostContext {
    /// CPU the measuring thread last ran on.
    pub cpu: Option<u32>,
    /// That CPU's `scaling_cur_freq`, in kHz.
    pub freq_khz: Option<u64>,
    /// That CPU's `scaling_governor`.
    pub governor: Option<String>,
    /// One-minute load average.
    pub load1: Option<f64>,
    /// The process cgroup's cumulative `nr_throttled`.
    pub throttled: Option<u64>,
}

/// Field 39 (`processor`) of a `/proc/<pid>/task/<tid>/stat` line. The command
/// name may contain spaces and parentheses, so fields resume after the last `)`.
pub fn parse_last_cpu(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the `)` the first field is field 3 (state), so field 39 is index 36.
    rest.split_whitespace().nth(36)?.parse().ok()
}

/// First field of `/proc/loadavg`.
pub fn parse_load1(loadavg: &str) -> Option<f64> {
    let v: f64 = loadavg.split_whitespace().next()?.parse().ok()?;
    v.is_finite().then_some(v)
}

/// `nr_throttled` from a cgroup `cpu.stat`.
pub fn parse_nr_throttled(cpu_stat: &str) -> Option<u64> {
    cpu_stat.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        (parts.next()? == "nr_throttled").then(|| parts.next()?.parse().ok())?
    })
}

/// The unified (v2) cgroup path from `/proc/self/cgroup` (`0::/path`).
pub fn parse_cgroup_v2_path(cgroup: &str) -> Option<String> {
    cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|p| p.trim().to_string())
}

impl HostContext {
    /// Sample from `read`, which maps an absolute path to its contents.
    /// Tests pass fixtures; [`HostContext::sample`] passes the filesystem.
    pub fn from_reader(read: impl Fn(&str) -> Option<String>) -> Self {
        let cpu = read("/proc/thread-self/stat").and_then(|s| parse_last_cpu(&s));
        let cpufreq = |name: &str| {
            cpu.and_then(|n| read(&format!("/sys/devices/system/cpu/cpu{n}/cpufreq/{name}")))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let freq_khz = cpufreq("scaling_cur_freq").and_then(|s| s.parse().ok());
        let governor = cpufreq("scaling_governor");
        let load1 = read("/proc/loadavg").and_then(|s| parse_load1(&s));
        let throttled = read("/proc/self/cgroup")
            .and_then(|s| parse_cgroup_v2_path(&s))
            .and_then(|path| {
                let path = path.trim_end_matches('/');
                read(&format!("/sys/fs/cgroup{path}/cpu.stat"))
            })
            .or_else(|| read("/sys/fs/cgroup/cpu.stat"))
            .and_then(|s| parse_nr_throttled(&s));
        Self {
            cpu,
            freq_khz,
            governor,
            load1,
            throttled,
        }
    }

    /// Sample this host now (best effort).
    pub fn sample() -> Self {
        Self::from_reader(|path| std::fs::read_to_string(path).ok())
    }
}

/// `value` or `na`.
pub fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "na".to_string(), |v| v.to_string())
}

/// The host fields of one report row: start and end context side by side.
pub fn host_fields(start: &HostContext, end: &HostContext) -> String {
    let mut out = String::new();
    let governor = end.governor.as_ref().or(start.governor.as_ref());
    let throttled = match (start.throttled, end.throttled) {
        (Some(a), Some(b)) => Some(b.saturating_sub(a)),
        _ => None,
    };
    let _ = write!(
        out,
        "cpu_start={} cpu_end={} freq_start_khz={} freq_end_khz={} governor={} \
         load1_start={} load1_end={} cgroup_throttled_delta={}",
        opt(start.cpu),
        opt(end.cpu),
        opt(start.freq_khz),
        opt(end.freq_khz),
        opt(governor),
        opt(start.load1.map(|l| format!("{l:.2}"))),
        opt(end.load1.map(|l| format!("{l:.2}"))),
        opt(throttled),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A stat line whose command name has spaces and a `)`, on CPU 12.
    fn stat_on(cpu: u32) -> String {
        let mut fields = vec!["S".to_string()];
        // Fields 4..=38 are placeholders; field 39 is the CPU.
        fields.extend((4..=38).map(|n| n.to_string()));
        fields.push(cpu.to_string());
        fields.extend(["0", "0", "0"].map(String::from));
        format!("4242 (coppa bench) x) {}", fields.join(" "))
    }

    fn reader(files: HashMap<&'static str, String>) -> impl Fn(&str) -> Option<String> {
        move |path| files.get(path).cloned()
    }

    #[test]
    fn host_context_uses_measured_cpu() {
        let files = HashMap::from([
            ("/proc/thread-self/stat", stat_on(12)),
            (
                "/sys/devices/system/cpu/cpu12/cpufreq/scaling_cur_freq",
                "3600000\n".to_string(),
            ),
            (
                "/sys/devices/system/cpu/cpu12/cpufreq/scaling_governor",
                "schedutil\n".to_string(),
            ),
            // A different CPU's figures must not be picked up.
            (
                "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
                "800000\n".to_string(),
            ),
            (
                "/proc/loadavg",
                "13.68 12.00 11.00 3/900 4242\n".to_string(),
            ),
            ("/proc/self/cgroup", "0::/user.slice/bench\n".to_string()),
            (
                "/sys/fs/cgroup/user.slice/bench/cpu.stat",
                "usage_usec 10\nnr_periods 5\nnr_throttled 7\nthrottled_usec 9\n".to_string(),
            ),
        ]);
        let ctx = HostContext::from_reader(reader(files));
        assert_eq!(ctx.cpu, Some(12));
        assert_eq!(ctx.freq_khz, Some(3_600_000));
        assert_eq!(ctx.governor.as_deref(), Some("schedutil"));
        assert_eq!(ctx.load1, Some(13.68));
        assert_eq!(ctx.throttled, Some(7));

        // A migration between the ends shows as two CPUs.
        let mut moved = ctx.clone();
        moved.cpu = Some(3);
        moved.throttled = Some(9);
        let fields = host_fields(&ctx, &moved);
        assert!(fields.contains("cpu_start=12 cpu_end=3"), "{fields}");
        assert!(fields.contains("freq_start_khz=3600000"), "{fields}");
        assert!(fields.contains("load1_start=13.68"), "{fields}");
        assert!(fields.contains("cgroup_throttled_delta=2"), "{fields}");
    }

    #[test]
    fn missing_host_context_is_unavailable() {
        let ctx = HostContext::from_reader(|_| None);
        assert_eq!(ctx, HostContext::default());
        let fields = host_fields(&ctx, &ctx);
        assert_eq!(
            fields,
            "cpu_start=na cpu_end=na freq_start_khz=na freq_end_khz=na governor=na \
             load1_start=na load1_end=na cgroup_throttled_delta=na"
        );

        // Malformed lines are unavailable too, never zero.
        assert_eq!(parse_last_cpu("4242 (x) S 1 2"), None);
        assert_eq!(parse_last_cpu("no parenthesis"), None);
        assert_eq!(parse_load1("busy"), None);
        assert_eq!(parse_load1("NaN 1 1"), None);
        assert_eq!(parse_nr_throttled("nr_periods 5\n"), None);
        assert_eq!(parse_nr_throttled("nr_throttled x\n"), None);
        assert_eq!(parse_cgroup_v2_path("1:cpu:/x\n"), None);
        // Present stat, missing cpufreq directory (a VM): CPU known, clock not.
        let files = HashMap::from([("/proc/thread-self/stat", stat_on(5))]);
        let ctx = HostContext::from_reader(reader(files));
        assert_eq!(ctx.cpu, Some(5));
        assert_eq!(ctx.freq_khz, None);
        assert_eq!(ctx.governor, None);
    }

    #[test]
    fn live_host_reads_do_not_panic() {
        let ctx = HostContext::sample();
        #[cfg(target_os = "linux")]
        assert!(ctx.cpu.is_some(), "Linux exposes /proc/thread-self/stat");
        let _ = host_fields(&ctx, &ctx);
    }

    #[test]
    fn thread_clock_advances_with_work() {
        let Some(start) = thread_cpu_ns() else {
            #[cfg(target_os = "linux")]
            panic!("Linux has a thread CPU clock");
            #[cfg(not(target_os = "linux"))]
            return;
        };
        let ms = calibrate_ms().expect("calibration on a thread CPU clock");
        assert!(ms > 0.0 && ms.is_finite());
        assert!(thread_cpu_ns().unwrap() > start);
    }
}
