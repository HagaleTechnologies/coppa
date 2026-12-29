//! Power measurements for audio passbands.

use coppa_dsp::fft::FftProcessor;
use num_complex::Complex32;

/// Fraction of positive-frequency power between `lo_hz` and `hi_hz`.
///
/// Takes one zero-padded FFT over every sample of the input, so the whole
/// waveform counts, frame tail included. By Parseval's theorem the result is the
/// share of the signal's energy inside the band. COP-279 validation found the
/// earlier one-second Welch windows skipped the last partial second of a frame.
pub fn band_power_fraction(samples: &[f32], sample_rate: u32, lo_hz: f32, hi_hz: f32) -> f64 {
    if samples.is_empty() || sample_rate == 0 || lo_hz >= hi_hz {
        return 0.0;
    }
    let n = samples.len().max(2).next_power_of_two();
    let fft = FftProcessor::new(n);
    let input: Vec<Complex32> = (0..n)
        .map(|i| Complex32::new(samples.get(i).copied().unwrap_or(0.0), 0.0))
        .collect();
    let mut inside = 0.0_f64;
    let mut total = 0.0_f64;
    for (bin, value) in fft.forward(&input).iter().take(n / 2 + 1).enumerate() {
        let power = value.norm_sqr() as f64;
        total += power;
        let hz = bin as f64 * sample_rate as f64 / n as f64;
        if hz >= lo_hz as f64 && hz <= hi_hz as f64 {
            inside += power;
        }
    }
    if total > 0.0 {
        inside / total
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_noise_has_the_expected_fraction() {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(279);
        let noise: Vec<f32> = (0..48_000)
            .map(|_| rng.random::<f32>() * 2.0 - 1.0)
            .collect();
        let fraction = band_power_fraction(&noise, 48_000, 325.0, 825.0);
        assert!((fraction - 500.0 / 24_000.0).abs() < 0.005, "{fraction}");
    }

    #[test]
    fn tone_and_short_input_are_measured() {
        let tone: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 575.0 * i as f32 / 48_000.0).sin())
            .collect();
        // The whole hard-keyed second counts, so its keying splatter (about
        // 0.035% outside the band) does too; Hann windows used to hide it.
        assert!(band_power_fraction(&tone, 48_000, 325.0, 825.0) > 0.999);
        assert!(band_power_fraction(&tone, 48_000, 1000.0, 2000.0) < 0.0001);
        assert!(band_power_fraction(&tone[..4_800], 48_000, 325.0, 825.0) > 0.9);
    }

    #[test]
    fn the_frame_tail_is_measured() {
        // 1.0 s in band, then 0.4 s at 2 kHz: the tail holds 2/7 of the energy.
        let mut samples: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 575.0 * i as f32 / 48_000.0).sin())
            .collect();
        samples.extend(
            (0..19_200).map(|i| (std::f32::consts::TAU * 2_000.0 * i as f32 / 48_000.0).sin()),
        );
        let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
        assert!((fraction - 5.0 / 7.0).abs() < 0.01, "{fraction}");
    }
}
