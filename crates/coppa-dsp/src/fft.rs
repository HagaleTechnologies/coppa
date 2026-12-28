//! FFT utilities for OFDM processing.
//!
//! Wraps `rustfft` to provide convenient forward/inverse FFT operations
//! for OFDM modulation and demodulation. The planner and FFT objects are
//! cached at construction time for efficient repeated use.
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Why an [`FftProcessor`] could not be built or could not transform an input.
///
/// Marked `#[non_exhaustive]`: a match outside this crate needs a wildcard arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum FftError {
    /// The requested transform size was 0.
    ZeroSize,
    /// The input slice's length differs from the processor's size.
    LengthMismatch {
        /// The processor's configured size, in samples.
        expected: usize,
        /// The length of the slice the caller passed, in samples.
        got: usize,
    },
}

impl std::fmt::Display for FftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FftError::ZeroSize => write!(f, "FFT size must be > 0"),
            FftError::LengthMismatch { expected, got } => {
                write!(
                    f,
                    "FFT input length {} != configured size {}",
                    got, expected
                )
            }
        }
    }
}

impl std::error::Error for FftError {}

/// A cached forward/inverse FFT pair of a fixed size.
///
/// The inverse transform is scaled by `1/N`, so a forward followed by an
/// inverse reconstructs the original signal:
///
/// ```
/// use coppa_dsp::fft::FftProcessor;
/// use num_complex::Complex32;
///
/// let fft = FftProcessor::new(8);
/// let input: Vec<Complex32> = (0..8)
///     .map(|i| Complex32::new(i as f32, 0.0))
///     .collect();
///
/// let freq = fft.forward(&input);
/// let reconstructed = fft.inverse(&freq);
///
/// for (a, b) in input.iter().zip(reconstructed.iter()) {
///     assert!((a - b).norm() < 1e-4);
/// }
/// ```
#[derive(Clone)]
pub struct FftProcessor {
    size: usize,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
}

