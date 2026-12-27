//! COP-310: AX.25 frames, the digipeater helpers, and the HDLC, FX.25 and IL2P
//! decoders (through coppa-codec's `_fuzzing` forwarding functions).
#![no_main]
use coppa_codec::fuzzing as codec;
use coppa_protocol::ax25::{self, Ax25Address, Ax25Frame};
use libfuzzer_sys::fuzz_target;

fn bits_lsb(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|b| (0..8).map(move |i| (b >> i) & 1))
        .collect()
}
fn bits_msb(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
        .collect()
}
fn frame(bytes: &[u8]) {
    let _ = Ax25Address::from_bytes(bytes);
    let _ = Ax25Frame::from_bytes(bytes);
    let _ = ax25::is_ui(bytes);
    let _ = ax25::dedupe_key(bytes);
    if let Some(out) = ax25::digipeat(bytes, "WIDE1", 1) {
        assert!(out.len() <= bytes.len() + 7);
    }
}

fuzz_target!(|data: &[u8]| {
    frame(data);
    // Raw bit streams into the HDLC and IL2P receivers.
    let bits = bits_lsb(data);
    for f in codec::hdlc_frames(&bits) {
        assert!(f.len() <= data.len());
        frame(&f);
    }
    let _ = codec::hdlc_unstuff(&bits);
    let symbols: Vec<bool> = bits.iter().map(|&b| b != 0).collect();
    assert_eq!(codec::nrzi_decode(&symbols).len(), symbols.len());
    for f in codec::il2p_frames(&bits_msb(data)) {
        assert!(f.len() <= 2048);
    }
    if let Some(f) = codec::il2p_decode(data) {
        assert!(f.len() <= 2048);
        frame(&f);
    }
    if data.len() >= 8 {
        let _ = codec::fx25_find_tag(u64::from_le_bytes(data[..8].try_into().unwrap()));
    }
    // Structured: encode a fuzz-chosen frame, XOR up to 7 fuzz-chosen bytes in, decode.
    let Some((&control, rest)) = data.split_first() else {
        return;
    };
    let (flips, payload) = rest.split_at(usize::from(control & 7).min(rest.len()));
    let index = usize::from(control >> 3);
    let mut block = codec::fx25_encode(payload, index);
    for (i, &x) in flips.iter().enumerate() {
        let n = block.len();
        block[(i * 37) % n] ^= x;
    }
    if let Some(out) = codec::fx25_decode(&block, index) {
        assert!(out.len() <= block.len());
    }
    // Arbitrary received block: the AFSK receiver decodes whatever data + parity
    // bytes follow a matched tag, so also decode the raw input, zero-padded or
    // cut to this profile's block length. Unlike the codeword above, it can
    // carry more errors than the code corrects.
    let mut raw = rest.to_vec();
    raw.resize(block.len(), 0);
    if let Some(out) = codec::fx25_decode(&raw, index) {
        assert!(out.len() <= raw.len());
    }
    if let Some(mut packet) = codec::il2p_encode(payload, control & 0x80 != 0) {
        let n = packet.len() - 4;
        for (i, &x) in flips.iter().enumerate() {
            packet[4 + (i * 41) % n] ^= x;
        }
        if let Some(f) = codec::il2p_decode(&packet[4..]) {
            assert!(f.len() <= 2048);
        }
        for f in codec::il2p_frames(&bits_msb(&packet)) {
            assert!(f.len() <= 2048);
        }
    }
});
