//! FFT-based spectrum sensing and noise floor estimation.

use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::cmp::Ordering;
use std::f32::consts::PI;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

/// How many transform lengths a sensor keeps planned (COP-289).
///
/// A sensor sees a few block lengths in steady state: the daemon's busy gate
/// sees its 20 ms block plus the segment lengths a ring drain produces, and the
/// WebSocket sensor sees one 4096-point window. Eight lengths, kept most
/// recently used first, hold all of them. The cache is bounded on purpose: a
/// held `FftPlanner` keeps every length it ever planned, and one that has
/// planned every length from 1 to 1024 (the TNC worker can feed any of them)
/// retains about 4.9 MB. Measured retained memory with this bound is about
/// 40-110 KB per busy gate. A source cycling through more than eight lengths
/// re-plans on each call, which is still one plan per transform where the
/// sensor used to build one per call.
const CACHED_LENGTHS: usize = 8;

/// One planned transform length: its plan and its Hann window.
struct Transform {
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
}

/// The state a sensor reuses across calls so that steady state allocates
/// nothing: planned transforms, the windowed input, the FFT's scratch, the
/// last spectrum and the noise-floor selection buffer. Every buffer is
/// overwritten before it is read, and a transform is inserted only once
/// complete, so a workspace left behind by a panic is still valid.
#[derive(Default)]
struct Workspace {
    /// Most recently used first; at most `CACHED_LENGTHS` entries.
    transforms: Vec<Transform>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
    spectrum: Vec<f32>,
    select: Vec<f32>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lengths: Vec<usize> = self.transforms.iter().map(|t| t.n).collect();
        f.debug_struct("Workspace")
            .field("cached_lengths", &lengths)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    /// Move the transform for length `n` to the front, planning it on a miss
    /// and evicting the least recently used entry when the cache is full.
    fn bring_to_front(&mut self, n: usize) {
        if let Some(i) = self.transforms.iter().position(|t| t.n == n) {
            self.transforms[..=i].rotate_right(1);
            return;
        }
        if self.transforms.len() >= CACHED_LENGTHS {
            self.transforms.pop();
        }
        let fft = FftPlanner::new().plan_fft_forward(n);
        let window = (0..n)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / n as f32).cos()))
            .collect();
        self.transforms.insert(0, Transform { n, fft, window });
    }

    /// Compute the power spectrum in dB of the first `fft_size.min(len)`
    /// samples into `self.spectrum` and return it. The arithmetic and its
    /// order are those of the per-call plan this replaced, so the result is
    /// bit-identical.
    fn compute(&mut self, fft_size: usize, samples: &[f32]) -> &[f32] {
        let n = fft_size.min(samples.len());
        self.spectrum.clear();
        if n == 0 {
            return &self.spectrum;
        }
        self.bring_to_front(n);
        let Self {
            transforms,
            buffer,
            scratch,
            spectrum,
            ..
        } = self;
        let transform = &transforms[0];

        // Apply Hann window and convert to complex
        buffer.clear();
        buffer.extend(
            samples[..n]
                .iter()
                .zip(&transform.window)
                .map(|(&s, &window)| Complex32::new(s * window, 0.0)),
        );

        let need = transform.fft.get_inplace_scratch_len();
        if scratch.len() < need {
            scratch.resize(need, Complex32::new(0.0, 0.0));
        }
        transform
            .fft
            .process_with_scratch(buffer, &mut scratch[..need]);

        // Convert to power in dB
        spectrum.extend(buffer.iter().map(|c| {
            let power = (c.norm_sqr() / n as f32).max(1e-20);
            10.0 * power.log10()
        }));
        spectrum
    }
}

