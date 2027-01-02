//! COP-283: `coppa-bench efficiency` through the real binary.
//!
//! These tests assert row IDs, denominators and field formats, not clock
//! readings: the CPU figures depend on the host.

use std::collections::BTreeMap;
use std::process::Command;

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_coppa-bench"))
        .args(args)
        .output()
        .expect("run coppa-bench");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).expect("utf-8 stdout"),
        String::from_utf8(out.stderr).expect("utf-8 stderr"),
    )
}

/// `key=value` fields of one row, after its leading ID.
fn fields(row: &str) -> (String, BTreeMap<String, String>) {
    let mut parts = row.split_whitespace();
    let id = parts.next().expect("row ID").to_string();
    let map = parts
        .map(|p| {
            let (k, v) = p
                .split_once('=')
                .unwrap_or_else(|| panic!("field {p} in {row}"));
            (k.to_string(), v.to_string())
        })
        .collect();
    (id, map)
}

fn number(map: &BTreeMap<String, String>, key: &str) -> f64 {
    map[key]
        .parse()
        .unwrap_or_else(|_| panic!("{key}={} is not a number", map[key]))
}

const ROW_FIELDS: &[&str] = &[
    "audio_s",
    "cpu_ms",
    "cpu_ms_per_audio_s",
    "wall_ms",
    "decoded",
    "frames",
    "allocs",
    "allocs_per_frame",
    "bytes",
    "bytes_per_frame",
    "allocs_per_audio_s",
    "bytes_per_audio_s",
    "peak_bytes",
    "live_delta_bytes",
    "alloc_limit",
    "cpu_ratio",
    "cpu_ratio_limit",
    "cpu_start",
    "cpu_end",
    "freq_start_khz",
    "freq_end_khz",
    "governor",
    "load1_start",
    "load1_end",
    "cgroup_throttled_delta",
];

/// Check one row's fields and the arithmetic that ties them together.
fn check_row(row: &str) -> String {
    let (id, map) = fields(row);
    for key in ROW_FIELDS {
        assert!(map.contains_key(*key), "{id}: no {key} in {row}");
    }
    assert_eq!(
        map.len(),
        ROW_FIELDS.len(),
        "{id}: unexpected fields in {row}"
    );
    // The counting allocator is installed in the binary, so counts are numbers.
    let allocs = number(&map, "allocs");
    let bytes = number(&map, "bytes");
    assert!(number(&map, "peak_bytes") >= 0.0);
    assert!(number(&map, "alloc_limit") >= 0.0, "{id}: has a ceiling");
    assert!(number(&map, "wall_ms") >= 0.0);
    let frames = number(&map, "frames");
    if frames > 0.0 {
        let per = number(&map, "allocs_per_frame");
        assert!(
            (per - allocs / frames).abs() < 1e-3,
            "{id}: allocs_per_frame"
        );
        let per = number(&map, "bytes_per_frame");
        assert!(
            (per - bytes / frames).abs() < 1e-3 * bytes.max(1.0),
            "{id}: bytes_per_frame"
        );
    } else {
        assert_eq!(
            map["allocs_per_frame"], "na",
            "{id}: idle rows have no frames"
        );
    }
    if id == "engine-construction" {
        assert_eq!(map["audio_s"], "na");
        assert_eq!(map["cpu_ms_per_audio_s"], "na");
    } else {
        let audio = number(&map, "audio_s");
        assert!(audio > 0.0, "{id}: audio_s");
        let per = number(&map, "allocs_per_audio_s");
        assert!(
            (per - allocs / audio).abs() < 1e-3 * per.max(1.0),
            "{id}: allocs_per_audio_s"
        );
        if cfg!(target_os = "linux") {
            let cpu = number(&map, "cpu_ms");
            let per = number(&map, "cpu_ms_per_audio_s");
            assert!(
                (per - cpu / audio).abs() <= 1e-3 + 1e-3 * per,
                "{id}: cpu_ms_per_audio_s"
            );
        }
    }
    if let Some((got, want)) = map["decoded"].split_once('/') {
        assert_eq!(got, want, "{id}: decoded count");
    }
    if cfg!(target_os = "linux") {
        assert_ne!(
            map["cpu_start"], "na",
            "{id}: Linux reports the measuring CPU"
        );
        assert_ne!(
            map["load1_start"], "na",
            "{id}: Linux reports the load average"
        );
    }
    id
}

