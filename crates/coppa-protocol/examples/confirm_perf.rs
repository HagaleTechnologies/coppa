//! COP-285 perf evidence: run in release mode.
//!
//! `cargo run --release -p coppa-protocol --example confirm_perf --features perf-instrument`
//!
//! Measures the ticket's acceptance bar — timing and frequency confirmation
//! under 5% of a clean decode (level 8) — plus the rows that show where the
//! rest of the cost went: level 4, VHF level 9, one streamed frame (sync
//! searches per frame, expected 1), and 10 s of noise-only streaming (the
//! realtime multiple `docs/LIMITATIONS.md` quotes). Medians over at least
//! 101 frames per row (30 before COP-301; more frames steady the median on a
//! shared host). This program reports, it does not gate: it always exits 0.
//! The Pi 4 number itself is measured by the owner running the same command
//! on a Pi 4 (see BENCHMARKS.md, "COP-285").

// This program times wall-clock work, so it reads the clock (COP-90 guard).
#![allow(clippy::disallowed_methods)]

use std::time::Instant;

use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_codec::perf;
use coppa_protocol::modem::streaming::StreamingReceiver;
use coppa_protocol::modem::transceiver::CoppaTransceiver;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

const FRAMES: usize = 101;

/// Median of a slice of durations, in milliseconds.
fn median_ms(times: &[std::time::Duration]) -> f64 {
    let mut sorted: Vec<f64> = times.iter().map(|t| t.as_secs_f64() * 1000.0).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    sorted[sorted.len() / 2]
}

/// Decode `FRAMES` clean frames at (profile, level) through the batch
/// receive path, timing the whole decode and the whole confirmation (window
/// copy, scratch acquisition, analytic-signal pass, hypothesis search and
/// candidate selection; transforms are planned once per process, COP-301) via the `perf-instrument` counters,
/// snapshotted per frame.
fn batch_row(name: &str, profile: &CoppaProfile, level: u8) {
    let tx = CoppaTransceiver::new(profile.clone(), 1);
    let payload: Vec<u8> = (0..60u8).map(|i| i.wrapping_mul(151) ^ level).collect();
    let header = CoppaHeader {
        version: 1,
        phy_mode: 0,
        frame_type: CoppaFrameType::Data,
        bandwidth: profile.bandwidth_id,
        fec_type: 0,
        speed_level: level,
        seq_num: 0,
        payload_len: payload.len() as u16,
        codewords: 1,
    };
    let frame = tx
        .transmit(&header, &payload)
        .expect("payload within this level's capacity");

    // Warm-up (also pays the one-time construction searches outside the
    // measurement).
    assert!(tx.receive_with_metrics(&frame).is_ok());

    let mut decode_times = Vec::with_capacity(FRAMES);
    let mut confirm_times = Vec::with_capacity(FRAMES);
    for _ in 0..FRAMES {
        let confirms_before = perf::confirmations();
        let nanos_before = perf::confirmation_time().as_nanos();
        let started = Instant::now();
        let decoded = tx.receive_with_metrics(&frame);
        decode_times.push(started.elapsed());
        assert!(decoded.is_ok(), "clean frame must decode");
        let confirms = perf::confirmations() - confirms_before;
        let nanos = perf::confirmation_time().as_nanos() - nanos_before;
        assert_eq!(confirms, 1, "one confirmation per batch decode");
        confirm_times.push(std::time::Duration::from_nanos(nanos as u64));
    }
    let decode_ms = median_ms(&decode_times);
    let confirm_ms = median_ms(&confirm_times);
    let share = confirm_ms / decode_ms * 100.0;
    let target = (level == 8 && profile.phy_mode == 0).then_some(" (target < 5%)");
    let target = target.unwrap_or("");
    println!(
        "{name} level {level} : decode {decode_ms:6.2} ms/frame, confirmation {confirm_ms:5.3} ms = {share:4.1}%{target}"
    );
}

fn main() {
    let hf = CoppaProfile::hf_standard();
    let vhf = CoppaProfile::vhf_wide();

    // --- Batch rows: HF level 8 (the bar), HF level 4, VHF level 9 ---
    batch_row("HF ", &hf, 8);
    batch_row("HF ", &hf, 4);
    batch_row("VHF", &vhf, 9);

    // --- One streamed frame: wall time and preamble searches per frame ---
    {
        let tx = CoppaTransceiver::new(hf.clone(), 1);
        let payload: Vec<u8> = (0..60u8).map(|i| i.wrapping_mul(151)).collect();
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: hf.bandwidth_id,
            fec_type: 0,
            speed_level: 4,
            seq_num: 0,
            payload_len: payload.len() as u16,
            codewords: 1,
        };
        let frame = tx
            .transmit(&header, &payload)
            .expect("payload within this level's capacity");
        let sym = hf.fft_size + hf.cp_samples;

        let mut rx = StreamingReceiver::new(hf.clone(), 1);
        let warm = {
            let mut segment = vec![0.0f32; 4 * sym];
            segment.extend_from_slice(&frame);
            segment.extend(std::iter::repeat_n(0.0f32, 4 * sym));
            rx.push_samples(&segment)
        };
        assert_eq!(warm.len(), 1, "warm-up decode should succeed");

        let mut times = Vec::with_capacity(FRAMES);
        let mut second_searches = Vec::with_capacity(FRAMES);
        let mut confirmations = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let mut segment = vec![0.0f32; 4 * sym];
            segment.extend_from_slice(&frame);
            segment.extend(std::iter::repeat_n(0.0f32, 4 * sym));
            let detects_before = perf::detect_calls();
            let confirms_before = perf::confirmations();
            let started = Instant::now();
            let decoded = rx.push_samples(&segment);
            times.push(started.elapsed());
            assert_eq!(decoded.len(), 1, "frame should decode every trial");
            // A second preamble search would be a `detect_all`/`detect_first`
            // call over the already-located frame; candidate reuse keeps
            // that at zero. The streaming detector's own confirmations
            // (acquisition plus any discarded spurious candidates) are
            // reported separately.
            second_searches.push(perf::detect_calls() - detects_before);
            confirmations.push(perf::confirmations() - confirms_before);
        }
        let ms = median_ms(&times);
        let max_second = second_searches.iter().max().copied().unwrap_or(0);
        let max_confirms = confirmations.iter().max().copied().unwrap_or(0);
        println!(
            "streamed  HF level 4 : {ms:6.2} ms/frame, second preamble searches per frame: \
             {max_second} (expected 0), streaming confirmations: {max_confirms}"
        );
    }

    // --- 10 s of noise-only streaming (VHF level 9 profile), realtime multiple ---
    {
        let mut rx = StreamingReceiver::new(vhf.clone(), 1);
        let mut rng = StdRng::seed_from_u64(4);
        let sr = vhf.sample_rate as usize;
        let total = 10 * sr;
        let chunk = 512usize;
        let started = Instant::now();
        let mut pushed = 0usize;
        while pushed < total {
            let n = chunk.min(total - pushed);
            let samples: Vec<f32> = (0..n)
                .map(|_| rng.random_range(-0.05f32..0.05f32))
                .collect();
            let frames = rx.push_samples(&samples);
            assert!(frames.is_empty(), "pure noise must not produce frames");
            pushed += n;
        }
        let elapsed = started.elapsed();
        let ratio = elapsed.as_secs_f64() / (total as f64 / sr as f64);
        println!("idle streaming, 10 s of noise (VHF level 9): {ratio:.5}x realtime");
    }
}
