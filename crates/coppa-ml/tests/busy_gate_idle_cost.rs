//! COP-289 AC2: an idle busy detector costs at most 0.3% of one Pi 4 core.
//!
//! The ticket measured the unmodified detector at 1.36% of one Pi 4 core and
//! asks for at most 0.3%, a factor of 1.36 / 0.3 = 4.53. This container is not
//! a Pi, and on a shared x86 host the absolute cost of the same code swings by
//! about 40% with load alone. So the test measures a ratio in one process:
//! the gate against a straightforward copy of the pre-COP-289 per-block work
//! (two fresh planners, two windows, two `process` calls, a clone and a full
//! sort), interleaved, keeping the minimum of 15 repetitions of each. It
//! asserts the gate is at least 4.53 times cheaper.
//!
//! Wall-clock timing means release only: run it with
//! `cargo test --release -p coppa-ml --test busy_gate_idle_cost -- --nocapture`.
//! CI does not run release tests, so it runs only when invoked. The Pi 4
//! figure it prints is a projection (1.36% divided by the measured speed-up)
//! until COP-283's in-repo harness runs on the hardware.
#![cfg(not(debug_assertions))]

use coppa_ml::BusyGate;
use num_complex::Complex32;
use rustfft::FftPlanner;
use std::hint::black_box;
use std::time::{Duration, Instant};

const SAMPLE_RATE: usize = 48_000;
const BLOCK: usize = 960;
const SECONDS: usize = 10;
const REPS: usize = 15;
/// The ticket's measured 1.36% of a Pi 4 core over its 0.3% bar.
const REQUIRED_SPEEDUP: f64 = 1.36 / 0.3;
/// The ticket comment's newer Pi 4 figure, 1.54%, over the same bar.
const COMMENT_SPEEDUP: f64 = 1.54 / 0.3;

/// A cost stand-in for the pre-COP-289 gate's per-block work, not a
/// behavioural oracle: per 960-sample block it builds two plans and two
/// windows, transforms twice, counts the 300-2800 Hz band against the floor
/// plus 6 dB, accumulates, clones and fully sorts the spectrum and applies
/// the EWMA. The bit-identity of the real code is checked by the unit tests
/// in `spectrum_sensor.rs`.
struct Reference {
    floor: f32,
    count: usize,
    accum: Vec<f32>,
}

impl Reference {
    fn new() -> Self {
        Self {
            floor: -100.0,
            count: 0,
            accum: vec![0.0; 1024],
        }
    }

    fn spectrum(samples: &[f32]) -> Vec<f32> {
        let n = 1024.min(samples.len());
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(n);
        let mut buffer: Vec<Complex32> = samples[..n]
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos());
                Complex32::new(s * window, 0.0)
            })
            .collect();
        fft.process(&mut buffer);
        buffer
            .iter()
            .map(|c| 10.0 * (c.norm_sqr() / n as f32).max(1e-20).log10())
            .collect()
    }

    fn observe(&mut self, samples: &[f32]) -> f32 {
        let first = Self::spectrum(samples);
        let n = first.len();
        let res = SAMPLE_RATE as f32 / n as f32;
        let lo = ((300.0 / res).floor() as usize).min(n / 2);
        let hi = ((2800.0 / res).ceil() as usize).min(n / 2);
        let threshold = self.floor + 6.0;
        let occupied = first[lo..hi].iter().filter(|&&p| p > threshold).count();

        let second = Self::spectrum(samples);
        for (acc, &s) in self.accum.iter_mut().zip(&second) {
            *acc += s;
        }
        self.count += 1;
        let mut sorted = second.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let quartile = sorted[sorted.len() / 4];
        self.floor = if self.count == 1 {
            quartile
        } else {
            0.1 * quartile + 0.9 * self.floor
        };
        occupied as f32 / (hi - lo) as f32
    }
}

/// -26 dBFS RMS uniform noise from a fixed xorshift stream.
fn fill(state: &mut u64, chunk: &mut [f32]) {
    const AMPLITUDE: f32 = 0.086_808;
    for sample in chunk {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        let unit = (*state >> 40) as f32 / (1u64 << 24) as f32;
        *sample = (2.0 * unit - 1.0) * AMPLITUDE;
    }
}

/// Ten seconds of audio in 960-sample blocks through `observe`, timed. The
/// noise is generated up front so only the detector's work is measured.
fn run<S>(state: &mut S, audio: &[f32], mut observe: impl FnMut(&mut S, &[f32])) -> Duration {
    let start = Instant::now();
    for block in audio.chunks_exact(BLOCK) {
        observe(state, black_box(block));
    }
    start.elapsed()
}

#[test]
fn idle_busy_gate_is_cheaper_than_the_old_per_block_work() {
    let mut noise = 0x0c0f_f289_u64;
    let mut audio = vec![0.0f32; SECONDS * SAMPLE_RATE];
    fill(&mut noise, &mut audio);

    let mut gate = BusyGate::new(SAMPLE_RATE as f32);
    let mut reference = Reference::new();
    let observe_gate = |gate: &mut BusyGate, block: &[f32]| {
        black_box(gate.observe(block));
    };
    let observe_reference = |reference: &mut Reference, block: &[f32]| {
        black_box(reference.observe(block));
    };

    // Warm-up: plans, buffers and caches reach their steady state.
    run(&mut gate, &audio, observe_gate);
    run(&mut reference, &audio, observe_reference);

    let mut best_gate = Duration::MAX;
    let mut best_reference = Duration::MAX;
    for _ in 0..REPS {
        best_reference = best_reference.min(run(&mut reference, &audio, observe_reference));
        best_gate = best_gate.min(run(&mut gate, &audio, observe_gate));
    }

    let speedup = best_reference.as_secs_f64() / best_gate.as_secs_f64();
    let audio_secs = SECONDS as f64;
    let gate_ms = best_gate.as_secs_f64() * 1e3;
    let reference_ms = best_reference.as_secs_f64() * 1e3;
    let gate_core_percent = best_gate.as_secs_f64() / audio_secs * 100.0;
    println!(
        "busy gate: {gate_ms:.3} ms per {SECONDS} s of audio ({gate_core_percent:.4}% of this \
         core); old per-block work {reference_ms:.3} ms; speed-up {speedup:.2}x (required \
         {REQUIRED_SPEEDUP:.2}x; the comment's 1.54% would need {COMMENT_SPEEDUP:.2}x); \
         projected Pi 4: {:.3}% of one core (1.36% / speed-up, not measured on a Pi)",
        1.36 / speedup
    );
    assert!(
        speedup >= REQUIRED_SPEEDUP,
        "the idle busy gate is only {speedup:.2}x cheaper than the old per-block work; \
         the ticket's 1.36% -> 0.3% needs {REQUIRED_SPEEDUP:.2}x"
    );
}