/// Fraction of the bins of `spectrum` in `[low_hz, high_hz)` (positive half
/// only) whose power exceeds `threshold`.
fn band_fraction(
    spectrum: &[f32],
    sample_rate: f32,
    threshold: f32,
    low_hz: f32,
    high_hz: f32,
) -> f32 {
    let n = spectrum.len();
    let half = n / 2; // Only positive frequencies are meaningful.
    if half == 0 {
        return 0.0;
    }
    // NOT `self.frequency_resolution()` (`sample_rate / fft_size`, the constructor's
    // FIXED size): `power_spectrum` computes an FFT of `n = fft_size.min(samples.len())`,
    // so whenever the caller passes fewer samples than `fft_size` (the daemon's normal
    // steady-state case -- see this method's call site in `BusyGate`, fed whatever a
    // ~20ms poll tick currently has available, routinely fewer than a 1024-sample
    // `fft_size` at 48kHz) the REAL bin spacing of `spectrum` is `sample_rate / n`, not
    // `sample_rate / fft_size`. Using the fixed-size resolution here would silently
    // mis-band the 300-2800 Hz gate under exactly the block sizes this actually runs on.
    let res = sample_rate / n as f32;

    let lo_bin = ((low_hz / res).floor().max(0.0) as usize).min(half);
    let hi_bin = ((high_hz / res).ceil().max(0.0) as usize).min(half);
    if hi_bin <= lo_bin {
        return 0.0;
    }

    let occupied = spectrum[lo_bin..hi_bin]
        .iter()
        .filter(|&&p| p > threshold)
        .count();
    occupied as f32 / (hi_bin - lo_bin) as f32
}

/// FFT-based spectrum analyzer for channel sensing.
#[derive(Debug)]
pub struct SpectrumSensor {
    fft_size: usize,
    sample_rate: f32,
    noise_floor: f32,
    /// EWMA smoothing factor for noise floor.
    noise_alpha: f32,
    /// Power spectrum accumulator for averaging.
    spectrum_accum: Vec<f32>,
    accum_count: usize,
    /// Plans, windows and buffers reused across calls (COP-289). A `Mutex`
    /// rather than bare fields: it lets the `&self` methods reuse the plan,
    /// and it keeps the sensor `UnwindSafe` and `RefUnwindSafe`, which a held
    /// `Arc<dyn Fft>` alone would not be.
    workspace: Mutex<Workspace>,
}

impl SpectrumSensor {
    /// Create a new spectrum sensor.
    ///
    /// * `fft_size` - FFT size (must be power of 2)
    /// * `sample_rate` - Sample rate in Hz
    pub fn new(fft_size: usize, sample_rate: f32) -> Self {
        Self {
            fft_size,
            sample_rate,
            noise_floor: -100.0,
            noise_alpha: 0.1,
            spectrum_accum: vec![0.0; fft_size],
            accum_count: 0,
            workspace: Mutex::new(Workspace::default()),
        }
    }

    /// Run `f` on the power spectrum of `samples`, computed in the held
    /// workspace. If another thread holds the workspace, the spectrum is
    /// computed in a throwaway one instead, so the call never blocks and
    /// returns the same bits either way.
    fn with_spectrum<R>(&self, samples: &[f32], f: impl FnOnce(&[f32]) -> R) -> R {
        match self.workspace.try_lock() {
            Ok(mut workspace) => f(workspace.compute(self.fft_size, samples)),
            Err(TryLockError::Poisoned(poisoned)) => {
                let mut workspace = poisoned.into_inner();
                f(workspace.compute(self.fft_size, samples))
            }
            Err(TryLockError::WouldBlock) => {
                let mut workspace = Workspace::default();
                f(workspace.compute(self.fft_size, samples))
            }
        }
    }

