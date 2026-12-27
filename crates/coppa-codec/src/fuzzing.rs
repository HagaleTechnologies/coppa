//! COP-310: forwarding-only entry points for `fuzz/`. Each function calls the
//! production decoder unchanged; none adds parsing logic of its own. Not a
//! stable API: enabled only by the `_fuzzing` feature.

/// Feed `bits` (low bit of each byte) through the HDLC decoder and return its frames.
pub fn hdlc_frames(bits: &[u8]) -> Vec<Vec<u8>> {
    let mut decoder = crate::hdlc::HdlcDecoder::default();
    for &bit in bits {
        decoder.process_bit(bit & 1);
    }
    decoder.take_frames()
}
/// HDLC bit unstuffing.
pub fn hdlc_unstuff(bits: &[u8]) -> Option<Vec<u8>> {
    crate::hdlc::bit_unstuff(bits)
}
/// NRZI decoding.
pub fn nrzi_decode(symbols: &[bool]) -> Vec<u8> {
    crate::hdlc::nrzi_decode(symbols)
}
/// Number of FX.25 correlation-tag profiles.
pub const FX25_PROFILES: usize = crate::fx25::PROFILES.len();
/// The FX.25 profile for a received correlation tag, as (data, parity) lengths.
pub fn fx25_find_tag(tag: u64) -> Option<(usize, usize)> {
    crate::fx25::find_tag(tag).map(|p| (p.data, p.parity))
}
/// Reed-Solomon encode `data`, zero-padded or truncated to the data length of
/// profile `index` (the production encoder asserts that exact length).
pub fn fx25_encode(data: &[u8], index: usize) -> Vec<u8> {
    let profile = crate::fx25::PROFILES[index % FX25_PROFILES];
    let mut data = data.to_vec();
    data.resize(profile.data, 0);
    crate::fx25::encode(&data, profile)
}
/// Reed-Solomon decode one FX.25 block under profile `index`.
pub fn fx25_decode(block: &[u8], index: usize) -> Option<Vec<u8>> {
    crate::fx25::decode(block, crate::fx25::PROFILES[index % FX25_PROFILES])
}
/// IL2P-encode an FCS-free AX.25 frame; the output starts with the 4-byte sync.
pub fn il2p_encode(frame: &[u8], max_fec: bool) -> Option<Vec<u8>> {
    crate::il2p::fuzz_encode(frame, max_fec)
}
/// Decode one IL2P packet that starts at its header (after the sync word).
pub fn il2p_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    crate::il2p::fuzz_decode(bytes)
}
/// Feed `bits` (MSB first) through the IL2P sync search and packet slicer.
pub fn il2p_frames(bits: &[u8]) -> Vec<Vec<u8>> {
    crate::il2p::fuzz_frames(bits)
}

#[cfg(test)]
mod tests {
    #[test]
    fn il2p_round_trip_offsets() {
        let frame = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/il2p/ui-max.ax25"
        ))
        .unwrap();
        for max in [false, true] {
            let enc = super::il2p_encode(&frame, max).unwrap();
            assert_eq!(&enc[..4], &[0x55, 0xf1, 0x5e, 0x48]);
            assert_eq!(super::il2p_decode(&enc[4..]).unwrap(), frame);
            let bits: Vec<u8> = enc
                .iter()
                .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
                .collect();
            assert_eq!(super::il2p_frames(&bits), vec![frame.clone()], "max={max}");
        }
    }
    #[test]
    fn fx25_round_trip_every_profile() {
        for index in 0..super::FX25_PROFILES {
            let block = super::fx25_encode(b"N0CALL", index);
            let data = super::fx25_decode(&block, index).unwrap();
            assert_eq!(&data[..6], b"N0CALL", "profile {index}");
            assert!(data[6..].iter().all(|&b| b == 0), "profile {index}");
        }
    }
}