#[test]
fn efficiency_selects_one_workload() {
    let (code, stdout, stderr) = run(&["efficiency", "--workload", "hf-decode-l4", "--reps", "2"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "header and one row: {stdout}");
    assert!(lines[0].starts_with("efficiency profile="), "{}", lines[0]);
    assert!(lines[0].contains(&format!("arch={}", std::env::consts::ARCH)));
    let id = check_row(lines[1]);
    assert_eq!(id, "hf-decode-l4");
    let (_, map) = fields(lines[1]);
    assert_eq!(map["decoded"], "1/1");
    assert_eq!(map["frames"], "1");
    // 0.7875 s of level 4 airtime on hf_standard.
    assert!(
        (number(&map, "audio_s") - 0.7875).abs() < 0.05,
        "{}",
        map["audio_s"]
    );

    let (code, _, stderr) = run(&["efficiency", "--workload", "no-such-workload"]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("unknown workload no-such-workload"),
        "{stderr}"
    );
}

#[test]
fn efficiency_reports_all_workloads() {
    let (code, stdout, stderr) = run(&["efficiency", "--reps", "1"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let mut lines = stdout.lines();
    let header = lines.next().expect("header");
    assert!(header.starts_with("efficiency profile="), "{header}");
    if cfg!(target_os = "linux") {
        assert!(header.contains("clock=thread_cpu"), "{header}");
    }
    let ids: Vec<String> = lines.map(check_row).collect();
    // The ticket's scenario, plus the follow-up's rows.
    for id in [
        "hf-encode-l1",
        "hf-encode-l4",
        "hf-encode-l8",
        "hf-decode-l1",
        "hf-decode-l4",
        "hf-decode-l8",
        "hf-encode-l6-8cw",
        "hf-decode-l6-8cw",
        "vhf-encode-l5",
        "vhf-encode-l9",
        "vhf-decode-l5",
        "vhf-decode-l9",
        "vhf-decode-l9-8cw",
        "hf-encode-l4-short-cp",
        "hf-decode-l4-short-cp",
        "vhf-stream-idle",
        "vhf-stream-l9",
        "hf-stream-idle",
        "hf-stream-l4",
        "floor-idle",
        "busy-idle",
        "afsk-rx-idle",
        "afsk-rx-gaps",
        "afsk-rx-back-to-back",
        "afsk-fx25-rx",
        "afsk-tx",
        "engine-construction",
        "hf-decode-l4-watterson",
        "hf-decode-l4-awgn",
        "hf-decode-l6-watterson",
        "hf-decode-l6-awgn",
        "resample-capture",
        "resample-playback",
        "level-meter",
        "websocket-spectrum",
        "afsk-il2p-rx",
        "link-idle-floor-on",
        "link-idle-floor-off",
        "link-session-l4",
    ] {
        assert!(ids.iter().any(|i| i == id), "no {id} row in {stdout}");
    }
    assert_eq!(ids.len(), 39, "the complete in-process matrix");
    let unique: std::collections::BTreeSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "one row per workload");
}

#[cfg(not(all(target_os = "linux", feature = "cpal-backend")))]
#[test]
fn efficiency_process_requires_audio_support() {
    let (code, stdout, stderr) = run(&["efficiency", "process"]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("efficiency process requires Linux and a coppa-bench build with --features cpal-backend"),
        "{stderr}"
    );
}

#[cfg(all(target_os = "linux", feature = "cpal-backend"))]
#[test]
#[ignore = "requires release coppad and coppa with cpal-backend,kiss-tnc and a live ALSA cable"]
fn efficiency_process_uses_live_audio() {
    let root = coppa_bench::compare::repo_root();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| root.join("target"), |target| root.join(target));
    let coppad = target.join("release/coppad");
    let coppa = target.join("release/coppa");
    let (code, stdout, stderr) = run(&[
        "efficiency",
        "process",
        "--coppad",
        coppad.to_str().unwrap(),
        "--coppa",
        coppa.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stderr}\n{stdout}");
    assert!(stdout
        .lines()
        .next()
        .unwrap()
        .contains("audio=alsa-file-pcm"));
    let mut measured = std::collections::BTreeSet::new();
    for row in stdout.lines().skip(1) {
        let (case, map) = fields(row);
        if map.contains_key("tid") {
            assert!(map.contains_key("voluntary_switches"));
            continue;
        }
        assert!(measured.insert((case.clone(), map["station"].clone())));
        assert!(number(&map, "audio_s") > 0.0, "{row}");
        assert!(number(&map, "cpu_ms") > 0.0, "{row}");
        assert!(number(&map, "threads_matched") > 0.0, "{row}");
        assert_eq!(map["allocs"], "na", "{row}");
        assert_eq!(
            map["delivered_bytes"],
            if case == "coppad-session" {
                "3000"
            } else {
                "0"
            }
        );
    }
    assert_eq!(
        measured,
        [
            ("coppad-idle", "A"),
            ("coppad-session", "A"),
            ("coppad-session", "B"),
            ("tnc-idle", "A")
        ]
        .into_iter()
        .map(|(case, side)| (case.to_string(), side.to_string()))
        .collect()
    );
}
