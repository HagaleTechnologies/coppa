//! OFDM synchronization: preamble generation and CFO estimation.
//!
//! The live timing-detection path (Schmidl-Cox autocorrelation + confirm +
//! first-path refinement) now lives in [`super::sync_detector::SyncDetector`],
//! which replaced this module's old batch/O(N) `SchmidlCox`, `LtsCorrelator`,
//! `detect_coppa_version`, `coppa_version_correlation`, and `detect_coppa_sync`
//! (all deleted; their behaviors are covered by `SyncDetector`'s own tests).
//! This module retains the pieces that stay: preamble generation (used both to
//! transmit and as `SyncDetector`'s cached confirmation reference) and CFO
//! estimation/removal (still applied post-sync in `coppa_modem.rs`; two-stage
//! CFO estimation folding into `SyncDetector` itself is Task 6).
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use coppa_dsp::fft::FftProcessor;
use num_complex::Complex32;

use super::CoppaProfile;

// ---------------------------------------------------------------------------
// Coppa version-keyed preamble sync
// ---------------------------------------------------------------------------

/// Generate a deterministic BPSK PN sequence for a given protocol version.
///
/// Uses a 7-bit LFSR with polynomial x^7 + x + 1 (taps at bits 6 and 0),
/// seeded with the version number (offset by 1 to avoid the all-zero state).
/// Returns `fft_size / 2` values, each +1.0 or -1.0.
pub fn coppa_pn_sequence(version: u8) -> Vec<f32> {
    let length = 480; // half of FFT size 960
    let mut state: u8 = version.wrapping_add(1); // avoid seed 0
    if state == 0 {
        state = 1;
    }
    // Keep only lower 7 bits
    state &= 0x7F;
    if state == 0 {
        state = 1;
    }

    let mut seq = Vec::with_capacity(length);
    for _ in 0..length {
        // Output bit is LSB
        let bit = state & 1;
        seq.push(if bit == 1 { 1.0f32 } else { -1.0f32 });
        // Feedback: new bit = bit6 XOR bit0
        let feedback = ((state >> 6) ^ (state & 1)) & 1;
        state = ((state >> 1) | (feedback << 6)) & 0x7F;
        if state == 0 {
            state = 1;
        }
    }
    seq
}

/// Even FFT bins inside the profile's active band — the preamble comb.
/// Even-only placement makes the symbol body periodic with N/2, which both
/// preserves the two-identical-halves Schmidl-Cox structure and enables the
/// lag-N/2 coarse CFO utility. Acquisition instead searches fine-stage hypotheses
/// through ±171 Hz on standard HF, without changing this transmitted comb.
pub fn preamble_comb_bins(profile: &CoppaProfile) -> Vec<usize> {
    let first = profile.first_active_bin();
    let last = profile.carrier_offset + profile.total_active_carriers();
    (first..=last).filter(|b| b % 2 == 0).collect()
}

/// Newman phases for K tones: phi_k = pi*(k-1)^2/K — near-minimal PAPR (~3 dB)
/// for an equal-amplitude comb. `rotation` cyclically shifts the phase sequence
/// to key the preamble by protocol version without changing its envelope class.
fn newman_phases(k_tones: usize, rotation: usize) -> Vec<f32> {
    (0..k_tones)
        .map(|k| {
            let kk = (k + rotation) % k_tones;
            std::f32::consts::PI * (kk * kk) as f32 / k_tones as f32
        })
        .collect()
}

