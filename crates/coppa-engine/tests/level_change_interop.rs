//! COP-287 scenario 3: engines that change level several times still decode
//! each other's frames, and an in-place level change encodes exactly what a
//! freshly built engine does.

use coppa_engine::{CoppaCore, EngineConfig, OfdmBand};
use coppa_protocol::cp_negotiator::CpMode;

fn config(level: u8, band: OfdmBand) -> EngineConfig {
    EngineConfig {
        speed_level: level,
        ofdm_band: band,
        ..EngineConfig::default()
    }
}

fn walk(core: &mut CoppaCore, levels: &[u8]) {
    for &l in levels {
        core.set_speed_level(l).unwrap();
        assert_eq!(core.speed_level(), l);
    }
}

/// `from` encodes `payload`; `to` receives it with 4800 zero samples before,
/// 20000 after, in 960-sample chunks. Exactly one frame, payload intact,
/// `speed_level == from.speed_level()`.
fn exchange(from: &CoppaCore, to: &mut CoppaCore, payload: &[u8]) {
    let mut stream = vec![0.0f32; 4800];
    stream.extend(from.encode_bytes(payload).unwrap());
    stream.extend(std::iter::repeat_n(0.0f32, 20_000));
    let mut frames = Vec::new();
    for chunk in stream.chunks(960) {
        frames.extend(to.push_samples(chunk));
    }
    assert_eq!(frames.len(), 1, "one frame for {payload:?}");
    assert_eq!(frames[0].payload.as_ref().unwrap(), payload);
    assert_eq!(frames[0].speed_level, from.speed_level());
}

fn both_ways(a: &mut CoppaCore, b: &mut CoppaCore, tag: &str) {
    exchange(a, b, format!("a to b {tag}").as_bytes());
    exchange(b, a, format!("b to a {tag}").as_bytes());
}

#[test]
fn hf_engines_decode_each_other_after_repeated_level_changes() {
    let mut a = CoppaCore::with_config(config(4, OfdmBand::Hf));
    let mut b = CoppaCore::with_config(config(1, OfdmBand::Hf));
    walk(&mut a, &[5, 2, 8, 3, 6]);
    walk(&mut b, &[7, 4, 5]);
    both_ways(&mut a, &mut b, "first");
    walk(&mut a, &[1, 8]);
    walk(&mut b, &[2]);
    both_ways(&mut a, &mut b, "second");
}

#[test]
fn vhf_engines_decode_each_other_after_repeated_level_changes() {
    let mut a = CoppaCore::with_config(config(9, OfdmBand::Vhf));
    let mut b = CoppaCore::with_config(config(3, OfdmBand::Vhf));
    walk(&mut a, &[5, 1, 7]);
    walk(&mut b, &[9, 2]);
    both_ways(&mut a, &mut b, "vhf first");
    walk(&mut a, &[9]);
    walk(&mut b, &[5]);
    both_ways(&mut a, &mut b, "vhf second");
}

#[test]
fn level_derived_engines_decode_each_other_across_the_band_boundary() {
    let mut a = CoppaCore::with_config(config(1, OfdmBand::LevelDerived));
    let mut b = CoppaCore::with_config(config(4, OfdmBand::LevelDerived));
    walk(&mut a, &[3, 2, 4]);
    walk(&mut b, &[1, 3]);
    both_ways(&mut a, &mut b, "both hf");
    walk(&mut a, &[6, 9]);
    walk(&mut b, &[5, 7]);
    assert!(a.on_vhf_profile() && b.on_vhf_profile());
    both_ways(&mut a, &mut b, "both vhf");
    walk(&mut a, &[2]);
    walk(&mut b, &[4]);
    assert!(!a.on_vhf_profile() && !b.on_vhf_profile());
    both_ways(&mut a, &mut b, "both hf again");
}

#[test]
fn short_cp_engines_decode_each_other_after_repeated_level_changes() {
    let mut a = CoppaCore::with_config(config(4, OfdmBand::Hf));
    let mut b = CoppaCore::with_config(config(2, OfdmBand::Hf));
    a.set_cp_profile(CpMode::ShortCp);
    b.set_cp_profile(CpMode::ShortCp);
    walk(&mut a, &[5, 3, 8]);
    walk(&mut b, &[2, 6]);
    assert_eq!(a.cp_mode(), CpMode::ShortCp);
    assert_eq!(b.cp_mode(), CpMode::ShortCp);
    both_ways(&mut a, &mut b, "short cp first");
    walk(&mut a, &[4, 5]);
    walk(&mut b, &[3]);
    assert_eq!(a.cp_mode(), CpMode::ShortCp);
    assert_eq!(b.cp_mode(), CpMode::ShortCp);
    both_ways(&mut a, &mut b, "short cp second");
}

fn assert_same_samples(changed: &CoppaCore, fresh: &CoppaCore, payload: &[u8]) {
    let x = changed.encode_bytes(payload).unwrap();
    let y = fresh.encode_bytes(payload).unwrap();
    assert_eq!(x.len(), y.len());
    for (i, (p, q)) in x.iter().zip(&y).enumerate() {
        assert_eq!(p.to_bits(), q.to_bits(), "sample {i} differs");
    }
}

#[test]
fn in_place_level_change_encodes_the_same_samples_as_a_fresh_engine() {
    let mut a = CoppaCore::with_config(config(4, OfdmBand::Hf));
    a.set_speed_level(5).unwrap();
    let fresh = CoppaCore::with_config(config(5, OfdmBand::Hf));
    assert_same_samples(&a, &fresh, b"bit-identical after an in-place change");

    let mut a = CoppaCore::with_config(config(9, OfdmBand::Vhf));
    a.set_speed_level(5).unwrap();
    let fresh = CoppaCore::with_config(config(5, OfdmBand::Vhf));
    assert_same_samples(&a, &fresh, b"bit-identical on vhf too");
}
