//! AC7 (COP-290): `ConstellationMapper::demap_soft_into` appends exactly the
//! bits `demap_soft` returns, for every mapper in this crate and for a
//! mapper that relies on the trait's default body.

use coppa_codec::bpsk::BpskMapper;
use coppa_codec::psk8::Psk8Mapper;
use coppa_codec::qam16::Qam16Mapper;
use coppa_codec::qam64::Qam64Mapper;
use coppa_codec::qpsk::QpskMapper;
use coppa_codec::traits::ConstellationMapper;
use num_complex::Complex32;

const NOISE_VARIANCES: [f32; 8] = [0.0, -1.0, 1e-12, 1e-10, 1e-6, 0.01, 1.0, 100.0];
const SENTINEL: f32 = -12345.678;

/// re and im values: -2.0 to 2.0 in steps of 0.05, plus +0.0 and -0.0.
fn axis_values() -> Vec<f32> {
    let mut values: Vec<f32> = (0..=80).map(|i| i as f32 * 0.05 - 2.0).collect();
    values.push(0.0);
    values.push(-0.0);
    values
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Checks `demap_soft_into` against `demap_soft` over the whole grid and
/// returns how many symbol/noise pairs it compared.
fn check_mapper(name: &str, mapper: &dyn ConstellationMapper) -> usize {
    let axis = axis_values();
    let bps = mapper.bits_per_symbol();
    let mut out = Vec::with_capacity(1 + bps);
    let mut checked = 0;
    for &re in &axis {
        for &im in &axis {
            let symbol = Complex32::new(re, im);
            for &nv in &NOISE_VARIANCES {
                let expected = mapper.demap_soft(symbol, nv);
                assert_eq!(expected.len(), bps, "{name}: demap_soft length");

                out.clear();
                out.push(SENTINEL);
                mapper.demap_soft_into(symbol, nv, &mut out);

                assert_eq!(
                    out[0].to_bits(),
                    SENTINEL.to_bits(),
                    "{name}: sentinel overwritten for symbol {symbol:?}, nv {nv:e}"
                );
                assert_eq!(
                    out.len(),
                    1 + bps,
                    "{name}: appended length for symbol {symbol:?}, nv {nv:e}"
                );
                assert_eq!(
                    bits(&out[1..]),
                    bits(&expected),
                    "{name}: LLR bits differ for symbol {symbol:?}, nv {nv:e}: \
                     demap_soft_into {:?}, demap_soft {:?}",
                    &out[1..],
                    expected
                );
                checked += 1;
            }
        }
    }
    checked
}

#[test]
fn demap_soft_into_matches_demap_soft_for_every_mapper() {
    let mappers: [(&str, &dyn ConstellationMapper); 5] = [
        ("BpskMapper", &BpskMapper),
        ("QpskMapper", &QpskMapper),
        ("Psk8Mapper", &Psk8Mapper),
        ("Qam16Mapper", &Qam16Mapper),
        ("Qam64Mapper", &Qam64Mapper),
    ];
    let axis_len = axis_values().len();
    for (name, mapper) in mappers {
        let checked = check_mapper(name, mapper);
        assert_eq!(
            checked,
            axis_len * axis_len * NOISE_VARIANCES.len(),
            "{name}: grid size"
        );
    }
}

/// A mapper that implements only the trait's required methods, so it gets
/// the default `demap_soft_into` body.
struct RequiredOnlyMapper;

impl ConstellationMapper for RequiredOnlyMapper {
    fn bits_per_symbol(&self) -> usize {
        3
    }

    fn map(&self, bits: &[u8]) -> Complex32 {
        Complex32::new(f32::from(bits[0]), f32::from(bits[1]) - f32::from(bits[2]))
    }

    fn demap_hard(&self, symbol: Complex32) -> Vec<u8> {
        vec![u8::from(symbol.re < 0.0), u8::from(symbol.im < 0.0), 0]
    }

    fn demap_soft(&self, symbol: Complex32, noise_variance: f32) -> Vec<f32> {
        vec![
            symbol.re / noise_variance,
            symbol.im * noise_variance,
            symbol.re - symbol.im,
        ]
    }
}

#[test]
fn default_demap_soft_into_appends_demap_soft() {
    let mapper = RequiredOnlyMapper;
    let checked = check_mapper("RequiredOnlyMapper", &mapper);
    assert!(checked > 0);

    // Appending twice keeps both symbols' LLRs in order.
    let a = Complex32::new(0.5, -1.25);
    let b = Complex32::new(-0.75, 2.0);
    let mut out = vec![SENTINEL];
    mapper.demap_soft_into(a, 0.25, &mut out);
    mapper.demap_soft_into(b, 0.25, &mut out);
    let mut expected = vec![SENTINEL];
    expected.extend(mapper.demap_soft(a, 0.25));
    expected.extend(mapper.demap_soft(b, 0.25));
    assert_eq!(bits(&out), bits(&expected));
}