/// Generate a 2-symbol Schmidl-Cox preamble for a given Coppa profile and version.
///
/// Places a Newman-phase comb (near-minimal PAPR, ~3 dB) on the profile's in-band
/// even FFT bins ([`preamble_comb_bins`]), Hermitian-mirrored so the IFFT output is
/// real-valued. `version` cyclically rotates the Newman phase assignment, keying the
/// preamble per protocol version while preserving its low-PAPR envelope class.
/// Returns 2 identical unit-RMS symbols, each with its cyclic prefix prepended; the
/// two-identical-halves Schmidl-Cox structure and per-symbol period N/2 are both
/// preserved (see `docs/adr/003-phase1-waveform-break.md`, decision 2).
pub fn generate_coppa_preamble(profile: &CoppaProfile, version: u8) -> Vec<f32> {
    let n = profile.fft_size;
    let cp = profile.cp_samples;
    let fft = FftProcessor::new(n);
    let bins = preamble_comb_bins(profile);
    let phases = newman_phases(bins.len(), version as usize);

    let mut freq = vec![Complex32::new(0.0, 0.0); n];
    for (&bin, &ph) in bins.iter().zip(phases.iter()) {
        let v = Complex32::new(ph.cos(), ph.sin());
        freq[bin] = v;
        freq[n - bin] = v.conj();
    }
    let time = fft.inverse(&freq);

    let mut symbol = Vec::with_capacity(cp + n);
    symbol.extend(time[n - cp..].iter().map(|s| s.re));
    symbol.extend(time.iter().map(|s| s.re));

    // Unit-RMS normalize: section power leveling happens in the modem's TX power
    // plan, which needs a known reference.
    let rms = (symbol.iter().map(|x| x * x).sum::<f32>() / symbol.len() as f32).sqrt();
    if rms > 1e-12 {
        for s in &mut symbol {
            *s /= rms;
        }
    }

    let mut out = Vec::with_capacity(2 * symbol.len());
    out.extend_from_slice(&symbol);
    out.extend_from_slice(&symbol);
    out
}

/// Every profile input [`generate_coppa_preamble`] reads, plus the version:
/// `(fft_size, cp_samples, carrier_offset, total_active_carriers(), version)`.
/// The comb bins ([`preamble_comb_bins`]) depend only on `carrier_offset` and
/// `total_active_carriers()`; nothing else in the profile reaches the preamble.
type PreambleKey = (usize, usize, usize, usize, u8);

/// How many distinct preambles [`shared_preamble`] keeps. A process uses one
/// or two profiles at a time, so this is ample; past it the oldest is dropped.
const PREAMBLE_CACHE_CAP: usize = 8;

/// [`shared_preamble`]'s entries, oldest first.
type PreambleCache = Vec<(PreambleKey, Arc<[f32]>)>;

/// The preamble [`generate_coppa_preamble`] returns for `profile` and
/// `version`, built on first use and shared afterwards, so detectors and
/// modems for the same profile hold one copy instead of regenerating it.
/// An entry is immutable once built, so a poisoned lock (a panic in another
/// thread while it held the list) leaves nothing half-written and is
/// recovered.
pub(crate) fn shared_preamble(profile: &CoppaProfile, version: u8) -> Arc<[f32]> {
    static PREAMBLES: OnceLock<Mutex<PreambleCache>> = OnceLock::new();
    cached_preamble(
        PREAMBLES.get_or_init(|| Mutex::new(Vec::new())),
        profile,
        version,
    )
}

/// [`shared_preamble`]'s lookup against a given cache, so a test can use a
/// cache no other thread touches.
fn cached_preamble(
    cache: &Mutex<PreambleCache>,
    profile: &CoppaProfile,
    version: u8,
) -> Arc<[f32]> {
    let key: PreambleKey = (
        profile.fft_size,
        profile.cp_samples,
        profile.carrier_offset,
        profile.total_active_carriers(),
        version,
    );
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, preamble)) = cache.iter().find(|(k, _)| *k == key) {
        return Arc::clone(preamble);
    }
    let preamble: Arc<[f32]> = generate_coppa_preamble(profile, version).into();
    if cache.len() >= PREAMBLE_CACHE_CAP {
        cache.remove(0);
    }
    cache.push((key, Arc::clone(&preamble)));
    preamble
}

// ---------------------------------------------------------------------------
// Carrier frequency offset (CFO) estimation + correction
// ---------------------------------------------------------------------------

/// Analytic (complex) signal via FFT-Hilbert. Mirrors the watterson/frequency_shift routine:
/// keep DC, double positive-frequency bins, zero the negative ones, then inverse FFT.
///
/// `pub(crate)`: also used by `sync_detector` to derotate its real-valued confirmation
/// window by the two-stage CFO estimate before the confirm/first-path xcorr steps.
pub(crate) fn analytic_signal(x: &[f32]) -> Vec<Complex32> {
    let n = x.len();
    if n == 0 {
        return Vec::new();
    }
    let fft = FftProcessor::new(n);
    analytic_signal_with(&fft, x)
}

