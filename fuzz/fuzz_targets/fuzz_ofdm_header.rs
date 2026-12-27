//! COP-310: the OFDM frame header, as raw bytes, raw bits, hard-decision coded
//! bits and soft LLRs (finite values only; NaN LLRs belong to the DSP path).
#![no_main]
use coppa_codec::ofdm::{frame::CoppaHeader, header_fec};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() >= 6 {
        let _ = CoppaHeader::from_bytes(data[..6].try_into().unwrap());
    }
    let _ = CoppaHeader::from_bits(data);
    let bits: Vec<u8> = data
        .iter()
        .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
        .collect();
    let _ = CoppaHeader::from_bits(&bits);
    let _ = header_fec::decode_header(&bits);
    let llrs: Vec<f32> = data.iter().map(|&b| f32::from(b as i8) / 8.0).collect();
    let _ = header_fec::decode_header_soft(&llrs);
});
