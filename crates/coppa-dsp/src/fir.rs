//! Linear-phase FIR design (windowed sinc), block filtering (FFT overlap-save
//! for long blocks, an exact direct form otherwise) and streaming filtering.

use std::fmt;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

/// Outputs per register tile in [`Fir`]'s exact direct form (COP-284).
const TILE: usize = 32;
/// Outputs per register tile in [`StreamingFir`] and [`DecimatingFir`].
const STREAM_TILE: usize = 16;
/// Filters with fewer taps than this never take the FFT path: the direct form
/// is already cheap for them.
const FFT_MIN_TAPS: usize = 64;
/// A block goes through the direct form when its peak magnitude, the taps'
/// absolute sum, or the two multiplied is below this, so FFT intermediates
/// (the taps' spectrum divided by the transform size, and its product with
/// the block's) do not underflow into subnormals.
const FFT_MIN_PEAK: f32 = 1e-25;
/// A block goes through the direct form when its peak magnitude, the taps'
/// absolute sum, or the two multiplied is above this, so FFT intermediates
/// never overflow f32. Each is bounded by one of: the taps' absolute sum (the
/// taps' spectrum), `sqrt(2) * nfft * peak` (the block's spectrum), and
/// `sqrt(2) * nfft * peak * sum` (the product and its inverse transform).
const FFT_MAX_PEAK: f32 = 1e25;

/// Odd-length linear-phase bandpass via Blackman-windowed sinc.
#[must_use]
pub fn design_bandpass(taps: usize, fs: f32, f_lo: f32, f_hi: f32) -> Vec<f32> {
    assert!(taps % 2 == 1, "linear phase needs odd length");
    let m = (taps - 1) as f32 / 2.0;
    let (w_lo, w_hi) = (
        std::f32::consts::TAU * f_lo / fs,
        std::f32::consts::TAU * f_hi / fs,
    );
    (0..taps)
        .map(|i| {
            let k = i as f32 - m;
            let ideal = if k.abs() < 1e-9 {
                (w_hi - w_lo) / std::f32::consts::PI
            } else {
                ((w_hi * k).sin() - (w_lo * k).sin()) / (std::f32::consts::PI * k)
            };
            let x = std::f32::consts::TAU * i as f32 / (taps - 1) as f32;
            let win = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
            ideal * win
        })
        .collect()
}

/// Odd-length Hilbert transformer (type-III FIR): h\[k\] = 2/(pi*k) for odd k, else 0,
/// Blackman-windowed. Pass real x; get the quadrature component with (taps-1)/2 delay.
#[must_use]
pub fn design_hilbert(taps: usize) -> Vec<f32> {
    assert!(taps % 2 == 1, "Hilbert FIR needs odd length");
    let m = (taps - 1) as i64 / 2;
    (0..taps)
        .map(|i| {
            let k = i as i64 - m;
            let ideal = if k != 0 && k % 2 != 0 {
                2.0 / (std::f32::consts::PI * k as f32)
            } else {
                0.0
            };
            let x = std::f32::consts::TAU * i as f32 / (taps - 1) as f32;
            let win = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
            ideal * win
        })
        .collect()
}

/// Streaming FIR with carry-over state (history of `taps - 1` input samples), for
/// filtering a signal delivered in chunks without discontinuities at chunk boundaries.
#[derive(Debug, Clone)]
pub struct StreamingFir {
    coeffs: Vec<f32>,
    /// The last `coeffs.len() - 1` input samples seen, oldest first.
    history: Vec<f32>,
    /// `(k, coeffs[k])` for every structurally-nonzero tap. Designs like
    /// `design_hilbert` are exactly half zero by construction (even lags); skipping
    /// those multiplications is a pure speedup (identical output, since a zero
    /// coefficient contributes nothing) and matters on the per-sample hot path
    /// (e.g. `SyncDetector`'s streaming analytic signal).
    nonzero: Vec<(usize, f32)>,
    /// COP-347: storage for `history ++ x`, reused by every `process` call so
    /// a steady chunk size allocates nothing. Empty between calls.
    scratch: Vec<f32>,
}

impl StreamingFir {
    /// Creates a filter with taps `coeffs` and an all-zero history, so the
    /// first `coeffs.len() - 1` outputs see zeros before the signal starts.
    #[must_use]
    pub fn new(coeffs: Vec<f32>) -> Self {
        let hist_len = coeffs.len().saturating_sub(1);
        let nonzero = coeffs
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c != 0.0)
            .map(|(k, &c)| (k, c))
            .collect();
        Self {
            coeffs,
            history: vec![0.0; hist_len],
            nonzero,
            scratch: Vec::new(),
        }
    }

    /// Filter `x`, appending exactly `x.len()` output samples to `out`. Carries
    /// convolution state across calls, so pushing a signal in arbitrary-sized
    /// chunks produces the same output as filtering it all at once.
    pub fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        let taps = self.coeffs.len();
        if taps == 0 || x.is_empty() {
            return;
        }
        let hist_len = self.history.len();
        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        buf.extend_from_slice(&self.history);
        buf.extend_from_slice(x);

        out.reserve(x.len());
        // COP-284: STREAM_TILE outputs at once. Lane `w` of the tile starting
        // at output `n` reads `buf[n + w + taps - 1 - k]`, so each tap reads
        // one contiguous window and the lanes vectorize. Every output still
        // sums the same products in the same order from 0.0, so the result is
        // bit-identical to the per-output loop below.
        let mut n = 0;
        while n + STREAM_TILE <= x.len() {
            let mut acc = [0.0f32; STREAM_TILE];
            for &(k, c) in &self.nonzero {
                let lanes = lanes::<STREAM_TILE>(&buf, n + taps - 1 - k);
                for (a, &v) in acc.iter_mut().zip(lanes) {
                    *a += c * v;
                }
            }
            out.extend_from_slice(&acc);
            n += STREAM_TILE;
        }
        for n in n..x.len() {
            let window = &buf[n..n + taps];
            let mut acc = 0.0f32;
            for &(k, c) in &self.nonzero {
                acc += c * window[taps - 1 - k];
            }
            out.push(acc);
        }

        if hist_len > 0 {
            let total = buf.len();
            self.history.copy_from_slice(&buf[total - hist_len..]);
        }
        buf.clear();
        self.scratch = buf;
    }
}

