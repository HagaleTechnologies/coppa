//! COP-294 reproduction driver: does one long-lived streaming receiver
//! return every clean frame?
//!
//! Encodes one maximum-size frame with
//! `CoppaCore::encode_uncompressed_with_codewords`, embeds it in `lead_s`
//! seconds of Gaussian noise before and `trail_s` seconds after, optionally
//! shifts the whole buffer by `cfo_hz`, and pushes it through the same
//! `CoppaCore::push_samples` receiver `passes` times in `chunk`-sample
//! pieces. The noise level is set from `snr_db` against the frame's RMS over
//! the full 24 kHz band.
//!
//! ```text
//! cargo run --release -p coppa-engine --example stream_frame -- \
//!     <hf|vhf> <level> <snr_db> [passes=100] [codewords=1] [lead_s=2] \
//!     [trail_s=2] [chunk=960] [cfo_hz=0]
//! ```
//!
//! `COPPA_STREAM_FRAME_FRESH_HARQ=1` sets
//! `HarqPolicy { key_mask: 0xFF, rv0_starts_fresh: true, multi_codeword: false }`,
//! so a failed pass does not pile into one HARQ buffer with the next (the
//! driver repeats one frame with one noise realization).
//!
//! Prints `ok=<frames> byte_exact=<n> empty_passes=<n>` on a summary line and
//! the per-pass outcome on the next: `#` one frame, `+` more than one, `.`
//! none. See `docs/benchmarks/2026-12-24-cop-294-vhf-cfo-alias.md`.

use coppa_engine::{CoppaCore, EngineConfig, OfdmBand};
use coppa_protocol::modem::speed_levels::max_multi_payload_for_level;
use coppa_protocol::modem::transceiver::HarqPolicy;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

const SAMPLE_RATE: f32 = 48_000.0;

/// One standard-normal sample (Box-Muller).
fn gauss(rng: &mut StdRng) -> f32 {
    let u1: f32 = rng.random_range(1e-9f32..1.0);
    let u2: f32 = rng.random_range(0.0f32..1.0);
    (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
}

/// Positional argument `i`, or `default` when it is absent.
fn arg<T: std::str::FromStr>(args: &[String], i: usize, default: T) -> T {
    match args.get(i) {
        None => default,
        Some(s) => s.parse().unwrap_or_else(|_| {
            eprintln!("argument {i} ({s:?}) does not parse");
            std::process::exit(2)
        }),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let band = args.get(1).map(String::as_str).unwrap_or("vhf");
    let ofdm_band = match band {
        "vhf" => OfdmBand::Vhf,
        "hf" => OfdmBand::Hf,
        other => {
            eprintln!("band must be hf or vhf, got {other:?}");
            std::process::exit(2)
        }
    };
    let level: u8 = arg(&args, 2, 9);
    let snr_db: f32 = arg(&args, 3, 100.0);
    let passes: usize = arg(&args, 4, 100);
    let codewords: u8 = arg(&args, 5, 1);
    let lead_s: f32 = arg(&args, 6, 2.0);
    let trail_s: f32 = arg(&args, 7, 2.0);
    let chunk: usize = arg(&args, 8, 960).max(1);
    let cfo_hz: f32 = arg(&args, 9, 0.0);
    let fresh_harq = std::env::var("COPPA_STREAM_FRAME_FRESH_HARQ").is_ok_and(|v| v == "1");

    let mut core = CoppaCore::with_config(EngineConfig {
        speed_level: level,
        ofdm_band,
        ..Default::default()
    });
    if fresh_harq {
        core.set_harq_policy(HarqPolicy {
            key_mask: 0xFF,
            rv0_starts_fresh: true,
            multi_codeword: false,
        });
    }
    let Some(len) = max_multi_payload_for_level(level, codewords) else {
        eprintln!("no speed level {level}");
        std::process::exit(2)
    };
    let payload: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let frame = match core.encode_uncompressed_with_codewords(&payload, codewords) {
        Ok(frame) => frame,
        Err(e) => {
            eprintln!("encode failed: {e}");
            std::process::exit(1)
        }
    };
    let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
    let noise_rms = rms / 10f32.powf(snr_db / 20.0);
    let mut rng = StdRng::seed_from_u64(0xC0FFEE);
    let lead = (lead_s * SAMPLE_RATE) as usize;
    let trail = (trail_s * SAMPLE_RATE) as usize;
    let mut buf: Vec<f32> = Vec::with_capacity(lead + frame.len() + trail);
    buf.extend((0..lead).map(|_| gauss(&mut rng) * noise_rms));
    buf.extend(frame.iter().map(|&s| s + gauss(&mut rng) * noise_rms));
    buf.extend((0..trail).map(|_| gauss(&mut rng) * noise_rms));
    if cfo_hz != 0.0 {
        buf = coppa_channel::frequency_shift(&buf, cfo_hz, SAMPLE_RATE);
    }

    let mut ok = 0usize;
    let mut byte_exact = 0usize;
    let mut empty_passes = 0usize;
    let mut per_pass = String::with_capacity(passes);
    for _ in 0..passes {
        let mut got = 0usize;
        for c in buf.chunks(chunk) {
            for f in core.push_samples(c) {
                got += 1;
                if f.payload.as_ref().is_ok_and(|v| v == &payload) {
                    byte_exact += 1;
                }
            }
        }
        ok += got;
        if got == 0 {
            empty_passes += 1;
        }
        per_pass.push(match got {
            0 => '.',
            1 => '#',
            _ => '+',
        });
    }
    println!(
        "band={band} level={level} cw={codewords} snr={snr_db}dB cfo={cfo_hz}Hz \
         fresh_harq={fresh_harq} frame={}smp ({:.3}s) payload={}B passes={passes} \
         ok={ok} byte_exact={byte_exact} empty_passes={empty_passes}",
        frame.len(),
        frame.len() as f32 / SAMPLE_RATE,
        payload.len()
    );
    println!("{per_pass}");
}