/// Same FFT-Hilbert analytic signal as [`analytic_signal`], reusing a caller
///held transform of exactly `x.len()` points (COP-285: `SyncDetector` passes
/// its lazily-planned confirmation transform so a full-length confirm window
/// plans no FFT of its own). Panics if the sizes disagree.
pub(crate) fn analytic_signal_with(fft: &FftProcessor, x: &[f32]) -> Vec<Complex32> {
    let n = x.len();
    assert_eq!(
        fft.size(),
        n,
        "analytic_signal_with: transform size mismatch"
    );
    let xc: Vec<Complex32> = x.iter().map(|&v| Complex32::new(v, 0.0)).collect();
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
    fft.inverse(&xf)
}

/// [`analytic_signal_with`] without allocating (COP-301), in place: `buf`
/// holds the real input in its real parts on entry (imaginary parts ignored)
/// and the analytic signal on return. `spectrum` is working space of the
/// same length and `scratch` at least `fft.scratch_len()` long. Uses
/// `forward_into`/`inverse_into`, which are bit-identical to
/// `forward`/`inverse`, so the result equals [`analytic_signal_with`]'s bit
/// for bit. Panics if a length disagrees with `fft.size()`.
pub(crate) fn analytic_signal_into(
    fft: &FftProcessor,
    buf: &mut [Complex32],
    spectrum: &mut [Complex32],
    scratch: &mut [Complex32],
) {
    let n = buf.len();
    assert_eq!(
        fft.size(),
        n,
        "analytic_signal_into: transform size mismatch"
    );
    for z in buf.iter_mut() {
        z.im = 0.0;
    }
    fft.forward_into(buf, spectrum, scratch);
    let half = n / 2;
    for s in spectrum.iter_mut().take(n).skip(half + 1) {
        *s = Complex32::new(0.0, 0.0);
    }
    for s in spectrum.iter_mut().take(half).skip(1) {
        *s *= 2.0;
    }
    if n % 2 == 1 && half >= 1 {
        spectrum[half] *= 2.0;
    }
    fft.inverse_into(spectrum, buf, scratch);
}

/// The FFT-Hilbert analytic signal of a real window of even length `N`
/// from two `N/2`-point complex transforms instead of two `N`-point ones
/// (COP-301 Phase 5, textbook real-FFT packing). It keeps the same spectrum
/// mask as [`analytic_signal_with`]: DC and Nyquist kept, positive bins
/// doubled, negative bins zeroed. Its imaginary part is therefore the
/// real-valued Hilbert transform, with spectrum `-i sgn(k) X[k]`, and its
/// real part is the input itself.
///
/// The packed transform of `y[m] = x[2m] + i x[2m+1]` gives `X`, and the
/// Hilbert transform comes back through one packed inverse whose output is
/// `h[2m] + i h[2m+1]`. The real part of the result is the input exactly.
/// The imaginary part agrees with [`analytic_signal`]'s to `f32` rounding,
/// not bit for bit. Only the FFT confirmation's fast path uses it; the
/// reference oracle keeps [`analytic_signal`].
#[derive(Debug)]
pub(crate) struct RealAnalytic {
    /// The `N/2`-point transform.
    half: FftProcessor,
    /// `W^k = e^{-i 2 pi k / N}` for `k < N/2`, rounded from `f64`.
    twiddles: Vec<Complex32>,
}

