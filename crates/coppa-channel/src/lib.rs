//! Channel models for testing signal impairments.
//!
//! Provides AWGN (`awgn`, `awgn_seeded`, and the 3 kHz-referenced
//! `awgn_ref_seeded`), a two-tap Watterson/ITU-R F.1487 HF fading model
//! (`watterson`), a 300-2700 Hz SSB passband filter (`ssb_filter`), wideband
//! and single-sideband frequency offsets, fractional timing offset,
//! sample-clock offset, and a deterministic sinusoidal amplitude fade.
//!
//! Note: the [`fading`] function is a simple deterministic sinusoidal amplitude
//! fade (periodic AM), NOT a statistical HF/VHF channel model. It is intended
//! for exercising AGC tracking, not for evaluating performance over a realistic
//! ionospheric channel. For a realistic Rayleigh/Watterson HF channel model,
//! see the [`watterson`] module.

#![warn(missing_docs, missing_debug_implementations)]

pub mod impairments;
pub mod persistent;
pub mod spectrum;
pub mod watterson;

use coppa_dsp::fft::FftProcessor;
use num_complex::Complex32;
use rand::RngExt;
use std::f32::consts::TAU;

/// Apply a clean wideband carrier-frequency offset to a real passband signal.
///
/// Unlike the narrowband [`freq_offset`] (which mixes around a single carrier),
/// this shifts the *entire* band by `offset_hz`. It forms the analytic (complex)
/// signal via an FFT Hilbert transform, rotates it by `offset_hz`, and returns
/// the real part. Used to measure CFO tolerance.
pub fn frequency_shift(samples: &[f32], offset_hz: f32, sample_rate: f32) -> Vec<f32> {
    let n = samples.len();
    if n == 0 {
        return Vec::new();
    }
    let fft = FftProcessor::new(n);

    // Analytic signal via FFT Hilbert: keep DC, double positive-frequency bins,
    // zero the negative ones (mirrors `watterson::analytic`).
    let xc: Vec<Complex32> = samples.iter().map(|&v| Complex32::new(v, 0.0)).collect();
    let mut xf = fft.forward(&xc);
    let half = n / 2;
    for s in xf.iter_mut().take(n).skip(half + 1) {
        *s = Complex32::new(0.0, 0.0);
    }
    for s in xf.iter_mut().take(half).skip(1) {
        *s *= 2.0;
    }
    // Odd n has no exact Nyquist bin, so `half` is a positive frequency too.
    if n % 2 == 1 && half >= 1 {
        xf[half] *= 2.0;
    }
    let analytic = fft.inverse(&xf);

    analytic
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let phase = TAU * offset_hz * i as f32 / sample_rate;
            (c * Complex32::new(phase.cos(), phase.sin())).re
        })
        .collect()
}

/// Add white Gaussian noise at the specified SNR (in dB).
///
/// Uses `rand::thread_rng()` for non-deterministic noise. For deterministic
/// tests, use [`awgn_seeded`] instead.
pub fn awgn(samples: &[f32], snr_db: f32) -> Vec<f32> {
    let mut rng = rand::rng();
    awgn_with_rng(samples, snr_db, &mut rng)
}

/// Add white Gaussian noise with a seeded RNG for deterministic tests.
pub fn awgn_seeded(samples: &[f32], snr_db: f32, seed: u64) -> Vec<f32> {
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    let mut rng = StdRng::seed_from_u64(seed);
    awgn_with_rng(samples, snr_db, &mut rng)
}

fn awgn_with_rng<R: rand::Rng>(samples: &[f32], snr_db: f32, rng: &mut R) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }

    let signal_power = samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32;
    let noise_power = signal_power / 10.0f32.powf(snr_db / 10.0);
    let noise_std = noise_power.sqrt();

    samples
        .iter()
        .map(|&s| {
            // Box-Muller transform for Gaussian noise
            let u1: f32 = (1.0 - rng.random::<f32>()).max(1e-10);
            let theta: f32 = rng.random_range(0.0f32..TAU);
            let noise = noise_std * (-2.0 * u1.ln()).sqrt() * theta.cos();
            s + noise
        })
        .collect()
}

