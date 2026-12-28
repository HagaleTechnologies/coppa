//! COP-283: `coppa-bench efficiency`, CPU and allocations per frame.
//!
//! One command measures every always-on and per-frame path in process
//! ([`workloads::WORKLOADS`]) and prints one row per workload: CPU time per
//! second of audio, allocation events and requested bytes per frame and per
//! audio second, peak transient heap, and the host's clock and load at both
//! ends of the window. `crates/coppa-bench/efficiency-ceilings.toml` holds
//! the recorded baselines and limits that two lib tests enforce:
//!
//! - `efficiency_allocations_within_ceilings` (every profile, every
//!   platform): the largest allocation event count over a workload's windows
//!   must not exceed `2 x baseline - 1` for the build's profile family
//!   (debug assertions on or off).
//! - `efficiency_cpu_within_ceilings` (release, Linux x86-64 only): CPU per
//!   audio second divided by the CPU time of a fixed calibration loop on the
//!   same thread must not exceed twice the recorded ratio. The ratio cancels
//!   most of a shared host's clock-speed swing; it does not make figures
//!   comparable across architectures.
//!
//! Record new baselines with `efficiency_record_baselines` (ignored; see the
//! bench README).

pub mod alloc;
pub mod measure;
pub mod workloads;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Deserialize;

use measure::{host_fields, opt};
use workloads::{Measurement, Workload, FRAME_REPS, WORKLOADS};

/// The checked-in ceiling table.
pub const CEILINGS_TOML: &str = include_str!("../../efficiency-ceilings.toml");

/// The command to rerun when a ceiling trips.
pub const RECORD_HINT: &str =
    "rerun cargo test -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture";

/// One workload's recorded baselines and limits.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Ceiling {
    /// Allocation events under the default `test` profile.
    pub test_alloc_baseline: u64,
    /// Allocation events under `--profile ci`.
    pub ci_alloc_baseline: u64,
    /// Allocation events under `--release`.
    pub release_alloc_baseline: u64,
    /// Inclusive cap with debug assertions on: `2 x max(test, ci) - 1`, or 0.
    pub debug_alloc_limit: u64,
    /// Inclusive cap with debug assertions off: `2 x release - 1`, or 0.
    pub release_alloc_limit: u64,
    /// Median CPU ratio of three release runs on Linux x86-64.
    pub linux_x86_64_cpu_ratio_baseline: f64,
    /// Inclusive cap on that ratio: twice the baseline.
    pub linux_x86_64_cpu_ratio_limit: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CeilingFile {
    workload: BTreeMap<String, Ceiling>,
}

/// The allocation cap for a baseline: `2 x baseline - 1`, or 0 for 0.
pub fn alloc_cap(baseline: u64) -> u64 {
    (2 * baseline).saturating_sub(1)
}

/// Parse a ceiling table and check it covers exactly `ids` with consistent limits.
pub fn parse_ceilings(text: &str, ids: &[&str]) -> Result<BTreeMap<String, Ceiling>, String> {
    let file: CeilingFile =
        toml::from_str(text).map_err(|e| format!("efficiency-ceilings.toml: {e}"))?;
    for id in ids {
        if !file.workload.contains_key(*id) {
            return Err(format!(
                "efficiency-ceilings.toml: no entry for workload {id}"
            ));
        }
    }
    for (id, c) in &file.workload {
        if !ids.contains(&id.as_str()) {
            return Err(format!(
                "efficiency-ceilings.toml: entry {id} names no workload"
            ));
        }
        let debug = alloc_cap(c.test_alloc_baseline.max(c.ci_alloc_baseline));
        if c.debug_alloc_limit != debug {
            return Err(format!(
                "efficiency-ceilings.toml: {id}: debug_alloc_limit {} is not {debug} \
                 (2 x max(test, ci) - 1)",
                c.debug_alloc_limit
            ));
        }
        let release = alloc_cap(c.release_alloc_baseline);
        if c.release_alloc_limit != release {
            return Err(format!(
                "efficiency-ceilings.toml: {id}: release_alloc_limit {} is not {release} \
                 (2 x release - 1)",
                c.release_alloc_limit
            ));
        }
        let (base, limit) = (
            c.linux_x86_64_cpu_ratio_baseline,
            c.linux_x86_64_cpu_ratio_limit,
        );
        if !(base.is_finite() && limit.is_finite() && base > 0.0 && limit > 0.0) {
            return Err(format!(
                "efficiency-ceilings.toml: {id}: CPU ratio baseline {base} and limit {limit} \
                 must be finite and positive"
            ));
        }
        if (limit - 2.0 * base).abs() > 1e-3 * base.max(1e-9) + 5e-4 {
            return Err(format!(
                "efficiency-ceilings.toml: {id}: CPU ratio limit {limit} is not twice the \
                 baseline {base}"
            ));
        }
    }
    Ok(file.workload)
}