/// Streaming FIR filter that keeps one output in every `factor` and computes
/// only the outputs it keeps.
///
/// Output `k` is the filter output at input index `k * factor`, counting every
/// sample passed to `process` since construction. Like [`StreamingFir`], it
/// carries `taps - 1` input samples between calls, so the output does not
/// depend on how the input is split into chunks. Each output's content is
/// delayed by [`group_delay`](Self::group_delay) input samples. With no taps,
/// `process` appends nothing. No argument can make it panic.
///
/// ```
/// use std::num::NonZeroUsize;
/// use coppa_dsp::fir::{design_bandpass, DecimatingFir};
///
/// let mut fir = DecimatingFir::new(
///     design_bandpass(121, 48_000.0, 250.0, 2850.0),
///     NonZeroUsize::new(4).expect("4 is non-zero"),
/// );
/// let mut out = Vec::new();
/// fir.process(&[0.0; 4800], &mut out);
/// assert_eq!(out.len(), 1200); // 48 kHz in, 12 kHz out
/// assert_eq!(fir.group_delay(), 60);
/// ```
#[derive(Debug, Clone)]
pub struct DecimatingFir {
    coeffs: Vec<f32>,
    factor: NonZeroUsize,
    /// The last `coeffs.len() - 1` input samples seen, oldest first.
    history: Vec<f32>,
    /// Input samples passed to `process` since construction.
    consumed: u64,
    /// COP-347: storage for `history ++ x`, reused across calls. Empty
    /// between calls.
    scratch: Vec<f32>,
    /// COP-347: storage for the polyphase copy, reused across calls. Empty
    /// between calls.
    poly_scratch: Vec<f32>,
}

impl DecimatingFir {
    /// Creates a filter with taps `coeffs` that keeps one output in every
    /// `factor`, with an all-zero history.
    #[must_use]
    pub fn new(coeffs: Vec<f32>, factor: NonZeroUsize) -> Self {
        let hist_len = coeffs.len().saturating_sub(1);
        Self {
            coeffs,
            factor,
            history: vec![0.0; hist_len],
            consumed: 0,
            scratch: Vec::new(),
            poly_scratch: Vec::new(),
        }
    }

    /// Filter `x` and append the kept outputs to `out`.
    pub fn process(&mut self, x: &[f32], out: &mut Vec<f32>) {
        let taps = self.coeffs.len();
        if taps == 0 || x.is_empty() {
            self.consumed = self.consumed.wrapping_add(x.len() as u64);
            return;
        }
        let hist_len = self.history.len();
        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        buf.extend_from_slice(&self.history);
        buf.extend_from_slice(x);

        let factor = self.factor.get();
        let f = factor as u64;
        // First index in this chunk whose absolute input index is a multiple
        // of `factor`. The remainder is below `factor`, so it fits a usize.
        let mut n = ((f - self.consumed % f) % f) as usize;
        out.reserve(x.len() / factor + 1);
        // COP-284: STREAM_TILE kept outputs at once, over a polyphase copy of
        // `buf` (row `r` holds `buf[r], buf[r + factor], ...`), so lane `w`'s
        // input `buf[p + w * factor]` sits at column `p / factor + w` of row
        // `p % factor` and each tap reads one contiguous window. Every output
        // still sums the same products in the same order from 0.0, so the
        // result is bit-identical to the per-output loop below.
        // Checked, so a huge `factor` skips the tile path instead of
        // overflowing. Once `n + span < x.len()` holds, `factor` is under
        // `x.len() / 15`, so the arithmetic below stays in range.
        let span = (STREAM_TILE - 1)
            .checked_mul(factor)
            .filter(|&span| n.checked_add(span).is_some_and(|end| end < x.len()));
        if let Some(span) = span {
            let stride = buf.len().div_ceil(factor);
            let mut poly = std::mem::take(&mut self.poly_scratch);
            poly.clear();
            poly.resize(factor * stride, 0.0);
            for (i, &v) in buf.iter().enumerate() {
                poly[(i % factor) * stride + i / factor] = v;
            }
            while n + span < x.len() {
                let mut acc = [0.0f32; STREAM_TILE];
                // `p = n + taps - 1 - k`, walked down one sample per tap.
                let p = n + taps - 1;
                let (mut row, mut col) = (p % factor, p / factor);
                for &c in &self.coeffs {
                    let lanes = lanes::<STREAM_TILE>(&poly, row * stride + col);
                    for (a, &v) in acc.iter_mut().zip(lanes) {
                        *a += c * v;
                    }
                    if row == 0 {
                        row = factor - 1;
                        // Wraps only after the last tap, when it is not read.
                        col = col.wrapping_sub(1);
                    } else {
                        row -= 1;
                    }
                }
                out.extend_from_slice(&acc);
                n += STREAM_TILE * factor;
            }
            poly.clear();
            self.poly_scratch = poly;
        }
        while n < x.len() {
            let window = &buf[n..n + taps];
            let mut acc = 0.0f32;
            for (k, &c) in self.coeffs.iter().enumerate() {
                acc += c * window[taps - 1 - k];
            }
            out.push(acc);
            n += factor;
        }
        self.consumed = self.consumed.wrapping_add(x.len() as u64);

        if hist_len > 0 {
            let total = buf.len();
            self.history.copy_from_slice(&buf[total - hist_len..]);
        }
        buf.clear();
        self.scratch = buf;
    }

    /// The decimation factor: one output is kept per `factor` inputs.
    #[must_use]
    pub fn factor(&self) -> usize {
        self.factor.get()
    }

    /// `(taps - 1) / 2` input samples (0 with no taps).
    #[must_use]
    pub fn group_delay(&self) -> usize {
        self.coeffs.len().saturating_sub(1) / 2
    }
}

