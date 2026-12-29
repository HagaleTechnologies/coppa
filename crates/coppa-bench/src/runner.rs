//! Trial runner: drive `CoppaTransceiver` through a channel and collect outcomes.

use coppa_codec::ofdm::frame::{CoppaFrameType, CoppaHeader};
use coppa_protocol::modem::transceiver::CoppaTransceiver;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

use crate::metrics::{aggregate, bit_errors, FailureMode, MeasurementPoint, TrialOutcome};
use crate::scenario::{mode_for_level, select_profile, ChannelSpec, Scenario};
use coppa_channel::watterson::WattersonPreset;

fn make_header(level: u8, payload_len: u16, bandwidth: u8) -> CoppaHeader {
    // phy_mode is fixed here to mirror CoppaCore::encode_bytes, which also hardcodes
    // it regardless of speed level; the modem selects its OFDM profile from
    // construction, not from these header fields, so the measurement stays representative.
    // bandwidth, unlike phy_mode, DOES come from the active profile — CoppaCore::encode_bytes
    // reads it as `self.transceiver.profile().bandwidth_id`, so this must match.
    CoppaHeader {
        version: 1,
        phy_mode: 0,
        frame_type: CoppaFrameType::Data,
        bandwidth,
        fec_type: 0,
        speed_level: level,
        seq_num: 0,
        payload_len,
        codewords: 1,
    }
}

/// One trial: random payload → transmit → channel(snr) → receive.
/// Returns the outcome and the transmitted-frame sample count (airtime).
#[allow(clippy::too_many_arguments)]
fn run_trial(
    tx: &CoppaTransceiver,
    level: u8,
    payload_bytes: usize,
    snr_db: f32,
    channel: ChannelSpec,
    cfo_hz: f32,
    sco_ppm: f32,
    ssb: bool,
    seed: u64,
) -> (TrialOutcome, usize) {
    let mut rng = StdRng::seed_from_u64(seed);
    let payload: Vec<u8> = (0..payload_bytes).map(|_| rng.random::<u8>()).collect();

    let header = make_header(level, payload_bytes as u16, tx.profile().bandwidth_id);
    let clean = tx
        .transmit(&header, &payload)
        .expect("payload within this level's capacity");
    let frame_samples = clean.len();
    let sr = crate::scenario::SAMPLE_RATE as f32;

    // Rig TX filter -> channel: emulate a realistic SSB audio passband on the
    // clean signal BEFORE Watterson/AWGN. A second RX-side filter is
    // unnecessary here — `CoppaTransceiver::receive` already applies its own
    // 250-2850 Hz RX bandpass on HF profiles.
    let tx_signal = if ssb {
        coppa_channel::ssb_filter(&clean, sr)
    } else {
        clean
    };

    // SNR convention: 3 kHz noise bandwidth, referenced to the CLEAN (post-rig-filter,
    // pre-fade) signal's power — a fade costs receive power instead of being
    // renormalized away.
    let p_clean = coppa_channel::mean_power(&tx_signal);
    let noise_seed = seed ^ 0x5555_5555_5555_5555;
    let faded = match channel {
        ChannelSpec::Awgn => {
            coppa_channel::awgn_ref_seeded(&tx_signal, snr_db, p_clean, sr, noise_seed)
        }
        ChannelSpec::Watterson(preset) => {
            let faded = coppa_channel::watterson::watterson_preset(
                &tx_signal,
                sr,
                preset,
                seed ^ 0x3333_3333_3333_3333,
            );
            coppa_channel::awgn_ref_seeded(&faded, snr_db, p_clean, sr, noise_seed)
        }
    };

    let rx_signal = if cfo_hz != 0.0 {
        coppa_channel::frequency_shift(&faded, cfo_hz, crate::scenario::SAMPLE_RATE as f32)
    } else {
        faded
    };

    let rx_signal = coppa_channel::sample_clock_offset(&rx_signal, sco_ppm)
        .expect("Scenario SCO ppm must produce a positive finite clock scale");

    let outcome = match tx.receive(&rx_signal) {
        Ok((_h, rx_payload, _rec_level)) => {
            let n = payload.len().min(rx_payload.len());
            let errs = bit_errors(&payload[..n], &rx_payload[..n]);
            let success =
                rx_payload.len() >= payload.len() && rx_payload[..payload.len()] == payload[..];
            TrialOutcome {
                success,
                bit_errors: errs,
                comparable: true,
                failure: (!success).then_some(FailureMode::WrongPayload),
            }
        }
        Err(error) => TrialOutcome {
            success: false,
            bit_errors: 0,
            comparable: false,
            failure: Some(FailureMode::from(&error)),
        },
    };

    // Every synthetic trial is an independent random payload, never a real
    // retransmission of a previous one -- but every trial shares `seq_num: 0`
    // (see `make_header`) and this same `tx` is reused across a whole SNR
    // sweep. `CoppaTransceiver`'s IR-HARQ receive-side LLR accumulator (Phase
    // 3 Task 3) only evicts on a successful decode, so a trial that
    // genuinely fails to converge (expected at a low-SNR sweep point) would
    // otherwise leave its buffer un-evicted and corrupt every later trial at
    // this seq -- including ones at much higher SNR that should trivially
    // decode. Evicting unconditionally here (a no-op on the already-evicted
    // success path) keeps trials i.i.d., matching what this sweep is
    // actually meant to measure. See
    // `ascending_sweep_low_snr_failure_does_not_poison_later_high_snr_trials`.
    tx.harq_evict(header.seq_num);

    (outcome, frame_samples)
}

