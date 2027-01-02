# Changelog

Release notes for the coppa workspace. Each release states four version
numbers separately, because they move independently:

- **Crate version**: the semver of every workspace crate and of `coppa --version`.
- **Air-protocol version**: the on-air format, carried in the PHY and MAC
  headers. `docs/SPEC.md` §0.3 states what version 1 freezes.
- **Host-API version**: the TCP command port and WebSocket API
  (`docs/HOST-API.md`).
- **C ABI version**: `coppa.h` and the `coppa-ffi` library
  (`docs/DECISIONS/2026-11-03-c-abi-versioning.md`).

Older releases have no entry here. Their on-air breaks are listed in
`docs/SPEC.md` §0.1.

## Unreleased: 0.25.0

- COP-408: coppad now gets its own data through to a floor-negotiated peer that keeps its send backlog full, as the library `Link` has since COP-385. When OFDM peer data arrives while coppad's own data waits, coppad keys one data frame where its ACK would go, keys the ACK once the peer answers, and holds again, so the two directions alternate one frame at a time. Before, none of 600 queued bytes crossed in 360 s, against a streaming `Link` or another coppad. Now they cross in about 57 s against a streaming `Link` and about 17 s between two coppads, on the noiseless cable at level 2. coppad's R1 hold also covers an OFDM frame still arriving before any peer data decoded, so a long first turn frame is not keyed over. v1 (OFDM-only) and `rs12-6` sessions take no turns. No public Rust API is added or removed. No wire change.
- COP-407: a coppad at a high speed level no longer keys its own data over a slightly slower peer's next frame on a floor-negotiated session. After OFDM peer data, the R1 hold now never ends before the peer's next frame header could decode (this station's turnaround and ACK, the peer's turnaround up to 1.5 s, and the profile's header lead-in, 0.19 s on `hf_standard`), plus a 350 ms latency allowance and twice the local PTT pre-delay. At level 8 with 1.5 s turnarounds the spare past that header decode on the noiseless cable is now 333.75 ms, with or without the default 50 ms pre-delays; before it was 187.5 ms with no PTT delays and 87.5 ms with the defaults, and a peer turning around in 1.8 s let the hold lapse or the station key over its next frame. The hold grows only at levels 5 to 8 with a local turnaround near 1.5 s, by up to about 0.25 s (level 8 with the default pre-delays: 4.03 s instead of 3.79 s). The default 500 ms turnaround, levels 1 to 4 and the library `Link` are unchanged. The 350 ms is not calibrated against a real-time R1 exchange (`docs/LIMITATIONS.md`). Rust API, additive: `coppa_protocol::modem::airtime::header_lead_in_s`. No wire change.
- COP-409: a held library `Link` sends its OFDM ACK when a due retry would switch to the floor, leaving the retry for after the R1 hold. This avoids an eight-second floor frame taking an R4 turn after two lost turns. New public Rust query: `FloorController::would_timeout_select_floor`. No wire, host-API or C ABI change.
- COP-385: a library `Link` whose peer keeps its send backlog full now gets its own data through. Before, rule R1 held the Link's data while the peer's data kept arriving, so on a clean level 4 cable none of 600 queued bytes crossed in 30 minutes. Now, when OFDM peer data arrives while the Link's own data waits, the Link keys one data frame where its ACK would go, sends the ACK once the peer answers, and holds again, so the two directions alternate one frame each. 600 bytes queued 120 s into the peer's stream now arrive about 22 s later (18 to 53 s when queued on the connection tick), and with both backlogs full each direction gets about half of the channel. Finite two-way transfers at level 1 can take up to 16% longer. coppad takes turns since COP-408. COP-385 itself added no public Rust API. No wire change.
- COP-406: a slow coppad no longer keys its own data over the peer's next frame after an outer-coded block ACK on a floor-negotiated session. After an outer-coded packet, the R1 hold now counts both copies of the block ACK and the wait until the burst's estimated end, when that ACK keys. A level 1 coppad that decodes the last of twelve level 8 outer packets with 1.5 s turnarounds holds 6.12 s instead of 4.76 s; before, its queued data keyed 0.97 s into the peer's next frame. With the last six packets erased it holds 8.49 s from the sixth packet, and level 2 at both ends holds 7.10 s instead of exactly 5.73 s. Plain `Data`, floor fragments and the library `Link` keep their holds. Default sessions (capabilities `0xc7`, outer coding off) are unaffected. Rust API, additive: `PeerDataAck` and `ofdm_peer_data_hold_acked`; `ofdm_peer_data_hold` is unchanged. No wire change.
- COP-405: a slow coppad no longer keys its own data over a faster peer's next frame on a floor-negotiated session. After OFDM peer data, the R1 hold now also counts the time this station's ACK outlasts the peer's frame. A level 1 coppad that decodes one level 8 codeword with 1.5 s turnarounds holds for 4.76 s instead of 3.79 s; before, its queued data keyed 0.58 s before the peer's next frame could start. When the ACK is no longer than the peer's frame the hold is unchanged (5.73 s for one level 2 codeword at the default turnaround). The library `Link` answers at the level it heard, so its holds do not change. Rust API, breaking: `coppa_protocol::floor_controller::ofdm_peer_data_hold` takes a new third argument, `ack_level`, the level the local ACK keys at. Pass the decoded `level` to keep the 0.24.0 result. No wire change.

## Unreleased: 0.24.0

- COP-307: the library `Link` can change its OFDM data speed level with the channel during a session. Rust API, breaking: `LinkConfig` gains the public field `adaptive_speed_level` (default `false`). A struct literal must name it or end with `..LinkConfig::new(callsign)`. With it on, a link starts each session at `engine.speed_level`, follows the recommendation on its peer's session ACKs (SPEC §18.3) within the OFDM profile it started on, and drops one level per unanswered OFDM window once engaged. A peer that sends bare ACKs leaves the level fixed. The robust floor and its recovery probe still take precedence. `Link::tx_speed_level()` reads the level of the last OFDM data frame keyed. Either way, the link's session ACK to an OFDM data frame now carries that frame's recommendation, so an adaptive coppad can adapt against a Link. Air protocol: unchanged (version 1; the byte is the existing optional §18.3 byte). Host API: unchanged. C ABI: 1.4, adding `coppa_link_config_v2_t`, `coppa_link_new_v2` and `coppa_link_tx_speed_level`. Set `base.struct_size` to `sizeof(coppa_link_config_v2_t)` and `adaptive_speed_level` to 0 or 1; `coppa_link_new` and `coppa_link_config_t` are unchanged and build a fixed-rate link. Check `coppa_abi_version()` for 1.4 or later before calling the new functions. Acceptance is on a clean virtual cable only (`docs/LIMITATIONS.md`).
- COP-347: an idle streaming receiver no longer allocates on every pushed chunk. Before, `StreamingReceiver::push_samples`, and so `CoppaCore::push_samples` and `coppa_engine_feed_samples`, made 6 heap allocations per push on `hf_standard` and 3 on `vhf_wide` while it heard only noise: 300 and 150 per second at 960-sample chunks. `StreamingFir`, `DecimatingFir` and `SyncDetector` now keep their per-call buffers, so steady-state idle receive makes none, and each receiver keeps about 13 KB of them at that chunk size. Decoded frames are unchanged. No public Rust API is added or removed, and the air-protocol, host-API and C ABI versions do not change.

## Unreleased: 0.23.0

- COP-348: the AFSK 1200 TNC's FX.25 receiver no longer allocates on every bit while a block is pending. Eight 100-byte FX.25 frames now make 507 allocation events on a fresh receiver instead of 84 189, and Reed-Solomon correction allocates nothing. Decoded frames are unchanged. A coppa-bench test fails when the count reaches 1 200, and `coppa-bench efficiency` gains an `afsk-fx25-rx` row. No public Rust API is added or removed.
- COP-314: Rust API, breaking. The crates now hold only code the modem runs: legacy code that no transmit or receive path called is deleted. Removed from `coppa-dsp`: the `carrier_recovery` module (`CostasLoop`), the `timing_recovery` module (`GardnerTimingRecovery`, `cubic_interpolate`) and the `filter` module (`RrcFilter`, `NormMode`); use `coppa_dsp::fir` for filtering. Removed from `coppa-codec`: `BpskModem`, the `Modem` trait and the variant-less `CodecError` with its `error` module; `BpskMapper` stays. Removed from `coppa-protocol`: the `fec::convolutional` module (`ConvEncoder`, `ViterbiDecoder`), the pre-OFDM `frame` module with its `Frame` re-export, and the eight `ProtocolError` variants only `Frame` returned (`FrameDataTooLong`, `FrameBitsTooShort`, `SyncBitsTooShort`, `SyncNotFound`, `SyncNotFoundEitherPolarity`, `FramePayloadTooShort`, `FrameTruncated`, `FrameCrcMismatch`). The root `coppa` package re-exports these crates and loses the same items. `cargo bench --bench throughput` drops the `rrc_filter_4096`, `conv_encode_128bits`, `viterbi_decode_128bits`, `bpsk_modulate_128bits` and `bpsk_demodulate_64bits` groups and keeps `engine_encode`, `engine_decode`, `agc_4096_samples`, the three FIR groups, `fft_256` and `fft_1024`. To produce audio, use `coppa_engine::CoppaCore`, or `coppa_codec::ofdm::coppa_modem::CoppaModem` with `BpskMapper`. The transmitted audio does not change, and the air-protocol, host-API and C ABI versions stay the same.

## Unreleased: 0.22.0

- COP-361: a long-running receiver no longer leaves a sync plateau open in digital silence. `SyncDetector` kept the rounding error of every sliding-sum update since its last exact sum, so after hours of input the COP-279 silence recheck could stop firing. After 6 h of a steady tone, a clean frame followed by exact zeros left the plateau open for 3 of 8 measured tones. The detector now re-adds its sums exactly every 8192 windows (0.17 s of input on the raw front end, 0.68 s on the HF pre-filtered one), with no measurable throughput cost. No public Rust API is added or removed.
- COP-378: coppad's TCI client no longer loses its last `TRX:0,false;` when it closes. Before, a keyed client that was dropped could close its socket while the server's last reply was still unread; Linux then reset the connection and discarded the unkey if it had not left the host yet, although the send had succeeded. The client now sends its Close and reads until the server's Close, the end of the connection or 1 s, on shutdown, on a reconnect and when startup is abandoned. No public Rust API is added or removed.
- COP-395: coppad now tries to unkey a TCI radio when it stops while the TCI link is down. Before, a SIGTERM during the reconnect wait after a keyed session was lost made coppad exit at once with no socket to carry `TRX:0,false;`, so the radio could stay keyed. If the lost session may have keyed the radio, the client now makes one connection (at most 2 s to open) that sends `TRX:0,false;`, repeats it if `READY;` arrives within 750 ms, and closes; coppad waits up to 5 s for this before it exits. A keyed reconnect that sent its unkey and then failed, for example on an unsupported audio rate, now closes its socket with a Close handshake instead of dropping it, so Linux does not reset away the unkey. An unreachable or unresponsive server can still leave the radio keyed. New public item in `coppa-radio` (feature `tci`): `TciClient::shutdown`.
- COP-343: `CpalSource::new`, `CpalSource::from_device`, `CpalSink::new` and `CpalSink::from_device` now report the rate their stream runs at. Before, on a device that lacks the requested rate, `sample_rate()` returned the requested rate while the stream ran at the nearest rate the device offers. On a device that offers only 44100 Hz, a 48000 request reported 48000. A sink built that way also timed `playback_progress` at the requested rate. They now match `with_options`. coppad, the TNC and the CLI open audio through `LiveSource` and `LiveSink`, which were not affected. No public Rust API is added or removed.
- COP-379: the Python binding (`bindings/python`) refuses a `turnaround_ms` outside 0..4294967295. `coppa.Link` raises `ValueError: turnaround_ms 4294967296 outside 0..4294967295` before it calls `coppa_link_new`. Before, ctypes kept the low 32 bits, so 4294967296 opened a link with the 500 ms default and -1 opened one with a 4294967295 ms turnaround that never let it answer a call. Values 0..4294967295 still reach the library unchanged. No Rust, C ABI or host-API change.
- COP-300: stations on different compression profiles now exchange session data intact. Before, an `HF_STANDARD` coppad in a session with an `HF_ROBUST` or `EMERGENCY` coppad, or with a default library `Link`, sent every frame the envelope shrank as compressed bytes starting `0xFE`. The compression-off host received those bytes as mail and the session stalled: of a 2,000-byte uppercase text, the host received the first frame as a 936-byte envelope and then nothing. coppad and the library `Link` now advertise the CONNECT capability `compression` bit (flags bit 0) from their engine, and send every session frame raw when the negotiated bit is clear (`docs/SPEC.md` §15.5). A default coppad's capabilities change from `00c8010208c600` to `00c8010208c700` (new §21 row P31). Two compressing stations still compress. A mixed pair pays airtime: those 2,000 bytes take 3 raw frames instead of 2 compressed ones. A compressing station from before this release still sends the envelope, so the compressing side of a mixed pair must be updated. Sessionless frames keep the station's own configuration. New public items in `coppa-engine`: `CoppaCore::encode_uncompressed_with_level_and_codewords`, `CoppaCore::encoded_payload_len_uncompressed` and `TransmitHalf::encode_uncompressed_with_level_and_codewords`. The air-protocol, host-API and C ABI versions do not change.
- COP-373: A full VARA-style data port now reclaims a finished sender even when its TCP writer stalls, allowing a newcomer to take the slot within about 1 s. Excess connections in a burst each close within about 1 s of arrival. Eviction allows up to 50 ms for queued data to drain, then may discard it.
- COP-363: the Python binding (`bindings/python`) refuses a `speed_level` outside 0..255. `coppa.Link` raises `ValueError: speed_level 260 outside 0..255` before it calls `coppa_link_new`. Before, ctypes kept the low 8 bits, so 260 opened a link at level 4, 512 opened one at the profile's default, and -1 failed with an error naming level 255. Levels 0..255 still go to the library, which refuses unknown ones as before. No Rust, C ABI or host-API change.
- COP-356: coppad no longer stops when a TCI radio refuses transmit (`TX_ENABLE:0,false`) on a resampled stream. Before, a transmission of about 2 s, such as `TUNE 2`, on a server that confirmed 8000, 12000 or 24000 Hz made coppad log `Audio output failed; TX output stopped error=audio output stalled while finalizing resampled tail` and exit with status 1 about 10 s later. While coppad holds no accepted key, a full TCI transmit queue now drops further audio at once. The transmission still fails after 5 s without playback, as before, and the radio is never keyed. No public Rust API is added or removed.
- COP-331: the KISS TNC's digipeater (`coppa tnc --digipeat`) no longer repeats a frame longer than 1024 bytes without FCS, the limit host frames already have. Before, such a frame heard on air was repeated whole, and one longer than 30 s of airtime was keyed for 30 s and cut mid-frame. It now logs `TNC digipeater frame SRC>DEST is longer than 1024 bytes; not repeated` at WARN with `bytes` and `max_bytes`, and PTT is not keyed. The frame still reaches KISS and AGWPE clients. No public Rust API is added or removed.
- COP-337: coppad's VARA-style data port gives back the slot of a connection its host closed. Before, a station that receives nothing, such as the sending side of a one-way transfer, refused every data connection after 16 open-and-close cycles, until it wrote to the stale clients or restarted. A 17th data connection now closes the oldest connection whose host has finished sending (a full close or a half-close) and takes its slot; a half-closed host still receives data until then. With 16 hosts still sending, the 17th data connection is closed within about 1 s instead of at once. Each such close logs `Data port full; closing its oldest connection whose host has finished sending` at INFO. `docs/HOST-API.md` states the rule. No public Rust API is added or removed, and the Host-API version is unchanged.
- COP-299: the KISS TNC hears another station's packet from its lead-in. Its channel-busy flag, which host frames and digipeater repeats wait on, now also reads busy while the AX.25, FX.25 or IL2P receiver hears a packet: from the fourth HDLC flag in a row, or the fourth byte of an IL2P `0x55` lead-in, until the frame ends. Measured on modulator audio: an 800 ms AFSK 1200 packet reads busy 45 ms after it starts (237 ms before), and 63 ms and 113 ms G3RUH 9600 packets read busy 24 ms after they start (never before). Ten minutes of white noise read busy at most 0.03 percent of the time. New public items in `coppa-codec`: `afsk::Demodulator::carrier_detected`, `g3ruh::Demodulator::carrier_detected` and `il2p::Demodulator::carrier_detected`. Crate, air-protocol, host-API and C ABI versions do not change.
- COP-330: the KISS TNC (`coppad --tnc`, `coppa tnc`) no longer keeps running deaf when its sound card disappears. When the audio input or output stream fails after `TNC ready.`, it logs `Audio device lost; stopping the TNC so its supervisor can restart it` at ERROR, releases PTT if a frame is keyed or queued, and exits with status 1 (`Error: audio input device lost` or `Error: audio output device lost`). The line `Audio input lost; the TNC no longer receives` is gone. An xrun is still not fatal. If teardown hangs on the vanished device, `coppad --tnc` exits 1 after 5 s and `coppa tnc` stops waiting for its audio threads after 5 s. No packaged unit runs the TNC; `docs/TNC.md` says how to run it under a supervisor that restarts it. No public Rust API is added or removed.

This release also includes TCI audio, PTT and frequency control (COP-282).
See the [0.21.0 notes](#unreleased-0210) for its configuration.

- COP-335: gated CI also fuzzes the WebSocket and dashboard port: the HTTP request head read before the token check, the handshake gate, and every WebSocket text request. No API change.
- COP-280: a WebSocket client can send one file of up to 65,536 bytes to
  the session peer, and the peer's client accepts or declines it. New
  requests `file_offer` (name and base64 `data`), `file_accept`,
  `file_decline` and `file_cancel`; new reliable pushes `file_offer`,
  `file_state`, `file_progress` and `file_complete`, the last carrying the
  whole file as base64 once the receiver's SHA-256 check passes. `status`
  gains an optional `files` array listing live transfers. Both stations need
  coppad 0.22.0 with `[host] websocket_enabled = true` (`status.chat` is
  `true`). One transfer each way at a time; an offer nobody answers ends as
  `unanswered` after 120 s, which is also the only sign of a 0.11.0 to
  0.21.0 peer. coppad sanitises file names, writes nothing to disk and keeps
  no copy. File data alternates one segment each with host data, chat still
  goes next, and file bytes are not counted in `BUFFER`. The five
  `FileTransfer` records and vectors A05 to A11 are in SPEC §23.9; the
  choices are in ADR-016 and the gaps in `docs/LIMITATIONS.md`.
- **Rust API, breaking for exhaustive matches and struct literals:** new
  `HostEvent::FileOffer`, `FileAccept`, `FileDecline` and `FileCancel`
  variants, new `WsClientMessage` and `WsServerMessage` file variants, a new
  `files` field on `WsServerMessage::Status`, and the new
  `coppa_host::websocket::FileBoard`, `FileSummary`, `FileOfferEntry`,
  `FileDirection` and `FileTransferState` types. `coppa-protocol` adds the
  `app_file` module and four `ProtocolError` variants, and
  `app_stream::DeliveryTracker` becomes generic, `DeliveryTracker<T = u64>`,
  so existing `DeliveryTracker` uses still compile.
- **New dependency:** `sha2` 0.10.9 (`MIT OR Apache-2.0`, no default
  features) in `coppa-protocol`. 0.11 needs Rust 1.88, above the 1.85.0 MSRV.
- COP-342: fixes in the Kotlin sample (`bindings/kotlin-sample`), for app
  authors who copied its files. `CoppaEngine` and `CoppaLink` refuse a
  `speedLevel` outside 0..255 instead of wrapping it to another level.
  `ModemPump.stop()` waits for the worker even if the calling thread is
  interrupted, and leaves the interrupt set. `DeadlineBench` stops both
  pumps during shutdown and reports `clockSetup` exceptions even if polling
  has ended.
  `LinkExercise` no longer calls `ByteArrayOutputStream.toString(Charset)`,
  which Android has only from API 33. The README example waits for
  `LinkEvent.Connected` before `send`. `tools/ffi/install-gradle.sh` and
  `tools/ffi/install-android-ndk.sh` now replace an earlier install in the
  same directory instead of failing.
- COP-368: the connected-session speed-level controller is measured.
  `COPPA_CL_SESSION=1 cargo run -p coppa-bench --release --example
  closed_loop_arq` runs 20,000-byte stop-and-wait transfers through a real
  `ArqTx` and `SessionRateControl` over a real `CoppaCore` and
  `PersistentChannel` link, adaptive against fixed levels 1 to 8, on seven
  channels (AWGN 30, 20 and 15 dB, AWGN 30 to 15 dB at 60 s, Watterson Good,
  Moderate and Poor at 24 dB) and ten seeds (BENCHMARKS.md, "COP-305:
  connected-session speed-level adaptation"). Decision D8 of the COP-305 plan
  failed, so `[session] adaptive_speed_level` stays `false`.
  No public Rust API is removed; `coppa-bench` gains the `session_rate`
  module.
- COP-305: a connected session can change its speed level with the
  channel. Every session ACK that answers an OFDM frame now carries one
  payload byte, the receiver's recommended level for that frame (SPEC
  §18.3); an ACK to a floor frame or fragment carries none. coppad sends it
  whatever its own settings. The new restart-only key
  `[session] adaptive_speed_level` (default `false`) makes this station act
  on it: new segments climb one level per ACK that recommends more and drop
  at once to a lower recommendation, and a retransmission may step down one
  level per unanswered window before its retry budget is spent, only to a
  level that holds the segment at its codeword count. A pinned level, the
  low-rate floor and COP-68 fade hold still take precedence, and the
  controller is off on HF_NARROW and under RS(12,6) fade protection. With
  the key on, `status.speed_level` and the `speed_level` push move during a
  session, and the engine returns to its sessionless level when the session
  ends. The key ships off: the COP-368 benchmark did not pass Decision D8
  (`docs/LIMITATIONS.md`).
  A peer that sends no recommendation (the library `Link`, coppad before
  0.22.0) leaves the session at a fixed level. A channel-monitor `ack`
  message for a session ACK shows `payload_bytes` 8 instead of 7 when a
  0.22.0 peer answers an OFDM frame. New public type
  `coppa_ml::SessionRateControl`.
- **Crate version:** 0.22.0. Minor bump over 0.21.0 for the `coppa-host`
  enum and struct changes above.
- **Air-protocol version:** 1, unchanged. The new records use the existing
  `AppProtocol::FileTransfer` id on stream 1, which older receivers skip by
  length (SPEC §23.5 rule 3). No capability bit is added. The COP-305 ACK
  byte is the optional suggestion SPEC §18.3 already allowed; older
  receivers keep it as payload and ignore it (§18.4).
- **Host-API version:** 1, unchanged. The file requests, pushes and the
  `status.files` field are additive. COP-305 changes only the monitor
  `payload_bytes` of a session ACK.
- **C ABI version:** unchanged.

## Unreleased: 0.21.0

- COP-282: `coppad` gains `[audio] backend = "tci"`, `[radio] tci_address` and TCI PTT behind the `tci` feature, which release binaries include. Receive and transmit audio, PTT and fresh `FREQ` reads share one WebSocket. `coppa_radio::tci_protocol` and feature-gated `coppa_radio::tci` are new, and `PttControl::query_frequency` is a provided method. Host-API, air-protocol and C ABI versions are unchanged.

- COP-290: a warm level 4 frame makes 25 allocation events to encode and
  253 to decode, down from 361 and 3,204, and the 44.1 kHz resamplers make
  none in steady state. New public methods, all additive:
  `coppa_dsp::fft::FftProcessor::forward_into`, `inverse_into` and
  `scratch_len` transform into a caller's buffer with a caller's scratch, and
  `coppa_codec::traits::ConstellationMapper::demap_soft_into` (a provided
  method, so other implementors compile unchanged) appends LLRs to a caller's
  vector. All are bit-identical to the allocating methods. A `coppa-bench`
  test fails when either level 4 count reaches its budget (40 and 300). The
  wire format and the C ABI are unchanged.
- COP-176: two image packages and one new daemon key. `contrib/digipi/`
  holds a DigiPi launcher, systemd unit, config template and installer; the
  three Linux release archives now carry it, and
  `docs/tutorials/digipi.md` is the guide. `contrib/buildroot/package/coppa/`
  is a Buildroot package for the X6100 image that installs the armv7 release
  binary and starts coppad at boot, receive only (`docs/tutorials/x6100.md`);
  `release.py buildroot-hash` writes its hash file from the published
  archive. The new `[host] websocket_allow_address_origin` key (off by
  default, restart-only) lets a browser open the dashboard by the IP address
  and port the connection reached, for a phone on the radio's Wi-Fi; host
  names and `https` never match it, and the token is still required. Neither
  package has run on its device, and neither has been offered upstream yet
  (`docs/tutorials/upstream-packages.md`). Host-API version: the WebSocket
  handshake accepts one more origin form when the key is on; nothing else
  changes.
- COP-310: gated CI now runs fixed-seed fuzz smoke across production
  over-the-air and host-port parsers. Removed legacy `fuzz_frame_parse` and
  `fuzz_viterbi` targets. A non-default, doc-hidden `_fuzzing` feature exposes
  codec decoders to `fuzz/` without changing the default API.
- COP-171: each release also carries coppa's C library for phone apps, built
  in CI from the tag. `coppa-ffi-<version>-ios.xcframework.zip` holds
  `CoppaFFI.xcframework` (static libraries for arm64 iOS devices and the arm64
  simulator, iOS 15.0 or later, module `CoppaFFI`), and
  `coppa-ffi-<version>-android.aar` holds the shared library for arm64-v8a and
  x86_64 (API 24 or later, 16 KB page aligned). The new release jobs "Build
  the iOS XCFramework" and "Build the Android AAR" check every library with
  `tools/ffi/mobile.py` (architecture, platform, minimum OS, SONAME, linked
  libraries and exports against `coppa.h`), and `publish` now expects ten
  archives. The C ABI stays 1.3 and the wire format is unchanged. The Kotlin
  sample (`bindings/kotlin-sample/lib`) binds the library with JNA, runs the
  encode/decode and link exercise, keeps coppa off the audio thread with
  `ModemPump`, and measures a paced 2 KB transfer with 20 ms callbacks on a
  desktop JVM; ci.yml runs its tests on every pull request. Its Android app
  and the Swift sample are not in this release yet, and no phone has run the
  libraries (COP-340).
- COP-309: the library link (`coppa_engine::link::Link`, `coppa_link_*` and
  `coppa.Link`) can hold a call while another station is on the air. The
  link feeds the receive audio it already gets to the same busy detector
  coppad uses, so an app can read the channel state and opt into a bounded
  wait before its CONNECT request keys. The wait is off by default; an app
  that sets nothing keys as before. A positive bound holds the opening
  CONNECT_REQ and its retries while the channel reads busy, and, after a
  busy-to-clear reading, until it has read clear for the turnaround plus
  500 ms (1 s at the default turnaround). A channel that never read busy adds
  no delay. The bound counts from the dial time. If it runs out while the
  first request is still held, the call ends with one `Disconnected` event
  with reason `ChannelBusy` and nothing is keyed; if a retry is held when it
  runs out, the reason is `HandshakeFailed`. Replies (CONNECT_ACK, CFM and
  ACKs) never wait. The handshake timeout of a held first request starts when
  it keys. The detector needs about 250 ms of disagreeing audio to change
  state and keeps its last reading while the link transmits; its limits are
  in `docs/OPERATING.md` ("Busy lines on the command port"). See ADR-011.
- **Rust API, source-breaking for struct literals:** new `LinkConfig::busy_wait:
  Duration` field (`LinkConfig::new` sets `Duration::ZERO`, off); code that
  builds `LinkConfig` with a struct literal adds `busy_wait: Duration::ZERO`
  to keep its current behaviour. New `Link::channel_busy()`,
  `Link::set_busy_wait(Duration)` (applies to the next successful `connect`)
  and `DisconnectReason::ChannelBusy` (the enum is non-exhaustive).
- **C:** `coppa_link_set_busy_wait(link, bound_ms)` (a `uint32_t` in ms;
  0 = off) and `coppa_link_channel_busy(link)` (1 busy, 0 clear, or a
  negative error), plus `COPPA_LINK_REASON_CHANNEL_BUSY` (6).
  `coppa_link_config_t` keeps its layout; ABI 1 freezes it, so the wait is a
  setter.
- **Python:** `coppa.Link(..., *, busy_wait_ms=0)` takes an int from 0 to
  4294967295 (`ValueError` outside it, `TypeError` for a non-int), the
  read-only `Link.channel_busy` bool, and `DisconnectReason.CHANNEL_BUSY`.
  The binding now needs ABI 1.3 and refuses an ABI 1.2 library.
- **Crate version:** 0.21.0. Minor bump over 0.20.0 for the `LinkConfig`
  field above.
- **Air-protocol version:** unchanged.
- **Host-API version:** 1, unchanged.
- **C ABI version:** 1.2 to 1.3 (COP-309), compatible additions only: the two
  functions and reason 6. No existing function, struct layout or constant
  changed, so binaries built against 1.2 keep working, and a link reports
  reason 6 only after the app sets a positive wait.

## Unreleased: 0.20.0

- COP-136: `coppa-bench compare hardware` drives two running coppad stations
  wired through an external channel simulator and appends each trial to
  `results/compare/hardware.csv`, with the same seeds, payloads and scoring as
  the library and black-box rows. The comparison page gains a "Hardware
  simulator" region, which reads "Not recorded yet." because no simulator
  run has been made. `docs/testing/hardware-matrix.md` is the run book for the
  IONOS matrix, the VHF-FM two-rig test and the HF NVIS test with Pat. No
  public API outside `coppa-bench` changes (`coppa-bench` is not
  semver-checked).

- COP-329: coppad now refuses the WebSocket example token once printed in
  `docs/OPERATING.md` with `[host] websocket_token is an example value published
  in coppa's documentation`. A station that used that example must generate a
  new token with `openssl rand -hex 32`. No public Rust API is added or removed
  (`coppa-daemon` is not semver-checked).

- COP-304: coppad no longer keeps running deaf when its sound card
  disappears. When the audio input or output stream fails after `Daemon
  ready`, coppad logs `Audio device lost; stopping coppad so its service
  manager can restart it` at ERROR, releases PTT if keyed, logs `audio input
  device lost: ...` (or `audio output device lost: ...`) and exits with
  status 1, so the packaged systemd units and launchd plist restart it. If
  teardown hangs, it exits 1 after 5 s. An xrun is still not fatal; an input
  xrun now logs WARN `CPAL input overrun (stream recovered)` instead of ERROR
  `CPAL input error`. `CpalSource::read` and `LiveSource::read` on a running
  stream now return an error after a terminal stream error or once the
  capture callback is gone, instead of `Ok(0)` forever, so `coppa rx` and
  `coppa listen` on a live device end with an error. A playback stream no
  longer fails on cpal's `RealtimeDenied`. The KISS TNC only logs an input
  loss (COP-330). No public Rust API is added or removed; the `coppa-daemon`
  `DaemonEvent` enum gains an `AudioFailed` variant and `OutputWorker::run`
  an `on_failure` argument (`coppa-daemon` is not semver-checked).
- COP-270: a coppad driven only from its web dashboard can answer inbound
  calls. The WebSocket API gains a `listen` request,
  `{"type":"listen","enabled":true,"id":1}`, which turns listening on or off
  for the whole daemon through the same path as VARA `LISTEN ON`/`OFF`; off
  also ends a pending inbound attempt. Every WebSocket client gets a reliable
  `{"type":"listening","state":true}` push when any host changes the switch,
  and `status` gains an optional `listening` field. The new `[host]
  listen_on_start` key (default `false`, restart-only) starts coppad
  listening. The dashboard's Session card gains a Listen switch that follows
  the daemon. A WebSocket `connect` refused because another session holds the
  link now gets an `error` with the request's `id`, `The link is busy: a
  session with <CALL> holds it; disconnect first`, in place of the `ack`; if
  the link is taken between that check and the dial, the client gets the
  `ack` and then the same `error` without an `id`.
- **Rust API, breaking for exhaustive matches and struct literals:** new
  `WsClientMessage::Listen` and `WsServerMessage::Listening` variants, and a
  new `listening` field on the `WsServerMessage::Status` variant and on
  `WsStatus`.
- COP-272: the library link (`coppa_engine::link::Link`, `coppa_link_*` and
  `coppa.Link`) recovers from a restarted peer, a lost CONNECT_CFM and a
  silent peer, following coppad's rules (ADR-015). A listening link answers
  a restarted peer's call that arrives 30 s or more after the session was
  established: it ends the old session with `Disconnected { Remote }` (C
  `COPPA_LINK_REASON_REMOTE`), then connects again. A lost CONNECT_CFM no
  longer leaves the two ends disagreeing: the initiator re-sends its cached
  CFM up to three times at its CONNECT_REQ retry interval while nothing is
  in flight, until it hears the responder. An idle link keys one DISCONNECT
  and ends with `Disconnected { Timeout }` 180 s after it last heard its
  peer (375 s after the peer's last data). A received keepalive no longer
  resets the link's keepalive timer, so both ends of an idle link key their
  own; keep `keepalive_interval` at 60 s or less. The C example gains a
  `link_loopback restart` run, in which the caller restarts without
  disconnecting and dials again; with no argument it prints what it printed
  before. No wire-format change, and COP-272 changes none of the version
  numbers. See ADR-011 and ADR-015.
- COP-308: host apps using the library link can read the session's signal
  quality. `Link::stats()` returns a `LinkStats`. Its `last_frame` is a
  `FrameSignal` with the last decoded frame's SNR, carrier offset and speed
  level, and is `None` until the link decodes a frame. Its
  `frames_retransmitted` and `frames_failed` count the frames keyed again and
  the frames that failed to decode since the session started. C gets
  `coppa_link_stats()` and `coppa_link_stats_t`, whose `struct_size` the
  caller sets and whose `heard` is 0 until a frame is decoded. Python gets
  the `Link.stats` property, which returns `coppa.LinkStats` and
  `coppa.FrameSignal`. C ABI 1.2: `COPPA_ABI_VERSION_MINOR` goes to 2, and
  the Python binding refuses an ABI 1.1 library. New Rust items, all
  additive: `coppa_engine::FrameSignal` and `coppa_engine::LinkStats` (both
  non-exhaustive) and `Link::stats`. What the counters miss is in
  `docs/LIMITATIONS.md`.
- **Crate version:** 0.20.0. Minor bump over 0.19.0 for the `coppa-host`
  changes above.
- **Air-protocol version:** unchanged.
- **Host-API version:** 1, unchanged. The `listen` request, the `listening`
  message and the `status.listening` field are additive.
- **C ABI version:** 1.1 to 1.2 (COP-308), compatible additions only:
  `coppa_link_stats()` and `coppa_link_stats_t`. No existing function,
  struct layout or constant changed, so binaries built against 1.1 keep
  working.

## Unreleased: 0.19.0

- coppad lists every coppa frame it hears or sends (COP-275). A WebSocket
  client that sends `{"type":"monitor","enabled":true}` gets one lossy
  `monitor` message for each MAC frame coppad decodes (`"direction":"rx"`),
  including frames between two other stations, and for each frame it keys
  (`"direction":"tx"`), so a session reads as a conversation. Each message
  carries the source and destination callsigns, the SSID, the frame kind
  (`data`, `ack`, `connect_req`, `beacon`, `outer_data` and the rest), the
  waveform (`ofdm` or `floor`), the speed level and S/N when they exist, the
  payload size, and for `data` and `datagram` frames the payload as `text`
  when it is UTF-8 or `base64` when it is not. Monitoring is opt-in per
  client and transmits nothing. A fade-protected burst is 12 `outer_data`
  messages, size only. The dashboard gains a third tab, `Monitor`, that lists
  the newest 200 frames since the page opened with time, direction,
  stations, kind, S/N, level and size, and shows text off the air as plain
  text only. See `docs/HOST-API.md` ("Channel monitor") and
  `docs/OPERATING.md` ("The Monitor tab").
- **Rust API, breaking for exhaustive matches:** new `WsClientMessage::Monitor`
  and `WsServerMessage::Monitor` variants; new `MonitorFrame`,
  `MonitorDirection`, `MonitorFrameKind` (non-exhaustive) and
  `MonitorWaveform` (non-exhaustive).
- **Crate version:** 0.19.0. Minor bump over 0.18.0 for the `coppa-host` enum
  changes above.
- **Air-protocol version:** unchanged.
- **Host-API version:** 1, unchanged. The `monitor` request and message are
  additive.
- **C ABI version:** unchanged.

## Unreleased: 0.18.0

- COP-269: a web page in the operator's browser can no longer key the
  transmitter or change settings through coppad's host ports. The VARA-style
  command and data ports, the ARDOP command and data ports, both KISS ports
  (OFDM datagrams and the AFSK TNC) and the AGWPE port now close a connection
  whose first bytes are `GET `, `HEAD `, `POST ` or `OPTIONS ` followed by a
  space, or a TLS handshake (`0x16 0x03`). coppad acts on none of its bytes
  and sends no reply. It logs one warning per refused connection,
  `Refused a web request; closing the connection`, with the port's name, the
  kind (`HTTP` or `TLS`) and the client's address, and never the request's
  bytes. Only the first bytes of a connection are checked, and no timer is
  added. The ports still have no password, so any program on the machine can
  still connect, and Pat and other hosts work unchanged. A VARA data-port
  host whose first bytes start the same way is refused too, and so is an
  ARDOP host whose first data frame is exactly 5,635 bytes long; see
  `docs/HOST-API.md#security` for every case. The WebSocket port is
  unchanged. Crate, air-protocol, host-API and C ABI versions do not change.
- COP-277: C and C++ programs on Linux can install coppa's C library and
  find it with pkg-config. `tools/ffi/install.sh --prefix DIR` (with
  `DESTDIR` for staging) builds `coppa-ffi` with SONAME `libcoppa_ffi.so.1`,
  taken from `COPPA_ABI_VERSION_MAJOR` in `coppa.h`, and installs the header
  as `include/coppa/coppa.h`, `libcoppa_ffi.so.1.1` with its
  `libcoppa_ffi.so.1` and `libcoppa_ffi.so` links, `libcoppa_ffi.a` and
  `lib/pkgconfig/coppa.pc`. After that,
  `cc prog.c $(pkg-config --cflags --libs coppa)` builds a program. The
  in-tree library in `target/` keeps no SONAME, so `-Ltarget/debug
  -lcoppa_ffi` builds still run. Each release gains three
  `coppa-dev-<version>-<target>.tar.gz` developer archives for x86-64,
  aarch64 and armv7 Linux at the glibc 2.31 floor, so a release now has
  eight archives. See `docs/tutorials/embedding.md`. Crate, air-protocol,
  host-API and C ABI versions do not change.
- COP-274: with compression on (`HF_STANDARD`, `VHF_FAST`), the engine sends
  a payload raw when the compression envelope would not shrink it. A payload
  whose first byte is `0xFE` still gets the envelope, so a receiver cannot
  misread it. Random or already-compressed data no longer grows on the wire,
  and both chunkers cut larger chunks of it. 16,384 random bytes take 170.6 s
  of data-frame airtime at level 2 instead of 302.1 s, at coppad's default of
  up to 8 codewords per frame. `encode_bytes`, `encoded_payload_len`,
  `coppa tx` and the C `coppa_encode_bytes` return the raw bytes for such
  input. Receivers need no change: they already decompress only a payload
  that starts with `0xFE`. Because the CONNECT handshake now goes raw, a
  compressing station and a station on a compression-off profile can connect,
  and the compression-off host then receives envelope bytes for every frame
  the envelope shrank. Stations must still share a profile; COP-300 tracks
  the fix. SPEC §15.5 states the sender rule and §15.6 adds its vectors.
  Crate, air-protocol, host-API and C ABI versions do not change.
- COP-276: the packet TNC (`coppa tnc`, `coppad --tnc`) no longer keys over
  other stations. A KISS or AGWPE frame now waits for the busy detector to
  read clear and then runs the KISS p-persistence procedure, and the TNC
  follows KISS commands 1 (TXDELAY), 2 (persistence), 3 (slot time) and 5
  (full duplex) on port 0. Values are per TNC, and the most recent value from
  any client wins. Until a host sends one, the KISS defaults apply: TXDELAY 50,
  persistence 63, slot time 10, half duplex. The default lead-in therefore
  grows to 500 ms, from 240 ms at 1200 baud and 30 ms at 9600 baud; send
  TXDELAY 24 (1200 baud) or TXDELAY 3 (9600 baud) for the old timing. A frame
  that has not keyed 60 s after the TNC took it is dropped with one warning,
  `TNC dropped a host frame after waiting 60 s for the channel`. Digipeater
  repeats are unchanged: fixed 36-flag lead-in and the 5 s busy wait. The busy
  detector now runs whenever the TNC runs, not only when digipeating; its
  237 ms onset and the short 9600 baud packets it misses are in
  `docs/LIMITATIONS.md` (COP-299 tracks a faster detector). New public items,
  all additive: `coppa_host::kiss::KissChannelParams`,
  `KissServer::channel_params`, `afsk::modulate_with_preamble`,
  `afsk::modulate_fx25_with_preamble`, `g3ruh::modulate_with_preamble` and
  `il2p::modulate_with_lead_in`. See `docs/TNC.md`, "Channel access". Crate,
  air-protocol, host-API and C ABI versions do not change.
- COP-293: a floor-capable library `Link` cuts floor-sized (19-byte)
  segments only while it is on the robust floor or probing, not for the whole
  session, so 2000 bytes at level 4 on a clean channel take 38.0 s instead of
  279.8 s. It now advertises CONNECT bit 7 (`floor_fragments`) whenever it
  advertises `robust_floor`, and when it falls back to the floor with an
  OFDM-sized segment in flight it sends that segment as floor fragments under
  its original sequence, as coppad does. Against a peer without bit 7 it
  keeps the 19-byte cut for the whole session. The fragment codec moved from
  coppad to a new public module, `coppa_protocol::floor_fragments`. Crate,
  air-protocol, host-API and C ABI versions do not change.
- COP-278: coppad can record what its receiver hears. A new `[recording]`
  section (`enabled`, `directory`, `max_total_mb`, `max_file_minutes`) writes
  a 48 kHz mono 16-bit WAV and a JSON-lines decode log with the same name,
  `coppa-rx-<UTC start>-<sequence>.wav` and `.jsonl`. The log lists every
  decoded frame, every frame whose header decoded but whose payload failed,
  floor frames, this station's transmit spans and input overflows, each at its
  offset in the WAV, so `coppa rx --json --profile <profile>` replays the
  frames the log lists. Recording is off by default; files are owner-only,
  the directory stays under `max_total_mb`, and a write failure stops
  recording with one warning while the modem keeps running. Under the packaged
  systemd unit the directory needs a `ReadWritePaths=` drop-in
  (`docs/OPERATING.md`, "Recording received audio"). The field-report form
  gains an optional `Recording of the failure` field. `coppa-protocol` and
  `coppa-engine` add the additive receive API `FailedFrame`,
  `FrameFailureKind`, `MAX_FAILED_FRAMES`, `take_failed_frames` and
  `samples_pushed`.
- COP-271: coppad answers a connect request from the station it is already
  connected to once the session is 30 s old, so a caller whose station
  crashed can reconnect at once; the host sees `DISCONNECTED`, `PENDING`,
  then `CONNECTED`. An idle session now ends after 180 s with no decodable
  frame from the peer (at least 375 s after the peer's last data frame):
  coppad keys one `DISCONNECT`, and the host sees `DISCONNECTED`. Each station now keys its own keepalive after 30 s without
  transmitting, and receiving the peer's keepalive no longer resets that
  timer, so idle keepalive traffic doubles. An idle session with a coppad
  built before this change, or with the library `Link`, ends after about
  180 s. No wire-format change; the crate, host-API and C ABI versions do
  not change. See ADR-015.

- COP-251: Floor frames now peak-normalize to -6.02 dBFS, about 6 dB lower
  in peak and RMS. Normal floor transmissions no longer trigger the
  daemon's TX clipping warning.

- COP-258: coppad runs each transmit encode (KISS datagrams, sessionless
  sends, ARQ replies and retransmits, session data, outer-code bursts, floor
  fragments, keepalives, handshakes and station IDs) on one blocking job at a
  time while its event loop drains the audio input ring every 5 ms, and the
  PTT pre-delay is now a draining wait, so a slow encode or a long lead no
  longer overflows the default 8192-sample ring. A real overflow still logs
  `Audio input buffer overflow` once per counter increase, including while
  keyed. `coppa-engine` adds the additive `TransmitHalf` take/put API
  (`CoppaCore::take_transmit`/`put_transmit`, half-side `encode_*` twins and
  `EngineError::TransmitHalfUnavailable`) for moving the encoder to a worker,
  mirroring COP-246's `ReceiveHalf`.
- COP-256: `coppa-bench compare blackbox` records s16le trials at the low
  end of the SNR grid instead of refusing them. Each trial derives one
  fixed whole-dB capture gain from the calibrated TX power, the cell's
  channel and SNR and the native capture rate, and scales both captures
  after the channel and before quantization, so the SNR is unchanged; the
  gain is recorded as a final `capture_gain_db` column and a resumed run
  must derive the same value for the requested cell, while a CSV from
  before the column is refused. The integrity probe and the calibration
  stay at unity gain, f32le rows record 0, and a block that would still
  clip is refused exactly as before. The six published coppad rows gained
  the column as a schema migration, not a re-record.
- COP-246: coppad decodes received frames and runs the floor detector on a
  worker task while its event loop drains the audio input ring. A decode slower
  than the default ring no longer drops the next frame under CPU contention.
  `coppa-engine` adds the `ReceiveHalf` take/put API for moving receive DSP.
- COP-248: a coppad dial that keys one request (`RETRIES 0`, or a pinned
  speed level with `RETRIES` unset) now times out 30 s after that request
  keys, as `docs/HOST-API.md` states. Before, its timeout ran from
  `CONNECT`, so a busy-channel wait shortened it.
- COP-227: `coppa-bench compare blackbox` records each trial's payload CRC-32
  as a last `payload_crc32` column and refuses to resume into a CSV without it
  or with another payload. Stream trials count `delivered_bytes` only up to
  the first byte that differs from the payload, and KISS trials count each
  intact datagram once. The six published coppad self-test rows were
  re-recorded with coppad 0.18.0 and the seeded payload.
- COP-222: Auto coppad retries a floor-sized outer-coded segment as ordinary
  floor Data. Two peers advertising CONNECT bit 7 can recover an oversized
  in-flight reliable segment through stop-and-wait floor fragments, retaining
  its sequence and final session ACK. Mixed-version peers keep the OFDM retry
  for oversized segments. A segment rebuilt from RS(12,6) packets whose ACK
  was lost is re-ACKed when its fragments arrive; a receiver that pins a speed
  level keeps hearing a negotiated exchange; a fragment waits for PTT release
  and its response timer counts PTT delays. Rust `LinkCapabilities` adds `floor_fragments`, and
  floor-only `MacFrameType` values 11 and 12 require `MacPdu::from_floor_bytes`.
  The crate minor version advances to 0.18.0; host and C ABI versions do not
  change.
- COP-224: `coppa-bench compare blackbox` counts starved and overflow relay
  ticks from the dial, as the comparison page states, instead of from the
  payload write.
- COP-244: the coppad-kiss black-box profile gives each coppad a
  131072-sample audio ring, so the KISS live test survives a CPU-contended
  host. KISS datagrams are never resent, and the 16384-sample ring dropped
  one when a decode stalled.

## 0.17.0

- coppad reports the session waveform to WebSocket hosts and the dashboard
  (COP-210). `status` gains an optional `phy_mode` object, `{"tx": .., "rx": ..}`,
  each `null`, `"floor"` or `"ofdm:<level>"`. `tx` is the waveform of the last
  session frame keyed. `rx` is the waveform of the last session frame a session
  handler accepted, so frames for other stations, stale ACKs and replayed
  handshakes do not move it. Both clear to `null` when the session ends. A new
  reliable `phy_mode` push reports a change within one 500 ms tick, and goes out
  at once with both values `null` when the session ends. The dashboard's Speed
  level card shows `TX floor · auto` and `RX floor (last decoded frame)` during
  a floor session. Clients that ignore the field keep working.
- Two coppads that dial each other at once now make one session each
  (COP-210). As in the library Link, the station whose callsign sorts higher
  drops its own dial and answers the other's request, even with `LISTEN OFF`,
  and its host sees the call complete as its own `CONNECTED` with no
  `PENDING`. A lexically higher Auto caller waits one more retry interval plus
  one floor response window after each request it sends on OFDM, on every
  dial. New shared helpers
  `coppa_protocol::floor_controller::answers_simultaneous_call` and
  `calling_retry_stagger` carry the rule for both adapters.
- **Rust API, breaking for struct literals and exhaustive matches:** new
  `coppa_host::websocket::PhyMode` (non-exhaustive) and `PhyModeReport`, a new
  `WsStatus.phy_mode` field, a new `phy_mode` field on `WsServerMessage::Status`
  and a new `WsServerMessage::PhyMode` variant.
- **Crate version:** 0.17.0. Minor bump over 0.16.0 for the `coppa-host` struct
  and enum changes above.
- **Air-protocol version:** unchanged.
- **Host-API version:** 1, unchanged. The `phy_mode` status field and push are
  additive.
- **C ABI version:** unchanged.

## Unreleased: 0.16.0

- Add `coppa-bench compare channel-check` (COP-214). It measures the three
  Watterson presets through `PersistentChannel` at 48 kHz and records delay,
  path-power balance, Doppler spread and 3 kHz noise-reference error in
  `results/compare/channel-check.csv`.
- Add `coppa-bench compare blackbox` (COP-214) on Linux with the
  `cpal-backend` feature. It drives two unmodified modem processes through an
  ALSA FIFO cable and rejects a failed 10 s signal integrity probe before
  writing trials. The published CSV holds coppad self-test trials only.

- Add `coppa-bench compare` (COP-170): runs coppa's library `Link` through
  the WGN, MPG and MPP channels at the 2020 Winlink comparison's SNR grid for
  2 KB and 16 KB transfers, records each trial in a resumable, seed-reproducible
  CSV, and renders `docs/benchmarks/comparison.md`: mean net bytes/min with a
  95% interval, completed/n and a replay command per cell. `compare --check`
  reports a stale page. Coppa rows only; all 42 cells are recorded (COP-215).
  COP-214 adds the black-box harness and the channel cross-check.
- coppad's rate loop and `RateLoop::default_coppa()` now step up after one higher
  recommendation instead of five (COP-183). On the simulated closed-loop bench this
  lifts standard-profile adaptive goodput past the best fixed level; adaptive/oracle
  stays below 0.8. Drops are unchanged. See BENCHMARKS.md's COP-183 log.
- Add negotiated low-rate floor sessions to the Rust library Link. Discovery
  starts on OFDM, falls back after two unanswered windows, and probes OFDM
  after five distinct acknowledged floor exchanges. Set
  `LinkConfig.robust_floor = false` for the previous OFDM-only behavior.
- Expose the last transmitted and validated received modes through
  `Link::phy_mode()`. Host mode reporting remains open.
- coppad negotiates the low-rate floor for its sessions (COP-202). In Auto it
  advertises bit 6, sends a floor CONNECT_REQ after two unanswered OFDM
  windows and answers in the received waveform, so two daemons connect at
  −6 dB AWGN (10/10 recorded). It reuses the library's `FloorController`.
  A session established on the floor sends floor-sized data segments on it,
  probes OFDM level 1 after five acknowledged floor segments, and keys its
  ACKs, keepalives and DISCONNECT through the same controller.
- A coppad session that negotiated the floor returns to it after two unanswered
  data windows, as the library Link does, including after a successful OFDM
  probe (COP-211). Before, only a lost probe could return it, so a session
  whose probe succeeded during a signal peak ended in the COP-68 fade hold
  when the signal fell back.
- An unset VARA `RETRIES` now means 3 additional connect requests while the
  speed level is automatic (none with a pinned level). An explicit
  `RETRIES n` is honoured exactly.
- **Rust API, additive:** the shared
  floor policy functions `admits_floor_pdu`, `floor_caps_unusable`,
  `floor_segment_limit`, `floor_rto_floor`, `floor_keepalive_interval` and
  `calling_handshake_timeout` in `coppa_protocol::floor_controller`.
- Allocate CONNECT capability flags bit 6 to `robust_floor` in the existing
  seven-byte layout. With otherwise default settings, coppad sends flags
  `0x46` in Auto and `0x06` with a pinned speed level.
- **Crate version:** 0.16.0. Minor bump over 0.15.0 because
  `coppa_engine::LinkConfig` and `coppa_protocol::session::LinkCapabilities` each gain a
  public field, `robust_floor`, which breaks struct-literal callers that do not end with
  `..LinkConfig::new(callsign)` or `..LinkCapabilities::default()`.
- **Air-protocol version:** unchanged (1, plus 2 for the floor from 0.14.0). In version 1,
  CONNECT capability flags bit 6 is now named `robust_floor` (SPEC §20.1). It is negotiated
  as an AND and CONNECT_CFM must carry exactly the AND
  (`ProtocolError::RobustFloorMismatch`). The library Link sets it by default; coppad sets
  it while its speed level is automatic (flags `0x46`, `0x56` with the WebSocket API on,
  `0x42` with `fade_protection = "off"`).
- **Host-API version:** 1, unchanged.
- **C ABI version:** unchanged.

## Unreleased: 0.15.0

- **Crate version:** 0.15.0. Minor bump over 0.14.0 (COP-190) because
  `coppa_protocol::session::LinkCapabilities` gains a public field, `windowed_arq`, which
  breaks struct-literal callers that do not use `..LinkCapabilities::default()`.
- **Air-protocol version:** unchanged (1, plus 2 for the floor from 0.14.0). In version 1,
  CONNECT capability flags bit 5 is now named
  `windowed_arq` (COP-168, SPEC §20.1). It is negotiated as an AND and CONNECT_CFM must
  carry exactly the AND (`ProtocolError::WindowedArqMismatch`). No release sets it yet,
  so every coppad still sends the 0.12.0 bytes.
- **Host-API version:** 1, unchanged.
- **C ABI version:** unchanged.
- **Rust API, additive:** `LinkCapabilities::windowed_window`, `arq::MAX_SESSION_WINDOW`,
  `arq::windowed_phy_seq`, `arq::windowed_harq_key`, `arq::phy_following`,
  `arq::RV_SCHEDULE`, `arq::rv_for_session_attempt`, `ArqTx::unacked` and the
  `ProtocolError::WindowedArqMismatch` variant: the wire
  primitives for windowed session ARQ. The windowed sender and receiver are not built yet
  (`docs/LIMITATIONS.md`).
- **Rust API, additive (receive-side HARQ):** `modem::HarqPolicy`,
  `CoppaTransceiver::{set_harq_policy, harq_policy, harq_combined_successes}`,
  `StreamingReceiver::{set_harq_policy, harq_policy, harq_combined_successes,
  take_failed_headers}`, `streaming::MAX_FAILED_HEADERS` and
  `CoppaCore::{encode_bytes_tagged, set_harq_policy, take_failed_headers,
  harq_combined_successes}`. The default policy keeps the old combining.
- **Behaviour change:** a soft-combining buffer now restarts when a frame under the same
  key has a different payload length, not only a different level, so two frames of
  different lengths that share `seq_num` 0 no longer add their soft bits together.

## Unreleased: 0.14.0

COP-190 adds the low-rate floor as a production air format, framed at
air-protocol version 2. It is a separate format from the OFDM speed
ladder: nothing a version-1 station sends or parses changes.

- **Crate version:** 0.14.0 (minor: new public modules).
- **Air-protocol version:** 2 allocated for the floor, in addition to the
  unchanged version 1. SPEC §0.3.3 registers the allocation and
  `docs/adr/014-cop190-low-rate-floor.md` freezes the framing: 16-FSK, 50
  baud, 600–1350 Hz, 4-byte header (version, length, CRC16) repeated four
  times and decoded jointly, NR BG2 LDPC payload with CRC32, 40-byte PDU
  in a fixed 8.0 s airtime. New `coppa_codec::floor` (modulation) and
  `coppa_protocol::modem::floor` (`FloorFrame`, `FloorStream`,
  `FloorError`, `FLOOR_AIR_PROTOCOL_VERSION`), guarded by
  `air_v2_conformance.rs` and `floor_receive.rs`.
- **Host-API version:** 1, unchanged. The `phy_mode` status field and the
  floor-aware session controller are not built yet; see
  `docs/LIMITATIONS.md`, COP-169 section.
- **C ABI version:** unchanged; no exported symbol or layout change.

## Unreleased: 0.12.0

The first release covered by the air-protocol version 1 compatibility
contract (COP-178). A 0.12.0 station and any later release that still sends
air-protocol version 1 interoperate on every item in SPEC §0.3's freeze table.
Releases before 0.12.0 also sent version 1 but are not covered.

- **Crate version:** 0.12.0.
- **Air-protocol version:** 1, unchanged. No on-air field changed. SPEC §0.3
  now freezes the frame fields, FEC parameters and session messages of
  version 1 and names the test that guards each one.
- **Host-API version:** 1, unchanged. Additive only:
  - TCP: the new `VERSIONINFO` command answers
    `VERSIONINFO crate_version=0.12.0 air_protocol_version=1 host_api_version=1`.
    The greeting and the `VERSION` reply are unchanged. An older daemon answers
    `WRONG`.
  - WebSocket: the authenticated `hello` gains `crate_version`,
    `air_protocol_version` and `host_api_version`. The existing `version` and
    `server` fields are unchanged.
- **C ABI version:** 1.0 to 1.1, compatible additions only:
  `coppa_air_protocol_version()` and `coppa_host_api_version()`. No existing
  function, struct layout or constant changed, so binaries built against 1.0
  keep working. The Python binding exposes both as
  `coppa.air_protocol_version()` and `coppa.host_api_version()` and requires
  ABI 1.1.

## Template for an incompatible on-air change

SPEC §0.3 requires every release that changes a frozen on-air item to carry
this block. Never reuse an air-protocol version number.

```markdown
### Air-protocol break: version N to version N+1

- Old version: N. New version: N+1 (PHY header and MAC header).
- Incompatible fields: <SPEC §-numbers and field names>.
- First release that transmits version N+1: <crate version>.
- Peers: <must upgrade | this release keeps a version-N decoder until <release>>.
- Detection: a version-N receiver fails preamble acquisition on version N+1
  frames; it does not report the mismatch to its host.
```