impl RealAnalytic {
    /// The plan for windows of `n` samples, or `None` when `n` is odd or
    /// below 2 (callers then use [`analytic_signal_into`]).
    pub(crate) fn new(n: usize) -> Option<Self> {
        use std::f64::consts::TAU;
        if n < 2 || n % 2 != 0 {
            return None;
        }
        let m = n / 2;
        let twiddles = (0..m)
            .map(|k| {
                let ph = -TAU * k as f64 / n as f64;
                Complex32::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect();
        Some(Self {
            half: FftProcessor::new(m),
            twiddles,
        })
    }

    /// The window length `N` this plan serves.
    #[cfg(test)]
    pub(crate) fn size(&self) -> usize {
        2 * self.half.size()
    }

    /// rustfft scratch, in `Complex32` elements, that [`Self::analytic_into`] needs.
    pub(crate) fn scratch_len(&self) -> usize {
        self.half.scratch_len()
    }

    /// In place, like [`analytic_signal_into`]: `buf` holds the real input
    /// in its real parts on entry (imaginary parts ignored). On return the
    /// real parts are unchanged and the imaginary parts hold the Hilbert
    /// transform. `work` must be at least `N` long and `scratch` at least
    /// [`Self::scratch_len`]. Panics if `buf.len()` is not `N`.
    pub(crate) fn analytic_into(
        &self,
        buf: &mut [Complex32],
        work: &mut [Complex32],
        scratch: &mut [Complex32],
    ) {
        let m = self.half.size();
        assert_eq!(buf.len(), 2 * m, "RealAnalytic: window length mismatch");
        let (packed, spec) = work[..2 * m].split_at_mut(m);
        for (p, pair) in packed.iter_mut().zip(buf.chunks_exact(2)) {
            *p = Complex32::new(pair[0].re, pair[1].re);
        }
        self.half.forward_into(packed, spec, scratch);
        // With `a = Y[k]` and `b = conj(Y[M-k])`, the even and odd sample
        // spectra are `(a + b)/2` and `-i (a - b)/2`. The Hilbert spectrum
        // `G[k] = -i X[k]` (`0 < k < M`) folds into the packed inverse's
        // input `G[k] + conj(G[M-k]) + i w^k (G[k] - conj(G[M-k]))`, with
        // `w = conj(W)`. That simplifies to `(a + b) conj(W^k) - W^k (a - b)`.
        // The extra 1/2 is the inverse's `1/M` against the `1/N` the
        // full-length inverse would apply. `G` has no DC or Nyquist term,
        // so bin 0 is zero.
        packed[0] = Complex32::new(0.0, 0.0);
        for k in 1..m {
            let a = spec[k];
            let b = spec[m - k].conj();
            let w = self.twiddles[k];
            packed[k] = ((a + b) * w.conj() - w * (a - b)) * 0.5;
        }
        self.half.inverse_into(packed, spec, scratch);
        for (pair, h) in buf.chunks_exact_mut(2).zip(spec.iter()) {
            pair[0].im = h.re;
            pair[1].im = h.im;
        }
    }
}

/// Single-lag Moose CFO estimate: `arg(Sum_m z*[start+m]*z[start+m+lag]) * fs / (2*pi*lag)`,
/// summed over `m in 0..len`. This is the one Moose correlation shared by both the
/// legacy single-lag `estimate_cfo_hz` (lag = symbol_len, unambiguous within
/// ±fs/(2*symbol_len)) and the two-stage `estimate_cfo_two_stage` below (lag = N/2 for a
/// wide-but-noisy coarse estimate, disambiguating a lag = symbol_len fine estimate).
/// Returns 0.0 if the window doesn't fit (rather than panicking) so callers can pass a
/// possibly-short trailing window without their own bounds bookkeeping.
fn moose_lag_estimate(
    analytic: &[Complex32],
    start: usize,
    lag: usize,
    len: usize,
    sample_rate: f32,
) -> f32 {
    use std::f32::consts::TAU;
    if lag == 0 || len == 0 || start + len + lag > analytic.len() {
        return 0.0;
    }
    let mut p = Complex32::new(0.0, 0.0);
    for m in 0..len {
        p += analytic[start + m].conj() * analytic[start + m + lag];
    }
    p.arg() * sample_rate / (TAU * lag as f32)
}

/// Estimate carrier frequency offset (Hz) from the Schmidl-Cox preamble (two identical
/// `symbol_len` blocks at `timing_offset`). Unambiguous within ±sample_rate/(2*symbol_len).
///
/// **Legacy, test-only (Task 9):** superseded in production by
/// `estimate_cfo_two_stage` below (wider unambiguous range via a coarse+fine
/// pair sharing the same `moose_lag_estimate` primitive this function also
/// uses). Confirmed via a full-repo grep to have zero production callers --
/// `#[cfg(test)]`-gated rather than deleted outright because it still
/// provides real, useful isolated coverage of the shared single-lag Moose
/// math (see `estimate_cfo_recovers_injected_offset` below), the same
/// treatment already applied to the Golay hard-decision reference decoder
/// (Phase 2).
#[cfg(test)]
pub fn estimate_cfo_hz(
    samples: &[f32],
    timing_offset: usize,
    symbol_len: usize,
    sample_rate: f32,
) -> f32 {
    let end = (timing_offset + 2 * symbol_len).min(samples.len());
    if symbol_len == 0 || end <= timing_offset + symbol_len {
        return 0.0;
    }
    let a = analytic_signal(&samples[timing_offset..end]);
    let len = symbol_len.min(a.len().saturating_sub(symbol_len));
    moose_lag_estimate(&a, 0, symbol_len, len, sample_rate)
}

/// Two-stage Moose CFO from the 2-symbol preamble at `coarse_start` (see the task/design
/// doc for the derivation): a coarse estimate at lag `fft_size/2` (unambiguous within
/// ±fs/(fft_size), e.g. ±50 Hz at fft_size=960/fs=48k) disambiguates a fine estimate at lag
/// `symbol_len = fft_size+cp` (unambiguous within ±fs/(2*symbol_len) ~ ±19 Hz at this
/// profile, but far more precise since it integrates over a much longer lag/window).
///
/// `analytic` must be an analytic-signal window covering at least
/// `coarse_start..coarse_start+2*symbol_len` (the full 2-symbol preamble); `coarse_start`
/// is the sample index, within `analytic`, of the very first preamble sample (i.e. the
/// start of its own cyclic prefix).
///
/// Math (locked, see task brief): `f_coarse` sums lag-`fft_size/2` products over
/// `m in cp..cp+(fft_size-fft_size/2)` (one half of the first preamble symbol's body,
/// correlated against the other half — the comb's even-bin placement makes the body
/// periodic with `fft_size/2`, which is exactly what a `fft_size/2`-sample lag measures).
/// `f_fine` sums lag-`symbol_len` products over the whole 2-symbol preamble
/// (`m in 0..symbol_len`) — the ordinary single-lag Moose estimate `estimate_cfo_hz` also
/// computes, just operating directly on an already-analytic window instead of re-deriving
/// one from real samples. `k = round((f_coarse-f_fine)/Delta)` picks the fine estimate's
/// wrap count using the coarse (wide-range, low-precision) estimate as a coarse compass;
/// `f_hat = f_fine + k*Delta` is the final, wide-range AND precise estimate.
/// Retained as a public utility with isolated test coverage. Acquisition uses
/// fine-stage hypotheses selected by confirm correlation instead.
pub fn estimate_cfo_two_stage(
    analytic: &[Complex32],
    coarse_start: usize,
    fft_size: usize,
    cp: usize,
    sample_rate: f32,
) -> f32 {
    let n_half = fft_size / 2;
    let symbol_len = fft_size + cp;
    let coarse_len = fft_size.saturating_sub(n_half);
    let body_start = coarse_start + cp;

    let f_coarse = moose_lag_estimate(analytic, body_start, n_half, coarse_len, sample_rate);
    let f_fine = estimate_cfo_fine(analytic, coarse_start, symbol_len, sample_rate);

    let delta = sample_rate / symbol_len as f32;
    if delta <= 0.0 {
        return f_fine;
    }
    let k = ((f_coarse - f_fine) / delta).round();
    f_fine + k * delta
}

/// Fine Moose estimate, wrapped into ±sample_rate/(2*symbol_len).
pub(crate) fn estimate_cfo_fine(
    analytic: &[Complex32],
    coarse_start: usize,
    symbol_len: usize,
    sample_rate: f32,
) -> f32 {
    moose_lag_estimate(analytic, coarse_start, symbol_len, symbol_len, sample_rate)
}

/// Remove a carrier frequency offset of `cfo_hz` from a real passband signal (de-rotate the
/// analytic signal by -cfo and take the real part).
pub fn remove_cfo(samples: &[f32], cfo_hz: f32, sample_rate: f32) -> Vec<f32> {
    use std::f32::consts::TAU;
    let a = analytic_signal(samples);
    a.iter()
        .enumerate()
        .map(|(i, &z)| {
            let ph = -TAU * cfo_hz * i as f32 / sample_rate;
            (z * Complex32::new(ph.cos(), ph.sin())).re
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// COP-301: the allocation-free analytic signal equals
    /// `analytic_signal` bit for bit (even lengths of the three confirm
    /// windows and one odd length).
    #[test]
    fn analytic_signal_into_matches_analytic_signal() {
        for n in [3120usize, 2496, 2160, 1001] {
            let x: Vec<f32> = (0..n)
                .map(|i| ((i as f32) * 0.173).sin() + 0.3 * ((i as f32) * 1.91).cos())
                .collect();
            let expected = analytic_signal(&x);
            let fft = FftProcessor::new(n);
            let mut buf: Vec<Complex32> = x.iter().map(|&v| Complex32::new(v, 7.0)).collect();
            let mut spectrum = vec![Complex32::new(0.0, 0.0); n];
            let mut scratch = vec![Complex32::new(0.0, 0.0); fft.scratch_len()];
            analytic_signal_into(&fft, &mut buf, &mut spectrum, &mut scratch);
            for (i, (a, b)) in buf.iter().zip(&expected).enumerate() {
                assert!(
                    a.re.to_bits() == b.re.to_bits() && a.im.to_bits() == b.im.to_bits(),
                    "length {n}, sample {i}: {a} != {b}"
                );
            }
        }
    }

    /// COP-301 Phase 5: the real-input analytic signal agrees with
    /// `analytic_signal` within 4e-6 per sample and part on unit-RMS windows
    /// of the three confirm window lengths (noise-like and tonal inputs),
    /// and its real part is the input exactly.
    #[test]
    fn real_input_analytic_matches_analytic_signal() {
        for n in [3120usize, 2496, 2160] {
            let mut state = 0x301u64 + n as u64;
            let noise: Vec<f32> = (0..n)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    ((state >> 40) as f32 / (1u64 << 24) as f32) - 0.5
                })
                .collect();
            let tones: Vec<f32> = (0..n)
                .map(|i| ((i as f32) * 0.173).sin() + 0.3 * ((i as f32) * 1.91).cos() + 0.05)
                .collect();
            for raw in [noise, tones] {
                let rms = (raw.iter().map(|v| v * v).sum::<f32>() / n as f32).sqrt();
                let x: Vec<f32> = raw.iter().map(|v| v / rms).collect();
                let expected = analytic_signal(&x);
                let plan = RealAnalytic::new(n).expect("even length");
                assert_eq!(plan.size(), n);
                let mut buf: Vec<Complex32> = x.iter().map(|&v| Complex32::new(v, 7.0)).collect();
                let mut work = vec![Complex32::new(0.0, 0.0); n];
                let mut scratch = vec![Complex32::new(0.0, 0.0); plan.scratch_len()];
                plan.analytic_into(&mut buf, &mut work, &mut scratch);
                for (i, ((a, b), &v)) in buf.iter().zip(&expected).zip(&x).enumerate() {
                    assert_eq!(a.re.to_bits(), v.to_bits(), "length {n}, sample {i}");
                    // Per component: the reference's own real part carries
                    // `N`-point rounding (this one is exact). Both sides'
                    // `f32` transform rounding scales with the window's RMS
                    // and depends on rustfft's CPU kernels (measured on
                    // x86-64: up to 9.5e-7), so the bound leaves 4x margin
                    // for other CI targets. A packing error would be O(1).
                    let tol = 4e-6;
                    assert!(
                        (a.re - b.re).abs() <= tol && (a.im - b.im).abs() <= tol,
                        "length {n}, sample {i}: {a} vs {b}"
                    );
                }
            }
        }
        assert!(RealAnalytic::new(1001).is_none());
    }

    #[test]
    fn estimate_cfo_recovers_injected_offset() {
        use crate::ofdm::coppa_modem::CoppaModem;
        use crate::ofdm::frame::{CoppaFrameType, CoppaHeader};
        let profile = CoppaProfile::hf_standard();
        let symbol_len = profile.fft_size + profile.cp_samples;
        let modem = CoppaModem::new(profile.clone(), 1);
        // Build a real frame (preamble starts at sample 0).
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level: 2,
            seq_num: 0,
            payload_len: 4,
            codewords: 1,
        };
        let symbols = vec![num_complex::Complex32::new(1.0, 0.0); 200];
        let frame = modem.modulate_mapped(&header, &symbols, 6.0);
        // Inject +5 Hz by removing -5 Hz.
        let injected = remove_cfo(&frame, -5.0, profile.sample_rate as f32);
        let est = estimate_cfo_hz(&injected, 0, symbol_len, profile.sample_rate as f32);
        assert!((est - 5.0).abs() < 1.0, "estimate {est} should be ~+5 Hz");
        // And removing it returns ~0 estimate.
        let corrected = remove_cfo(&injected, est, profile.sample_rate as f32);
        let est2 = estimate_cfo_hz(&corrected, 0, symbol_len, profile.sample_rate as f32);
        assert!(est2.abs() < 1.0, "residual {est2} should be ~0");
    }

    #[test]
    fn two_stage_cfo_recovers_large_offsets() {
        // +-47 Hz is beyond the old +-19 Hz single-lag-1260 wrap; must recover to <1 Hz
        // error using the coarse (lag 480) estimate to disambiguate the fine one.
        use crate::ofdm::coppa_modem::CoppaModem;
        use crate::ofdm::frame::{CoppaFrameType, CoppaHeader};
        let profile = CoppaProfile::hf_standard();
        let modem = CoppaModem::new(profile.clone(), 1);
        let header = CoppaHeader {
            version: 1,
            phy_mode: 0,
            frame_type: CoppaFrameType::Data,
            bandwidth: 1,
            fec_type: 0,
            speed_level: 2,
            seq_num: 0,
            payload_len: 4,
            codewords: 1,
        };
        let symbols = vec![Complex32::new(1.0, 0.0); 200];
        let frame = modem.modulate_mapped(&header, &symbols, 6.0);

        for inj in [-47.0f32, -25.0, 13.0, 31.0, 47.0] {
            // Inject `inj` Hz by removing `-inj` Hz (frame's preamble starts at sample 0).
            let shifted = remove_cfo(&frame, -inj, profile.sample_rate as f32);
            let analytic = analytic_signal(&shifted);
            let est = estimate_cfo_two_stage(
                &analytic,
                0,
                profile.fft_size,
                profile.cp_samples,
                profile.sample_rate as f32,
            );
            assert!(
                (est - inj).abs() < 1.0,
                "injected {inj} Hz: estimate {est} should be within 1 Hz"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Coppa version-keyed preamble tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_coppa_pn_sequences_are_different_per_version() {
        let pn1 = coppa_pn_sequence(1);
        let pn2 = coppa_pn_sequence(2);
        assert_eq!(pn1.len(), 480);
        assert_eq!(pn2.len(), 480);
        assert_ne!(pn1, pn2, "PN sequences for different versions must differ");
    }

    #[test]
    fn test_coppa_pn_sequences_are_bpsk() {
        for version in 1..=4u8 {
            let pn = coppa_pn_sequence(version);
            assert_eq!(pn.len(), 480);
            for (i, &val) in pn.iter().enumerate() {
                assert!(
                    val == 1.0 || val == -1.0,
                    "Version {} index {}: expected +1.0 or -1.0, got {}",
                    version,
                    i,
                    val
                );
            }
        }
    }

    // `test_coppa_version_detect_v1`/`test_coppa_version_detect_v1_not_v2` (which
    // exercised the legacy `detect_coppa_version`/`coppa_version_correlation`
    // full-search correlator, deleted in Task 5's `SyncDetector` migration) are
    // gone along with those functions. The meaningful decorrelation guarantee
    // (compared at the true aligned samples, not a spurious best-lag search) is
    // covered by `preamble_versions_are_distinguishable` below; version-keyed
    // detection itself is covered by `SyncDetector`'s own tests in
    // `sync_detector.rs`.

    // -----------------------------------------------------------------------
    // Newman-phase in-band preamble tests (Phase 1 Task 2; see
    // `docs/adr/003-phase1-waveform-break.md`, decision 2)
    // -----------------------------------------------------------------------

    #[test]
    fn preamble_is_in_band_and_low_papr() {
        let p = CoppaProfile::hf_standard();
        let pre = generate_coppa_preamble(&p, 1);
        // (a) Spectral confinement: FFT one symbol body; all energy on even bins 8..=54.
        let n = p.fft_size;
        let cp = p.cp_samples;
        let body: Vec<num_complex::Complex32> = pre[cp..cp + n]
            .iter()
            .map(|&x| num_complex::Complex32::new(x, 0.0))
            .collect();
        let fft = coppa_dsp::fft::FftProcessor::new(n);
        let spec = fft.forward(&body);
        let total: f32 = spec[1..n / 2].iter().map(|c| c.norm_sqr()).sum();
        let in_band: f32 = (8..=54).step_by(2).map(|b| spec[b].norm_sqr()).sum();
        assert!(
            in_band / total > 0.999,
            "preamble energy must sit on the in-band even comb"
        );
        // (b) PAPR: Newman phasing keeps the comb's PAPR far below the ~11 dB PN-BPSK
        // comb it replaces (and the ~19.8 dB all-ones probe symbol it also replaces).
        // NOTE ON THRESHOLD: the plan's design-decision doc (Task 2 rationale) cites the
        // Newman ~3 dB figure, which is the *asymptotic* result for large tone counts;
        // it does not hold tightly at this profile's K=24 in-band tones. Independently
        // verified (both this crate's FFT and a from-scratch reference DFT in Python)
        // that version 1's rotation measures ~4.93 dB, and versions 1-4 range ~4.9-5.8
        // dB. 6.0 dB keeps meaningful margin above that measured range while still
        // asserting the real, large win over the schemes being replaced.
        let rms = (pre.iter().map(|x| x * x).sum::<f32>() / pre.len() as f32).sqrt();
        let peak = pre.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        let papr_db = 20.0 * (peak / rms).log10();
        assert!(
            papr_db < 6.0,
            "Newman preamble PAPR should be far below the ~11 dB PN-BPSK comb it \
             replaces, got {papr_db}"
        );
        // (c) Two identical halves at symbol_len lag (Schmidl-Cox structure preserved).
        let sym = n + cp;
        for i in 0..sym {
            assert!((pre[i] - pre[i + sym]).abs() < 1e-6);
        }
    }

    fn all_profiles() -> [CoppaProfile; 7] {
        [
            CoppaProfile::hf_standard(),
            CoppaProfile::hf_robust(),
            CoppaProfile::hf_narrow(),
            CoppaProfile::hf_wide(),
            CoppaProfile::hf_standard_short_cp(),
            CoppaProfile::vhf_narrow(),
            CoppaProfile::vhf_wide(),
        ]
    }

    /// AC11: the cached preamble is the generated one, bit for bit, for every
    /// public `CoppaProfile` constructor and versions 0 to 15, and a repeat
    /// call with the same arguments hands back the same allocation while the
    /// entry is resident. The identity check uses a cache of its own: on the
    /// process-wide cache another test thread could evict the entry between
    /// the two lookups and hand back an equal preamble in a new allocation.
    #[test]
    fn shared_preamble_matches_generate_and_is_shared() {
        let cache: Mutex<PreambleCache> = Mutex::new(Vec::new());
        for p in &all_profiles() {
            for v in 0..=15u8 {
                let first = cached_preamble(&cache, p, v);
                let second = cached_preamble(&cache, p, v);
                assert!(
                    Arc::ptr_eq(&first, &second),
                    "{p:?} v{v}: two calls must share one allocation"
                );
                let generated = generate_coppa_preamble(p, v);
                let fresh: Vec<u32> = generated.iter().map(|x| x.to_bits()).collect();
                for got in [first, shared_preamble(p, v)] {
                    let cached: Vec<u32> = got.iter().map(|x| x.to_bits()).collect();
                    assert_eq!(cached, fresh, "{p:?} v{v}: cached preamble differs");
                }
            }
        }
    }

    /// The interleaving the identity check above avoids: once
    /// `PREAMBLE_CACHE_CAP` other keys arrive between two lookups, the
    /// oldest entry is gone and the second lookup builds a new allocation
    /// with the same samples.
    #[test]
    fn cached_preamble_evicts_oldest_past_cap() {
        let cache: Mutex<PreambleCache> = Mutex::new(Vec::new());
        let p = CoppaProfile::hf_standard();
        let first = cached_preamble(&cache, &p, 0);
        for v in 1..=PREAMBLE_CACHE_CAP as u8 {
            cached_preamble(&cache, &p, v);
        }
        assert_eq!(cache.lock().unwrap().len(), PREAMBLE_CACHE_CAP);
        let again = cached_preamble(&cache, &p, 0);
        assert!(
            !Arc::ptr_eq(&first, &again),
            "evicted entry must be rebuilt"
        );
        assert_eq!(first[..], again[..]);
    }

    #[test]
    fn preamble_versions_are_distinguishable() {
        let p = CoppaProfile::hf_standard();
        let a = generate_coppa_preamble(&p, 1);
        let b = generate_coppa_preamble(&p, 2);
        let dot: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        let ea: f32 = a.iter().map(|x| x * x).sum();
        assert!(
            dot.abs() / ea < 0.5,
            "version-rotated Newman combs must decorrelate"
        );
    }
}
