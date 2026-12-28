//! COP-279 HF_NARROW diagnostic: transmit-band containment and streaming loss.
//!
//! Prints, per level 1-4, the 325-825 Hz power fraction of a data frame (the
//! same whole-frame metric the tests use), then the streaming-receiver loss
//! at +15 dB in 3 kHz on AWGN, Watterson Good and Watterson Moderate. Each
//! streaming run sends 100 frames with 1 s gaps through one continuous
//! channel, so fading carries across frames, and feeds the capture to a
//! fresh `StreamingReceiver` in 100 ms chunks. Frames are encoded through
//! the narrow transmit filter.
//!
//! `cargo run --release -p coppa-bench --example narrow_segment`
use coppa_channel::persistent::{Direction, SnrProfile, VirtualCable};
use coppa_channel::spectrum::band_power_fraction;
use coppa_channel::watterson::WattersonPreset;
use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_codec::ofdm::CoppaProfile;
use coppa_engine::{CoppaCore, HF_NARROW};
use coppa_protocol::modem::streaming::StreamingReceiver;
use coppa_protocol::modem::transceiver::CoppaTransceiver;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

const SAMPLE_RATE: f32 = 48_000.0;
const FRAMES: usize = 100;
const GAP_S: f64 = 1.0;
const SNR_DB: f32 = 15.0;
const PAYLOAD_BYTES: usize = 32;
const CHUNK: usize = 4_800;
const SEED: u64 = 279;

fn main() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    for level in 1..=4 {
        let samples = core.encode_bytes_at_level(&[0x55; 32], level).unwrap();
        let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
        println!("level {level}: power in 325-825 Hz = {fraction:.6}");
    }
    println!(
        "streaming loss, {FRAMES} frames of {PAYLOAD_BYTES} bytes, {GAP_S} s gaps, \
         +{SNR_DB} dB in 3 kHz, seed {SEED}"
    );
    let channels: [(&str, Option<WattersonPreset>); 3] = [
        ("AWGN", None),
        ("Watterson Good", Some(WattersonPreset::Good)),
        ("Watterson Moderate", Some(WattersonPreset::Moderate)),
    ];
    for (name, preset) in channels {
        let losses: Vec<String> = (1..=4)
            .map(|level| {
                let lost = streaming_losses(level, preset, SEED + u64::from(level));
                format!("L{level} {lost}/{FRAMES}")
            })
            .collect();
        println!("{name}: {}", losses.join(", "));
    }
}

/// Frames the streaming receiver failed to deliver out of [`FRAMES`].
fn streaming_losses(level: u8, preset: Option<WattersonPreset>, seed: u64) -> usize {
    let profile = CoppaProfile::hf_narrow();
    let tx = CoppaTransceiver::new(profile.clone(), 1);
    let mut rng = StdRng::seed_from_u64(seed);
    let payloads: Vec<Vec<u8>> = (0..FRAMES)
        .map(|_| (0..PAYLOAD_BYTES).map(|_| rng.random::<u8>()).collect())
        .collect();
    let frames: Vec<Vec<f32>> = payloads
        .iter()
        .enumerate()
        .map(|(i, payload)| {
            let header = CoppaHeader {
                version: 1,
                phy_mode: 0,
                frame_type: CoppaFrameType::Data,
                bandwidth: profile.bandwidth_id,
                fec_type: 0,
                speed_level: level,
                seq_num: (i % 256) as u8,
                payload_len: PAYLOAD_BYTES as u16,
                codewords: 1,
            };
            tx.transmit(&header, payload).expect("a 32-byte frame fits")
        })
        .collect();
    let reference = coppa_channel::mean_power(&frames[0]);
    let fading = preset.map(WattersonPreset::config);
    let mut cable = VirtualCable::new(
        SAMPLE_RATE,
        fading.as_ref(),
        Some(SnrProfile::constant(SNR_DB)),
        reference,
        seed,
    );
    let mut stream = StreamingReceiver::new(profile, 1);
    let mut delivered = vec![false; FRAMES];
    let mut feed = |capture: Vec<f32>, delivered: &mut Vec<bool>| {
        for chunk in capture.chunks(CHUNK) {
            for frame in stream.push_samples(chunk) {
                let got = &frame.payload[..frame.payload.len().min(PAYLOAD_BYTES)];
                if let Some(i) = payloads.iter().position(|p| p.as_slice() == got) {
                    delivered[i] = true;
                }
            }
        }
    };
    feed(cable.idle(GAP_S).at_b, &mut delivered);
    for frame in &frames {
        feed(cable.transmit(Direction::AToB, frame).at_b, &mut delivered);
        feed(cable.idle(GAP_S).at_b, &mut delivered);
    }
    delivered.iter().filter(|d| !**d).count()
}