/// Conventional HF noise reference bandwidth (Hz). SNRs quoted by HF modems
/// (MIL-STD-188-110, FreeDV, VARA) reference noise power in a 3 kHz bandwidth.
pub const HF_NOISE_BW_HZ: f32 = 3000.0;

/// Mean power (mean square) of a real signal. Empty input → 0.0.
pub fn mean_power(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32
}

/// Add white Gaussian noise at an SNR defined by the HF convention:
/// signal power is the caller-supplied `ref_signal_power` (measure it on the
/// CLEAN signal so that channel fading costs SNR instead of being renormalized
/// away), and noise power is referenced to a 3 kHz noise bandwidth
/// ([`HF_NOISE_BW_HZ`]) rather than the full Nyquist band. The noise itself is
/// white across the whole band; there is simply (fs/2)/3000 ≈ 8x more of it in
/// total than a full-band SNR at the same nominal dB (≈ +9.03 dB of noise).
pub fn awgn_ref_seeded(
    samples: &[f32],
    snr_db: f32,
    ref_signal_power: f32,
    sample_rate: f32,
    seed: u64,
) -> Vec<f32> {
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    if samples.is_empty() {
        return Vec::new();
    }
    let snr_linear = 10.0f32.powf(snr_db / 10.0);
    let noise_power = ref_signal_power / snr_linear * (sample_rate / 2.0) / HF_NOISE_BW_HZ;
    let noise_std = noise_power.sqrt();
    let mut rng = StdRng::seed_from_u64(seed);
    samples
        .iter()
        .map(|&s| {
            let u1: f32 = (1.0 - rng.random::<f32>()).max(1e-10);
            let theta: f32 = rng.random_range(0.0f32..TAU);
            let noise = noise_std * (-2.0 * u1.ln()).sqrt() * theta.cos();
            s + noise
        })
        .collect()
}

/// Number of FIR taps for [`ssb_filter`]. Matches the TX bandpass in
/// `coppa_codec`'s `CoppaModem` (601), not because the two filters need equal
/// margins (this one's passband is narrower — 300-2700 Hz vs the modem's
/// 250-2850 Hz), but because 601 was directly measured (see the `ssb_filter_*`
/// tests below) to already clear -30 dB attenuation at genuinely out-of-band
/// guard frequencies with comfortable margin (~-59 dB at 100 Hz, ~-110 dB at
/// 4 kHz), so there is nothing to gain by tuning it down for this task.
const SSB_FILTER_TAPS: usize = 601;

/// Emulate a typical SSB amateur-radio rig's audio passband: a 300-2700 Hz
/// bandpass applied to the transmitted/received audio. Real rigs' TX and RX
/// audio filters roughly bound the signal to this range (a conventional
/// "communications quality" voice passband); this models that constraint for
/// benching against a realistic channel instead of an idealized full-band one.
///
/// Reuses [`coppa_dsp::fir::design_bandpass`] at `SSB_FILTER_TAPS` taps — see
/// that constant's doc for why 601 (not fewer) is justified here by direct
/// measurement rather than assumption.
pub fn ssb_filter(samples: &[f32], sample_rate: f32) -> Vec<f32> {
    let fir = coppa_dsp::fir::Fir::new(coppa_dsp::fir::design_bandpass(
        SSB_FILTER_TAPS,
        sample_rate,
        300.0,
        2700.0,
    ));
    fir.filter_block(samples)
}

