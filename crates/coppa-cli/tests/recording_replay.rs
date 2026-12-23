//! COP-278 Scenario 1 with the real binary: `coppa rx` replays a recording
//! written by coppad's recorder to the frames its log lists.

use coppa_daemon::config::RecordingConfig;
use coppa_daemon::recording::{parse_recording_name, RecordEvent, Recorder, RecordingHeader};
use coppa_engine::profiles::get_profile;
use coppa_engine::{CoppaCore, EngineConfig};
use std::path::PathBuf;
use std::time::Duration;

/// CRC-32 (zlib/ISO-HDLC), as the recording log writes it.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn engine() -> CoppaCore {
    CoppaCore::with_config(EngineConfig::from_profile(
        get_profile("HF_STANDARD").unwrap(),
    ))
}

#[test]
fn coppa_rx_reports_the_frames_a_recording_log_lists() {
    assert_eq!(crc32(b"hello coppa"), 0x0db3_5d7b);
    let dir = std::env::temp_dir().join(format!("cop278-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // The planning probe's stream: four frames at levels 2, 4, 1 and 3.
    let tx = engine();
    let mut stream = vec![0.0f32; 4_800];
    for (level, len) in [(2u8, 11usize), (4, 150), (1, 40), (3, 100)] {
        let payload: Vec<u8> = if len == 11 {
            b"hello coppa".to_vec()
        } else {
            (0..len)
                .map(|i| (i as u8).wrapping_mul(3) ^ level)
                .collect()
        };
        stream.extend(tx.encode_bytes_at_level(&payload, level).unwrap());
        stream.extend(std::iter::repeat_n(0.0f32, 20_000));
    }

    let config = RecordingConfig {
        enabled: true,
        directory: dir.to_string_lossy().into_owned(),
        max_total_mb: 100,
        ..RecordingConfig::default()
    };
    let header = RecordingHeader {
        coppad_version: env!("CARGO_PKG_VERSION").to_string(),
        git_sha: "test".to_string(),
        profile: "HF_STANDARD".to_string(),
        band: "hf".to_string(),
        cp_mode: "long".to_string(),
        sample_rate: 48_000,
    };
    let mut recorder = Recorder::start(&config, header).unwrap();
    let mut rx = engine();
    let mut position = 0u64;
    for chunk in stream.chunks(960) {
        recorder.audio(chunk, true);
        let mut half = rx.take_receive().unwrap();
        let frames = half.push_samples(chunk);
        let pushed = half.samples_pushed();
        rx.put_receive(half);
        position += chunk.len() as u64;
        for frame in frames {
            let payload = frame.payload.unwrap();
            recorder.event(RecordEvent::Frame {
                at: position - (pushed - frame.frame_start),
                level: frame.speed_level,
                snr_db: frame.snr_db,
                cfo_hz: frame.cfo_hz,
                payload_len: payload.len(),
                payload_crc32: Some(crc32(&payload)),
                decompress_error: false,
            });
        }
    }
    assert!(
        recorder.finish(Duration::from_secs(10)),
        "the writer finished"
    );

    let mut wav = None;
    let mut log = None;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path: PathBuf = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(parse_recording_name(&name).is_some(), "{name}");
        match path.extension().and_then(|e| e.to_str()) {
            Some("wav") => wav = Some(path),
            Some("jsonl") => log = Some(path),
            _ => panic!("unexpected file {name}"),
        }
    }
    let (wav, log) = (wav.expect("a WAV"), log.expect("a log"));
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let profile = lines[0]["profile"].as_str().unwrap().to_string();
    let logged: Vec<&serde_json::Value> = lines
        .iter()
        .filter(|line| line["event"] == "frame")
        .collect();
    assert_eq!(logged.len(), 4, "{lines:?}");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_coppa"))
        .args(["rx", "--json", "--profile", &profile])
        .arg(&wav)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "coppa rx failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reported: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(reported.len(), logged.len(), "{reported:?}");
    for (out, line) in reported.iter().zip(&logged) {
        assert_eq!(out["frame_start"], line["sample"]);
        assert_eq!(out["speed_level"], line["level"]);
        let payload = unhex(out["payload_hex"].as_str().unwrap());
        assert_eq!(
            format!("{:08x}", crc32(&payload)),
            line["payload_crc32"].as_str().unwrap()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