    /// The held workspace, without locking (`&mut self` is exclusive).
    fn workspace_mut(&mut self) -> &mut Workspace {
        self.workspace
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Compute the power spectrum of a block of samples.
    ///
    /// Returns power in dB for each frequency bin. The FFT plan, window and
    /// scratch are reused across calls, so only the returned vector is
    /// allocated in steady state.
    pub fn power_spectrum(&self, samples: &[f32]) -> Vec<f32> {
        self.with_spectrum(samples, <[f32]>::to_vec)
    }

    /// Process a block and update noise floor estimate.
    ///
    /// # Panics
    ///
    /// Panics if `samples` is empty.
    pub fn update(&mut self, samples: &[f32]) {
        let fft_size = self.fft_size;
        self.workspace_mut().compute(fft_size, samples);
        self.fold();
    }

    /// Fold the workspace's current spectrum into the average and the noise
    /// floor.
    fn fold(&mut self) {
        let Self {
            noise_floor,
            noise_alpha,
            spectrum_accum,
            accum_count,
            workspace,
            ..
        } = self;
        let Workspace {
            spectrum, select, ..
        } = workspace.get_mut().unwrap_or_else(PoisonError::into_inner);

        // Accumulate for averaging
        for (acc, &s) in spectrum_accum.iter_mut().zip(spectrum.iter()) {
            *acc += s;
        }
        *accum_count += 1;

        // Estimate noise floor as the 25th percentile of the spectrum. A partial
        // selection returns the same value as a full sort: the spectrum holds no
        // NaN (`max(1e-20)`) and no -0.0, so the comparator is a total order and
        // the order statistic is one bit pattern.
        select.clear();
        select.extend_from_slice(spectrum);
        let quartile = select.len() / 4;
        // 25th percentile ≈ noise floor
        let (_, &mut median, _) = select
            .select_nth_unstable_by(quartile, |a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

        // EWMA update
        if *accum_count == 1 {
            *noise_floor = median;
        } else {
            *noise_floor = *noise_alpha * median + (1.0 - *noise_alpha) * *noise_floor;
        }
    }

    /// `band_occupancy(samples, low_hz, high_hz, margin_db)` followed by
    /// `update(samples)`, with one transform instead of two. The occupancy is
    /// judged against the noise floor from before this block is folded in, and
    /// the return value and the state it leaves are bit-identical to the two
    /// calls.
    pub(crate) fn band_occupancy_then_update(
        &mut self,
        samples: &[f32],
        low_hz: f32,
        high_hz: f32,
        margin_db: f32,
    ) -> f32 {
        let fft_size = self.fft_size;
        let sample_rate = self.sample_rate;
        let threshold = self.noise_floor + margin_db;
        let spectrum = self.workspace_mut().compute(fft_size, samples);
        let occupancy = band_fraction(spectrum, sample_rate, threshold, low_hz, high_hz);
        self.fold();
        occupancy
    }

    /// Current noise floor estimate in dB.
    pub fn noise_floor(&self) -> f32 {
        self.noise_floor
    }

    /// Detect if a tone is present at the given frequency.
    ///
    /// Returns true if the power at that frequency exceeds the noise floor
    /// by at least `threshold_db`.
    pub fn detect_tone(&self, samples: &[f32], freq_hz: f32, threshold_db: f32) -> bool {
        let bin = (freq_hz * self.fft_size as f32 / self.sample_rate) as usize;
        let noise_floor = self.noise_floor;
        self.with_spectrum(samples, |spectrum| {
            if bin >= spectrum.len() {
                return false;
            }

            // Check if the bin power exceeds noise floor by threshold
            spectrum[bin] - noise_floor > threshold_db
        })
    }

    /// Estimate channel occupancy as a fraction of bins above noise floor + margin.
    pub fn channel_occupancy(&self, samples: &[f32], margin_db: f32) -> f32 {
        let threshold = self.noise_floor + margin_db;
        self.with_spectrum(samples, |spectrum| {
            let n = spectrum.len() / 2; // Only positive frequencies

            let occupied = spectrum[..n].iter().filter(|&&p| p > threshold).count();

            occupied as f32 / n as f32
        })
    }

    /// Get the frequency resolution in Hz.
    pub fn frequency_resolution(&self) -> f32 {
        self.sample_rate / self.fft_size as f32
    }

    /// Estimate occupancy as a fraction of bins above `noise_floor() + margin_db`,
    /// restricted to the `[low_hz, high_hz)` band (e.g. Coppa's ~300-2800 Hz SSB
    /// passband — see `docs/adr/003-phase1-waveform-break.md`). Unlike
    /// `channel_occupancy` (which scans the whole positive-frequency half of the
    /// spectrum), this is the band-limited occupancy gate Phase 3 Task 7's daemon
    /// telemetry (`BUSY ON`/`OFF`) needs: energy outside the modem's own passband
    /// (e.g. a co-channel signal well below 300 Hz) shouldn't count as "the channel
    /// is busy" for this modem's purposes.
    pub fn band_occupancy(
        &self,
        samples: &[f32],
        low_hz: f32,
        high_hz: f32,
        margin_db: f32,
    ) -> f32 {
        let threshold = self.noise_floor + margin_db;
        self.with_spectrum(samples, |spectrum| {
            band_fraction(spectrum, self.sample_rate, threshold, low_hz, high_hz)
        })
    }

    /// Get the averaged power spectrum (if accumulations have been done).
    pub fn averaged_spectrum(&self) -> Vec<f32> {
        if self.accum_count == 0 {
            return self.spectrum_accum.clone();
        }
        self.spectrum_accum
            .iter()
            .map(|&s| s / self.accum_count as f32)
            .collect()
    }

    /// Reset accumulator and noise floor.
    pub fn reset(&mut self) {
        self.spectrum_accum = vec![0.0; self.fft_size];
        self.accum_count = 0;
        self.noise_floor = -100.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate_tone(freq: f32, sample_rate: f32, num_samples: usize, amplitude: f32) -> Vec<f32> {
        (0..num_samples)
            .map(|i| amplitude * (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate).sin())
            .collect()
    }

    #[test]
    fn test_power_spectrum_length() {
        let sensor = SpectrumSensor::new(256, 8000.0);
        let samples = vec![0.0f32; 256];
        let spectrum = sensor.power_spectrum(&samples);
        assert_eq!(spectrum.len(), 256);
    }

    #[test]
    fn test_tone_detection() {
        let mut sensor = SpectrumSensor::new(1024, 8000.0);

        // Update noise floor with silence
        let silence = vec![0.0f32; 1024];
        sensor.update(&silence);

        // Generate a 1000 Hz tone
        let tone = generate_tone(1000.0, 8000.0, 1024, 1.0);
        let detected = sensor.detect_tone(&tone, 1000.0, 10.0);
        assert!(detected, "Should detect 1000 Hz tone");
    }

    #[test]
    fn test_noise_floor_estimation() {
        let mut sensor = SpectrumSensor::new(256, 8000.0);

        // Process several blocks of near-silence
        for _ in 0..10 {
            let noise: Vec<f32> = (0..256)
                .map(|_| 0.001 * (rand_like_hash() as f32 / u32::MAX as f32 - 0.5))
                .collect();
            sensor.update(&noise);
        }

        // Noise floor should be very low
        assert!(
            sensor.noise_floor() < -20.0,
            "Noise floor should be low: {}",
            sensor.noise_floor()
        );
    }

    #[test]
    fn test_frequency_resolution() {
        let sensor = SpectrumSensor::new(1024, 8000.0);
        let res = sensor.frequency_resolution();
        assert!((res - 7.8125).abs() < 0.01); // 8000/1024
    }

    #[test]
    fn test_channel_occupancy_silence() {
        let mut sensor = SpectrumSensor::new(256, 8000.0);
        let silence = vec![0.0f32; 256];
        sensor.update(&silence);
        sensor.update(&silence);

        let occupancy = sensor.channel_occupancy(&silence, 10.0);
        assert!(
            occupancy < 0.1,
            "Silence should have low occupancy: {}",
            occupancy
        );
    }

    #[test]
    fn test_band_occupancy_silence_is_low() {
        let mut sensor = SpectrumSensor::new(1024, 8000.0);
        let silence = vec![0.0f32; 1024];
        sensor.update(&silence);
        sensor.update(&silence);

        let occ = sensor.band_occupancy(&silence, 300.0, 2800.0, 6.0);
        assert!(occ < 0.2, "Silence should have low band occupancy: {}", occ);
    }

    /// Establish a realistic (non-zero) noise floor with low-level broadband noise.
    /// An idealized all-zero "silence" floor sits near the FFT's own numerical noise
    /// floor (~-200 dB), which makes ordinary spectral leakage from any tone look
    /// "occupied" nearly everywhere -- not representative of a real receiver.
    fn settle_noise_floor(sensor: &mut SpectrumSensor) {
        for _ in 0..10 {
            let noise: Vec<f32> = (0..1024)
                .map(|_| 0.01 * (rand_like_hash() as f32 / u32::MAX as f32 - 0.5))
                .collect();
            sensor.update(&noise);
        }
    }

    #[test]
    fn test_band_occupancy_detects_in_band_tone() {
        let mut sensor = SpectrumSensor::new(1024, 8000.0);
        settle_noise_floor(&mut sensor);

        // A strong 1500 Hz tone sits inside the 300-2800 Hz band.
        let tone = generate_tone(1500.0, 8000.0, 1024, 1.0);
        let occ = sensor.band_occupancy(&tone, 300.0, 2800.0, 6.0);
        assert!(
            occ > 0.0,
            "In-band tone should raise band occupancy above zero: {}",
            occ
        );
    }

    #[test]
    fn test_band_occupancy_ignores_out_of_band_tone() {
        let mut sensor = SpectrumSensor::new(1024, 8000.0);
        settle_noise_floor(&mut sensor);

        // A modest 100 Hz tone -- well below the 300-2800 Hz band -- shouldn't read
        // as significant in-band occupancy once clear of its own near-tone leakage.
        let tone = generate_tone(100.0, 8000.0, 1024, 0.05);
        let occ = sensor.band_occupancy(&tone, 300.0, 2800.0, 6.0);
        assert!(
            occ < 0.05,
            "Out-of-band tone must not register as significant in-band occupancy: {}",
            occ
        );
    }

    /// Review finding: `band_occupancy` must use the ACTUAL spectrum length's bin
    /// resolution (`sample_rate / n`), not the constructor's fixed `fft_size` -- the
    /// daemon's real call site (`BusyGate`, fed whatever a ~20ms poll tick has available)
    /// routinely passes fewer samples than `fft_size`. Under the old (buggy) fixed-size
    /// resolution, a shorter block's `half` (correctly derived from the real spectrum
    /// length) no longer lines up with the fixed-size resolution's bin math, silently
    /// widening the gated band -- e.g. at fft_size=1024/sample_rate=8000 fed only 512
    /// samples, the old code's hi_bin clamped to the (correct) `half=256`, which in real
    /// frequency terms is 4000 Hz, not the intended 2800 Hz -- so a 3200 Hz tone
    /// (genuinely out of the 300-2800 Hz band) would have been misclassified as in-band.
    #[test]
    fn test_band_occupancy_uses_actual_block_length_not_constructor_fft_size() {
        let mut sensor = SpectrumSensor::new(1024, 8000.0);
        settle_noise_floor(&mut sensor);

        // Half as many samples as the constructor's fft_size -- exactly the daemon's
        // normal "poll tick has less than fft_size samples available" case.
        let tone = generate_tone(3200.0, 8000.0, 512, 1.0);
        let occ = sensor.band_occupancy(&tone, 300.0, 2800.0, 6.0);
        assert!(
            occ < 0.05,
            "a 3200 Hz tone is outside the 300-2800 Hz band and must not register as \
             in-band occupancy even when fed a shorter-than-fft_size block: {occ}"
        );
    }

    #[test]
    fn test_reset() {
        let mut sensor = SpectrumSensor::new(256, 8000.0);
        // Use broadband signal so noise floor rises well above -100
        let broadband: Vec<f32> = (0..256)
            .map(|i| (i as f32 * 0.1).sin() + (i as f32 * 0.7).cos() + (i as f32 * 2.3).sin())
            .collect();
        sensor.update(&broadband);
        assert!(sensor.noise_floor() > -100.0);

        sensor.reset();
        assert_eq!(sensor.noise_floor(), -100.0);
        assert_eq!(sensor.accum_count, 0);
    }

    // Simple deterministic hash for test "randomness" (no rand dep in this crate)
    fn rand_like_hash() -> u32 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let val = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut hasher = DefaultHasher::new();
        val.hash(&mut hasher);
        hasher.finish() as u32
    }

    // ---- COP-289: the held workspace must not change a single bit ----

    /// The pre-COP-289 `power_spectrum` body, verbatim: a fresh planner, a
    /// window computed per sample and `process` with its own scratch on every
    /// call. The held workspace is checked bit for bit against it.
    fn reference_power_spectrum(fft_size: usize, samples: &[f32]) -> Vec<f32> {
        let n = fft_size.min(samples.len());
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(n);

        // Apply Hann window and convert to complex
        let mut buffer: Vec<Complex32> = samples[..n]
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos());
                Complex32::new(s * window, 0.0)
            })
            .collect();

