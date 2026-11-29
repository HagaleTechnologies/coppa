//! A required signal-path test before a black-box measurement.

use anyhow::{bail, Result};

#[derive(Debug, Clone, Copy)]
pub struct Metrics {
    pub correlation: f64,
    pub level_db: f64,
    pub cable_latency_ms: f64,
}

pub fn analyse(
    sent: &[f32],
    received: &[f32],
    sample_rate: usize,
    starved: u64,
    overflow: u64,
) -> Result<Metrics> {
    if sample_rate == 0 || sent.len() < sample_rate || received.len() < sent.len() {
        bail!("integrity probe requires the whole transmitted signal to be captured");
    }
    // COP-253: discard one leading 20 ms tick of the signal before alignment
    // and scoring. On a busy host the probe child's first write can leave the
    // sink before the output stream has built its latency, so that block
    // arrives ahead of the bulk (kept COP-236 capture: 960 samples, 335 ms
    // early). Scoring it would fail a cable that passed every sample. The
    // owner's scope note sanctions this: "discard a leading block before
    // alignment; never loosen the correlation threshold". The gates below
    // are unchanged; what this gives up is any check on the first 20 ms.
    let head = sample_rate / 50;
    let tail = &sent[head..];
    // Find the lead by normalized cross-correlation over a bounded 1 s window.
    // A broadband, nonperiodic probe makes the maximum unambiguous.
    let limit = received
        .len()
        .saturating_sub(tail.len())
        .min(sample_rate + head);
    let n = sample_rate.min(tail.len());
    let mut best = (f64::NEG_INFINITY, 0usize, 0.0f64);
    let sx = tail[..n]
        .iter()
        .step_by(24)
        .map(|x| f64::from(*x).powi(2))
        .sum::<f64>();
    if sx <= 0.0 {
        bail!("integrity probe sent silence");
    }
    let score = |lag: usize| {
        let mut dot = 0.0;
        let mut sy = 0.0;
        for (&x, &y) in tail[..n]
            .iter()
            .step_by(24)
            .zip(received[lag..lag + n].iter().step_by(24))
        {
            if !y.is_finite() {
                bail!("integrity probe received non-finite audio");
            }
            dot += f64::from(x) * f64::from(y);
            sy += f64::from(y).powi(2);
        }
        let corr = if sy > 0.0 {
            dot / (sx * sy).sqrt()
        } else {
            0.0
        };
        Ok::<_, anyhow::Error>((corr, sy))
    };
    // Every lag: a white probe has no correlation one sample off its true
    // lead, so a coarse grid would miss a lead that is not on it. The tail's
    // lag starts at `head`, so the signal never starts before the capture
    // and the searched leads stay 0 to 1 s, as before COP-253.
    for lag in head..=limit {
        let (corr, sy) = score(lag)?;
        if corr > best.0 {
            best = (corr, lag, sy);
        }
    }
    let full_sent = tail.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>();
    let mut full_dot = 0.0;
    let mut full_received = 0.0;
    for (&x, &y) in tail.iter().zip(&received[best.1..best.1 + tail.len()]) {
        if !y.is_finite() {
            bail!("integrity probe received non-finite audio");
        }
        full_dot += f64::from(x) * f64::from(y);
        full_received += f64::from(y).powi(2);
    }
    let full_correlation = full_dot / (full_sent * full_received).sqrt();
    let level_db = 10.0 * (full_received / full_sent).log10();
    let metrics = Metrics {
        correlation: full_correlation,
        level_db,
        // The signal's start offset in the capture: the tail's lag less the
        // discarded head, so the CSV column keeps its meaning.
        cable_latency_ms: (best.1 - head) as f64 * 1000.0 / sample_rate as f64,
    };
    if metrics.correlation < 0.999 || metrics.level_db.abs() > 0.1 || starved != 0 || overflow != 0
    {
        bail!("integrity probe FAIL: correlation {:.6}, level {:+.2} dB, {starved} starved, {overflow} overflow", metrics.correlation, metrics.level_db);
    }
    Ok(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn signal() -> Vec<f32> {
        (0..1000)
            .map(|i| ((i * 7919 % 997) as f32 / 997.0 - 0.5) * 0.2)
            .collect()
    }
    #[test]
    fn identical_signals_pass() {
        let s = signal();
        assert!(analyse(&s, &s, 1000, 0, 0).is_ok());
    }
    #[test]
    fn a_dropped_block_fails() {
        let s = signal();
        let mut r = s.clone();
        r[300..400].fill(0.0);
        assert!(analyse(&s, &r, 1000, 0, 0).is_err());
    }
    #[test]
    fn a_gain_error_fails() {
        let s = signal();
        let r: Vec<_> = s.iter().map(|v| v * 0.75).collect();
        assert!(analyse(&s, &r, 1000, 0, 0).is_err());
    }
    #[test]
    fn a_lead_off_any_coarse_grid_is_found() {
        let mut state = 0x1700_2140u64;
        let s: Vec<f32> = (0..2000)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                ((state >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.2
            })
            .collect();
        let mut r = vec![0.0f32; 37];
        r.extend_from_slice(&s);
        r.extend(std::iter::repeat_n(0.0, 100));
        let metrics = analyse(&s, &r, 1000, 0, 0).unwrap();
        assert!((metrics.cable_latency_ms - 37.0).abs() < 1e-9);
    }
    #[test]
    fn zero_padded_capture_fails() {
        let s = signal();
        let mut r = s.clone();
        for v in r.iter_mut().step_by(3) {
            *v = 0.0;
        }
        assert!(analyse(&s, &r, 1000, 0, 0).is_err());
    }

    /// The f32 48 kHz probe child writes 960 samples (20 ms) per loop.
    const BLOCK: usize = 960;

    /// The kept COP-236 `probe.raw`: the first 960-sample write arrived at
    /// capture offset 960, about 335 ms ahead of the rest, and samples 960 to
    /// 479999 arrived bit-exact from offset 17040. Before COP-253 the gate
    /// scored this capture `correlation 0.998959` and failed a cable that
    /// had passed every sample.
    fn displaced_head_capture(head: Option<&[f32]>, sent: &[f32]) -> Vec<f32> {
        let mut received = vec![0.0f32; 576_000];
        if let Some(head) = head {
            received[BLOCK..2 * BLOCK].copy_from_slice(head);
        }
        received[17_040..17_040 + sent.len() - BLOCK].copy_from_slice(&sent[BLOCK..]);
        received
    }

    /// COP-253 AC1.
    #[test]
    fn a_leading_block_displaced_ahead_of_the_bulk_passes() {
        let sent = crate::compare::blackbox::native::NativeFormat::CHANNEL.probe_signal();
        assert_eq!(sent.len(), 480_000);
        let received = displaced_head_capture(Some(&sent[..BLOCK]), &sent);
        let metrics = analyse(&sent, &received, 48_000, 0, 0).unwrap();
        assert!(metrics.correlation >= 0.999, "{metrics:?}");
        assert!(metrics.level_db.abs() <= 0.1, "{metrics:?}");
        // The bulk's own lead: offset 17040 less the 960-sample head.
        assert!(
            (metrics.cable_latency_ms - 335.0).abs() < 1e-9,
            "{metrics:?}"
        );
    }

    /// COP-253, the boundary of AC1. The owner's scope note sanctions
    /// discarding "a leading block before alignment", so the first 20 ms of
    /// the signal is the part this gate gives up: a capture whose leading
    /// block is silent also passes.
    #[test]
    fn a_dropped_leading_block_passes_the_documented_gap() {
        let sent = crate::compare::blackbox::native::NativeFormat::CHANNEL.probe_signal();
        let received = displaced_head_capture(None, &sent);
        assert!(analyse(&sent, &received, 48_000, 0, 0).is_ok());
    }

    /// COP-253: discarding the head never lets the signal start before the
    /// capture. A capture that begins at the signal's second block, its
    /// first 20 ms lost before the capture started, still fails instead of
    /// passing with a negative cable lead.
    #[test]
    fn a_capture_that_starts_inside_the_signal_fails() {
        let sent = crate::compare::blackbox::native::NativeFormat::CHANNEL.probe_signal();
        let mut received = sent[BLOCK..].to_vec();
        received.extend(std::iter::repeat_n(0.0, 2 * BLOCK));
        assert!(analyse(&sent, &received, 48_000, 0, 0).is_err());
    }

    /// COP-253 AC2: a cable that reorders two 20 ms blocks mid-signal still
    /// fails the gate.
    #[test]
    fn a_reordered_mid_signal_block_fails() {
        let sent = crate::compare::blackbox::native::NativeFormat::CHANNEL.probe_signal();
        let lead = 40_000;
        let mut received = vec![0.0f32; lead];
        received.extend_from_slice(&sent);
        let (a, b) = (100_000, 150_000);
        let first: Vec<f32> = received[a..a + BLOCK].to_vec();
        received.copy_within(b..b + BLOCK, a);
        received[b..b + BLOCK].copy_from_slice(&first);
        assert!(analyse(&sent, &received, 48_000, 0, 0).is_err());
    }
}
