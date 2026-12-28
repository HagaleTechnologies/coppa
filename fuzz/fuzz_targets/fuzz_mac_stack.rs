//! COP-310: MAC, beacon, transport, session, app PDUs and the app record stream.
//! Input: the bytes are parsed as each layer; the first byte also sets the
//! chunk size for the record stream.
#![no_main]
use coppa_protocol::app::AppPdu;
use coppa_protocol::app_stream::RecordReader;
use coppa_protocol::mac::{MacPdu, StationIdPayload};
use coppa_protocol::session::LinkCapabilities;
use coppa_protocol::transport::TransportPdu;
use libfuzzer_sys::fuzz_target;

fn layers(bytes: &[u8]) {
    if let Ok(t) = TransportPdu::from_bytes(bytes) {
        assert!(t.payload.len() <= bytes.len());
        if let Ok(a) = AppPdu::from_bytes(&t.payload) {
            assert!(a.payload.len() <= t.payload.len());
        }
    }
    let _ = StationIdPayload::from_bytes(bytes);
    let _ = LinkCapabilities::from_bytes(bytes);
    let _ = AppPdu::from_bytes(bytes);
}

fuzz_target!(|data: &[u8]| {
    for pdu in [MacPdu::from_bytes(data), MacPdu::from_floor_bytes(data)] {
        if let Ok(mac) = pdu {
            assert!(mac.payload.len() <= data.len());
            layers(&mac.payload);
        }
    }
    layers(data);
    let step = usize::from(data.first().copied().unwrap_or(1)).max(1);
    let mut reader = RecordReader::default();
    let mut records = 0;
    for chunk in data.chunks(step) {
        records += reader.push(chunk).len();
    }
    assert!(records <= data.len());
});
