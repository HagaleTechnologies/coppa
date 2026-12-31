//! Generate the committed COP-310 parser corpus. `--check` verifies it byte for byte.
use coppa_protocol::app::AppPdu;
use coppa_protocol::mac::{Callsign, MacPdu};
use coppa_protocol::outer_code::OuterPacket;
use coppa_protocol::transport::TransportPdu;
use coppa_radio::tci_protocol::{self, SampleFormat, StreamHeader, StreamType};
use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds");
    let check = std::env::args().any(|a| a == "--check");
    let mut seeds: Vec<(&str, String, Vec<u8>)> = Vec::new();
    let call = Callsign::new("N0CALL").unwrap();
    let encoded = call.encode();
    assert!(Callsign::decode(&encoded).is_ok());
    seeds.push(("fuzz_callsign", "callsign.bin".into(), b"N0CALL-7".to_vec()));
    seeds.push(("fuzz_callsign", "encoded.bin".into(), encoded.to_vec()));
    for (i, packet) in coppa_protocol::outer_code::encode_block(1, b"hello", 16)
        .unwrap()
        .into_iter()
        .enumerate()
    {
        let bytes = packet.to_bytes().unwrap();
        assert!(OuterPacket::from_bytes(&bytes).is_ok());
        seeds.push(("fuzz_outer_packet", format!("packet-{i}.bin"), bytes));
    }
    let app = AppPdu::new_text(b"hello").to_bytes();
    assert!(AppPdu::from_bytes(&app).is_ok());
    let transport = TransportPdu::new_reliable(1, 1, 0, app).to_bytes();
    assert!(TransportPdu::from_bytes(&transport).is_ok());
    let mac = MacPdu::new_data(call.clone(), call, 0, transport).to_bytes();
    assert!(MacPdu::from_bytes(&mac).is_ok());
    seeds.push(("fuzz_mac_stack", "data.bin".into(), mac));
    let beacon = coppa_protocol::mac::StationIdPayload {
        callsign: "N0CALL".into(),
        grid: Some("FN20".into()),
        level: 1,
    }
    .to_bytes()
    .unwrap();
    assert!(coppa_protocol::mac::StationIdPayload::from_bytes(&beacon).is_ok());
    let beacon_mac = MacPdu::new(
        coppa_protocol::mac::MacFrameType::Beacon,
        Callsign::broadcast(),
        Callsign::new("N0CALL").unwrap(),
        0,
        beacon,
    )
    .to_bytes();
    assert!(MacPdu::from_bytes(&beacon_mac).is_ok());
    seeds.push(("fuzz_mac_stack", "beacon.bin".into(), beacon_mac));
    let caps = coppa_protocol::session::LinkCapabilities::default().to_bytes();
    assert!(coppa_protocol::session::LinkCapabilities::from_bytes(&caps).is_ok());
    seeds.push(("fuzz_mac_stack", "capabilities.bin".into(), caps));
    let ack = TransportPdu::new_ack(1, 1, 0).to_bytes();
    assert!(TransportPdu::from_bytes(&ack).is_ok());
    seeds.push(("fuzz_mac_stack", "ack.bin".into(), ack));
    let mut records = coppa_protocol::app_stream::chat_record("hi").unwrap();
    records.extend(coppa_protocol::app_stream::chat_record("there").unwrap());
    let mut reader = coppa_protocol::app_stream::RecordReader::default();
    assert_eq!(reader.push(&records).len(), 2);
    seeds.push(("fuzz_mac_stack", "records.bin".into(), records));
    let pdu = vec![42u8; 60];
    let id = coppa_protocol::floor_fragments::Identity::new(&pdu, 7).unwrap();
    let mut records = Vec::new();
    let mut rx = coppa_protocol::floor_fragments::Rx::default();
    for index in 0..id.count() {
        let tx = coppa_protocol::floor_fragments::Tx {
            id,
            data: pdu.clone(),
            index: index as u8,
            deadline: std::time::Instant::now(),
            keyed: false,
            failed_exchanges: 0,
        };
        let fragment = tx.frame_payload();
        let (parsed, n, bytes) =
            coppa_protocol::floor_fragments::Identity::parse(&fragment).unwrap();
        let _ = rx.push(parsed, n, bytes, 7);
        let mut record = vec![7];
        record.extend_from_slice(&fragment);
        records.extend_from_slice(&(record.len() as u16).to_le_bytes());
        records.extend_from_slice(&record);
    }
    seeds.push(("fuzz_floor_broadcast", "fragments.bin".into(), records));
    let mut broadcast = Vec::new();
    let mut receiver = coppa_protocol::broadcast_file::FileReceiver::new();
    for packet in coppa_protocol::broadcast_file::encode_file(b"CQ CQ DE N0CALL").unwrap() {
        assert!(receiver.push(&packet).is_ok());
        broadcast.extend_from_slice(&(packet.len() as u16).to_le_bytes());
        broadcast.extend_from_slice(&packet);
    }
    seeds.push(("fuzz_floor_broadcast", "broadcast.bin".into(), broadcast));
    let header = coppa_codec::ofdm::frame::CoppaHeader {
        version: 1,
        phy_mode: 0,
        frame_type: coppa_codec::ofdm::frame::CoppaFrameType::Data,
        bandwidth: 0,
        fec_type: 0,
        speed_level: 1,
        seq_num: 7,
        payload_len: 10,
        codewords: 1,
    };
    let header_bytes = header.to_bytes();
    assert!(coppa_codec::ofdm::frame::CoppaHeader::from_bytes(&header_bytes).is_some());
    seeds.push((
        "fuzz_ofdm_header",
        "header.bin".into(),
        header_bytes.to_vec(),
    ));
    let coded = coppa_codec::ofdm::header_fec::encode_header(&header);
    assert!(coppa_codec::ofdm::header_fec::decode_header(&coded).is_some());
    seeds.push(("fuzz_ofdm_header", "coded.bin".into(), coded));
    let ax = coppa_protocol::ax25::Ax25Frame {
        dest: coppa_protocol::ax25::Ax25Address {
            callsign: "APRS".into(),
            ssid: 0,
        },
        src: coppa_protocol::ax25::Ax25Address {
            callsign: "N0CALL".into(),
            ssid: 0,
        },
        digipeaters: vec![],
        info: b"CQ CQ DE N0CALL".to_vec(),
    }
    .to_bytes();
    assert!(coppa_protocol::ax25::Ax25Frame::from_bytes(&ax).is_some());
    seeds.push(("fuzz_ax25_link", "ax25.bin".into(), ax.clone()));
    let mut kiss = vec![1, 0xc0, 0];
    kiss.extend_from_slice(&ax);
    kiss.push(0xc0);
    seeds.push(("fuzz_kiss", "frame.bin".into(), kiss));
    let mut agw = vec![2, ax.len() as u8];
    agw.extend_from_slice(&ax);
    for kind in *b"RXMV" {
        let mut record = vec![0u8; 36];
        record[4] = kind;
        agw.extend(record);
    }
    seeds.push(("fuzz_agw", "record.bin".into(), agw));
    seeds.push((
        "fuzz_host_ports",
        "vara.bin".into(),
        b"\0\x01MYCALL N0CALL\rLISTEN ON\rCONNECT N0CALL W1AW\rBW2300\r".to_vec(),
    ));
    seeds.push((
        "fuzz_host_ports",
        "ardop.bin".into(),
        b"\x01\x01INITIALIZE\rMYCALL N0CALL\rARQBW 2000MAX\rARQCALL W1AW 5\r".to_vec(),
    ));
    seeds.push((
        "fuzz_host_ports",
        "frame.bin".into(),
        b"\x02\x01\0\x05hello\0\x03abc".to_vec(),
    ));
    let huffman = coppa_protocol::compression::HuffmanCodec::new().encode(b"CQ CQ DE N0CALL K");
    let compressed = coppa_protocol::compression::lz4_compress(&huffman);
    assert!(coppa_protocol::compression::lz4_decompress(&compressed).is_ok());
    seeds.push(("fuzz_decompress", "compressed.bin".into(), compressed));
    // COP-354: one valid 48 kHz float32 mono RX block for `fuzz_tci`. The
    // samples are exact binary fractions, so the bytes match on every platform.
    // `encode_tx_block` writes stream type 2, which the RX parser refuses.
    let header = StreamHeader {
        receiver: 0,
        sample_rate: 48_000,
        format: SampleFormat::Float32 as u32,
        codec: 0,
        crc: 0,
        length: 512,
        stream_type: StreamType::RxAudio as u32,
        channels: 1,
        count: 0,
    };
    let mut head = [0u8; tci_protocol::HEADER_LEN];
    header.write_to(&mut head);
    let mut rx_block = head.to_vec();
    for i in 0..512 {
        rx_block.extend_from_slice(&(((i % 32) as f32 - 16.0) / 32.0).to_le_bytes());
    }
    assert_eq!(
        tci_protocol::parse_rx_block(&rx_block, 48_000)
            .unwrap()
            .samples()
            .count(),
        512
    );
    seeds.push(("fuzz_tci", "rx_block.bin".into(), rx_block));
    // COP-335: the WebSocket and dashboard port. `fuzz_websocket` reads
    // `<selector><step><rest>`; the token and origin match its harness.
    let upgrade = |path: &str, origin: &str, auth: &str| {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Origin: {origin}\r\n{auth}\r\n"
        )
        .into_bytes()
    };
    let bearer = |token: &str| format!("Authorization: Bearer {token}\r\n");
    let masked = |first: u8, payload: &[u8]| {
        let key = [0x37, 0xfa, 0x21, 0x3d];
        let len = u8::try_from(payload.len())
            .ok()
            .filter(|n| *n < 126)
            .unwrap();
        let mut f = vec![first, 0x80 | len];
        f.extend(key);
        f.extend(payload.iter().zip(key.iter().cycle()).map(|(b, k)| b ^ k));
        f
    };
    let ws = |control: &[u8], rest: &[u8]| [control, rest].concat();
    let token = "fuzz0token0fuzz0token";
    let origin = "http://localhost:3000";
    let mut up = upgrade("/ws", origin, &bearer(token));
    up.extend(masked(0x81, br#"{"type":"status","id":1}"#));
    let requests = [
        r#"{"type":"mycall","callsign":"N0CALL","id":1}"#,
        r#"{"type":"connect","source":"N0CALL","destination":"W1AW","id":2}"#,
        r#"{"type":"disconnect","id":3}"#,
        r#"{"type":"send","data":"hello","id":4}"#,
        r#"{"type":"send","data":"aGVsbG8=","encoding":"base64","id":5}"#,
        r#"{"type":"send","data":"!!","encoding":"base64","id":6}"#,
        r#"{"type":"status","id":7}"#,
        r#"{"type":"spectrum","enabled":true,"id":8}"#,
        r#"{"type":"audio_level","enabled":true,"id":9}"#,
        r#"{"type":"log","enabled":true,"id":10}"#,
        r#"{"type":"monitor","enabled":true,"id":11}"#,
        r#"{"type":"listen","enabled":true,"id":12}"#,
        r#"{"type":"tune","id":13}"#,
        r#"{"type":"tune","seconds":5,"single_hz":1000,"id":14}"#,
        r#"{"type":"tune","seconds":-1,"id":15}"#,
        r#"{"type":"set_speed_level","level":"auto","id":16}"#,
        r#"{"type":"set_speed_level","level":3,"id":17}"#,
        r#"{"type":"set_speed_level","level":99,"id":18}"#,
        r#"{"type":"chat","text":"hi","id":19}"#,
        r#"{"type":"chat","text":" ","id":27}"#,
        r#"{"type":"chat_history","id":20}"#,
        r#"{"type":"file_offer","name":"a.txt","data":"aGk=","id":21}"#,
        r#"{"type":"file_offer","name":"a.txt","data":"!!","id":22}"#,
        r#"{"type":"file_accept","transfer_id":1,"id":23}"#,
        r#"{"type":"file_decline","transfer_id":1,"id":24}"#,
        r#"{"type":"file_cancel","transfer_id":1,"id":25}"#,
        r#"{"type":"nope","id":26}"#,
        "not json",
    ]
    .join("\n");
    let pad = b"GET / HTTP/1.1\r\nHost: x\r\nX-Pad: ";
    let mut frames = masked(0x89, b"p");
    frames.extend(masked(0x01, br#"{"type":"sta"#));
    frames.extend(masked(0x80, br#"tus","id":1}"#));
    frames.extend(masked(0x88, &1000u16.to_be_bytes()));
    for (name, bytes) in [
        ("short-head.bin", ws(&[0, 0], b"G")),
        (
            "malformed-head.bin",
            ws(&[0, 3], b"G\x01T / HTTP/1.1\r\n\r\n"),
        ),
        (
            "health.bin",
            ws(&[0, 3], b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n"),
        ),
        (
            "dashboard-get.bin",
            ws(&[0, 3], b"GET /?v=1 HTTP/1.1\r\nHost: x\r\n\r\n"),
        ),
        (
            "dashboard-head.bin",
            ws(&[0, 3], b"HEAD / HTTP/1.1\r\nHost: x\r\n\r\n"),
        ),
        (
            "wrong-method.bin",
            ws(
                &[0, 3],
                b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi",
            ),
        ),
        (
            "not-found.bin",
            ws(&[0, 3], b"GET /missing HTTP/1.1\r\nHost: x\r\n\r\n"),
        ),
        ("upgrade.bin", ws(&[0, 6], &up)),
        (
            "wrong-token.bin",
            ws(
                &[0, 6],
                &upgrade("/ws", origin, &bearer("fuzz0token0fuzz0WRONG")),
            ),
        ),
        (
            "bad-origin.bin",
            ws(
                &[0, 6],
                &upgrade("/ws", "http://evil.example", &bearer(token)),
            ),
        ),
        (
            "query-token.bin",
            ws(&[0, 6], &upgrade(&format!("/ws?token={token}"), origin, "")),
        ),
        ("no-token.bin", ws(&[0, 6], &upgrade("/ws", origin, ""))),
        ("head-under.bin", ws(&[0x10, 15 << 3 | 6], pad)),
        ("head-at.bin", ws(&[0x10, 16 << 3 | 6], pad)),
        ("head-over.bin", ws(&[0x10, 17 << 3 | 6], pad)),
        ("request-lines.bin", ws(&[1, 7], requests.as_bytes())),
        ("request-lines-state.bin", ws(&[13, 7], requests.as_bytes())),
        ("frames.bin", ws(&[2, 6], &frames)),
    ] {
        seeds.push(("fuzz_websocket", name.into(), bytes));
    }
    // COP-310's targets commit one representative each (that slice was held to
    // forty files); `fuzz_websocket` commits every seed below, because each
    // reaches a branch the others do not (docs/testing/full-ci.md, COP-335).
    let selected = [
        ("fuzz_callsign", "encoded.bin"),
        ("fuzz_outer_packet", "packet-0.bin"),
        ("fuzz_mac_stack", "data.bin"),
        ("fuzz_floor_broadcast", "fragments.bin"),
        ("fuzz_ofdm_header", "header.bin"),
        ("fuzz_ax25_link", "ax25.bin"),
        ("fuzz_kiss", "frame.bin"),
        ("fuzz_agw", "record.bin"),
        ("fuzz_host_ports", "vara.bin"),
        ("fuzz_decompress", "compressed.bin"),
        ("fuzz_tci", "rx_block.bin"),
        ("fuzz_websocket", "short-head.bin"),
        ("fuzz_websocket", "malformed-head.bin"),
        ("fuzz_websocket", "health.bin"),
        ("fuzz_websocket", "dashboard-get.bin"),
        ("fuzz_websocket", "dashboard-head.bin"),
        ("fuzz_websocket", "wrong-method.bin"),
        ("fuzz_websocket", "not-found.bin"),
        ("fuzz_websocket", "upgrade.bin"),
        ("fuzz_websocket", "wrong-token.bin"),
        ("fuzz_websocket", "bad-origin.bin"),
        ("fuzz_websocket", "query-token.bin"),
        ("fuzz_websocket", "no-token.bin"),
        ("fuzz_websocket", "head-under.bin"),
        ("fuzz_websocket", "head-at.bin"),
        ("fuzz_websocket", "head-over.bin"),
        ("fuzz_websocket", "request-lines.bin"),
        ("fuzz_websocket", "request-lines-state.bin"),
        ("fuzz_websocket", "frames.bin"),
    ];
    for (target, name, bytes) in seeds {
        if !selected.iter().any(|(t, n)| *t == target && *n == name) {
            continue;
        }
        let dir = root.join(target);
        let path = dir.join(name);
        if check {
            assert_eq!(
                std::fs::read(&path).unwrap_or_else(|_| panic!("missing {}", path.display())),
                bytes,
                "{} differs",
                path.display()
            );
        } else {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
    }
}
