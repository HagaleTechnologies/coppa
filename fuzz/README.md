# Production parser fuzzing

`fuzz/` is outside the workspace. The gated `Fuzz smoke` job runs all targets with fixed seed and run counts; `.github/workflows/fuzz-deep.yml` runs longer on manual dispatch.

Run `bash tools/ci/run-fuzz.sh install`, then `FUZZ_TARGETS=fuzz_mac_stack bash tools/ci/run-fuzz.sh smoke`. Regenerate seeds with `cargo run --example write_fuzz_seeds`; verify them with `cargo run --example write_fuzz_seeds -- --check`.

To replay a CI crash, download the `fuzz-crashes` artifact and run `fuzz/target/x86_64-unknown-linux-gnu/release/<target> <crash-file>`. The `_fuzzing` feature exposes forwarding functions for crate-private HDLC, FX.25 and IL2P decoders without altering normal builds.

`fuzz_websocket` reads `<selector><step><rest>`; the header comment in `fuzz_targets/fuzz_websocket.rs` explains the raw, lines and frames shapes. Its seeds carry the harness's token and origin, so change both together and regenerate with `write_fuzz_seeds`. `tests/full_ci_contract.rs` pins the short-head and 8 KiB-cap seeds.

## Parser inventory


| Parser (path) | Target |
|---|---|
| `Callsign::new`, `Callsign::decode` (`coppa-protocol/src/mac.rs:93`, `:148`) | `fuzz_callsign` (kept) |
| `OuterPacket::from_bytes`, `OuterBlockRx::insert` (`outer_code.rs:59`, `:134`) | `fuzz_outer_packet` (kept) |
| `MacPdu::from_bytes`, `MacPdu::from_floor_bytes` (`mac.rs:254`, `:259`) | `fuzz_mac_stack` |
| `StationIdPayload::from_bytes` (beacon, `mac.rs:357`) | `fuzz_mac_stack` |
| `TransportPdu::from_bytes` (`transport.rs:261`) | `fuzz_mac_stack` |
| `LinkCapabilities::from_bytes` (`session.rs:203`) | `fuzz_mac_stack` |
| `AppPdu::from_bytes` (`app.rs:357`) | `fuzz_mac_stack` |
| `RecordReader::push`, arbitrary chunk splits (`app_stream.rs:109`) | `fuzz_mac_stack` |
| `floor_fragments::Identity::parse`, `Rx::push` (`floor_fragments.rs:62`, `:152`) | `fuzz_floor_broadcast` |
| `FileReceiver::push` (`broadcast_file.rs:80`) | `fuzz_floor_broadcast` |
| `CoppaHeader::from_bytes`, `from_bits` (`coppa-codec/src/ofdm/frame.rs:309`, `:347`) | `fuzz_ofdm_header` |
| `header_fec::decode_header`, `decode_header_soft` (`ofdm/header_fec.rs`) | `fuzz_ofdm_header` |
| `Ax25Address::from_bytes`, `Ax25Frame::from_bytes` (`coppa-protocol/src/ax25.rs:122`, `:196`) | `fuzz_ax25_link` |
| `ax25::digipeat`, `is_ui`, `dedupe_key` (`ax25.rs:47`, `:67`, `:75`) | `fuzz_ax25_link` |
| HDLC: `HdlcDecoder`, `bit_unstuff`, `nrzi_decode` (`coppa-codec/src/hdlc.rs`) | `fuzz_ax25_link` via `coppa_codec::fuzzing` |
| FX.25: `find_tag`, `decode` (`coppa-codec/src/fx25.rs`) | `fuzz_ax25_link` via `coppa_codec::fuzzing` |
| IL2P: `decode`, the `Slicer` sync search (`coppa-codec/src/il2p.rs`) | `fuzz_ax25_link` via `coppa_codec::fuzzing` |
| `kiss_decode`, `KissDecoder::push`, arbitrary chunk splits (`coppa-host/src/kiss.rs:193`, `:299`) | `fuzz_kiss` |
| AGWPE record framing, `call`, `ui`, `monitor`, `WebGuard` (`agw.rs:32`, `:74`, `:101`, `:337-370`) | `fuzz_agw` (real `AgwServer` over loopback TCP) |
| `VaraCommand::parse`, `RigMode::parse` (`vara/protocol.rs:148`, `:85`) | `fuzz_host_ports` |
| `ArdopCommand::parse` (`ardop/protocol.rs:72`) | `fuzz_host_ports` |
| VARA and ARDOP command-line reader `read_command`, `WebGuard` (`vara/command.rs:196`, `ardop/command.rs:194`) | `fuzz_host_ports` (real handlers over loopback TCP) |
| `ardop::frame::decode_tnc_frame`, `read_host_frame`, ARDOP data handler (`ardop/frame.rs:52`, `:74`, `ardop/data.rs:57`) | `fuzz_host_ports` |
| `lz4_decompress` + `HuffmanCodec::decode`/`try_decode`, as the engine calls them (`compression/lz4.rs:19`, `huffman.rs:454`, `:526`; `coppa-engine/src/engine.rs:438-446`, `:1023`) | `fuzz_decompress` |
| WebSocket/dashboard request head: `read_head`, `classify`, `static_answer`, `HeadError::response` (`coppa-host/src/http_route.rs:118`, `:156`, `:182`, `:95`) | `fuzz_websocket` (real `WebSocketServer` over loopback TCP) |
| WebSocket handshake gate: `authorize_handshake`, `presented_tokens`, `token_eq` (`websocket.rs:1544`, `:1611`, `:1634`) | `fuzz_websocket` |
| WebSocket text requests: `WsRequest` decoding and every `WsClientMessage` arm with its `WsStatus` and `FileBoard` check (`websocket.rs:2076-2163`) | `fuzz_websocket` |
| TCI 2.1 wire parsers: `StreamHeader::parse`, `parse_tx_chrono`, `parse_rx_block` at 8, 12, 24 and 48 kHz, `parse_text` (`coppa-radio/src/tci_protocol.rs:60`, `:143`, `:111`, `:189`) | `fuzz_tci` |
