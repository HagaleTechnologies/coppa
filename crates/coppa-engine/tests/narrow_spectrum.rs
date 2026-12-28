use coppa_channel::spectrum::band_power_fraction;
use coppa_engine::{morse, CoppaCore, HF_NARROW};

#[test]
fn every_narrow_frame_type_stays_inside_500_hz() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    use coppa_protocol::mac::{Callsign, MacFrameType, MacPdu};
    let source = Callsign::new("N1CALL").unwrap();
    let target = Callsign::new("N0CALL").unwrap();
    for kind in [
        MacFrameType::ConnectReq,
        MacFrameType::ConnectAck,
        MacFrameType::ConnectCfm,
        MacFrameType::Ack,
        MacFrameType::Beacon,
        MacFrameType::Disconnect,
    ] {
        let pdu = MacPdu::new(kind, target.clone(), source.clone(), 0, vec![0x55; 16]);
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
