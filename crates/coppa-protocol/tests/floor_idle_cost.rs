//! COP-286 AC1: an idle floor receiver costs a small fraction of one core.
//!
//! The ticket's bar is 3% of one Raspberry Pi 4 core, 30 ms of CPU per
//! second of audio there. The Pi 4 to x86-64 host ratio was measured at
//! 4.33x on the unmodified receiver (324.8 ms on the Pi 4, 75.0 ms on the
//! x86 CI container class), so the bar on this host class is 7.0 ms per
//! audio second. Release builds on Linux only: debug timings mean nothing
//! and the thread CPU clock is read from `/proc`.
#![cfg(all(not(debug_assertions), target_os = "linux"))]

use coppa_protocol::modem::floor::{FloorStream, CAPTURE_LIMIT};

const SAMPLE_RATE: usize = 48_000;
const CHUNK: usize = 960;
/// -26 dBFS RMS band noise, the ticket's idle input level.
const SIGMA: f64 = 0.050_118_723; // 10^(-26/20)
/// The translated 3%-of-a-Pi-4-core bar, in ms of CPU per audio second.
const BAR_MS_PER_AUDIO_SECOND: f64 = 7.0;

/// Deterministic Gaussian noise: a splitmix64 stream through Box-Muller.
struct Noise {
    state: u64,
    spare: Option<f64>,
}

impl Noise {
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn uniform(&mut self) -> f64 {
        // 53 random bits in (0, 1].
        ((self.next_u64() >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    }

    fn gaussian(&mut self) -> f64 {
        if let Some(spare) = self.spare.take() {
            return spare;
        }
        let radius = (-2.0 * self.uniform().ln()).sqrt();
        let angle = std::f64::consts::TAU * self.uniform();
        self.spare = Some(radius * angle.sin());
        radius * angle.cos()
    }

    fn fill(&mut self, chunk: &mut [f32]) {
        for sample in chunk {
            *sample = (SIGMA * self.gaussian()) as f32;
        }
    }
}

/// User plus system CPU time of the calling thread, in milliseconds.
fn thread_cpu_ms() -> f64 {
    let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
    // The command name may contain spaces; fields resume after its last ')'.
    let rest = &stat[stat.rfind(')').unwrap() + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // utime and stime are fields 14 and 15 of stat(5): 11 and 12 here.
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    // USER_HZ is 100 on every Linux ABI this workspace targets.
    ticks as f64 * 1000.0 / 100.0
}

#[test]
fn floor_idle_cpu_below_translated_bar() {
    let mut stream = FloorStream::default();
    let mut noise = Noise {
        state: 0x0c0f_f286,
        spare: None,
    };
    let mut chunk = vec![0.0f32; CHUNK];
    let mut push_seconds = |stream: &mut FloorStream, seconds: usize| {
        for _ in 0..seconds * SAMPLE_RATE / CHUNK {
            noise.fill(&mut chunk);
            assert!(stream.push(&chunk).is_empty(), "noise delivered a PDU");
        }
    };
    push_seconds(&mut stream, 10);
    let measured_seconds = 20;
    let before = thread_cpu_ms();
    push_seconds(&mut stream, measured_seconds);
    let spent = thread_cpu_ms() - before;
    let per_audio_second = spent / measured_seconds as f64;
    println!(
        "floor idle: {spent:.1} ms CPU over {measured_seconds} s of audio = \
         {per_audio_second:.2} ms per audio second (bar {BAR_MS_PER_AUDIO_SECOND} ms)"
    );
    // 30 s of finite audio: the first decode at 8 s, then one per second.
    assert_eq!(stream.decode_attempts(), 23);
    assert!(stream.retained_samples() <= CAPTURE_LIMIT);
    assert!(
        per_audio_second <= BAR_MS_PER_AUDIO_SECOND,
        "idle floor receive costs {per_audio_second:.2} ms per audio second, \
         above the {BAR_MS_PER_AUDIO_SECOND} ms bar"
    );
}
