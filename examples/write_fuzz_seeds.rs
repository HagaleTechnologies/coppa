//! Generate the committed COP-310 parser corpus. `--check` verifies it byte for byte.
use coppa_protocol::app::AppPdu;
use coppa_protocol::mac::{Callsign, MacPdu};
use coppa_protocol::outer_code::OuterPacket;
use coppa_protocol::transport::TransportPdu;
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
    let mut tci = vec![0u8; 64 + 512 * 4];
    for (i, value) in [0u32, 48_000, 3, 0, 0, 512, 1, 1, 0].iter().enumerate() {
        tci[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    seeds.push(("fuzz_tci", "rx_block.bin".into(), tci));
    // The committed smoke corpus keeps one representative per target to keep this
    // implementation slice at forty files. The other generated forms are checked
    // above and can be added as a separate corpus expansion.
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