/// The checked-in table, checked against the registry.
pub fn ceilings() -> Result<BTreeMap<String, Ceiling>, String> {
    let ids: Vec<&str> = WORKLOADS.iter().map(|w| w.id).collect();
    parse_ceilings(CEILINGS_TOML, &ids)
}

/// Which allocation baseline family this build belongs to.
pub fn profile_family() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// The build's allocation cap for a workload.
pub fn alloc_limit(c: &Ceiling) -> u64 {
    if cfg!(debug_assertions) {
        c.debug_alloc_limit
    } else {
        c.release_alloc_limit
    }
}

/// Fail when `events` exceeds the inclusive `limit`, naming the workload.
pub fn check_allocations(id: &str, events: u64, limit: u64) -> Result<(), String> {
    if events > limit {
        return Err(format!(
            "{id}: allocation events {events} exceed limit {limit} ({}, {} {}); {RECORD_HINT}",
            profile_family(),
            std::env::consts::OS,
            std::env::consts::ARCH,
        ));
    }
    Ok(())
}

/// Fail when `ratio` exceeds the inclusive `limit`, naming the workload and both values.
pub fn check_cpu(id: &str, ratio: f64, limit: f64) -> Result<(), String> {
    if !ratio.is_finite() || ratio > limit {
        return Err(format!(
            "{id}: CPU ratio {ratio:.3} exceeds limit {limit:.3} (release, linux x86_64); \
             {RECORD_HINT}"
        ));
    }
    Ok(())
}

/// Whether this build enforces the recorded CPU ratios.
pub fn cpu_ceiling_applies() -> bool {
    cfg!(all(
        not(debug_assertions),
        target_os = "linux",
        target_arch = "x86_64"
    ))
}

/// CPU per input duration over the calibration time: CPU ms per audio second
/// (or per construction) divided by calibration ms.
pub fn cpu_ratio(m: &Measurement, calibration_ms: Option<f64>) -> Option<f64> {
    let cpu_ms = m.best.cpu_ns? as f64 / 1e6;
    let per = match m.audio_s {
        Some(s) if s > 0.0 => cpu_ms / s,
        Some(_) => return None,
        None => cpu_ms,
    };
    let cal = calibration_ms.filter(|c| *c > 0.0)?;
    Some(per / cal)
}

fn ratio(n: f64, d: Option<f64>) -> String {
    match d {
        Some(d) if d > 0.0 => format!("{:.3}", n / d),
        _ => "na".to_string(),
    }
}

/// The header line of a report.
pub fn header_line(calibration_ms: Option<f64>) -> String {
    format!(
        "efficiency profile={} arch={} clock={} calibration_ms={}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::ARCH,
        if calibration_ms.is_some() {
            "thread_cpu"
        } else {
            "wall"
        },
        opt(calibration_ms.map(|c| format!("{c:.3}"))),
    )
}