/// Run a full scenario sweep: one `MeasurementPoint` per SNR.
pub fn run_scenario(scenario: &Scenario) -> Vec<MeasurementPoint> {
    let mode = mode_for_level(scenario.level)
        .unwrap_or_else(|| panic!("unknown speed level {}", scenario.level));
    let payload_bytes = mode.payload_bytes();
    let profile = scenario
        .profile_override
        .clone()
        .unwrap_or_else(|| select_profile(scenario.level));
    let tx = CoppaTransceiver::new(profile, 1);
    let channel_name = match scenario.channel {
        ChannelSpec::Awgn => "awgn",
        ChannelSpec::Watterson(WattersonPreset::Good) => "watterson-good",
        ChannelSpec::Watterson(WattersonPreset::Moderate) => "watterson-moderate",
        ChannelSpec::Watterson(WattersonPreset::Poor) => "watterson-poor",
    };

    let mut points = Vec::with_capacity(scenario.snr_db_points.len());
    for (si, &snr_db) in scenario.snr_db_points.iter().enumerate() {
        let mut outcomes = Vec::with_capacity(scenario.trials);
        let mut frame_samples = 0usize;
        for trial in 0..scenario.trials {
            let seed = scenario
                .seed
                .wrapping_add((si as u64) << 32)
                .wrapping_add(trial as u64);
            let (outcome, fs) = run_trial(
                &tx,
                scenario.level,
                payload_bytes,
                snr_db,
                scenario.channel,
                scenario.cfo_hz,
                scenario.sco_ppm,
                scenario.ssb,
                seed,
            );
            frame_samples = fs;
            outcomes.push(outcome);
        }
        points.push(aggregate(
            scenario.level,
            mode.name,
            channel_name,
            snr_db,
            payload_bytes,
            frame_samples,
            &outcomes,
        ));
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::wilson_ci95;
    use crate::scenario::ChannelSpec;

    /// Regression test: `select_profile` routes speed level >= 5 to `vhf_wide`. A
    /// prior bug left VHF profiles on an unconditioned TX path whose preamble sat
    /// ~30-34 dB hotter than the header/payload body; since this sweep's SNR is
    /// referenced to the whole frame's mean power, that imbalance silently starved
    /// the payload of its noise budget and caused 100% frame errors at every SNR,
    /// including 30 dB. Level 2 (HF) already has `awgn_sweep_decodes_at_high_snr_and_fails_at_low_snr`
    /// below; this covers the VHF-routed side of `select_profile`.
    #[test]
    fn vhf_routed_level_awgn_sweep_decodes_at_high_snr() {
        let scenario = Scenario {
            level: 5,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![30.0],
            trials: 20,
            seed: 0xABCD,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 1);
        assert!(
            points[0].fer <= 0.1,
            "level 5 (VHF-routed) should decode cleanly at 30 dB AWGN (fer={})",
            points[0].fer
        );
    }

    #[test]
    fn awgn_sweep_decodes_at_high_snr_and_fails_at_low_snr() {
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![30.0, -15.0],
            trials: 10,
            seed: 0xABCD,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 2);
        assert!(
            points[0].fer <= 0.1,
            "high SNR should decode (fer={})",
            points[0].fer
        );
        assert!(
            points[1].fer >= 0.5,
            "very low SNR should mostly fail (fer={})",
            points[1].fer
        );
        assert!(points[0].goodput_bps > 0.0);
    }

    /// Regression test for a real bug found investigating level 8's documented
    /// "anomalous, seed-dependent AWGN waterfall" (BENCHMARKS.md's `milstd`
    /// section): `run_trial` hardcodes every synthetic trial's `seq_num` to
    /// `0` and reuses one `CoppaTransceiver` across a whole SNR sweep.
    /// `CoppaTransceiver`'s IR-HARQ receive-side LLR accumulator (Phase 3
    /// Task 3) is only evicted on a *successful* decode -- so a trial that
    /// genuinely fails to converge (expected and correct at a low-SNR sweep
    /// point) leaves its accumulator un-evicted, and the next unrelated
    /// random-payload trial at the same seq gets its LLRs added on top of
    /// that stale buffer, corrupting every later trial at that seq --
    /// including ones at much higher SNR that should trivially decode.
    ///
    /// A real ascending sweep (`snr_points`, used by every CLI/example caller)
    /// hits this immediately: level 8's (64-QAM 2/3) genuine AWGN threshold is
    /// ~18 dB, so any sweep starting below that poisons the buffer before the
    /// sweep ever reaches a point that should succeed. Ordering the points
    /// high-then-low (as `awgn_sweep_decodes_at_high_snr_and_fails_at_low_snr`
    /// above does) hides this entirely, which is why that test never caught
    /// it -- this test uses ascending order specifically to reproduce it.
    #[test]
    fn ascending_sweep_low_snr_failure_does_not_poison_later_high_snr_trials() {
        let scenario = Scenario {
            level: 8,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![15.0, 60.0],
            trials: 20,
            seed: 0xABCD,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 2);
        assert!(
            points[0].fer >= 0.5,
            "15 dB is genuinely below level 8's threshold, should mostly fail (fer={})",
            points[0].fer
        );
        assert!(
            points[1].fer <= 0.1,
            "60 dB (near-noiseless) must decode cleanly regardless of the earlier \
             15 dB point's failures (fer={}) -- a non-zero FER here means a prior \
             trial's un-evicted IR-HARQ buffer is contaminating this one",
            points[1].fer
        );
    }

    #[test]
    fn profile_override_is_used() {
        // hf_robust must also decode cleanly at high SNR when forced via the override.
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![30.0],
            trials: 5,
            seed: 0xBEEF,
            profile_override: Some(coppa_codec::ofdm::CoppaProfile::hf_robust()),
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 1);
        assert!(
            points[0].fer < 0.2,
            "hf_robust should decode at 30 dB AWGN (fer={})",
            points[0].fer
        );
    }

    #[test]
    fn snr_is_referenced_to_clean_power_not_faded_power() {
        // With clean-reference SNR, a Watterson channel at a fixed nominal SNR must
        // show HIGHER FER than AWGN at the same nominal SNR near threshold — fades
        // now cost signal power. Level 2 at 15 dB(3kHz): AWGN decodes essentially
        // always; Watterson Poor must lose a nontrivial fraction to fades.
        //
        // ADJUSTED from the brief's 6 dB: with the new 3 kHz-referenced convention
        // (~+9 dB more noise at the same nominal dB vs the old full-Nyquist-band
        // convention), 6 dB now sits far below the level-2 threshold — AWGN itself
        // is already at fer=1, leaving no room to show fading's extra cost. Measured
        // (40 trials, seed 0x5EED): 6 dB -> awgn fer=1, poor fer=0.975 (no
        // discrimination, both at ceiling). 15 dB keeps AWGN clean (fer=0) while
        // Watterson Poor still loses a large fraction to fades (fer=0.45), which is
        // the regime this test is meant to exercise.
        let mk = |channel| Scenario {
            level: 2,
            channel,
            snr_db_points: vec![15.0],
            trials: 40,
            seed: 0x5EED,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let awgn = run_scenario(&mk(ChannelSpec::Awgn));
        let poor = run_scenario(&mk(ChannelSpec::Watterson(
            coppa_channel::watterson::WattersonPreset::Poor,
        )));
        assert!(
            poor[0].fer > awgn[0].fer + 0.05,
            "fading must cost SNR: poor fer={} awgn fer={}",
            poor[0].fer,
            awgn[0].fer
        );
    }

    #[test]
    fn ssb_channel_flag_decodes_cleanly_at_high_snr() {
        // Sanity check for the `ssb` wrapper: an HF-routed level through a realistic
        // rig audio passband (300-2700 Hz) plus the transceiver's own RX bandpass
        // (250-2850 Hz) must still decode cleanly at high AWGN SNR — both filters'
        // passbands comfortably contain the HF profile's active band (350-2700 Hz).
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![30.0],
            trials: 20,
            seed: 0x5CAB,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: true,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 1);
        assert!(
            points[0].fer <= 0.1,
            "ssb-filtered level 2 should decode cleanly at 30 dB AWGN (fer={})",
            points[0].fer
        );
    }

    #[test]
    fn sample_clock_offset_is_deterministic_and_zero_is_compatible() {
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![30.0],
            trials: 3,
            seed: 0x5C0,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 100.0,
            ssb: false,
        };
        let first = run_scenario(&scenario);
        let second = run_scenario(&scenario);
        assert_eq!(first[0].frame_errors, second[0].frame_errors);

        let mut zero = scenario;
        zero.sco_ppm = 0.0;
        assert_eq!(run_scenario(&zero)[0].frame_errors, 0);
    }

    #[test]
    fn extreme_sample_clock_offset_is_not_ignored() {
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![60.0],
            trials: 3,
            seed: 0x5C0,
            profile_override: Some(coppa_codec::ofdm::CoppaProfile::hf_standard()),
            cfo_hz: 0.0,
            sco_ppm: 50_000.0,
            ssb: false,
        };
        assert!(run_scenario(&scenario)[0].frame_errors > 0);
    }

    #[test]
    fn run_scenario_records_failure_modes_at_low_snr() {
        let scenario = Scenario {
            level: 2,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![-6.0],
            trials: 20,
            seed: 0xABCD,
            profile_override: None,
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        let failures = &points[0].failures;
        assert!(failures.frame_errors() > 0, "expected failures at -6 dB");
        assert_eq!(failures.frame_errors(), points[0].frame_errors);
    }

    /// Per-level AWGN waterfall bracket: one 20-trial cell below `level`'s
    /// measured waterfall that must fail (`>= 15/20` frame errors) and one
    /// above it that must decode all but at most one frame (`<= 1/20`). This
    /// is the per-push CI guard for the speed ladder's FER figures (COP-70).
    /// It replaces `tests/phase_c_loopback.rs`'s old Monte Carlo sweep, which
    /// used a full-band noise convention ~9 dB optimistic against
    /// `awgn_ref_seeded`'s 3 kHz one, swept only above every level's
    /// waterfall, asserted nothing, and ran only on demand -- so it could not
    /// fail.
    ///
    /// Anchors were measured 2026-10-28 at `3cbfd1e` (COP-70 research)
    /// through `run_scenario` (3 kHz noise bandwidth, clean-power referencing,
    /// fresh payload per trial, unconditional `harq_evict`), 40 trials/point,
    /// and re-confirmed by a 100-trial sweep (`tests/phase_c_loopback.rs`'s
    /// `test_snr_fer_monte_carlo`). FER<=10% waterfalls in dB: L1 4-6, L2/L3
    /// ~4, L4 4-6, L5 8-10, L6 ~8, L7 10-12, L8 14-16, L9 18-22. Every anchor
    /// sits at least 2 dB clear of its cliff. With these seeds every
    /// below-cell reads 20/20, and every above-cell reads 0/20 except level
    /// 2's, which reads 1/20 from one sporadic sync failure.
    ///
    /// Every level is pinned to `hf_standard`, which is deliberately not the
    /// production routing (`select_profile` sends level >= 5 to `vhf_wide`),
    /// so the anchors are the measurements above. Below-cells at the low
    /// levels sit in the sync-limited band, so that side checks detection,
    /// not FEC.
    ///
    /// A bracket, not a pass-only check: a regression fails the above-cell and
    /// an improvement of roughly 3-6 dB, depending on the level, fails the
    /// below-cell. Either failure means the anchors are stale: re-measure the
    /// waterfall and re-record both points, do not just loosen the assertion.
    ///
    /// The above-cell tolerates one error because sync still fails sporadically
    /// a few dB above the cliff (about 0.5% of frames at level 2, 8 dB), so
    /// demanding 0/20 would fail on an unlucky seed with no waterfall shift. A
    /// real shift reads far more: moving level 1's above-anchor from 8 dB to
    /// 2 dB reads 15/20. Both sides are point-estimate assertions:
    /// `wilson_ci95(0, 20)` has an upper bound of 0.161, so 20 trials cannot
    /// gate FER<=10% on a Wilson bound. The stricter upgrade is 40 trials per
    /// cell asserting `fer_hi <= 0.10` (0/40 gives 0.088). The Wilson bounds
    /// are printed in every failure message.
    /// High-side goodput floors are rounded about 10% below the measured
    /// 20-trial baselines (L1-L9: 328, 651, 1189, 1808, 2189, 1877, 2855,
    /// 3210, 4023 bps). They catch airtime regressions even when FER holds.
    fn bracket(level: u8, below_db: f32, above_db: f32, min_goodput_bps: f64) {
        const TRIALS: usize = 20;
        let scenario = Scenario {
            level,
            channel: ChannelSpec::Awgn,
            snr_db_points: vec![below_db, above_db],
            trials: TRIALS,
            // Spaced so no two levels share a per-trial seed (`run_scenario`
            // derives trial seeds as `seed + trial`).
            seed: 0x2710 + 10_000 * u64::from(level),
            profile_override: Some(coppa_codec::ofdm::CoppaProfile::hf_standard()),
            cfo_hz: 0.0,
            sco_ppm: 0.0,
            ssb: false,
        };
        let points = run_scenario(&scenario);
        assert_eq!(points.len(), 2);

        let below = &points[0];
        let (below_lo, below_hi) = wilson_ci95(below.frame_errors, below.trials);
        assert!(
            below.frame_errors >= 15,
            "level {level} at {below_db} dB (below its waterfall) must mostly fail: \
             {}/{} frame errors, FER Wilson 95% [{below_lo:.3}, {below_hi:.3}], \
             failures {:?}. The waterfall moved down; re-measure and re-record the anchors.",
            below.frame_errors,
            below.trials,
            below.failures,
        );

        let above = &points[1];
        let (above_lo, above_hi) = wilson_ci95(above.frame_errors, above.trials);
        assert!(
            above.frame_errors <= 1,
            "level {level} at {above_db} dB (above its waterfall) must decode all but at most \
             one frame: {}/{} frame errors, FER Wilson 95% [{above_lo:.3}, {above_hi:.3}], \
             failures {:?}. The waterfall moved up; this is a regression.",
            above.frame_errors,
            above.trials,
            above.failures,
        );
        assert!(
            above.goodput_bps >= min_goodput_bps,
            "level {level} at {above_db} dB: goodput {:.1} bps is below the \
             measured floor {min_goodput_bps:.1} bps; FER is {}/{}. \
             Re-measure frame airtime and goodput before changing the floor.",
            above.goodput_bps,
            above.frame_errors,
            above.trials,
        );
    }

    #[test]
    fn waterfall_bracket_level_1() {
        bracket(1, 0.0, 8.0, 290.0);
    }

    #[test]
    fn waterfall_cfo150_level_2() {
        for (sign, cfo_hz) in [-150.0, 150.0].into_iter().enumerate() {
            let points = run_scenario(&Scenario {
                level: 2,
                channel: ChannelSpec::Awgn,
                snr_db_points: vec![12.0],
                trials: 20,
                seed: 0x2710 + 20_000 + sign as u64 * 10_000,
                profile_override: Some(coppa_codec::ofdm::CoppaProfile::hf_standard()),
                cfo_hz,
                sco_ppm: 0.0,
                ssb: false,
            });
            assert!(points[0].frame_errors <= 1, "CFO {cfo_hz}: {points:?}");
        }
    }

    #[test]
    fn waterfall_bracket_level_2() {
        bracket(2, 0.0, 8.0, 580.0);
    }

    #[test]
    fn waterfall_bracket_level_3() {
        bracket(3, 0.0, 8.0, 1050.0);
    }

    #[test]
    fn waterfall_bracket_level_4() {
        bracket(4, 0.0, 8.0, 1600.0);
    }

    #[test]
    fn waterfall_bracket_level_5() {
        bracket(5, 4.0, 12.0, 1950.0);
    }

    #[test]
    fn waterfall_bracket_level_6() {
        bracket(6, 2.0, 12.0, 1650.0);
    }

    #[test]
    fn waterfall_bracket_level_7() {
        bracket(7, 6.0, 14.0, 2550.0);
    }

    #[test]
    fn waterfall_bracket_level_8() {
        bracket(8, 10.0, 18.0, 2850.0);
    }

    #[test]
    fn waterfall_bracket_level_9() {
        bracket(9, 14.0, 24.0, 3600.0);
    }
}

#[cfg(test)]
mod cop279_narrow_tests {
    use super::*;
    use crate::metrics::wilson_ci95;
    use crate::scenario::Scenario;
    #[test]
    fn narrow_offered_levels_pass_15_db_awgn() {
        for level in 1..=4 {
            let point = &run_scenario(&Scenario {
                level,
                channel: ChannelSpec::Awgn,
                snr_db_points: vec![15.0],
                trials: 60,
                seed: 0x2790 + 10_000 * u64::from(level),
                profile_override: Some(coppa_codec::ofdm::CoppaProfile::hf_narrow()),
                cfo_hz: 0.0,
                sco_ppm: 0.0,
                ssb: false,
            })[0];
            let (_, high) = wilson_ci95(point.frame_errors, point.trials);
            assert!(
                high <= 0.10,
                "level {level}: {}/{} errors, Wilson upper {high}",
                point.frame_errors,
                point.trials
            );
        }
    }
}