/// Apply a true single-sideband frequency shift to a passband signal.
pub fn freq_offset(
    samples: &[f32],
    offset_hz: f32,
    sample_rate: f32,
    carrier_freq: f32,
) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }

    let cycle_samples = (sample_rate / carrier_freq).round().max(1.0) as usize;
    let mut i_raw = Vec::with_capacity(samples.len());
    let mut q_raw = Vec::with_capacity(samples.len());

    for (n, &s) in samples.iter().enumerate() {
        let phase = TAU * carrier_freq * n as f32 / sample_rate;
        i_raw.push(2.0 * s * phase.cos());
        q_raw.push(-2.0 * s * phase.sin());
    }

    let i_bb = moving_average(&i_raw, cycle_samples);
    let q_bb = moving_average(&q_raw, cycle_samples);

    let mut output = Vec::with_capacity(samples.len());
    for n in 0..samples.len() {
        let t = n as f32 / sample_rate;
        let shift_phase = TAU * offset_hz * t;
        let (shift_cos, shift_sin) = (shift_phase.cos(), shift_phase.sin());

        let i_shifted = i_bb[n] * shift_cos - q_bb[n] * shift_sin;
        let q_shifted = i_bb[n] * shift_sin + q_bb[n] * shift_cos;

        let carrier_phase = TAU * carrier_freq * t;
        output.push(i_shifted * carrier_phase.cos() - q_shifted * carrier_phase.sin());
    }

    output
}

/// Apply a fractional sample delay using windowed sinc interpolation.
pub fn timing_offset(samples: &[f32], delay_samples: f32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }

    let n = samples.len();
    let mut output = Vec::with_capacity(n);
    let half_window = 16;

    for i in 0..n {
        let src = i as f32 - delay_samples;
        let mut sum = 0.0f32;

        for k in -half_window..=half_window {
            let idx = src.round() as isize + k as isize;
            if idx >= 0 && (idx as usize) < n {
                let delta = src - idx as f32;
                let w = sinc(delta) * blackman_harris(k as f32, half_window as f32);
                sum += samples[idx as usize] * w;
            }
        }

        output.push(sum);
    }

    output
}

/// Resample a waveform to model a constant sampling-clock offset (SCO).
///
/// The relative receiver clock scale is `1 + ppm / 1e6`. Positive `ppm`
/// advances through the source faster and therefore produces a shorter receive
/// buffer; negative `ppm` produces a longer one. Unlike [`timing_offset`], the
/// source-position displacement grows linearly with the output sample index.
///
/// Linear interpolation intentionally matches the modem's original validated
/// SCO test fixture. This impairment models timing drift, rather than serving
/// as a general-purpose high-fidelity sample-rate converter.
///
/// Returns `None` when `ppm` is non-finite or its resulting scale is below 0.5.
/// The lower bound limits this impairment API to at most 2x expansion and
/// prevents near-zero scales from requesting impractically large allocations.
/// The output length is `floor(samples.len() / scale)`.
pub fn sample_clock_offset(samples: &[f32], ppm: f32) -> Option<Vec<f32>> {
    if !ppm.is_finite() {
        return None;
    }
    let scale = 1.0f64 + f64::from(ppm) / 1.0e6;
    if scale < 0.5 {
        return None;
    }
    if samples.is_empty() {
        return Some(Vec::new());
    }
    if ppm == 0.0 {
        return Some(samples.to_vec());
    }

    let out_len = (samples.len() as f64 / scale).floor() as usize;
    let mut output = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let source = i as f64 * scale;
        let index = source.floor() as usize;
        let fraction = (source - index as f64) as f32;
        match (samples.get(index), samples.get(index + 1)) {
            (Some(&left), Some(&right)) => output.push(left + (right - left) * fraction),
            (Some(&last), None) => output.push(last),
            (None, _) => break,
        }
    }
    Some(output)
}