/// One report row. `counting` says whether the counting allocator is installed.
pub fn format_row(
    m: &Measurement,
    calibration_ms: Option<f64>,
    ceiling: Option<&Ceiling>,
    counting: bool,
) -> String {
    let s = &m.best;
    let cpu_ms = s.cpu_ns.map(|ns| ns as f64 / 1e6);
    let frames = (m.frames > 0).then_some(m.frames as f64);
    let audio = m.audio_s.filter(|a| *a > 0.0);
    let mut row = String::new();
    let _ = write!(
        row,
        "{} audio_s={}",
        m.id,
        opt(m.audio_s.map(|a| format!("{a:.6}")))
    );
    let _ = write!(row, " cpu_ms={}", opt(cpu_ms.map(|c| format!("{c:.3}"))));
    let per_audio = match (cpu_ms, audio) {
        (Some(c), Some(a)) => Some(format!("{:.3}", c / a)),
        _ => None,
    };
    let _ = write!(row, " cpu_ms_per_audio_s={}", opt(per_audio));
    let _ = write!(row, " wall_ms={:.3}", s.wall_ns as f64 / 1e6);
    let decoded = m.decoded.map(|(g, w)| format!("{g}/{w}"));
    let _ = write!(row, " decoded={} frames={}", opt(decoded), m.frames);
    if counting {
        let a = &s.alloc;
        let _ = write!(
            row,
            " allocs={} allocs_per_frame={} bytes={} bytes_per_frame={} allocs_per_audio_s={} \
             bytes_per_audio_s={} peak_bytes={} live_delta_bytes={}",
            a.events,
            ratio(a.events as f64, frames),
            a.bytes,
            ratio(a.bytes as f64, frames),
            ratio(a.events as f64, audio),
            ratio(a.bytes as f64, audio),
            a.peak_bytes,
            a.live_delta_bytes,
        );
    } else {
        row.push_str(
            " allocs=na allocs_per_frame=na bytes=na bytes_per_frame=na allocs_per_audio_s=na \
             bytes_per_audio_s=na peak_bytes=na live_delta_bytes=na",
        );
    }
    let _ = write!(row, " alloc_limit={}", opt(ceiling.map(alloc_limit)));
    let r = cpu_ratio(m, calibration_ms);
    let _ = write!(row, " cpu_ratio={}", opt(r.map(|r| format!("{r:.3}"))));
    let limit = ceiling
        .filter(|_| cpu_ceiling_applies())
        .map(|c| format!("{:.3}", c.linux_x86_64_cpu_ratio_limit));
    let _ = write!(row, " cpu_ratio_limit={}", opt(limit));
    let _ = write!(row, " {}", host_fields(&s.start, &s.end));
    row
}

/// The workloads a filter selects: all of them for `None`.
pub fn select(filter: Option<&str>) -> Result<Vec<&'static Workload>, String> {
    match filter {
        None => Ok(WORKLOADS.iter().collect()),
        Some(id) => workloads::find(id).map(|w| vec![w]).ok_or_else(|| {
            let known: Vec<&str> = WORKLOADS.iter().map(|w| w.id).collect();
            format!(
                "efficiency: unknown workload {id}; known: {}",
                known.join(", ")
            )
        }),
    }
}

