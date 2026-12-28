//! Keep the published narrow airtime table tied to the encoder geometry.
use coppa_codec::ofdm::CoppaProfile;
use coppa_protocol::modem::airtime::multi_frame_airtime_s;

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