/// Apply a deterministic sinusoidal amplitude fade (periodic AM).
///
/// This is NOT Rayleigh, Watterson, or any Doppler-spread fading model. It
/// multiplies the signal by a single low-frequency cosine that swings between
/// full amplitude and `-depth_db` down, with the swing rate set by
/// `fade_rate_hz`. It is useful only for testing AGC tracking against a smooth,
/// predictable amplitude variation. Modeling realistic HF/VHF fading would
/// require a statistical model (e.g. Rayleigh or Watterson), which this crate
/// does not implement.
///
/// ```
/// let samples = vec![1.0f32; 8000];
/// // 1 Hz fade, 20 dB deep, at 8 kHz sample rate.
/// let faded = coppa_channel::fading(&samples, 1.0, 20.0, 8000.0);
/// assert_eq!(faded.len(), samples.len());
/// // The fade dips well below the original amplitude somewhere in the buffer.
/// let min = faded.iter().cloned().fold(f32::MAX, f32::min);
/// assert!(min < 0.5);
/// ```
pub fn fading(samples: &[f32], fade_rate_hz: f32, depth_db: f32, sample_rate: f32) -> Vec<f32> {
    let depth_linear = 10.0f32.powf(-depth_db / 20.0);

    samples
        .iter()
        .enumerate()
        .map(|(n, &s)| {
            let t = n as f32 / sample_rate;
            let fade = 0.5 * (1.0 + depth_linear)
                + 0.5 * (1.0 - depth_linear) * (TAU * fade_rate_hz * t).cos();
            s * fade
        })
        .collect()
}

fn moving_average(samples: &[f32], window: usize) -> Vec<f32> {
    let window = window.max(1);
    let mut output = Vec::with_capacity(samples.len());
    let mut sum = 0.0f32;

    for i in 0..samples.len() {
        sum += samples[i];
        if i >= window {
            sum -= samples[i - window];
        }
        let count = (i + 1).min(window);
        output.push(sum / count as f32);
    }

    output
}

fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-7 {
        1.0
    } else {
        let px = std::f32::consts::PI * x;
        px.sin() / px
    }
}

