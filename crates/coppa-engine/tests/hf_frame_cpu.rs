//! COP-284: CPU cost of one HF level-4 frame, as the ticket's first two
//! scenarios state it for a Raspberry Pi 4.
//!
//! The tests run only in an optimized build (`cargo test --release -p
//! coppa-engine --test hf_frame_cpu -- --nocapture`), where timings mean
//! something. On aarch64 they assert the ticket's literal bars. On x86-64 the
//! bars are translated through measured Pi 4 to x86-64 ratios (see the
//! constants and `docs/benchmarks/2026-12-23-cop-284-hf-band-pass-cpu.md`).
#![allow(clippy::disallowed_methods)]
// This file times wall-clock work, as `coppa-protocol/examples/streaming_perf.rs`
// does: it is the clock's caller, so `Instant::now` is legitimate here.

#[cfg(all(
    not(debug_assertions),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod release {
    use std::time::{Duration, Instant};

    use coppa_dsp::fir::{design_bandpass, Fir};
    use coppa_engine::{CoppaCore, EngineConfig};
    use coppa_protocol::modem::speed_levels::max_payload_for_level;

    /// Encode budget for one level-4 maximum-size single-codeword frame.
    /// aarch64: the ticket's own 15 ms bar for a Pi 4.
    #[cfg(target_arch = "aarch64")]
    const ENCODE_BAR: Duration = Duration::from_millis(15);
    /// x86-64: 15 ms divided by 7.0, which rounds up the largest measured
    /// Pi 4 to x86-64 ratio for the encode work left after COP-284 (6.8x:
    /// the ticket's Pi 4 non-filter encode, 61.5 - 57.5 = 4.0 ms, against
    /// 0.59-0.69 ms on a Ryzen 9 5950X).
    #[cfg(target_arch = "x86_64")]
    const ENCODE_BAR: Duration = Duration::from_micros(2_100);

    /// Largest share of a clean decode the receive band-pass may take.
    /// aarch64: the ticket's 15 percent bar.
    #[cfg(target_arch = "aarch64")]
    const SHARE_BAR: f64 = 0.15;
    /// x86-64: the Pi 4 paid the old filter 1.9x more, relative to the rest
    /// of decode, than x86-64 did (59 percent against 43.4 percent). Allowing
    /// 3.5x for the FFT kernel, 4.8 percent here keeps a Pi 4 under 15
    /// percent; the bar is set at 4.5 percent.
    #[cfg(target_arch = "x86_64")]
    const SHARE_BAR: f64 = 0.045;

    const LEVEL: u8 = 4;
    const FRAME_SAMPLES: usize = 37_800;

    /// 3 warm-up calls, then the minimum of `n` timed calls.
    fn min_of<T>(n: usize, mut f: impl FnMut() -> T) -> Duration {
        for _ in 0..3 {
            std::hint::black_box(f());
        }
        (0..n)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(f());
                start.elapsed()
            })
            .min()
            .expect("n > 0")
    }

    /// The level-4 HF engine, a maximum-size payload and its single-codeword
    /// frame, checked to round-trip.
    fn level4_frame() -> (CoppaCore, Vec<u8>, Vec<f32>) {
        let core = CoppaCore::with_config(EngineConfig {
            speed_level: LEVEL,
            ..Default::default()
        });
        assert!(!core.on_vhf_profile(), "level 4 must be an HF profile");
        let len = max_payload_for_level(LEVEL).expect("level 4 exists");
        let payload: Vec<u8> = std::iter::once(0x19)
            .chain((1..len).map(|i| (i * 37 % 251) as u8))
            .collect();
        let samples = core
            .encode_uncompressed_with_codewords(&payload, 1)
            .expect("encode");
        assert_eq!(samples.len(), FRAME_SAMPLES, "one level-4 codeword frame");
        assert_eq!(
            core.decode_bytes(&samples).expect("clean decode"),
            payload,
            "clean channel round trip"
        );
        (core, payload, samples)
    }

    #[test]
    fn hf_level4_encode_fits_the_pi4_budget() {
        let (core, payload, _) = level4_frame();
        let encode = min_of(25, || {
            core.encode_uncompressed_with_codewords(&payload, 1)
                .expect("encode")
        });
        println!(
            "COP-284 level-4 encode: {:.3} ms (bar {:.3} ms)",
            encode.as_secs_f64() * 1e3,
            ENCODE_BAR.as_secs_f64() * 1e3
        );
        assert!(
            encode <= ENCODE_BAR,
            "encode took {encode:?}, over the {ENCODE_BAR:?} budget"
        );
    }

    #[test]
    fn hf_level4_receive_bandpass_share_fits_the_pi4_budget() {
        let (core, payload, samples) = level4_frame();
        // Built as `CoppaTransceiver` builds its receive band-pass.
        let bandpass = Fir::new(design_bandpass(601, 48_000.0, 250.0, 2850.0));
        let decode = min_of(25, || {
            let got = core.decode_bytes(&samples).expect("decode");
            assert_eq!(got, payload);
            got
        });
        let filter = min_of(25, || bandpass.filter_block(&samples));
        let share = filter.as_secs_f64() / decode.as_secs_f64();
        println!(
            "COP-284 level-4 decode: {:.3} ms, band-pass {:.3} ms, share {:.2}% (bar {:.1}%)",
            decode.as_secs_f64() * 1e3,
            filter.as_secs_f64() * 1e3,
            share * 100.0,
            SHARE_BAR * 100.0
        );
        #[cfg(target_arch = "aarch64")]
        assert!(
            share < SHARE_BAR,
            "band-pass is {share:.3} of decode, not under {SHARE_BAR}"
        );
        #[cfg(target_arch = "x86_64")]
        assert!(
            share <= SHARE_BAR,
            "band-pass is {share:.3} of decode, over {SHARE_BAR}"
        );
    }
}
