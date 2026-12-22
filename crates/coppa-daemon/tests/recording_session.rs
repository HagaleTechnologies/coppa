//! COP-278 Scenario 1: a session is recorded and replayed.
//!
//! Two real `EventLoop` stations on the half-duplex virtual cable of
//! `pat_vara_session.rs`. Station B records with `[recording] enabled =
//! true`; A connects, sends 500 bytes and disconnects. Every recording B
//! wrote is then replayed the way `coppa rx` replays a WAV
//! (`EngineConfig::from_profile`, 4,096-sample reads, 8,192 samples of
//! trailing silence), and the frames it finds must be the frames the log
//! lists. `crates/coppa-cli/tests/recording_replay.rs` runs the real `coppa rx`
//! binary on a recording.

// COP-142: the std-clock ban in clippy.toml targets event_loop only.
#![allow(clippy::disallowed_methods)]

mod vara_loop;
use vara_loop::*;

use coppa_daemon::recording::parse_recording_name;
use coppa_engine::profiles::get_profile;
use coppa_engine::{CoppaCore, EngineConfig, StreamFrame};
use std::path::{Path, PathBuf};
use std::time::Duration;

const CRC: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| b' ' + ((i as u8).wrapping_mul(7).wrapping_add(seed) % 94))
        .collect()
}

/// Decode `wav` as `coppa rx --profile <profile>` does.
fn replay(wav: &Path, profile: &str) -> Vec<StreamFrame> {
    let mut reader = hound::WavReader::open(wav).unwrap();
    let spec = reader.spec();
    assert_eq!(
        (spec.channels, spec.sample_rate, spec.bits_per_sample),
        (1, 48_000, 16),
        "{}",
        wav.display()
    );
    let samples: Vec<f32> = reader
        .samples::<i16>()
        .map(|s| f32::from(s.unwrap()) / 32768.0)
        .collect();
    let mut core = CoppaCore::with_config(EngineConfig::from_profile(
        get_profile(profile).expect("the log names a known profile"),
    ));
    let mut frames = Vec::new();
    for chunk in samples.chunks(4096) {
        frames.extend(core.push_samples(chunk));
    }
    frames.extend(core.push_samples(&[0.0; 8192]));
    frames
}

/// Every recording pair in `dir`, lowest sequence first, checking that each
/// file has its partner and that nothing else is there.
fn pairs(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut out: Vec<(u64, PathBuf, PathBuf)> = Vec::new();
    for name in &names {
        let (seq, _) =
            parse_recording_name(name).unwrap_or_else(|| panic!("{name} is not a recording name"));
        if let Some(stem) = name.strip_suffix(".wav") {
            let log = format!("{stem}.jsonl");
            assert!(names.contains(&log), "{name} has no log");
            out.push((seq, dir.join(name), dir.join(log)));
        } else {
            let stem = name.strip_suffix(".jsonl").unwrap();
            assert!(names.contains(&format!("{stem}.wav")), "{name} has no WAV");
        }
    }
    out.sort_by_key(|(seq, _, _)| *seq);
    out.into_iter().map(|(_, wav, log)| (wav, log)).collect()
}

#[tokio::test(start_paused = true)]
async fn recorded_session_replays_to_the_frames_its_log_lists() {
    let scratch = std::env::temp_dir().join(format!("cop278-session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let dir = scratch.join("recordings");
    let local = tokio::task::LocalSet::new();
    let directory = dir.to_string_lossy().into_owned();
    local
        .run_until(async {
            let (a_station, a_audio) = station("N1CALL").await;
            let (b_station, b_audio, control) = station_with("N0CALL", |config| {
                config.recording.enabled = true;
                config.recording.directory = directory;
            })
            .await;
            let control = control.expect("B records");
            spawn_cable(&a_station, a_audio, &b_station, b_audio);

            let mut a = PatVara::open(&a_station).await;
            let mut b = PatVara::open(&b_station).await;
            b.command("LISTEN ON", "OK").await;
            a.command("CONNECT N1CALL N0CALL", "OK").await;
            a.wait("CONNECTED", CONNECT_TIMEOUT).await;
            b.wait("CONNECTED", CONNECT_TIMEOUT).await;

            let block = pattern(500, 5);
            a.write_data(&block).await;
            a.flush().await;
            assert_eq!(b.read_data(block.len()).await, block, "500 B, byte-exact");

            a.close().await;
            b.wait("DISCONNECTED", DISCONNECT_TIMEOUT).await;
            // Let B hear (and record) the rest of the cable.
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                control.sync(Duration::from_secs(10)),
                "the writer caught up"
            );
        })
        .await;

    let pairs = pairs(&dir);
    assert!(!pairs.is_empty(), "B wrote a recording");
    let mut total_frames = 0;
    for (wav, log) in &pairs {
        let text = std::fs::read_to_string(log).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["event"], "start", "{}", log.display());
        let profile = lines[0]["profile"].as_str().unwrap().to_string();
        assert_eq!(profile, "HF_STANDARD");
        let logged: Vec<&serde_json::Value> = lines
            .iter()
            .filter(|line| line["event"] == "frame" && line["decompress_error"] != true)
            .collect();
        let replayed = replay(wav, &profile);
        println!(
            "{}: {} frame lines, {} replayed",
            wav.display(),
            logged.len(),
            replayed.len()
        );
        assert_eq!(logged.len(), replayed.len(), "{}: {text}", wav.display());
        for (line, frame) in logged.iter().zip(&replayed) {
            let sample = line["sample"].as_i64().unwrap();
            assert!(sample >= 0, "{line}");
            assert!(
                (sample - frame.frame_start as i64).abs() <= 48,
                "logged {sample}, replay {}",
                frame.frame_start
            );
            let payload = frame.payload.as_ref().unwrap();
            assert_eq!(line["level"], u64::from(frame.speed_level));
            assert_eq!(line["payload_len"], payload.len() as u64);
            assert_eq!(
                line["payload_crc32"],
                format!("{:08x}", CRC.checksum(payload))
            );
        }
        total_frames += logged.len();
    }
    assert!(total_frames > 0, "the log lists at least one frame");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        for (wav, log) in &pairs {
            assert_eq!(mode(wav), 0o600);
            assert_eq!(mode(log), 0o600);
        }
    }

    // For the manual check in the plan's Verification section only.
    if let Some(keep) = std::env::var_os("COPPA_KEEP_RECORDING_DIR") {
        let keep = PathBuf::from(keep);
        std::fs::create_dir_all(&keep).unwrap();
        for (wav, log) in &pairs {
            for path in [wav, log] {
                std::fs::copy(path, keep.join(path.file_name().unwrap())).unwrap();
            }
        }
    }
    drop(local);
    let _ = std::fs::remove_dir_all(&scratch);
}