/// `N` consecutive samples of `x` starting at `start`.
///
/// # Panics
///
/// If `x` holds fewer than `start + N` samples; every caller stays in bounds.
fn lanes<const N: usize>(x: &[f32], start: usize) -> &[f32; N] {
    x[start..]
        .first_chunk::<N>()
        .expect("register tile stays inside the buffer")
}

/// A block FIR filter: each call filters one block on its own, with no state
/// carried between calls (see [`StreamingFir`] for that).
#[derive(Debug, Clone)]
pub struct Fir {
    coeffs: Vec<f32>,
    /// FFT overlap-save state, present for filters of at least
    /// `FFT_MIN_TAPS` taps (COP-284).
    fast: Option<OverlapSave>,
}

impl Fir {
    /// Creates a filter with taps `coeffs`. The methods assume at least one
    /// tap.
    ///
    /// For 64 taps or more this also plans the FFT used by
    /// [`filter_block`](Self::filter_block) on long blocks, once.
    #[must_use]
    pub fn new(coeffs: Vec<f32>) -> Self {
        let fast = (coeffs.len() >= FFT_MIN_TAPS)
            .then(|| tap_gain(&coeffs))
            .filter(|&gain| in_fft_range(gain))
            .map(|gain| OverlapSave::new(&coeffs, gain));
        Self { coeffs, fast }
    }
    /// Group delay in samples: (taps-1)/2.
    #[must_use]
    pub fn group_delay(&self) -> usize {
        (self.coeffs.len() - 1) / 2
    }
    /// Convolve a block (output length = input length; zero-padded edges).
    ///
    /// Output `i` is `sum_j coeffs[j] * x[i + j - (taps - 1)]`, with samples
    /// outside the block taken as zero.
    ///
    /// Two paths compute it (COP-284):
    ///
    /// - A filter of 64 or more finite taps whose absolute sum `g` is in
    ///   `[1e-25, 1e25]`, given a block of at least `(nfft - taps + 1) / 2`
    ///   samples (1,748 for 601 taps, where `nfft` is 4,096) that are all
    ///   finite with both `max|x|` and `g * max|x|` in `[1e-25, 1e25]`, uses
    ///   FFT overlap-save block convolution. The error grows with the taps'
    ///   size: for the HF band-pass and the 129-tap Hilbert (`g` about 2.4
    ///   and 2.8), each output is within `1e-5 * max|x|` of the direct sum
    ///   (measured at most about 2e-6).
    /// - Every other block gets the direct sum, taps in ascending order, bit
    ///   for bit the same as a plain scalar loop. So a NaN or infinity spoils
    ///   only the outputs whose window holds it, as before, whether it is in
    ///   the block or in the taps.
    ///
    /// With no taps the output is all zeros.
    #[must_use]
    pub fn filter_block(&self, x: &[f32]) -> Vec<f32> {
        if let Some(fast) = &self.fast {
            if x.len() >= fast.min_len() && fits_fft_range(x, fast.gain) {
                return fast.filter(x);
            }
        }
        direct_block(&self.coeffs, x)
    }
}

/// The taps' absolute sum, in f64 so it cannot overflow: a bound on every
/// value of the taps' spectrum. Infinite or NaN when a tap is.
fn tap_gain(coeffs: &[f32]) -> f64 {
    coeffs.iter().map(|&c| f64::from(c.abs())).sum()
}

/// True when `v` lies in `[FFT_MIN_PEAK, FFT_MAX_PEAK]` (never for NaN).
fn in_fft_range(v: f64) -> bool {
    (f64::from(FFT_MIN_PEAK)..=f64::from(FFT_MAX_PEAK)).contains(&v)
}

/// True when every sample is finite and both the peak magnitude and the peak
/// times `gain` (the taps' absolute sum) lie in `[FFT_MIN_PEAK, FFT_MAX_PEAK]`.
fn fits_fft_range(x: &[f32], gain: f64) -> bool {
    let mut peak = 0.0f32;
    for &v in x {
        if !v.is_finite() {
            return false;
        }
        peak = peak.max(v.abs());
    }
    let peak = f64::from(peak);
    in_fft_range(peak) && in_fft_range(peak * gain)
}

/// The exact direct form of [`Fir::filter_block`]: output `i` sums
/// `coeffs[j] * x[i + j - (l - 1)]` over `j` ascending from 0.0, skipping
/// indices outside `x`.
///
/// Interior outputs are computed `TILE` at a time: lane `w` of the tile
/// starting at `i` reads `x[i + w + j - (l - 1)]`, one contiguous window per
/// tap, so the lanes vectorize while each output keeps its own summation
/// order. The left edge and the ragged tail use the scalar loop.
fn direct_block(coeffs: &[f32], x: &[f32]) -> Vec<f32> {
    let n = x.len();
    let mut y = vec![0.0f32; n];
    let Some(lead) = coeffs.len().checked_sub(1) else {
        return y;
    };
    let scalar = |i: usize| -> f32 {
        let mut acc = 0.0f32;
        for (j, &c) in coeffs.iter().enumerate() {
            if i + j >= lead {
                let k = i + j - lead;
                if k < n {
                    acc += c * x[k];
                }
            }
        }
        acc
    };
    let edge = lead.min(n);
    for (i, out) in y.iter_mut().enumerate().take(edge) {
        *out = scalar(i);
    }
    let mut i = edge;
    // Interior: every index `i + w + j - lead` lies in `0..n`.
    while i + TILE <= n {
        let mut acc = [0.0f32; TILE];
        let base = i - lead;
        for (j, &c) in coeffs.iter().enumerate() {
            let lanes = lanes::<TILE>(x, base + j);
            for (a, &v) in acc.iter_mut().zip(lanes) {
                *a += c * v;
            }
        }
        y[i..i + TILE].copy_from_slice(&acc);
        i += TILE;
    }
    for (i, out) in y.iter_mut().enumerate().skip(i) {
        *out = scalar(i);
    }
    y
}

