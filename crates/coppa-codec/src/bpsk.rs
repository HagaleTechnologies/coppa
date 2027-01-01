//! BPSK (Binary Phase Shift Keying) constellation mapper.
use num_complex::Complex32;

use crate::traits::ConstellationMapper;

/// BPSK constellation mapper.
///
/// Bit `0` maps to `+1` and bit `1` maps to `-1`, so a hard demap of the
/// mapped symbol recovers the original bit:
///
/// ```
/// use coppa_codec::bpsk::BpskMapper;
/// use coppa_codec::traits::ConstellationMapper;
///
/// let mapper = BpskMapper;
/// for bit in [0u8, 1] {
///     let symbol = mapper.map(&[bit]);
///     assert_eq!(mapper.demap_hard(symbol), vec![bit]);
/// }
/// ```
#[derive(Debug)]
pub struct BpskMapper;

impl ConstellationMapper for BpskMapper {
    fn bits_per_symbol(&self) -> usize {
        1
    }

    fn map(&self, bits: &[u8]) -> Complex32 {
        if bits.is_empty() || bits[0] == 0 {
            Complex32::new(1.0, 0.0)
        } else {
            Complex32::new(-1.0, 0.0)
        }
    }

    fn demap_hard(&self, symbol: Complex32) -> Vec<u8> {
        vec![if symbol.re >= 0.0 { 0 } else { 1 }]
    }

    fn demap_soft(&self, symbol: Complex32, noise_variance: f32) -> Vec<f32> {
        let nv = if noise_variance > 1e-10 {
            noise_variance
        } else {
            1e-10
        };
        // Exact max-log BPSK LLR = 4 * re / sigma^2 (positive means more likely 0).
        // Matches `push_header_llrs` in `coppa_codec::ofdm::coppa_modem` (the
        // protected-header path), which already uses this exact scale -- see
        // Task 2's review finding: this mapper previously used `2 * re / sigma^2`,
        // a factor-of-2 mismatch against the header path.
        vec![4.0 * symbol.re / nv]
    }

    fn demap_soft_into(&self, symbol: Complex32, noise_variance: f32, out: &mut Vec<f32>) {
        // Same expressions, in the same order, as `demap_soft` above.
        let nv = if noise_variance > 1e-10 {
            noise_variance
        } else {
            1e-10
        };
        out.push(4.0 * symbol.re / nv);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bpsk_mapper_roundtrip() {
        let mapper = BpskMapper;
        for bit in [0u8, 1] {
            let sym = mapper.map(&[bit]);
            let demapped = mapper.demap_hard(sym);
            assert_eq!(demapped[0], bit);
        }
    }

    #[test]
    fn test_bpsk_soft_demap() {
        let mapper = BpskMapper;
        let llr = mapper.demap_soft(Complex32::new(0.5, 0.0), 1.0);
        assert!(llr[0] > 0.0, "Positive re should give positive LLR (bit 0)");
        assert!(
            (llr[0] - 2.0).abs() < 0.01,
            "LLR should be ~4*0.5/1.0 = 2.0, got {}",
            llr[0]
        );

        let llr = mapper.demap_soft(Complex32::new(-0.5, 0.0), 1.0);
        assert!(llr[0] < 0.0, "Negative re should give negative LLR (bit 1)");
    }

    /// Exact max-log BPSK LLR scale (decision 8): `4 * re / sigma^2`. Matches
    /// `push_header_llrs`'s scale in `coppa_codec::ofdm::coppa_modem` exactly, so the
    /// header and payload paths compute LLRs on the same footing.
    #[test]
    fn test_bpsk_soft_demap_exact_max_log_scale() {
        let mapper = BpskMapper;
        let llr = mapper.demap_soft(Complex32::new(1.0, 0.0), 0.5);
        assert!(
            (llr[0] - 8.0).abs() < 1e-4,
            "LLR should be exactly 4*1.0/0.5 = 8.0, got {}",
            llr[0]
        );
    }
}
