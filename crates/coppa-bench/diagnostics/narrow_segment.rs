//! COP-279 transmit-band containment spot check, using the same power metric as tests.
use coppa_channel::spectrum::band_power_fraction;
use coppa_engine::{CoppaCore, HF_NARROW};

fn main() {
    let core = CoppaCore::from_profile(&HF_NARROW);
    for level in 1..=4 {
        let samples = core.encode_bytes_at_level(&[0x55; 32], level).unwrap();
        let fraction = band_power_fraction(&samples, 48_000, 325.0, 825.0);
        println!("level {level}: power in 325-825 Hz = {fraction:.6}");
    }
}
