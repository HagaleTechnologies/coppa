//! Fuzz the pure TCI 2.1 command and audio block parsers.
#![no_main]
use coppa_radio::tci_protocol::{parse_rx_block, parse_text, parse_tx_chrono, StreamHeader};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = StreamHeader::parse(data);
    let _ = parse_tx_chrono(data);
    for rate in [8_000, 12_000, 24_000, 48_000] {
        let _ = parse_rx_block(data, rate);
    }
    let _ = parse_text(&String::from_utf8_lossy(data));
});
