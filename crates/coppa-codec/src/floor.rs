//! Production 16-FSK low-rate floor modulation (COP-190, ADR-014).
//!
//! Sixteen orthogonal tones spaced 50 Hz apart, keyed at 50 baud on the
//! workspace's 48 kHz clock. The lowest tone is 600 Hz and the highest
//! 1350 Hz, inside the 300-2700 Hz SSB passband. This module is pure
//! modulation: the version-2 framing, header protection and FEC that use
//! it live in `coppa_protocol::modem::floor`.
//!
//! The design is the measured COP-169/COP-189 16-FSK candidate moved from
//! `coppa-bench` into a production crate; the experimental bench copy stays
//! frozen for measurement continuity.

use num_complex::Complex32;

/// All floor audio uses the workspace's 48 kHz clock.
pub const SAMPLE_RATE: usize = 48_000;
/// 50 baud: one symbol lasts 960 samples, making the 16 tones orthogonal.
pub const SYMBOL_SAMPLES: usize = 960;
/// Tone spacing of the 16-tone alphabet, equal to the baud rate.
pub const TONE_SPACING_HZ: usize = 50;
/// Lowest tone frequency of the alphabet.
pub const LOWEST_TONE_HZ: usize = 600;
/// Tone alphabet size: four bits per symbol.
pub const TONES: usize = 16;
/// Sliding matched-filter hop, one eighth of a symbol: the energy bank
/// evaluates all eight symbol phases.
pub const HOP: usize = SYMBOL_SAMPLES / 8;
/// 450..1500 Hz in 25 Hz steps covers all 16 tones at every CFO hypothesis
/// of the plus-or-minus 150 Hz search grid.
pub const SEARCH_BINS: usize = 43;
/// Matched-filter template length; the 25 Hz grid repeats every two symbols.
const TEMPLATE_SAMPLES: usize = 2 * SYMBOL_SAMPLES;
/// Blocks of `HOP` samples in one symbol: an energy row sums this many
/// consecutive block partials.
pub const BLOCKS_PER_SYMBOL: usize = SYMBOL_SAMPLES / HOP;

/// Matched-filter correlation of one `HOP`-sample block against every
/// search bin, before the squared magnitude is taken.
pub type BlockPartial = [Complex32; SEARCH_BINS];

/// The 16-FSK tone modulator and sliding matched-filter energy bank.
///
/// The oscillator bank is built once and reused for every frame in both
/// directions: [`FloorFsk::tone_waveform`] renders one symbol and
/// [`FloorFsk::energies`] evaluates every 25 Hz search bin at every
/// eighth-symbol phase. Memory is bounded by the bank: one phase-major
/// table of 1920 samples by 43 complex bins plus 16 real render templates.
///
/// A symbol-long correlation is the sum of eight correlations over
/// consecutive `HOP`-sample blocks (COP-286). [`FloorFsk::block_partial`]
/// computes one block and [`FloorFsk::row_from_partials`] combines eight
/// into an energy row, so a streaming receiver can keep block results
/// across calls and correlate each new sample once.
#[derive(Debug)]
pub struct FloorFsk {
    /// `table[n][bin]` is the unit phasor of search bin `bin` at sample `n`
    /// of the 1920-sample template period.
    table: Vec<BlockPartial>,
    tone_real: Vec<Vec<f32>>,
}

impl Default for FloorFsk {
    fn default() -> Self {
        Self::new()
    }
}

impl FloorFsk {
    /// Build the 450..1500 Hz complex search templates in 25 Hz steps and
    /// the 16 real render waveforms.
    #[must_use]
    pub fn new() -> Self {
        let table: Vec<BlockPartial> = (0..TEMPLATE_SAMPLES)
            .map(|n| {
                std::array::from_fn(|bin| {
                    Complex32::from_polar(
                        1.0,
                        std::f32::consts::TAU * (450 + 25 * bin) as f32 * n as f32
                            / SAMPLE_RATE as f32,
                    )
                })
            })
            .collect();
        let tone_real = (0..TONES)
            .map(|tone| {
                let bin = Self::tone_bin(tone);
                table[..SYMBOL_SAMPLES]
                    .iter()
                    .map(|row| row[bin].re)
                    .collect()
            })
            .collect();
        Self { table, tone_real }
    }

    /// Frequency of tone `tone` of the 16-tone alphabet, in Hz.
    #[must_use]
    pub fn tone_frequency_hz(tone: usize) -> usize {
        LOWEST_TONE_HZ + TONE_SPACING_HZ * tone
    }

    /// Search-bin index of tone `tone`. Consecutive tones sit two 25 Hz bins
    /// apart, so every CFO hypothesis of the search grid maps the whole
    /// alphabet onto the bank by bin offset alone.
    #[must_use]
    pub fn tone_bin(tone: usize) -> usize {
        6 + 2 * tone
    }

    /// One rendered symbol of `tone`: `SYMBOL_SAMPLES` samples of the
    /// unit-amplitude tone.
    #[must_use]
    pub fn tone_waveform(&self, tone: usize) -> &[f32] {
        &self.tone_real[tone]
    }