/// FFT overlap-save state for [`Fir`] (textbook block convolution with the
/// DFT): the taps' spectrum and the two transform plans.
///
/// Each transform carries two real blocks, one in the real part and one in
/// the imaginary part. The taps are real, so the convolution of `a + jb` is
/// `conv(a) + j conv(b)` and no unpacking step is needed.
struct OverlapSave {
    /// Transform size, a power of two of at least `4 * (taps - 1)`.
    nfft: usize,
    /// `taps - 1`: the leading outputs of each circular block that wrap.
    lead: usize,
    /// The taps' absolute sum (see [`tap_gain`]), within
    /// `[FFT_MIN_PEAK, FFT_MAX_PEAK]`.
    gain: f64,
    /// The FFT of the reversed taps, zero-padded to `nfft`, each divided by
    /// `nfft` (the inverse transform's normalization, folded in). Reversed
    /// because `filter_block`'s output `i` weights `x[i - m]` by
    /// `coeffs[taps - 1 - m]`.
    spectrum: Vec<Complex32>,
    // `AssertUnwindSafe` is sound here: a rustfft plan is immutable once
    // planned and works only in caller-supplied buffers, so a panic cannot
    // leave one half-updated. It keeps `Fir` `UnwindSafe` and
    // `RefUnwindSafe`, as it was before it held a plan.
    forward: AssertUnwindSafe<Arc<dyn Fft<f32>>>,
    inverse: AssertUnwindSafe<Arc<dyn Fft<f32>>>,
}

impl OverlapSave {
    /// Plans the transforms and computes the taps' spectrum. Needs at least
    /// two taps, all finite, whose absolute sum `gain` is in range.
    fn new(coeffs: &[f32], gain: f64) -> Self {
        let lead = coeffs.len() - 1;
        let nfft = (4 * lead).next_power_of_two();
        let mut planner = FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(nfft);
        let inverse = planner.plan_fft_inverse(nfft);
        let mut spectrum = vec![Complex32::new(0.0, 0.0); nfft];
        for (slot, &c) in spectrum.iter_mut().zip(coeffs.iter().rev()) {
            *slot = Complex32::new(c, 0.0);
        }
        forward.process(&mut spectrum);
        let scale = 1.0 / nfft as f32;
        for s in &mut spectrum {
            *s *= scale;
        }
        Self {
            nfft,
            lead,
            gain,
            spectrum,
            forward: AssertUnwindSafe(forward),
            inverse: AssertUnwindSafe(inverse),
        }
    }

    /// New outputs per circular block: `nfft - (taps - 1)`.
    fn step(&self) -> usize {
        self.nfft - self.lead
    }

    /// Shortest block worth a transform: half a step, since one transform
    /// carries two steps.
    fn min_len(&self) -> usize {
        self.step() / 2
    }

    /// Overlap-save convolution of `x`, two output blocks per transform.
    fn filter(&self, x: &[f32]) -> Vec<f32> {
        let n = x.len();
        let (lead, step) = (self.lead, self.step());
        let mut y = vec![0.0f32; n];
        let zero = Complex32::new(0.0, 0.0);
        let mut buf = vec![zero; self.nfft];
        let scratch_len = self
            .forward
            .get_inplace_scratch_len()
            .max(self.inverse.get_inplace_scratch_len());
        let mut scratch = vec![zero; scratch_len];
        // Input sample at signed index `start + s - lead`, zero outside `x`.
        let sample = |start: usize, s: usize| -> f32 {
            (start + s)
                .checked_sub(lead)
                .and_then(|k| x.get(k))
                .copied()
                .unwrap_or(0.0)
        };
        let mut b0 = 0;
        while b0 < n {
            let b1 = b0 + step;
            for (s, slot) in buf.iter_mut().enumerate() {
                *slot = Complex32::new(sample(b0, s), sample(b1, s));
            }
            self.forward.process_with_scratch(&mut buf, &mut scratch);
            for (b, h) in buf.iter_mut().zip(&self.spectrum) {
                *b *= h;
            }
            self.inverse.process_with_scratch(&mut buf, &mut scratch);
            // Circular outputs `lead..nfft` are free of wrap-around: output
            // `lead + k` of the block starting at `b` is `y[b + k]`.
            let valid = &buf[lead..];
            for (out, v) in y[b0..].iter_mut().zip(valid) {
                *out = v.re;
            }
            if b1 < n {
                for (out, v) in y[b1..].iter_mut().zip(valid) {
                    *out = v.im;
                }
            }
            b0 = b1 + step;
        }
        y
    }
}

impl Clone for OverlapSave {
    fn clone(&self) -> Self {
        Self {
            nfft: self.nfft,
            lead: self.lead,
            gain: self.gain,
            spectrum: self.spectrum.clone(),
            forward: AssertUnwindSafe(Arc::clone(&self.forward.0)),
            inverse: AssertUnwindSafe(Arc::clone(&self.inverse.0)),
        }
    }
}

