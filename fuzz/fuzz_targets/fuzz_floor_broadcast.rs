//! COP-310: floor fragment reassembly and broadcast-file reception.
//! Input: records `<len:u16 LE><bytes>`. A record is one floor fragment payload
//! (its first byte is the receiver's expected sequence) and one broadcast packet.
#![no_main]
use coppa_protocol::broadcast_file::FileReceiver;
use coppa_protocol::floor_fragments::{Identity, Receive, Rx, MAX_TRANSPORT};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut rx = Rx::default();
    let mut files = FileReceiver::new();
    let mut rest = data;
    while rest.len() >= 2 {
        let len = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
        let (record, tail) = rest[2..].split_at(len.min(rest.len() - 2));
        rest = tail;
        if let Some((&expected, fragment)) = record.split_first() {
            if let Some((id, index, bytes)) = Identity::parse(fragment) {
                if let Receive::Complete(pdu) = rx.push(id, index, bytes, expected) {
                    assert!(pdu.payload.len() <= MAX_TRANSPORT);
                }
            }
        }
        if let Ok(Some(file)) = files.push(record) {
            assert!(file.len() <= 1 << 20); // broadcast_file::LIMIT
        }
    }
});