    /// Correlate block `index` of a window, the `HOP` samples
    /// `window[index * HOP..(index + 1) * HOP]` passed as `block`, against
    /// every search bin. The template phase is the block's window-relative
    /// position modulo the 1920-sample template period, so a window that
    /// drops a whole number of template periods from its head keeps every
    /// later block result valid.
    ///
    /// # Panics
    /// Panics unless `block` holds exactly `HOP` samples.
    #[must_use]
    pub fn block_partial(&self, block: &[f32], index: usize) -> BlockPartial {
        assert_eq!(block.len(), HOP, "a block partial covers one hop");
        let phase = (index * HOP) % TEMPLATE_SAMPLES;
        let templates = &self.table[phase..phase + HOP];
        let mut re = [0.0f32; SEARCH_BINS];
        let mut im = [0.0f32; SEARCH_BINS];
        for (t, &x) in templates.iter().zip(block) {
            for bin in 0..SEARCH_BINS {
                re[bin] += t[bin].re * x;
                im[bin] += t[bin].im * x;
            }
        }
        std::array::from_fn(|bin| Complex32::new(re[bin], im[bin]))
    }

    /// One energy row: the squared magnitude of the sum of
    /// [`BLOCKS_PER_SYMBOL`] consecutive block partials, added in index
    /// order. Batch and streaming rows built from the same partials are
    /// therefore bit-identical.
    ///
    /// # Panics
    /// Panics unless `partials` holds exactly [`BLOCKS_PER_SYMBOL`] blocks.
    #[must_use]
    pub fn row_from_partials(partials: &[BlockPartial]) -> [f32; SEARCH_BINS] {
        assert_eq!(
            partials.len(),
            BLOCKS_PER_SYMBOL,
            "an energy row spans one symbol"
        );
        let mut sum = [Complex32::new(0.0, 0.0); SEARCH_BINS];
        for part in partials {
            for (s, p) in sum.iter_mut().zip(part) {
                *s += *p;
            }
        }
        sum.map(|z| z.norm_sqr().max(0.0))
    }

    /// Sliding matched-filter energies over `audio`, one row per `HOP`
    /// samples, each row holding the squared magnitude of every search bin.
    /// Returns an empty bank below one symbol of audio. Each sample is
    /// correlated once, inside its `HOP`-sample block, and each row sums
    /// eight block results.
    #[must_use]
    pub fn energies(&self, audio: &[f32]) -> Vec<[f32; SEARCH_BINS]> {
        let partials: Vec<BlockPartial> = audio
            .chunks_exact(HOP)
            .enumerate()
            .map(|(index, block)| self.block_partial(block, index))
            .collect();
        let mut out = Vec::with_capacity(partials.len().saturating_sub(BLOCKS_PER_SYMBOL - 1));
        out.extend(
            partials
                .windows(BLOCKS_PER_SYMBOL)
                .map(Self::row_from_partials),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row count of the old sliding recurrence:
    /// `(len - SYMBOL_SAMPLES) / HOP + 1` rows, none below one symbol.
    #[test]
    fn energies_row_count_matches_the_sliding_window() {
        let fsk = FloorFsk::new();
        for len in [0, 959, 960, 1079, 1080, 1081, 4_000, 48_000] {
            let expected = if len < SYMBOL_SAMPLES {
                0
            } else {
                (len - SYMBOL_SAMPLES) / HOP + 1
            };
            assert_eq!(fsk.energies(&vec![0.1; len]).len(), expected, "len {len}");
        }
    }

    /// A rendered tone peaks in its own bin on every symbol-aligned row, and
    /// the block bank agrees with a direct f64 correlation.
    #[test]
    fn block_bank_matches_a_direct_correlation() {
        let fsk = FloorFsk::new();
        let mut audio = Vec::new();
        for tone in [3, 11, 0, 15] {
            audio.extend_from_slice(fsk.tone_waveform(tone));
        }
        let rows = fsk.energies(&audio);
        for (row_index, row) in rows.iter().enumerate() {
            let start = row_index * HOP;
            for (bin, &energy) in row.iter().enumerate() {
                let freq = (450 + 25 * bin) as f64;
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for n in 0..SYMBOL_SAMPLES {
                    let phase =
                        std::f64::consts::TAU * freq * (start + n) as f64 / SAMPLE_RATE as f64;
                    re += phase.cos() * f64::from(audio[start + n]);
                    im += phase.sin() * f64::from(audio[start + n]);
                }
                let exact = re * re + im * im;
                assert!(
                    (f64::from(energy) - exact).abs() <= 1e-3 * exact.max(1.0),
                    "row {row_index} bin {bin}: {energy} vs {exact}"
                );
            }
        }
        for (symbol, tone) in [3, 11, 0, 15].into_iter().enumerate() {
            let row = rows[symbol * BLOCKS_PER_SYMBOL];
            let peak = (0..SEARCH_BINS)
                .max_by(|&a, &b| row[a].total_cmp(&row[b]))
                .unwrap();
            assert_eq!(peak, FloorFsk::tone_bin(tone), "symbol {symbol}");
        }
    }
}