/// Run the selected workloads and write one line each to `out` as it
/// completes. Returns the first workload error after running the rest.
pub fn run_report(
    filter: Option<&str>,
    reps: usize,
    mut out: impl std::io::Write,
) -> Result<(), String> {
    let selected = select(filter)?;
    let table = ceilings().ok();
    let counting = alloc::is_installed();
    let calibration = measure::calibrate_ms();
    writeln!(out, "{}", header_line(calibration)).map_err(|e| e.to_string())?;
    let mut first_error = None;
    for w in selected {
        match (w.run)(reps) {
            Ok(m) => {
                let ceiling = table.as_ref().and_then(|t| t.get(w.id));
                writeln!(out, "{}", format_row(&m, calibration, ceiling, counting))
                    .map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Default per-frame repetitions of the command.
pub const DEFAULT_REPS: usize = FRAME_REPS;

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(test: u64, ci: u64, release: u64, cpu: f64) -> String {
        format!(
            "test_alloc_baseline = {test}\nci_alloc_baseline = {ci}\nrelease_alloc_baseline = {release}\n\
             debug_alloc_limit = {}\nrelease_alloc_limit = {}\n\
             linux_x86_64_cpu_ratio_baseline = {cpu}\nlinux_x86_64_cpu_ratio_limit = {}\n",
            alloc_cap(test.max(ci)),
            alloc_cap(release),
            2.0 * cpu
        )
    }

    #[test]
    fn efficiency_ceilings_cover_registry() {
        let table = ceilings().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(table.len(), WORKLOADS.len());
        for w in WORKLOADS {
            assert!(table.contains_key(w.id), "{}", w.id);
        }
    }

    #[test]
    fn ceiling_table_rejects_missing_extra_and_invalid_entries() {
        let one = ["a"];
        let good = format!("[workload.a]\n{}", entry(10, 12, 8, 0.5));
        let table = parse_ceilings(&good, &one).unwrap();
        assert_eq!(table["a"].debug_alloc_limit, 23);
        assert_eq!(table["a"].release_alloc_limit, 15);

        let missing = parse_ceilings(&good, &["a", "b"]).unwrap_err();
        assert!(missing.contains("no entry for workload b"), "{missing}");
        let extra = format!("{good}[workload.z]\n{}", entry(1, 1, 1, 1.0));
        let err = parse_ceilings(&extra, &one).unwrap_err();
        assert!(err.contains("entry z names no workload"), "{err}");

        let wrong_cap = good.replace("debug_alloc_limit = 23", "debug_alloc_limit = 24");
        let err = parse_ceilings(&wrong_cap, &one).unwrap_err();
        assert!(err.contains("a: debug_alloc_limit 24 is not 23"), "{err}");
        let wrong_release = good.replace("release_alloc_limit = 15", "release_alloc_limit = 16");
        assert!(parse_ceilings(&wrong_release, &one).is_err());

        for (bad_base, bad_limit) in [
            ("-0.5", "-1"),
            ("nan", "nan"),
            ("inf", "inf"),
            ("0.0", "0.0"),
        ] {
            let text = good
                .replace(
                    "linux_x86_64_cpu_ratio_baseline = 0.5",
                    &format!("linux_x86_64_cpu_ratio_baseline = {bad_base}"),
                )
                .replace(
                    "linux_x86_64_cpu_ratio_limit = 1",
                    &format!("linux_x86_64_cpu_ratio_limit = {bad_limit}"),
                );
            let err = parse_ceilings(&text, &one).unwrap_err();
            assert!(
                err.contains("must be finite and positive"),
                "{bad_base}: {err}"
            );
        }
        let loose = good.replace(
            "linux_x86_64_cpu_ratio_limit = 1",
            "linux_x86_64_cpu_ratio_limit = 3",
        );
        let err = parse_ceilings(&loose, &one).unwrap_err();
        assert!(err.contains("not twice the baseline"), "{err}");

        let negative = good.replace("test_alloc_baseline = 10", "test_alloc_baseline = -10");
        assert!(parse_ceilings(&negative, &one).is_err());
        let unknown = format!("{good}surprise = 1\n");
        assert!(parse_ceilings(&unknown, &one).is_err());
        let malformed = "[workload.a\n";
        assert!(parse_ceilings(malformed, &one).is_err());
    }

    #[test]
    fn zero_baseline_caps_at_zero() {
        assert_eq!(alloc_cap(0), 0);
        assert_eq!(alloc_cap(1), 1);
        assert_eq!(alloc_cap(197), 393);
        assert!(check_allocations("floor-idle", 0, alloc_cap(0)).is_ok());
        assert!(check_allocations("floor-idle", 1, alloc_cap(0)).is_err());
    }

    #[test]
    fn doubled_level4_decode_names_workload() {
        // The ticket's scenario: a change doubles the allocations of a level 4
        // decode. The same checker the gate uses must fail and name it.
        let table = ceilings().unwrap();
        let c = &table["hf-decode-l4"];
        let baseline = if cfg!(debug_assertions) {
            c.test_alloc_baseline.max(c.ci_alloc_baseline)
        } else {
            c.release_alloc_baseline
        };
        assert!(baseline > 0);
        let limit = alloc_limit(c);
        assert!(check_allocations("hf-decode-l4", baseline, limit).is_ok());
        assert!(check_allocations("hf-decode-l4", 2 * baseline - 1, limit).is_ok());
        let err = check_allocations("hf-decode-l4", 2 * baseline, limit).unwrap_err();
        assert!(err.starts_with("hf-decode-l4: allocation events"), "{err}");
        assert!(
            err.contains(&format!("{} exceed limit {limit}", 2 * baseline)),
            "{err}"
        );
        assert!(err.contains("efficiency_record_baselines"), "{err}");
    }

    #[test]
    fn cpu_over_ceiling_names_workload() {
        assert!(check_cpu("hf-decode-l4", 1.330, 1.330).is_ok());
        let err = check_cpu("hf-decode-l4", 1.331, 1.330).unwrap_err();
        assert!(
            err.starts_with("hf-decode-l4: CPU ratio 1.331 exceeds limit 1.330"),
            "{err}"
        );
        assert!(check_cpu("busy-idle", f64::NAN, 1.0).is_err());
    }

    #[test]
    fn report_rows_use_na_for_missing_values() {
        let m = Measurement {
            id: "engine-construction",
            audio_s: None,
            frames: 1,
            decoded: None,
            best: workloads::Sample::default(),
            max_events: 0,
            reps: 1,
        };
        let row = format_row(&m, None, None, false);
        for field in [
            "audio_s=na",
            "cpu_ms=na",
            "cpu_ms_per_audio_s=na",
            "decoded=na",
            "allocs=na",
            "peak_bytes=na",
            "alloc_limit=na",
            "cpu_ratio=na",
            "cpu_ratio_limit=na",
            "cpu_start=na",
        ] {
            assert!(row.contains(field), "{field} missing from {row}");
        }
        assert!(header_line(None).contains("clock=wall calibration_ms=na"));
        assert!(select(Some("nope"))
            .unwrap_err()
            .contains("unknown workload nope"));
    }

    #[test]
    fn efficiency_allocations_within_ceilings() {
        assert!(alloc::is_installed(), "lib tests install ScopedCounting");
        let table = ceilings().unwrap_or_else(|e| panic!("{e}"));
        let run = |w: &Workload| (w.run)(DEFAULT_REPS).unwrap_or_else(|e| panic!("{e}"));
        let failures: Vec<String> = WORKLOADS
            .iter()
            .filter_map(|w| {
                let limit = alloc_limit(&table[w.id]);
                let first = run(w);
                check_allocations(w.id, first.max_events, limit).err()?;
                // coppa-codec's process-wide preamble and confirmation-plan
                // caches are FIFOs shared with the tests on other threads; one
                // of them can evict this workload's entry, and the next window
                // rebuilds it. That is a one-off. A real regression repeats,
                // so only a second run over the limit fails.
                let second = run(w);
                check_allocations(w.id, second.max_events, limit)
                    .err()
                    .map(|e| format!("{e} (first run: {} events)", first.max_events))
            })
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[cfg_attr(
        debug_assertions,
        ignore = "CPU ratios are recorded for release builds: cargo test --release -p coppa-bench --lib efficiency_cpu"
    )]
    fn efficiency_cpu_within_ceilings() {
        let table = ceilings().unwrap_or_else(|e| panic!("{e}"));
        let mut failures = Vec::new();
        for w in WORKLOADS {
            let limit = table[w.id].linux_x86_64_cpu_ratio_limit;
            // Calibrate next to each workload so both see the same clock.
            let cal = measure::calibrate_ms();
            let m = (w.run)(DEFAULT_REPS).unwrap_or_else(|e| panic!("{e}"));
            let ratio = cpu_ratio(&m, cal).expect("Linux has a thread CPU clock");
            if let Err(e) = check_cpu(w.id, ratio, limit) {
                failures.push(e);
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Print raw rows for recording baselines: the gate's own windows, no
    /// ceilings applied. Run under the default profile, `--profile ci` and
    /// `--release`; see the bench README.
    #[test]
    #[ignore = "records baselines; run explicitly with --ignored --nocapture"]
    fn efficiency_record_baselines() {
        println!("{}", header_line(measure::calibrate_ms()));
        for w in WORKLOADS {
            let cal = measure::calibrate_ms();
            let m = (w.run)(DEFAULT_REPS).unwrap_or_else(|e| panic!("{e}"));
            println!(
                "record {} family={} max_allocs={} cpu_ratio={}",
                m.id,
                profile_family(),
                m.max_events,
                opt(cpu_ratio(&m, cal).map(|r| format!("{r:.4}")))
            );
        }
    }
}
