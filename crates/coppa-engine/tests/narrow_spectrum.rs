use coppa_channel::spectrum::band_power_fraction;
use coppa_engine::{morse, CoppaCore, HF_NARROW};

#[test]
fn every_narrow_frame_type_stays_inside_500_hz() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    use coppa_protocol::mac::{Callsign, MacFrameType, MacPdu, StationIdPayload};
    let source = Callsign::new("N1CALL").unwrap();
    let target = Callsign::new("N0CALL").unwrap();
    // The payloads coppad sends: capabilities in the handshake, a transport
    // ACK, a station ID and an empty DISCONNECT (v1 has no DISCONNECT_ACK).
    let caps = coppa_protocol::session::LinkCapabilities::default().to_bytes();
    let ack = coppa_protocol::transport::TransportPdu::new_ack(0, 3, 0b111).to_bytes();
    let id = StationIdPayload {
        callsign: "N1CALL".into(),
        grid: Some("QF22".into()),
        level: 1,
    }
    .to_bytes()
    .unwrap();
    for (kind, payload) in [
        (MacFrameType::ConnectReq, caps.clone()),
        (MacFrameType::ConnectAck, caps.clone()),
        (MacFrameType::ConnectCfm, caps),
        (MacFrameType::Ack, ack),
        (MacFrameType::Beacon, id),
        (MacFrameType::Disconnect, Vec::new()),
    ] {
        let pdu = MacPdu::new(kind, target.clone(), source.clone(), 0, payload);
        for level in 1..=4 {
            let samples = core.encode_bytes_at_level(&pdu.to_bytes(), level).unwrap();
            let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
            assert!(fraction >= 0.99, "{kind:?} level {level}: {fraction}");
        }
    }
    for level in 1..=4 {
        for codewords in 1..=if level <= 2 { 1 } else { 2 } {
            let samples = core
                .encode_bytes_with_level_and_codewords(&[0x55; 32], level, codewords)
                .unwrap();
            let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
            assert!(
                fraction >= 0.99,
                "level {level}, codewords {codewords}: {fraction}"
            );
        }
    }
}

#[test]
fn narrow_cw_id_stays_inside_500_hz() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    for wpm in [15, 20, 60] {
        let samples = morse::keyed_tone(
            &morse::cw_id_text("VK3ABC/P"),
            wpm,
            core.cw_id_tone_hz(),
            48_000,
        )
        .unwrap();
        let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
        assert!(fraction >= 0.99, "{wpm} wpm: {fraction}");
    }
}

#[test]
fn cop357_narrow_two_tone_stays_inside_segment() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    assert_eq!(core.tune_two_tone_hz(), (450.0, 700.0));
    assert_eq!(core.tune_single_tone_hz(), 575);
    for seconds in [0.1, 0.37, 1.0, 10.0] {
        let samples = core.tune_tone(seconds, None);
        assert_eq!(samples.len(), (seconds * 48_000.0_f32).round() as usize);
        let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
        assert!(fraction >= 0.99, "{seconds}s: {fraction}");
    }
    let samples = core.tune_tone(1.0, None);
    let projection = |hz: f64| -> f64 {
        let (sin, cos) = samples
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(s, c), (i, &x)| {
                let phase = std::f64::consts::TAU * hz * i as f64 / 48_000.0;
                (s + x as f64 * phase.sin(), c + x as f64 * phase.cos())
            });
        sin.hypot(cos)
    };
    let low = projection(450.0);
    let high = projection(700.0);
    assert!(low > 1_000.0 && high > 1_000.0);
    assert!((low / high - 1.0).abs() < 0.01);
    assert!(projection(1900.0) < low * 0.01);
    let single = core.tune_tone(1.0, Some(core.tune_single_tone_hz() as f32));
    assert!(band_power_fraction(&single, 48_000, 325.0, 825.0) >= 0.99);
}

/// COP-357 validation: a 50 ms two-tone, which the dashboard and the VARA
/// `TUNE` command both accept, put only 98.98% of its power in the segment
/// while its edges were hard-keyed. Narrow TUNE edges are now raised-cosine
/// shaped, so bursts from 20 ms up stay inside 325-825 Hz too.
#[test]
fn cop357_short_narrow_tune_bursts_stay_inside_segment() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    let single = core.tune_single_tone_hz() as f32;
    for seconds in [0.02, 0.025, 0.05, 0.075] {
        for (name, tone) in [("two-tone", None), ("single", Some(single))] {
            let samples = core.tune_tone(seconds, tone);
            assert_eq!(samples.len(), (seconds * 48_000.0_f32).round() as usize);
            let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
            assert!(fraction >= 0.99, "{name} {seconds}s: {fraction}");
        }
    }
}
