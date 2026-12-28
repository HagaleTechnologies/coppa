//! Power measurements for audio passbands.

use coppa_dsp::fft::FftProcessor;
use num_complex::Complex32;

/// Fraction of positive-frequency power between `lo_hz` and `hi_hz`.
/// Uses one-second Hann windows and 50% overlap. Short inputs are zero padded.
pub fn band_power_fraction(samples: &[f32], sample_rate: u32, lo_hz: f32, hi_hz: f32) -> f64 {
    if samples.is_empty() || sample_rate == 0 || lo_hz >= hi_hz {
        return 0.0;
    }
    let n = sample_rate as usize;
    let hop = (n / 2).max(1);
    let fft = FftProcessor::new(n);
    let mut inside = 0.0_f64;
    let mut total = 0.0_f64;
    let starts: Vec<usize> = if samples.len() < n {
        vec![0]
    } else {
        (0..=samples.len() - n).step_by(hop).collect()
    };
    for start in starts {
        let window: Vec<Complex32> = (0..n)
            .map(|i| {
                let v = samples.get(start + i).copied().unwrap_or(0.0);
                let hann = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos();
                Complex32::new(v * hann, 0.0)
            })
            .collect();
        for (bin, value) in fft.forward(&window).iter().take(n / 2 + 1).enumerate() {
            let power = value.norm_sqr() as f64;
            total += power;
            let hz = bin as f32 * sample_rate as f32 / n as f32;
            if hz >= lo_hz && hz <= hi_hz {
                inside += power;
            }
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
        assert!(band_power_fraction(&tone, 48_000, 325.0, 825.0) > 0.9999);
        assert!(band_power_fraction(&tone, 48_000, 1000.0, 2000.0) < 0.0001);
        assert!(band_power_fraction(&tone[..4_800], 48_000, 325.0, 825.0) > 0.9);
    }
}
