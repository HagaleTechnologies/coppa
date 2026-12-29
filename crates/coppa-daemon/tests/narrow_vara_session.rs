//! End-to-end VARA host session over the narrow waveform, and the published
//! narrow airtime table it runs under.
#![allow(clippy::disallowed_methods)]
mod vara_loop;
use coppa_codec::ofdm::CoppaProfile;
use coppa_protocol::modem::airtime::multi_frame_airtime_s;
use rand::{RngExt, SeedableRng};
use std::time::Duration;
use vara_loop::*;

#[tokio::test(start_paused = true)]
async fn narrow_stations_hold_a_session_at_15_db() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (a_station, a_audio, _) =
                station_with("N1CALL", |c| c.engine.profile = "HF_NARROW".into()).await;
            let (b_station, b_audio, _) =
                station_with("N0CALL", |c| c.engine.profile = "HF_NARROW".into()).await;
            let taps = spawn_noisy_cable(&a_station, a_audio, &b_station, b_audio, 15.0, 279);
            let mut a = PatVara::open(&a_station).await;
            let mut b = PatVara::open(&b_station).await;
            b.command("LISTEN ON", "OK").await;
            a.command("CONNECT N1CALL N0CALL", "OK").await;
            assert_eq!(
                a.wait("CONNECTED", Duration::from_secs(180)).await,
                "CONNECTED N1CALL N0CALL 450"
            );
            assert_eq!(
                b.wait("CONNECTED", Duration::from_secs(180)).await,
                "CONNECTED N1CALL N0CALL 450"
            );
            let mut rng = rand::rngs::StdRng::seed_from_u64(279);
            let bytes: Vec<u8> = (0..1024).map(|_| rng.random()).collect();
            a.write_data(&bytes).await;
            a.flush_with_timeout(Duration::from_secs(900)).await;
            assert_eq!(
                b.read_data_with_timeout(bytes.len(), Duration::from_secs(900))
                    .await,
                bytes
            );
            a.close_with_timeout(Duration::from_secs(180)).await;
            b.wait("DISCONNECTED", Duration::from_secs(180)).await;
            for direction in [&taps.a_to_b, &taps.b_to_a] {
                let clean = direction.lock().unwrap();
                let mut start = None;
                let mut last_nonzero = 0;
                for i in 0..=clean.len() {
                    let active = i < clean.len() && clean[i] != 0.0;
                    if active {
                        start.get_or_insert(i);
                        last_nonzero = i;
                    }
                    if let Some(begin) = start {
                        if i == clean.len() || (!active && i.saturating_sub(last_nonzero) >= 12_000)
                        {
                            let segment = &clean[begin..=last_nonzero];
                            if segment.len() >= 4_800 {
                                let fraction = coppa_channel::spectrum::band_power_fraction(
                                    segment, 48_000, 325.0, 825.0,
                                );
                                assert!(
                                    fraction >= 0.99,
                                    "narrow transmit fraction at {begin}: {fraction}"
                                );
                            }
                            start = None;
                        }
                    }
                }
            }
        })
        .await;
}

/// Keeps the narrow airtime table in `docs/OPERATING.md` tied to the encoder geometry.
#[test]
fn operating_narrow_airtime_table_matches_the_code() {
    let docs = include_str!("../../../docs/OPERATING.md");
    let table = docs
        .split("### Narrow segments (HF_NARROW)")
        .nth(1)
        .unwrap();
    let profile = CoppaProfile::hf_narrow();
    for (level, cap) in [(1, 1), (2, 1), (3, 2), (4, 2)] {
        let line = table
            .lines()
            .find(|line| line.starts_with(&format!("| {level} |")))
            .unwrap();
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let one = multi_frame_airtime_s(level, 1, &profile).unwrap();
        let two = multi_frame_airtime_s(level, 2, &profile).unwrap();
        assert_eq!(cells[2], format!("{one:.2} s"));
        assert_eq!(cells[3], format!("{two:.2} s"));
        assert_eq!(cells[4], cap.to_string());
    }
}