fn blackman_harris(k: f32, half_window: f32) -> f32 {
    let x = (k + half_window) / (2.0 * half_window);
    let pi2x = TAU * x;
    0.35875 - 0.48829 * pi2x.cos() + 0.14128 * (2.0 * pi2x).cos() - 0.01168 * (3.0 * pi2x).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_clock_offset_validates_domain_and_identity() {
        assert_eq!(sample_clock_offset(&[], 120.0), Some(Vec::new()));
        let input = vec![0.0, 1.0, 2.0, 3.0];
        assert_eq!(sample_clock_offset(&input, 0.0), Some(input));
        assert!(sample_clock_offset(&[1.0], f32::NAN).is_none());
        assert!(sample_clock_offset(&[1.0], f32::INFINITY).is_none());
        assert!(sample_clock_offset(&[1.0], -1_000_000.0).is_none());
        assert!(sample_clock_offset(&[1.0], -500_001.0).is_none());
    }

    #[test]
    fn sample_clock_offset_has_signed_length_and_interpolation() {
        let ramp: Vec<f32> = (0..10_000).map(|value| value as f32).collect();
        let positive = sample_clock_offset(&ramp, 100_000.0).unwrap();
        let negative = sample_clock_offset(&ramp, -100_000.0).unwrap();
        assert_eq!(positive.len(), 9_090);
        assert_eq!(negative.len(), 11_111);
        assert!((positive[5] - 5.5).abs() < 1.0e-5);
        assert!((negative[5] - 4.5).abs() < 1.0e-5);
        assert!(negative.last().copied().unwrap() <= 9_999.0);
    }

    #[test]
    fn sample_clock_offset_accumulates_expected_displacement() {
        let ramp: Vec<f32> = (0..1_000_000).map(|value| value as f32).collect();
        for ppm in [-120.0, 120.0] {
            let output = sample_clock_offset(&ramp, ppm).unwrap();
            let index = output.len() / 2;
            let displacement = output[index] as f64 - index as f64;
            let expected = index as f64 * f64::from(ppm) / 1.0e6;
            assert!((displacement - expected).abs() < 0.05);
        }
    }

    #[test]
    fn sample_clock_offset_moves_a_landmark_with_the_documented_sign() {
        let mut input = vec![0.0; 20_000];
        input[10_000] = 1.0;
        for ppm in [-120.0, 120.0] {
            let output = sample_clock_offset(&input, ppm).unwrap();
            let peak = output
                .iter()
                .enumerate()
                .max_by(|(_, left), (_, right)| left.total_cmp(right))
                .unwrap()
                .0;
            let expected = (10_000.0 / (1.0 + f64::from(ppm) / 1.0e6)).round() as usize;
            assert!(peak.abs_diff(expected) <= 1, "ppm={ppm}, peak={peak}");
        }
    }

    #[test]
    fn test_awgn_preserves_length() {
        let samples = vec![1.0, -1.0, 1.0, -1.0];
        let noisy = awgn(&samples, 10.0);
        assert_eq!(noisy.len(), samples.len());
    }

    #[test]
    fn test_awgn_empty() {
        assert!(awgn(&[], 10.0).is_empty());
    }

    #[test]
    fn test_awgn_high_snr_preserves_sign() {
        let samples = vec![1.0; 100];
        let noisy = awgn(&samples, 40.0);
        for s in &noisy {
            assert!(*s > 0.5, "High SNR should preserve signal sign");
        }
    }

    #[test]
    fn test_freq_offset_preserves_length() {
        let samples = vec![1.0; 100];
        let shifted = freq_offset(&samples, 5.0, 8000.0, 1000.0);
        assert_eq!(shifted.len(), samples.len());
    }

    #[test]
    fn test_freq_offset_is_true_shift() {
        let sr = 8000.0;
        let fc = 1000.0;
        let n = 2048;
        let tone: Vec<f32> = (0..n).map(|i| (TAU * fc * i as f32 / sr).cos()).collect();

        let shifted = freq_offset(&tone, 50.0, sr, fc);

        let ref_1050: Vec<f32> = (0..n)
            .map(|i| (TAU * 1050.0 * i as f32 / sr).cos())
            .collect();
        let ref_950: Vec<f32> = (0..n)
            .map(|i| (TAU * 950.0 * i as f32 / sr).cos())
            .collect();

        let start = n / 2;
        let corr_1050: f32 =
            (start..n).map(|i| shifted[i] * ref_1050[i]).sum::<f32>() / (n - start) as f32;
        let corr_950: f32 =
            (start..n).map(|i| shifted[i] * ref_950[i]).sum::<f32>() / (n - start) as f32;

        assert!(
            corr_1050.abs() > corr_950.abs() * 3.0,
            "Should be a true shift, not DSB-AM. corr_1050={}, corr_950={}",
            corr_1050,
            corr_950
        );
    }

    #[test]
    fn test_timing_offset_preserves_length() {
        let samples: Vec<f32> = (0..200).map(|i| (i as f32 * 0.1).sin()).collect();
        let delayed = timing_offset(&samples, 3.7);
        assert_eq!(delayed.len(), samples.len());
    }

    #[test]
    fn frequency_shift_moves_a_tone() {
        // A pure tone at 1000 Hz, shifted by +200 Hz, should peak near 1200 Hz.
        let sr = 8000.0f32;
        let n = 4096usize;
        let f0 = 1000.0f32;
        let tone: Vec<f32> = (0..n)
            .map(|i| (std::f32::consts::TAU * f0 * i as f32 / sr).sin())
            .collect();
        let shifted = frequency_shift(&tone, 200.0, sr);
        assert_eq!(shifted.len(), n);
        // Find the dominant positive-frequency bin of the shifted signal via a coarse DFT at a few freqs.
        let power_at = |freq: f32, x: &[f32]| -> f32 {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (i, &v) in x.iter().enumerate() {
                let ph = std::f32::consts::TAU * freq * i as f32 / sr;
                re += v * ph.cos();
                im += v * ph.sin();
            }
            re * re + im * im
        };
        // Power should be higher at 1200 Hz (shifted) than at the original 1000 Hz.
        assert!(
            power_at(1200.0, &shifted) > power_at(1000.0, &shifted),
            "tone should move from 1000 to ~1200 Hz"
        );
    }

    #[test]
    fn test_fading_preserves_length() {
        let samples = vec![1.0; 100];
        let faded = fading(&samples, 1.0, 10.0, 8000.0);
        assert_eq!(faded.len(), samples.len());
    }

    #[test]
    fn test_fading_reduces_amplitude() {
        let samples = vec![1.0; 8000];
        let faded = fading(&samples, 1.0, 20.0, 8000.0);
        let min = faded.iter().cloned().fold(f32::MAX, f32::min);
        assert!(min < 0.5, "Fading should reduce amplitude at some points");
    }

    #[test]
    fn mean_power_of_unit_square_wave_is_one() {
        let x = vec![1.0f32, -1.0, 1.0, -1.0];
        assert!((mean_power(&x) - 1.0).abs() < 1e-6);
        assert_eq!(mean_power(&[]), 0.0);
    }

    #[test]
    fn awgn_ref_noise_power_follows_3khz_convention() {
        // Zeros in, ref power 1.0, 0 dB SNR(3 kHz) at 48 kHz → total noise power
        // = 1.0 * (24000/3000) = 8.0. n=200_000 → sample std of the power estimate
        // is ~8*sqrt(2/n) ≈ 0.025, so 5% tolerance is >15 sigma.
        let n = 200_000;
        let noisy = awgn_ref_seeded(&vec![0.0f32; n], 0.0, 1.0, 48_000.0, 42);
        let p = mean_power(&noisy);
        assert!(
            (p - 8.0).abs() / 8.0 < 0.05,
            "noise power should be ~8.0, got {p}"
        );
    }

    #[test]
    fn ssb_filter_rejects_out_of_band_tones() {
        // Direct time-domain measurement (same method as coppa-dsp's
        // `bandpass_rejects_out_of_band_tones`, which caught the TX filter's
        // 301-tap shortfall): steady-state RMS of a tone after filtering,
        // relative to an in-band tone. Guard frequencies (100 Hz, 4 kHz) are
        // NOT at this filter's own 300/2700 Hz cutoffs — testing exactly at a
        // cutoff always reads ~-6 dB regardless of tap count, by definition.
        let fs = 48_000.0f32;
        let tone = |f: f32| -> f32 {
            let x: Vec<f32> = (0..4800)
                .map(|i| (std::f32::consts::TAU * f * i as f32 / fs).sin())
                .collect();
            let y = ssb_filter(&x, fs);
            let tail = &y[2400..];
            (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt()
        };
        let in_band = tone(1500.0);
        let below_db = 20.0 * (tone(100.0) / in_band).log10();
        let above_db = 20.0 * (tone(4000.0) / in_band).log10();
        assert!(below_db < -30.0, "-30 dB at 100 Hz, got {below_db} dB");
        assert!(above_db < -30.0, "-30 dB at 4 kHz, got {above_db} dB");
        assert!(
            (0.9..1.1).contains(&(tone(1200.0) / in_band)),
            "flat passband well inside 300-2700 Hz"
        );
    }

    #[test]
    fn ssb_filter_preserves_length() {
        let x = vec![1.0f32; 500];
        let y = ssb_filter(&x, 48_000.0);
        assert_eq!(y.len(), x.len());
    }

    #[test]
    fn awgn_ref_high_snr_preserves_signal() {
        let x = vec![1.0f32; 1000];
        let noisy = awgn_ref_seeded(&x, 60.0, mean_power(&x), 48_000.0, 7);
        for s in &noisy {
            assert!(*s > 0.5, "60 dB SNR should preserve sign, got {s}");
        }
    }
}
