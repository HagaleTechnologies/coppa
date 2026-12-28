//! COP-288 AC1: the TNC's 1200-baud receive path idles at under 1% of a
//! Raspberry Pi 4 core.
//!
//! The bar is 10 ms of CPU per audio second on a Pi 4. On aarch64 and arm
//! hosts this test checks that bar directly. On other hosts it checks the bar
//! divided by 3.84, the largest Pi 4 to x86-64 ratio measured on the
//! unmodified receiver (COP-288 ticket comment: AX.25 alone 32.6-33.5 ms,
//! AX.25 plus IL2P 36.8-39.0 ms per audio second on a Pi 4 at full clock;
//! the x86-64 container class at eb48839: 8.75-9.57 and 10.15-10.57 ms).
//! Release builds on Linux only: debug timings mean nothing and the thread
//! CPU clock is read from `/proc`.
#![cfg(all(not(debug_assertions), target_os = "linux"))]

use coppa_codec::{afsk, il2p};

const SAMPLE_RATE: usize = 48_000;
/// Samples per read in the TNC's demodulation worker (`run_demod_worker`).
const CHUNK: usize = 1024;
/// -26 dBFS RMS noise, the idle level COP-286 used.
const SIGMA: f64 = 0.050_118_723; // 10^(-26/20)
const SECONDS: usize = 20;
const PASSES: usize = 3;
/// 1% of a Pi 4 core, translated to this host class (see the module doc).
const BAR_MS_PER_AUDIO_SECOND: f64 = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
    10.0
} else {
    2.6
};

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
}

/// CPU time of the calling thread in nanoseconds (first field of schedstat).
fn thread_cpu_ns() -> u64 {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat")
        .expect("/proc/thread-self/schedstat is needed to read thread CPU time");
    stat.split_whitespace()
        .next()
        .expect("schedstat has a first field")
        .parse()
        .expect("schedstat's first field is a nanosecond count")
}

/// Least CPU per audio second over `PASSES` fresh passes, in ms.
fn ms_per_audio_second(audio: &[f32], with_il2p: bool) -> f64 {
    (0..PASSES)
        .map(|_| {
            let mut ax25 = afsk::Demodulator::new();
            let mut rx = il2p::Demodulator::new();
            let mut frames = 0;
            let before = thread_cpu_ns();
            for chunk in audio.chunks(CHUNK) {
                ax25.process(chunk);
                frames += ax25.take_frames().len();
                if with_il2p {
                    rx.process(chunk);
                    frames += rx.take_frames().len();
                }
            }
            let spent_ms = (thread_cpu_ns() - before) as f64 / 1e6;
            assert_eq!(frames, 0, "noise delivered a frame");
            spent_ms / SECONDS as f64
        })
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn afsk_receive_path_idle_cpu_below_translated_bar() {
    let mut noise = Noise {
        state: 0x0c0f_f288,
        spare: None,
    };
    let audio: Vec<f32> = (0..SECONDS * SAMPLE_RATE)
        .map(|_| (SIGMA * noise.gaussian()) as f32)
        .collect();
    let ax25 = ms_per_audio_second(&audio, false);
    let pair = ms_per_audio_second(&audio, true);
    println!(
        "afsk idle: AX.25 {ax25:.2} ms, AX.25 + IL2P {pair:.2} ms of CPU per audio second \
         (bar {BAR_MS_PER_AUDIO_SECOND} ms)"
    );
    assert!(
        ax25 <= BAR_MS_PER_AUDIO_SECOND,
        "AX.25 demodulator: {ax25:.2} ms per audio second"
    );
    assert!(
        pair <= BAR_MS_PER_AUDIO_SECOND,
        "AX.25 + IL2P: {pair:.2} ms per audio second"
    );
}