        fft.process(&mut buffer);

        // Convert to power in dB
        buffer
            .iter()
            .map(|c| {
                let power = (c.norm_sqr() / n as f32).max(1e-20);
                10.0 * power.log10()
            })
            .collect()
    }

    /// The pre-COP-289 `update` over `reference_power_spectrum`, with the
    /// clone and full sort the partial selection replaced.
    struct ReferenceSensor {
        fft_size: usize,
        floor: f32,
        accum: Vec<f32>,
        count: usize,
    }

    impl ReferenceSensor {
        fn new(fft_size: usize) -> Self {
            Self {
                fft_size,
                floor: -100.0,
                accum: vec![0.0; fft_size],
                count: 0,
            }
        }

        fn update(&mut self, samples: &[f32]) {
            let spectrum = reference_power_spectrum(self.fft_size, samples);
            for (acc, &s) in self.accum.iter_mut().zip(spectrum.iter()) {
                *acc += s;
            }
            self.count += 1;
            let mut sorted: Vec<f32> = spectrum.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median = sorted[sorted.len() / 4];
            let alpha: f32 = 0.1;
            if self.count == 1 {
                self.floor = median;
            } else {
                self.floor = alpha * median + (1.0 - alpha) * self.floor;
            }
        }

        fn averaged(&self) -> Vec<f32> {
            if self.count == 0 {
                return self.accum.clone();
            }
            self.accum.iter().map(|&s| s / self.count as f32).collect()
        }

        fn reset(&mut self) {
            self.accum = vec![0.0; self.fft_size];
            self.count = 0;
            self.floor = -100.0;
        }
    }

    /// A seeded xorshift stream local to each test (a shared static counter
    /// made the busy-gate tests order-dependent).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// Uniform on [-0.5, 0.5).
        fn centered(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    const SIGNAL_KINDS: usize = 6;

    /// Six kinds of input: quiet noise, a loud burst, moderate noise, a
    /// 1500 Hz tone in noise, digital silence and a sporadic mix.
    fn signal(rng: &mut Rng, kind: usize, len: usize, sample_rate: f32) -> Vec<f32> {
        (0..len)
            .map(|i| match kind % SIGNAL_KINDS {
                0 => 0.01 * rng.centered(),
                1 => 0.5 * rng.centered(),
                2 => 0.04 * rng.centered(),
                3 => {
                    0.3 * (2.0 * std::f32::consts::PI * 1500.0 * i as f32 / sample_rate).sin()
                        + 0.01 * rng.centered()
                }
                4 => 0.0,
                _ => {
                    let spike = if rng.below(16) == 0 { 0.4 } else { 0.0 };
                    0.01 * rng.centered() + spike * rng.centered()
                }
            })
            .collect()
    }

    fn bits(values: &[f32]) -> Vec<u32> {
        values.iter().map(|v| v.to_bits()).collect()
    }

    #[test]
    fn power_spectrum_matches_the_per_call_plan_reference() {
        const LENGTHS: [usize; 19] = [
            0, 1, 2, 3, 5, 7, 100, 130, 255, 256, 480, 511, 960, 1000, 1024, 1025, 2049, 4096, 5000,
        ];
        let mut rng = Rng(0x5eed_0289);
        let mut cases = 0;
        for fft_size in [256, 1024, 4096] {
            for sample_rate in [8_000.0, 48_000.0] {
                for len in LENGTHS {
                    for kind in 0..SIGNAL_KINDS {
                        let samples = signal(&mut rng, kind, len, sample_rate);
                        let sensor = SpectrumSensor::new(fft_size, sample_rate);
                        let expected = reference_power_spectrum(fft_size, &samples);
                        let got = sensor.power_spectrum(&samples);
                        assert_eq!(
                            bits(&got),
                            bits(&expected),
                            "fft_size {fft_size}, rate {sample_rate}, len {len}, kind {kind}"
                        );
                        cases += 1;
                    }
                }
            }
        }
        assert_eq!(cases, 684);

        // One long-lived sensor over more than `CACHED_LENGTHS` lengths, so
        // entries are evicted and planned again.
        const MIXED: [usize; 15] = [
            1, 7, 100, 130, 255, 333, 480, 511, 512, 700, 960, 1000, 1023, 1024, 2049,
        ];
        let sensor = SpectrumSensor::new(1024, 48_000.0);
        for step in 0..3_000 {
            let len = MIXED[rng.below(MIXED.len())];
            let kind = rng.below(SIGNAL_KINDS);
            let samples = signal(&mut rng, kind, len, 48_000.0);
            assert_eq!(
                bits(&sensor.power_spectrum(&samples)),
                bits(&reference_power_spectrum(1024, &samples)),
                "step {step}, len {len}, kind {kind}"
            );
        }
    }

    #[test]
    fn update_matches_the_full_sort_reference() {
        const LENGTHS: [usize; 8] = [1, 130, 480, 960, 1024, 2049, 700, 256];
        const CONFIGS: [(usize, f32); 6] = [
            (256, 8_000.0),
            (256, 48_000.0),
            (1024, 8_000.0),
            (1024, 48_000.0),
            (4096, 8_000.0),
            (4096, 48_000.0),
        ];
        for seed in 0..40u64 {
            let (fft_size, sample_rate) = CONFIGS[seed as usize % CONFIGS.len()];
            let mut rng = Rng(0x0289_0000 + seed * 0x9e37_79b9 + 1);
            let mut sensor = SpectrumSensor::new(fft_size, sample_rate);
            let mut reference = ReferenceSensor::new(fft_size);
            for step in 1..=400 {
                let len = LENGTHS[rng.below(LENGTHS.len())];
                let kind = rng.below(SIGNAL_KINDS);
                let samples = signal(&mut rng, kind, len, sample_rate);
                sensor.update(&samples);
                reference.update(&samples);
                assert_eq!(
                    sensor.noise_floor().to_bits(),
                    reference.floor.to_bits(),
                    "seed {seed}, step {step}: noise floor"
                );
                assert_eq!(
                    bits(&sensor.averaged_spectrum()),
                    bits(&reference.averaged()),
                    "seed {seed}, step {step}: averaged spectrum"
                );
                if step % 97 == 0 {
                    sensor.reset();
                    reference.reset();
                }
            }
        }
    }

    #[test]
    fn band_occupancy_then_update_matches_two_calls() {
        const LENGTHS: [usize; 7] = [100, 480, 512, 960, 1000, 1024, 2049];
        const MARGINS: [f32; 3] = [6.0, 4.5, 9.0];
        let mut rng = Rng(0x00b5_9289);
        for sample_rate in [8_000.0, 48_000.0] {
            let mut fused = SpectrumSensor::new(1024, sample_rate);
            let mut two_calls = SpectrumSensor::new(1024, sample_rate);
            for step in 0..1_500 {
                let len = LENGTHS[rng.below(LENGTHS.len())];
                let kind = rng.below(SIGNAL_KINDS);
                let margin = MARGINS[rng.below(MARGINS.len())];
                let samples = signal(&mut rng, kind, len, sample_rate);

                let got = fused.band_occupancy_then_update(&samples, 300.0, 2800.0, margin);
                let expected = two_calls.band_occupancy(&samples, 300.0, 2800.0, margin);
                two_calls.update(&samples);

                assert_eq!(got.to_bits(), expected.to_bits(), "step {step}: occupancy");
                assert_eq!(
                    fused.noise_floor().to_bits(),
                    two_calls.noise_floor().to_bits(),
                    "step {step}: noise floor"
                );
                assert_eq!(
                    bits(&fused.averaged_spectrum()),
                    bits(&two_calls.averaged_spectrum()),
                    "step {step}: averaged spectrum"
                );
            }
        }
    }

    #[test]
    fn transform_cache_holds_at_most_eight_lengths() {
        const LENGTHS: [usize; 14] = [
            100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200, 1300, 1400,
        ];
        let mut rng = Rng(0x0cac_4e89);
        let mut sensor = SpectrumSensor::new(4096, 48_000.0);
        for len in LENGTHS {
            let samples = signal(&mut rng, 0, len, 48_000.0);
            sensor.power_spectrum(&samples);
            let transforms = &sensor.workspace_mut().transforms;
            assert!(
                transforms.len() <= CACHED_LENGTHS,
                "{} transforms cached after length {len}",
                transforms.len()
            );
            assert_eq!(transforms[0].n, len, "the latest length must be first");
        }
        assert_eq!(sensor.workspace_mut().transforms.len(), CACHED_LENGTHS);
        let held: Vec<usize> = sensor
            .workspace_mut()
            .transforms
            .iter()
            .map(|t| t.n)
            .collect();
        assert_eq!(held, [1400, 1300, 1200, 1100, 1000, 900, 800, 700]);

        // The first length was evicted; planning it again gives the same bits.
        let samples = signal(&mut rng, 3, LENGTHS[0], 48_000.0);
        assert_eq!(
            bits(&sensor.power_spectrum(&samples)),
            bits(&reference_power_spectrum(4096, &samples))
        );
        assert_eq!(sensor.workspace_mut().transforms[0].n, LENGTHS[0]);
        assert_eq!(sensor.workspace_mut().transforms.len(), CACHED_LENGTHS);

        // A hit moves its entry to the front without planning.
        let samples = signal(&mut rng, 2, 1000, 48_000.0);
        sensor.power_spectrum(&samples);
        let held: Vec<usize> = sensor
            .workspace_mut()
            .transforms
            .iter()
            .map(|t| t.n)
            .collect();
        assert_eq!(held, [1000, 100, 1400, 1300, 1200, 1100, 900, 800]);
    }

    #[test]
    fn power_spectrum_does_not_block_when_the_workspace_is_busy() {
        let mut rng = Rng(0x0b10_c289);
        let sensor = SpectrumSensor::new(1024, 48_000.0);
        let samples = signal(&mut rng, 3, 960, 48_000.0);
        let guard = sensor
            .workspace
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // `try_lock` sees the lock taken and computes in a throwaway
        // workspace; a blocking `lock` here would deadlock this thread.
        let got = sensor.power_spectrum(&samples);
        let occupancy = sensor.band_occupancy(&samples, 300.0, 2800.0, 6.0);
        drop(guard);
        assert_eq!(bits(&got), bits(&reference_power_spectrum(1024, &samples)));
        assert_eq!(
            occupancy.to_bits(),
            sensor
                .band_occupancy(&samples, 300.0, 2800.0, 6.0)
                .to_bits()
        );
    }

    #[test]
    fn power_spectrum_is_the_same_from_several_threads() {
        let mut rng = Rng(0x7d4e_a289);
        let sensor = SpectrumSensor::new(4096, 48_000.0);
        let samples = signal(&mut rng, 5, 4096, 48_000.0);
        let expected = bits(&sensor.power_spectrum(&samples));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        assert_eq!(bits(&sensor.power_spectrum(&samples)), expected);
                    }
                });
            }
        });
        assert_eq!(
            expected,
            bits(&reference_power_spectrum(4096, &samples)),
            "the shared result must also be the reference"
        );
    }

    #[test]
    fn sensor_and_gate_keep_their_auto_traits() {
        fn assert_auto_traits<
            T: Send + Sync + Unpin + std::panic::UnwindSafe + std::panic::RefUnwindSafe,
        >() {
        }
        assert_auto_traits::<SpectrumSensor>();
        assert_auto_traits::<crate::BusyGate>();
    }
}