impl std::fmt::Debug for FftProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The rustfft plans are `dyn Fft` trait objects with no `Debug`.
        f.debug_struct("FftProcessor")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl FftProcessor {
    /// Plans a forward and an inverse transform of `size` points.
    ///
    /// Panics if `size` is 0; use [`FftProcessor::try_new`] to get an error
    /// instead.
    #[must_use]
    pub fn new(size: usize) -> Self {
        assert!(size > 0, "FFT size must be > 0");
        let mut planner = FftPlanner::new();
        let fwd = planner.plan_fft_forward(size);
        let inv = planner.plan_fft_inverse(size);
        Self { size, fwd, inv }
    }

    /// Try to create a new FFT processor, returning an error if size is 0.
    pub fn try_new(size: usize) -> Result<Self, FftError> {
        if size == 0 {
            return Err(FftError::ZeroSize);
        }
        Ok(Self::new(size))
    }

    /// Forward FFT: time domain -> frequency domain.
    #[must_use]
    pub fn forward(&self, input: &[Complex32]) -> Vec<Complex32> {
        assert_eq!(
            input.len(),
            self.size,
            "FFT input length {} != configured size {}",
            input.len(),
            self.size
        );
        let mut buffer = vec![Complex32::new(0.0, 0.0); self.size];
        buffer[..self.size].copy_from_slice(&input[..self.size]);

        self.fwd.process(&mut buffer);
        buffer
    }

    /// Forward FFT with error handling instead of panic.
    pub fn try_forward(&self, input: &[Complex32]) -> Result<Vec<Complex32>, FftError> {
        if input.len() != self.size {
            return Err(FftError::LengthMismatch {
                expected: self.size,
                got: input.len(),
            });
        }
        Ok(self.forward(input))
    }

    /// Inverse FFT: frequency domain -> time domain.
    /// Output is scaled by 1/N.
    #[must_use]
    pub fn inverse(&self, input: &[Complex32]) -> Vec<Complex32> {
        assert_eq!(
            input.len(),
            self.size,
            "IFFT input length {} != configured size {}",
            input.len(),
            self.size
        );
        let mut buffer = vec![Complex32::new(0.0, 0.0); self.size];
        buffer[..self.size].copy_from_slice(&input[..self.size]);

        self.inv.process(&mut buffer);

        let scale = 1.0 / self.size as f32;
        for s in &mut buffer {
            *s *= scale;
        }
        buffer
    }

    /// Inverse FFT with error handling instead of panic.
    pub fn try_inverse(&self, input: &[Complex32]) -> Result<Vec<Complex32>, FftError> {
        if input.len() != self.size {
            return Err(FftError::LengthMismatch {
                expected: self.size,
                got: input.len(),
            });
        }
        Ok(self.inverse(input))
    }

    /// The transform length in points, fixed at construction.
    #[must_use]
    pub fn size(&self) -> usize {
        self.size
    }

    /// In-place scratch, in `Complex32` elements, that
    /// [`FftProcessor::forward_into`] and [`FftProcessor::inverse_into`]
    /// need: the larger of the two plans' requirements. It can be 0,
    /// because rustfft needs no scratch for some sizes. The value depends on
    /// the CPU's FFT kernels, so size scratch from this call.
    #[must_use]
    pub fn scratch_len(&self) -> usize {
        self.fwd
            .get_inplace_scratch_len()
            .max(self.inv.get_inplace_scratch_len())
    }

    /// Forward FFT of `input` into `output` without allocating (COP-290).
    ///
    /// Copies `input` into `output` and transforms it in place using
    /// `scratch`. The result is bit-identical to [`FftProcessor::forward`].
    ///
    /// Panics if `input.len()` or `output.len()` is not `self.size()`, or
    /// if `scratch.len() < self.scratch_len()`.
    pub fn forward_into(
        &self,
        input: &[Complex32],
        output: &mut [Complex32],
        scratch: &mut [Complex32],
    ) {
        self.check_into_lengths(input, output, scratch);
        output.copy_from_slice(input);
        let need = self.fwd.get_inplace_scratch_len();
        self.fwd.process_with_scratch(output, &mut scratch[..need]);
    }

    /// Inverse FFT of `input` into `output`, scaled by 1/N, without
    /// allocating (COP-290). Bit-identical to [`FftProcessor::inverse`].
    ///
    /// Panics like [`FftProcessor::forward_into`].
    pub fn inverse_into(
        &self,
        input: &[Complex32],
        output: &mut [Complex32],
        scratch: &mut [Complex32],
    ) {
        self.check_into_lengths(input, output, scratch);
        output.copy_from_slice(input);
        let need = self.inv.get_inplace_scratch_len();
        self.inv.process_with_scratch(output, &mut scratch[..need]);

        let scale = 1.0 / self.size as f32;
        for s in output.iter_mut() {
            *s *= scale;
        }
    }

    fn check_into_lengths(&self, input: &[Complex32], output: &[Complex32], scratch: &[Complex32]) {
        assert_eq!(
            input.len(),
            self.size,
            "FFT input length {} != configured size {}",
            input.len(),
            self.size
        );
        assert_eq!(
            output.len(),
            self.size,
            "FFT output length {} != configured size {}",
            output.len(),
            self.size
        );
        let need = self.scratch_len();
        assert!(
            scratch.len() >= need,
            "FFT scratch length {} < required {}",
            scratch.len(),
            need
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fft_roundtrip() {
        let fft = FftProcessor::new(256);
        let input: Vec<Complex32> = (0..256)
            .map(|i| Complex32::new((i as f32 * 0.1).sin(), 0.0))
            .collect();

        let freq = fft.forward(&input);
        let reconstructed = fft.inverse(&freq);

        for (a, b) in input.iter().zip(reconstructed.iter()) {
            assert!(
                (a - b).norm() < 1e-4,
                "FFT roundtrip should preserve signal"
            );
        }
    }

    #[test]
    fn test_fft_dc_bin() {
        let fft = FftProcessor::new(64);
        let input = vec![Complex32::new(1.0, 0.0); 64];
        let freq = fft.forward(&input);
        assert!(
            (freq[0].re - 64.0).abs() < 1e-4,
            "DC bin should be N for constant input"
        );
        for bin in freq.iter().skip(1) {
            assert!(
                bin.norm() < 1e-4,
                "Non-DC bins should be zero for constant input"
            );
        }
    }

    #[test]
    #[should_panic(expected = "FFT size must be > 0")]
    fn test_fft_zero_size_panics() {
        let _ = FftProcessor::new(0);
    }

    const INTO_SIZES: [usize; 10] = [1, 2, 7, 64, 480, 960, 1920, 4096, 4801, 6720];

    /// Deterministic input from a seeded xorshift.
    fn seeded_input(n: usize, seed: u64) -> Vec<Complex32> {
        let mut x = seed | 1;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        (0..n).map(|_| Complex32::new(next(), next())).collect()
    }

    fn assert_bits_eq(a: &[Complex32], b: &[Complex32], what: &str) {
        assert_eq!(a.len(), b.len(), "{what}: length");
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            assert_eq!(
                (x.re.to_bits(), x.im.to_bits()),
                (y.re.to_bits(), y.im.to_bits()),
                "{what}: bin {i}"
            );
        }
    }

    #[test]
    fn forward_into_matches_forward_bit_for_bit() {
        for &n in &INTO_SIZES {
            let fft = FftProcessor::new(n);
            // One junk-filled scratch reused across calls.
            let mut scratch = vec![Complex32::new(7.0, -3.0); fft.scratch_len()];
            let mut out = vec![Complex32::new(7.0, -3.0); n];
            for call in 0..3u64 {
                let input = seeded_input(n, 0x9e37_79b9 + call * 31 + n as u64);
                fft.forward_into(&input, &mut out, &mut scratch);
                assert_bits_eq(&out, &fft.forward(&input), &format!("forward n={n}"));
            }
        }
    }

    #[test]
    fn inverse_into_matches_inverse_bit_for_bit() {
        for &n in &INTO_SIZES {
            let fft = FftProcessor::new(n);
            let mut scratch = vec![Complex32::new(7.0, -3.0); fft.scratch_len()];
            let mut out = vec![Complex32::new(7.0, -3.0); n];
            for call in 0..3u64 {
                let input = seeded_input(n, 0x5bd1_e995 + call * 17 + n as u64);
                fft.inverse_into(&input, &mut out, &mut scratch);
                assert_bits_eq(&out, &fft.inverse(&input), &format!("inverse n={n}"));
            }
        }
    }

    #[test]
    #[should_panic(expected = "FFT input length")]
    fn forward_into_panics_on_short_input() {
        let fft = FftProcessor::new(960);
        let mut out = vec![Complex32::new(0.0, 0.0); 960];
        let mut scratch = vec![Complex32::new(0.0, 0.0); fft.scratch_len()];
        fft.forward_into(&[Complex32::new(0.0, 0.0); 959], &mut out, &mut scratch);
    }

    #[test]
    #[should_panic(expected = "FFT output length")]
    fn forward_into_panics_on_short_output() {
        let fft = FftProcessor::new(960);
        let mut out = vec![Complex32::new(0.0, 0.0); 959];
        let mut scratch = vec![Complex32::new(0.0, 0.0); fft.scratch_len()];
        fft.forward_into(&[Complex32::new(0.0, 0.0); 960], &mut out, &mut scratch);
    }

    #[test]
    #[should_panic(expected = "FFT scratch length")]
    fn forward_into_panics_on_short_scratch() {
        let fft = FftProcessor::new(960);
        assert!(fft.scratch_len() > 0, "960 needs scratch on every kernel");
        let mut out = vec![Complex32::new(0.0, 0.0); 960];
        let mut scratch = vec![Complex32::new(0.0, 0.0); fft.scratch_len() - 1];
        fft.forward_into(&[Complex32::new(0.0, 0.0); 960], &mut out, &mut scratch);
    }

    #[test]
    fn fft_processor_stays_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<FftProcessor>();
    }
}