impl fmt::Debug for OverlapSave {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OverlapSave")
            .field("nfft", &self.nfft)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bandpass_rejects_out_of_band_tones() {
        let h = design_bandpass(601, 48_000.0, 250.0, 2850.0);
        let fir = Fir::new(h);
        let tone = |f: f32| -> f32 {
            // steady-state gain at frequency f: filter 4800 samples, measure RMS of the tail
            let x: Vec<f32> = (0..4800)
                .map(|i| (std::f32::consts::TAU * f * i as f32 / 48_000.0).sin())
                .collect();
            let y = fir.filter_block(&x);
            let tail = &y[2400..];
            (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt()
        };
        let in_band = tone(1500.0);
        assert!((tone(100.0) / in_band) < 0.03, "-30 dB at 100 Hz");
        assert!((tone(4000.0) / in_band) < 0.03, "-30 dB at 4 kHz");
        assert!(
            (0.9..1.1).contains(&(tone(500.0) / in_band)),
            "flat passband"
        );
    }

    #[test]
    #[should_panic(expected = "odd length")]
    fn design_hilbert_rejects_even_taps() {
        let _ = design_hilbert(128);
    }

    #[test]
    fn design_hilbert_is_antisymmetric_with_zeroed_center_and_even_taps() {
        let taps = 129;
        let h = design_hilbert(taps);
        assert_eq!(h.len(), taps);
        let m = (taps - 1) / 2;
        assert_eq!(h[m], 0.0, "center tap (k=0) must be exactly zero");
        for k in 1..=m {
            // Antisymmetric about the center: h[m-k] == -h[m+k].
            assert!(
                (h[m - k] + h[m + k]).abs() < 1e-6,
                "taps at +-{k} should be antisymmetric, got {} and {}",
                h[m - k],
                h[m + k]
            );
        }
        // Even-offset (k even, k!=0) taps must be exactly zero per the design formula.
        for k in (2..=m).step_by(2) {
            assert_eq!(h[m + k], 0.0, "even-lag tap {k} should be zero");
        }
    }

    #[test]
    fn hilbert_fir_produces_quadrature_with_expected_group_delay() {
        // A steady sine at frequency f, delayed by the filter's group delay,
        // should be 90 degrees out of phase with its Hilbert transform: i.e.
        // causally convolving x(n) = sin(wn) with the Hilbert FIR should produce
        // +-cos(w(n - group_delay)) in steady state (a quarter-cycle shift). The
        // absolute sign is a convention (irrelevant to the Schmidl-Cox |P|^2
        // metric downstream, which is invariant to a global sign/conjugate flip
        // of the analytic signal), so this only checks the magnitude/phase
        // relationship, not a specific sign.
        let taps = 129;
        let group_delay = (taps - 1) / 2;
        let h = design_hilbert(taps);
        let mut fir = StreamingFir::new(h);
        let fs = 48_000.0f32;
        let f = 1500.0f32;
        let n = 4800;
        let x: Vec<f32> = (0..n)
            .map(|i| (std::f32::consts::TAU * f * i as f32 / fs).sin())
            .collect();
        let mut y = Vec::new();
        fir.process(&x, &mut y);

        // Compare y[i] against +-cos(w*(i - group_delay)) over a steady-state tail.
        let mut err_pos = 0.0f32;
        let mut err_neg = 0.0f32;
        let mut count = 0;
        for (i, &yi) in y.iter().enumerate().take(n).skip(n / 2) {
            let expected = (std::f32::consts::TAU * f * (i as f32 - group_delay as f32) / fs).cos();
            err_pos += (yi - expected).powi(2);
            err_neg += (yi + expected).powi(2);
            count += 1;
        }
        let rmse = (err_pos.min(err_neg) / count as f32).sqrt();
        assert!(
            rmse < 0.05,
            "Hilbert output should track +-cos(w(n-delay)), rmse={rmse}"
        );
    }

    #[test]
    fn streaming_fir_matches_single_shot_across_chunk_boundaries() {
        // The streaming FIR must produce identical output whether fed all at once
        // or in arbitrary-sized chunks (carry-over state must seam chunks exactly).
        let h = design_hilbert(129);
        let n = 2000;
        let x: Vec<f32> = (0..n)
            .map(|i| (i as f32 * 0.05).sin() + 0.3 * (i as f32 * 0.011).cos())
            .collect();

        let mut single_shot = StreamingFir::new(h.clone());
        let mut expected = Vec::new();
        single_shot.process(&x, &mut expected);

        let mut streaming = StreamingFir::new(h);
        let mut got = Vec::new();
        for chunk in x.chunks(37) {
            streaming.process(chunk, &mut got);
        }
        assert_eq!(got.len(), expected.len());
        for (i, (&a, &b)) in got.iter().zip(expected.iter()).enumerate() {
            assert!(
                (a - b).abs() < 1e-4,
                "streaming vs single-shot mismatch at {i}: {a} vs {b}"
            );
        }
    }

    /// A deterministic two-tone-plus-ramp test signal.
    fn two_tone_ramp(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                (std::f32::consts::TAU * 700.0 * t).sin()
                    + 0.5 * (std::f32::consts::TAU * 5300.0 * t).sin()
                    + (i % 97) as f32 / 97.0
                    - 0.5
            })
            .collect()
    }

    fn four() -> NonZeroUsize {
        NonZeroUsize::new(4).expect("non-zero")
    }

    #[test]
    fn decimating_fir_keeps_every_factor_th_streaming_fir_output() {
        let h = design_bandpass(121, 48_000.0, 250.0, 2850.0);
        let x = two_tone_ramp(10_000);
        let mut full = Vec::new();
        StreamingFir::new(h.clone()).process(&x, &mut full);
        let mut dec = Vec::new();
        DecimatingFir::new(h, four()).process(&x, &mut dec);
        assert_eq!(dec.len(), 10_000_usize.div_ceil(4));
        for (k, &v) in dec.iter().enumerate() {
            assert!(
                (v - full[4 * k]).abs() < 1e-5,
                "output {k}: decimated {v} vs full {}",
                full[4 * k]
            );
        }
    }

    #[test]
    fn decimating_fir_output_does_not_depend_on_chunk_boundaries() {
        let h = design_bandpass(121, 48_000.0, 250.0, 2850.0);
        let x = two_tone_ramp(10_000);
        let mut whole = Vec::new();
        DecimatingFir::new(h.clone(), four()).process(&x, &mut whole);

        let mut chunked = Vec::new();
        let mut fir = DecimatingFir::new(h, four());
        let sizes = [1usize, 3, 7, 37, 512];
        let mut pos = 0;
        let mut i = 0;
        while pos < x.len() {
            let end = (pos + sizes[i % sizes.len()]).min(x.len());
            fir.process(&x[pos..end], &mut chunked);
            pos = end;
            i += 1;
        }
        assert_eq!(whole, chunked);
    }

    #[test]
    fn decimating_fir_with_factor_one_matches_streaming_fir() {
        let h = design_bandpass(121, 48_000.0, 250.0, 2850.0);
        let x = two_tone_ramp(3_000);
        let mut full = Vec::new();
        StreamingFir::new(h.clone()).process(&x, &mut full);
        let mut dec = Vec::new();
        DecimatingFir::new(h, NonZeroUsize::MIN).process(&x, &mut dec);
        assert_eq!(dec.len(), full.len());
        for (a, b) in dec.iter().zip(&full) {
            assert!((a - b).abs() < 1e-6, "{a} vs {b}");
        }
    }

    #[test]
    fn decimating_fir_with_a_huge_factor_does_not_panic() {
        let h = design_bandpass(121, 48_000.0, 250.0, 2850.0);
        for factor in [usize::MAX / 8, 1_229_782_938_247_303_442, usize::MAX] {
            let nz = NonZeroUsize::new(factor).expect("non-zero");
            let mut fir = DecimatingFir::new(h.clone(), nz);
            let mut out = Vec::new();
            fir.process(&[0.5; 20], &mut out);
            fir.process(&[0.5; 20], &mut out);
            assert_eq!(out, old_decimating(&h, factor, &[0.5; 40], 20));
        }
    }

    #[test]
    fn decimating_fir_with_no_taps_emits_nothing() {
        let mut fir = DecimatingFir::new(vec![], NonZeroUsize::new(4).expect("non-zero"));
        let mut out = Vec::new();
        fir.process(&[1.0; 100], &mut out);
        assert!(out.is_empty());
        assert_eq!(fir.group_delay(), 0);
        assert_eq!(fir.factor(), 4);
    }

    // ---- COP-284: frozen copies of the pre-COP-284 kernels (the oracle) ----

    /// `Fir::filter_block` as it was before COP-284, verbatim.
    fn old_filter_block(coeffs: &[f32], x: &[f32]) -> Vec<f32> {
        let l = coeffs.len();
        let mut y = vec![0.0f32; x.len()];
        for (i, out) in y.iter_mut().enumerate() {
            let mut acc = 0.0f32;
            for (j, &c) in coeffs.iter().enumerate() {
                if i + j >= l - 1 {
                    let k = i + j - (l - 1);
                    if k < x.len() {
                        acc += c * x[k];
                    }
                }
            }
            *out = acc;
        }
        y
    }

    /// `StreamingFir::process` as it was before COP-284, verbatim, fed the
    /// signal in `chunk`-sample pieces from a zero history.
    fn old_streaming(coeffs: &[f32], x: &[f32], chunk: usize) -> Vec<f32> {
        let taps = coeffs.len();
        let nonzero: Vec<(usize, f32)> = coeffs
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c != 0.0)
            .map(|(k, &c)| (k, c))
            .collect();
        let mut history = vec![0.0f32; taps.saturating_sub(1)];
        let mut out = Vec::new();
        for x in x.chunks(chunk) {
            let hist_len = history.len();
            let mut buf = Vec::with_capacity(hist_len + x.len());
            buf.extend_from_slice(&history);
            buf.extend_from_slice(x);
            for n in 0..x.len() {
                let window = &buf[n..n + taps];
                let mut acc = 0.0f32;
                for &(k, c) in &nonzero {
                    acc += c * window[taps - 1 - k];
                }
                out.push(acc);
            }
            if hist_len > 0 {
                let total = buf.len();
                history.copy_from_slice(&buf[total - hist_len..]);
            }
        }
        out
    }

    /// `DecimatingFir::process` as it was before COP-284, verbatim, fed the
    /// signal in `chunk`-sample pieces from a zero history.
    fn old_decimating(coeffs: &[f32], factor: usize, x: &[f32], chunk: usize) -> Vec<f32> {
        let taps = coeffs.len();
        let mut history = vec![0.0f32; taps.saturating_sub(1)];
        let mut consumed = 0u64;
        let mut out = Vec::new();
        for x in x.chunks(chunk) {
            let hist_len = history.len();
            let mut buf = Vec::with_capacity(hist_len + x.len());
            buf.extend_from_slice(&history);
            buf.extend_from_slice(x);
            let f = factor as u64;
            let mut n = ((f - consumed % f) % f) as usize;
            while n < x.len() {
                let window = &buf[n..n + taps];
                let mut acc = 0.0f32;
                for (k, &c) in coeffs.iter().enumerate() {
                    acc += c * window[taps - 1 - k];
                }
                out.push(acc);
                n += factor;
            }
            consumed = consumed.wrapping_add(x.len() as u64);
            if hist_len > 0 {
                let total = buf.len();
                history.copy_from_slice(&buf[total - hist_len..]);
            }
        }
        out
    }

    /// Deterministic uniform noise in [-1, 1) from a 64-bit LCG.
    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (s >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    fn tone(n: usize, hz: f32, scale: f32) -> Vec<f32> {
        (0..n)
            .map(|i| scale * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin())
            .collect()
    }

    fn hf_bandpass() -> Vec<f32> {
        design_bandpass(601, 48_000.0, 250.0, 2850.0)
    }

    /// One frame's worth of samples at level 4.
    const FRAME: usize = 37_800;

    /// `(name, taps, block)` for every case of the COP-284 accuracy corpus.
    fn corpus() -> Vec<(String, Vec<f32>, Vec<f32>)> {
        let bp = hf_bandpass();
        let mut cases: Vec<(String, Vec<f32>, Vec<f32>)> = vec![
            ("white noise".into(), bp.clone(), noise(FRAME, 1)),
            ("in-band tone".into(), bp.clone(), tone(FRAME, 1500.0, 1.0)),
            (
                "tone below band".into(),
                bp.clone(),
                tone(FRAME, 100.0, 1.0),
            ),
            (
                "tone above band".into(),
                bp.clone(),
                tone(FRAME, 4000.0, 1.0),
            ),
            ("dc".into(), bp.clone(), vec![0.7; FRAME]),
            (
                "nyquist".into(),
                bp.clone(),
                (0..FRAME)
                    .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
                    .collect(),
            ),
            ("impulse".into(), bp.clone(), {
                let mut x = vec![0.0; FRAME];
                x[FRAME / 2] = 1.0;
                x
            }),
            ("tone x1e-20".into(), bp.clone(), tone(FRAME, 1500.0, 1e-20)),
            ("tone x1e20".into(), bp.clone(), tone(FRAME, 1500.0, 1e20)),
            ("burst then silence".into(), bp.clone(), {
                let mut x = noise(FRAME, 2);
                x[FRAME / 4..].fill(0.0);
                x
            }),
            ("all zero".into(), bp.clone(), vec![0.0; FRAME]),
            ("empty".into(), bp.clone(), Vec::new()),
            (
                "63-tap filter".into(),
                design_bandpass(63, 48_000.0, 250.0, 2850.0),
                noise(FRAME, 3),
            ),
            ("no taps".into(), Vec::new(), noise(100, 4)),
            // Antisymmetric taps on the FFT path: proves the spectrum uses
            // the taps in `filter_block`'s (reversed) orientation.
            ("hilbert 129".into(), design_hilbert(129), noise(FRAME, 13)),
        ];
        for len in [
            1, 2, 599, 600, 601, 602, 1_000, 1_747, 1_748, 3_496, 3_497, 7_860, FRAME, 65_520,
        ] {
            cases.push((
                format!("noise len {len}"),
                bp.clone(),
                noise(len, len as u64),
            ));
        }
        for (name, bad) in [
            ("nan", f32::NAN),
            ("+inf", f32::INFINITY),
            ("-inf", f32::NEG_INFINITY),
        ] {
            let mut x = noise(FRAME, 5);
            x[5_000] = bad;
            cases.push((format!("block holding {name}"), bp.clone(), x));
        }
        for peak in [1e30f32, 1e-30] {
            let x = noise(FRAME, 6).iter().map(|v| v * peak).collect();
            cases.push((format!("peak {peak:e}"), bp.clone(), x));
        }
        cases
    }

    /// Same bits, counting any NaN as equal to any NaN.
    fn same_bits(a: f32, b: f32) -> bool {
        (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    #[test]
    fn filter_block_stays_within_1e5_of_the_old_kernel() {
        let mut worst_in = 0.0f64;
        let mut worst_out = 0.0f64;
        for (name, taps, x) in corpus() {
            let new = Fir::new(taps.clone()).filter_block(&x);
            let old = old_filter_block(&taps, &x);
            assert_eq!(new.len(), x.len(), "{name}: length");
            if taps.is_empty() {
                assert!(new.iter().all(|&v| v.to_bits() == 0), "{name}: no taps");
                continue;
            }
            let (x_peak, old_peak) = (f64::from(peak(&x)), f64::from(peak(&old)));
            if x_peak == 0.0 {
                assert!(new.iter().all(|&v| v == 0.0), "{name}: zero in, zero out");
                continue;
            }
            for (i, (&a, &b)) in new.iter().zip(&old).enumerate() {
                if !a.is_finite() || !b.is_finite() {
                    assert!(same_bits(a, b), "{name}: sample {i} new {a} old {b}");
                    continue;
                }
                let diff = (f64::from(a) - f64::from(b)).abs();
                let r_in = diff / x_peak;
                assert!(
                    r_in <= 1e-5,
                    "{name}: sample {i} off by {r_in:e} of input peak"
                );
                worst_in = worst_in.max(r_in);
                if old_peak > 0.0 && old_peak.is_finite() {
                    let r_out = diff / old_peak;
                    assert!(
                        r_out <= 1e-5,
                        "{name}: sample {i} off by {r_out:e} of output peak"
                    );
                    worst_out = worst_out.max(r_out);
                }
            }
        }
        println!(
            "worst |new - old|: {worst_in:.3e} of the input peak, {worst_out:.3e} of the output peak"
        );
    }

    #[test]
    fn filter_block_exact_path_is_bit_identical_to_the_old_kernel() {
        let bp = hf_bandpass();
        let mut cases: Vec<(String, Vec<f32>, Vec<f32>)> = Vec::new();
        for len in [0, 1, 2, 599, 600, 601, 602, 1_000] {
            cases.push((format!("len {len}"), bp.clone(), noise(len, 7 + len as u64)));
        }
        cases.push((
            "63 taps".into(),
            design_bandpass(63, 48_000.0, 250.0, 2850.0),
            noise(FRAME, 8),
        ));
        cases.push(("no taps".into(), Vec::new(), noise(100, 9)));
        for (name, bad) in [
            ("nan", f32::NAN),
            ("+inf", f32::INFINITY),
            ("-inf", f32::NEG_INFINITY),
        ] {
            let mut x = noise(FRAME, 10);
            x[5_000] = bad;
            cases.push((name.into(), bp.clone(), x));
        }
        for p in [1e30f32, 1e-30] {
            let x = noise(FRAME, 11).iter().map(|v| v * p).collect();
            cases.push((format!("peak {p:e}"), bp.clone(), x));
        }
        for (name, taps, x) in cases {
            let new = Fir::new(taps.clone()).filter_block(&x);
            let old = old_filter_block(&taps, &x);
            assert_eq!(new.len(), old.len(), "{name}: length");
            for (i, (&a, &b)) in new.iter().zip(&old).enumerate() {
                assert!(same_bits(a, b), "{name}: sample {i} new {a} old {b}");
            }
        }
    }

    /// Taps whose size would push FFT intermediates out of f32's normal
    /// range take the exact path, whatever the block. The first case is the
    /// PR #343 review's: the taps' spectrum overflowed at its DC bin, so
    /// every output came out non-finite though the direct sum is finite.
    #[test]
    fn filter_block_with_out_of_range_taps_takes_the_exact_path() {
        let scaled = |s: f32| hf_bandpass().iter().map(|c| c * s).collect::<Vec<_>>();
        let mut nan_tap = hf_bandpass();
        nan_tap[300] = f32::NAN;
        let mut inf_tap = hf_bandpass();
        inf_tap[300] = f32::INFINITY;
        let cases: Vec<(&str, Vec<f32>, Vec<f32>)> = vec![
            ("64 taps of 1e37", vec![1e37; 64], vec![1e-3; 256]),
            ("nan tap", nan_tap, noise(FRAME, 14)),
            ("+inf tap", inf_tap, noise(FRAME, 15)),
            ("taps x1e-30", scaled(1e-30), noise(FRAME, 16)),
            ("taps x1e30", scaled(1e30), noise(FRAME, 17)),
            (
                "peak times taps above range",
                scaled(1e15),
                noise(FRAME, 18).iter().map(|v| v * 1e15).collect(),
            ),
        ];
        for (name, taps, x) in cases {
            let new = Fir::new(taps.clone()).filter_block(&x);
            assert_bits_eq(name, &new, &old_filter_block(&taps, &x));
        }
        // Control: the HF band-pass keeps its FFT path on an ordinary block.
        let fir = Fir::new(hf_bandpass());
        let fast = fir.fast.as_ref().expect("the HF band-pass plans the FFT");
        assert!(fits_fft_range(&noise(FRAME, 19), fast.gain));
    }

    /// The AC4 filter grid: Hilbert 129, band-pass 121, band-pass 601.
    fn streaming_filters() -> Vec<(&'static str, Vec<f32>)> {
        vec![
            ("hilbert 129", design_hilbert(129)),
            (
                "bandpass 121",
                design_bandpass(121, 48_000.0, 250.0, 2850.0),
            ),
            ("bandpass 601", hf_bandpass()),
        ]
    }

    /// Chunk sizes of the AC4 grid; `usize::MAX` stands for the whole signal.
    const CHUNKS: [usize; 10] = [1, 3, 7, 15, 16, 17, 37, 512, 960, usize::MAX];

    fn streaming_signal() -> Vec<f32> {
        noise(2_500, 12)
            .iter()
            .zip(two_tone_ramp(2_500))
            .map(|(a, b)| a + b)
            .collect()
    }

    fn assert_bits_eq(name: &str, new: &[f32], old: &[f32]) {
        assert_eq!(new.len(), old.len(), "{name}: length");
        for (i, (&a, &b)) in new.iter().zip(old).enumerate() {
            assert!(same_bits(a, b), "{name}: output {i} new {a} old {b}");
        }
    }

    #[test]
    fn streaming_fir_is_bit_identical_to_the_old_kernel() {
        let x = streaming_signal();
        for (fname, taps) in streaming_filters() {
            for chunk in CHUNKS {
                let mut fir = StreamingFir::new(taps.clone());
                let mut new = Vec::new();
                for piece in x.chunks(chunk) {
                    fir.process(piece, &mut new);
                }
                let old = old_streaming(&taps, &x, chunk);
                assert_bits_eq(&format!("{fname}, chunk {chunk}"), &new, &old);
            }
        }
    }

    #[test]
    fn decimating_fir_is_bit_identical_to_the_old_kernel() {
        let x = streaming_signal();
        for (fname, taps) in streaming_filters() {
            for factor in [1usize, 2, 3, 4, 7] {
                let nz = NonZeroUsize::new(factor).expect("non-zero");
                for chunk in CHUNKS {
                    let mut fir = DecimatingFir::new(taps.clone(), nz);
                    let mut new = Vec::new();
                    for piece in x.chunks(chunk) {
                        fir.process(piece, &mut new);
                    }
                    let old = old_decimating(&taps, factor, &x, chunk);
                    assert_bits_eq(
                        &format!("{fname}, factor {factor}, chunk {chunk}"),
                        &new,
                        &old,
                    );
                }
            }
        }
    }

    // ---- COP-347: filters reuse their scratch across calls ----

    /// Chunk sizes that grow and shrink, so one filter's reused scratch serves
    /// a shorter call after a longer one and a longer call after a shorter one.
    const RESIZING_CHUNKS: [usize; 8] = [960, 1, 512, 17, 2_048, 3, 100, 4_096];

    fn resizing_signal() -> Vec<f32> {
        noise(12_000, 347)
            .iter()
            .zip(two_tone_ramp(12_000))
            .map(|(a, b)| a + b)
            .collect()
    }

    fn for_each_resizing_chunk(x: &[f32], mut f: impl FnMut(&[f32])) {
        let mut pos = 0;
        for &size in RESIZING_CHUNKS.iter().cycle() {
            if pos >= x.len() {
                break;
            }
            let end = (pos + size).min(x.len());
            f(&x[pos..end]);
            pos = end;
        }
    }

    #[test]
    fn streaming_fir_reusing_its_scratch_is_bit_identical_to_the_old_kernel() {
        let x = resizing_signal();
        for (fname, taps) in streaming_filters() {
            let mut fir = StreamingFir::new(taps.clone());
            let mut new = Vec::new();
            for_each_resizing_chunk(&x, |piece| {
                fir.process(piece, &mut new);
                assert!(fir.scratch.is_empty(), "{fname}: scratch kept samples");
            });
            let old = old_streaming(&taps, &x, x.len());
            assert_bits_eq(fname, &new, &old);
        }
    }

    #[test]
    fn decimating_fir_reusing_its_scratch_is_bit_identical_to_the_old_kernel() {
        let x = resizing_signal();
        for (fname, taps) in streaming_filters() {
            for factor in [1usize, 2, 3, 4, 7] {
                let nz = NonZeroUsize::new(factor).expect("non-zero");
                let mut fir = DecimatingFir::new(taps.clone(), nz);
                let mut new = Vec::new();
                for_each_resizing_chunk(&x, |piece| {
                    fir.process(piece, &mut new);
                    assert!(
                        fir.scratch.is_empty() && fir.poly_scratch.is_empty(),
                        "{fname}, factor {factor}: scratch kept samples"
                    );
                });
                let old = old_decimating(&taps, factor, &x, x.len());
                assert_bits_eq(&format!("{fname}, factor {factor}"), &new, &old);
            }
        }
    }
}
