#![no_main]
//! COP-354: the TCI 2.1 wire parsers coppad's radio link runs on bytes from a
//! TCI server (`coppa-radio/src/tci_protocol.rs`). Every input goes to the
//! three binary parsers and, as lossy UTF-8, to the text command splitter.
//! A rejection is normal; a panic or a broken invariant is the failure.
use coppa_radio::tci_protocol::{
    parse_rx_block, parse_text, parse_tx_chrono, StreamHeader, HEADER_LEN, MAX_BLOCK_SAMPLES,
};
use libfuzzer_sys::fuzz_target;

// The sample rates coppad negotiates with a TCI server.
const RATES: [u32; 4] = [8_000, 12_000, 24_000, 48_000];

fuzz_target!(|data: &[u8]| {
    if let Ok(header) = StreamHeader::parse(data) {
        let mut out = [0u8; HEADER_LEN];
        header.write_to(&mut out);
        assert_eq!(StreamHeader::parse(&out), Ok(header));
    }
    if let Ok(count) = parse_tx_chrono(data) {
        assert!((1..=MAX_BLOCK_SAMPLES).contains(&count));
    }
    for rate in RATES {
        if let Ok(block) = parse_rx_block(data, rate) {
            let length = block.header.length;
            assert!((1..=MAX_BLOCK_SAMPLES).contains(&length));
            assert_eq!(block.header.sample_rate, rate);
            assert_eq!(block.data.len(), length as usize * 4);
            assert_eq!(block.samples().count(), length as usize);
        }
    }
    let text = String::from_utf8_lossy(data);
    assert!(parse_text(&text).len() <= text.matches(';').count());
});
