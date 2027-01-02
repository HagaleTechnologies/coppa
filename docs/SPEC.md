# Coppa Waveform & Protocol Conformance Specification

**Status:** Normative. Wire-format version 1, the version carried in the
PHY header (§4.2) and the MAC header (§17.1).

| Spec revision | Date | Workspace version | Checked against source |
|---|---|---|---|
| 2 (adds §16–§21, COP-130) | 2026-11-04 | 0.6.0 | `edb17bc` |
| 3 (adds §22, COP-119) | 2026-11-04 | 0.9.0 | `79ee3aa` |
| 4 (adds §23, COP-121) | 2026-11-08 | 0.11.0 | COP-121 branch, based on `f6e9951` |
| 5 (adds §0.3 air-protocol v1 contract, COP-178) | 2026-11-09 | 0.12.0 | COP-178 branch, based on `4237273` |
| 6 (registers air-protocol version 2, the low-rate floor, COP-190) | 2026-11-12 | 0.14.0 | COP-190 branch, based on `cddfc25` + COP-189 `84f0d5e` |
| 7 (names capability flag bit 5 `windowed_arq` in §20.1, COP-168) | 2026-11-12 | 0.15.0 | COP-168 branch, based on `28d4c9a`, merged over revision 6 |
| 8 (adds §15.5's per-payload sender rule and the §15.6 sender-rule vectors, COP-274) | 2026-12-24 | 0.18.0 | COP-274 branch, based on `6c317cb` |

There is no in-band version negotiation. §0.1 records the wire-break
history; §0.3 states what air-protocol version 1 freezes from crate 0.12.0
onward and how an incompatible change is signalled. Release notes live in
`CHANGELOG.md`.

## 0. Purpose, audience, and how to read this document

This document specifies the Coppa PHY waveform, frame header, forward error
correction (FEC), interleaving, multi-codeword framing, payload compression
(§15) and the MAC, transport, ARQ and session layers carried in the payload
(§16–§20, with byte-level vectors in §21) precisely enough
for an independent implementer to build a bit-compatible, interoperable
transmitter and receiver **without reading the Rust source**. It uses
RFC 2119-style **MUST** / **SHOULD** / **MAY** language.

Every normative numeric value or algorithm below is cited to the Rust
source symbol that defines it (`path/to/file.rs:SymbolName`), so a reviewer
can independently check each claim against the code. Sections or notes
marked **(Informative)** describe *this reference implementation's* internal
receiver strategy (e.g. its specific channel estimator or sync-detector
tuning); they are not required of a conformant independent implementation,
only the wire behavior they produce is.

Coppa is **not** RF/waveform-compatible with VARA or any other existing HF
modem; this spec describes only Coppa's own wire format.

### 0.1 Versioning and wire-format break history

- **COP-119 session fade protection (0.9.0)** adds negotiated RS(12,6)
  session packets, MAC type 10 and CONNECT flags bits 2 and 3. See §22.
  PHY and MAC versions remain 1. Non-negotiating stations keep their
  existing session data format.
- **COP-121 session chat (0.11.0)** adds negotiated application records on
  transport stream 1 and CONNECT flags bit 4. See §23. PHY and MAC versions
  remain 1. Non-negotiating stations keep their existing session data format.
- **COP-274 raw fallback (0.18.0)** lets a compressing transmitter send a
  payload raw when the §15 envelope is not shorter, and keeps the envelope
  for a payload that starts with `0xFE` (§15.5). Receivers are unchanged:
  they already decompress only a payload that starts with `0xFE`. PHY and
  MAC versions remain 1.

This spec describes **wire-format version 1** — the format produced when
`CoppaTransceiver`/`CoppaModem` are constructed with `version: 1`, which is
what every current production caller uses
(`crates/coppa-engine/src/engine.rs:WIRE_FORMAT_VERSION`, which `coppa
--version` prints). The protocol version
number is also carried on the wire (`CoppaHeader::version`, §4) and keys the
preamble/probe pseudo-random sequences (§2, §3), so a receiver can in
principle distinguish version-1 frames from a future version's frames at the
preamble-correlation stage, but this codec does not implement multi-version
interop — a `CoppaTransceiver` instance decodes exactly the version it was
constructed with.

This codebase has already broken its own wire format several times before
reaching version 1's current shape, without changing the header `version`; a future implementer should not assume any wire
compatibility across these boundaries:

- **Phase 1 waveform break** (carrier offset, Newman-phase preamble, TX
  conditioning, streaming sync, two-stage CFO) — see
  `docs/adr/003-phase1-waveform-break.md`.
- **NR BG2 LDPC break** (single shared BG2 mother code + circular-buffer
  rate matching replacing nine separate per-rate 802.11 QC-LDPC codes;
  speed level 10's nominal rate changed from 7/8 to 5/6) — see
  `docs/adr/005-nr-bg2-ldpc.md`.

- **COP-24 ladder renumber (0.2.0)** closes the gap and restricts 64-QAM
  5/6 to VHF. See `docs/adr/009-cop24-speed-ladder-renumber.md`.

  | Modulation / rate | 0.1.0 wire level | 0.2.0 wire level | Allowed band |
  |---|---|---|---|
  | BPSK 1/4 through 16-QAM 3/4 | 1-7 | 1-7 | HF and VHF |
  | 64-QAM 2/3 | 9 | 8 | HF and VHF |
  | 64-QAM 5/6 | 10 | 9 | VHF only |

  Levels 0 and 10-15 are invalid in 0.2.0. There are no old-number aliases
  or reserved gaps. Header protocol `version: 1` stays unchanged, following
  ADR-003/005. Both stations must run 0.2.0 to use levels above 7.

- **COP-38 connected-session ARQ (0.3.0)** changes the payload of session
  `Data` frames and adds session `Ack` frames, so connected-session data is
  acknowledged and retransmitted. See `docs/adr/010-cop38-session-arq.md`
  and the session-framing note in §11. Header protocol `version: 1` and the
  MAC `version` stay unchanged, following ADR-003/005; there is no
  negotiation. Both stations must run 0.3.0 to exchange session data.

- **COP-138 KISS datagrams (0.7.0)** adds MAC frame type 9 without a PHY
  change. Datagram framing is defined in §11. Older stations deliver unknown
  type-9 frames, including the MAC header, raw to their host data clients.

Two further ADRs describe additions layered on top of the same wire format:
`docs/adr/007-multi-codeword-frames.md` (multi-codeword
framing + intra-frame cross-codeword interleaving, §9 below) and
`docs/adr/008-phase3-system-layer.md` (payload integrity, ARQ, IR-HARQ, rate
loop, SCO tracking — the system-layer behaviors this spec documents where
they touch the wire). ADR-008's own Consequences section records two more
wire breaks: the transport ACK bitmap widened from u8 to u32 (a 4-byte to a
7-byte transport header, §18.1), and frames with `codewords > 1` (§9) cannot
be decoded by a single-codeword-only receiver.

### 0.2 Two OFDM stacks — this spec covers only the canonical one

`crates/coppa-codec/src/ofdm/mod.rs:7-31` documents that this module tree
contains **two** parallel OFDM implementations: a "generic" pedagogical stack
(`OfdmProfile`, `OfdmModulator`/`OfdmDemodulator`,
`equalizer::LinearInterpolationEstimator`, and `frame::SignalField`/
`generate_sts`/`generate_lts`) that carries **no real traffic** and is not on
the engine's data path, and the canonical "Coppa stack"
(`CoppaProfile`, `coppa_modem::CoppaModem`, `pilots::CoppaPilotPattern`,
`frame::CoppaHeader`, `sync_detector::SyncDetector`) that the engine and
`CoppaTransceiver` actually use. **This spec describes only the Coppa
stack.** The generic stack's types (`OfdmProfile::HF_STANDARD`,
`SignalField`, Schmidl-Cox `generate_sts`/`generate_lts`, MCS_TABLE) are
mentioned nowhere below except this note, precisely so a reader does not
mistake them for the wire format.

### 0.3 Air-protocol version 1 compatibility contract (COP-178)

This subsection is normative. It states what a station built against
air-protocol version 1 can rely on in later releases. The "air-protocol
version" is the value carried in the PHY header `version` field (§4.2) and the
MAC header version nibble (§17.1); earlier text in this document calls it the
"wire-format version". It is independent of the crate (package) version, the
host-API version (`docs/HOST-API.md`) and the C ABI version
(`docs/DECISIONS/2026-11-03-c-abi-versioning.md`). A host reads all of them at
runtime as separate fields: `VERSIONINFO` on the TCP command port, the
WebSocket `hello` message, and `coppa_air_protocol_version()`,
`coppa_host_api_version()`, `coppa_version()` and `coppa_abi_version()` in the
C library.

#### 0.3.1 The rule

Air-protocol version 1 freezes the canonical format described by this specification
at the COP-178 compatibility-contract release, crate version 0.12.0. Historical
releases that reused version 1 are covered only by the recorded break history.
An incompatible change MUST allocate a new air-protocol version, stamp that
version in both PHY and MAC headers, and use its version-keyed preamble and probe.
Release notes MUST name the old and new versions, the incompatible fields, the
first affected crate release, and the required peer upgrade or retained decoder.
No in-band version negotiation or automatic downgrade is promised.

The releases listed in §0.1 before 0.12.0 all carry header `version: 1`
although they are not mutually compatible. The promise starts at 0.12.0: a
0.12.0 station and any later release that still sends air-protocol version 1
MUST interoperate on every frozen item below. Nothing is promised about a
pre-0.12.0 peer.

#### 0.3.2 Signalling an incompatible change

- **On the air.** The new format carries its new version number in the PHY
  header `version` nibble (§4.2) and in the MAC header version nibble
  (§17.1), and its preamble and probe PN sequences are keyed by that number
  (§3). A version-1 receiver therefore fails preamble correlation on the new
  format instead of mis-decoding it.
- **In the release notes.** `CHANGELOG.md` MUST carry, for that release, the
  old and new air-protocol versions, the list of incompatible fields (by the
  §-numbers of this document), the first crate release that transmits the new
  version, and whether peers must upgrade or whether the release keeps a
  version-1 decoder.
- **In this document.** The change adds a §0.1 history entry and a new
  freeze table for the new version. The version-1 table below is never edited
  to describe a different format.

The current receiver decodes exactly one version (§0.1). It does not
negotiate, does not fall back, and does not reliably tell its host that a
peer uses another version: it may simply fail acquisition and report nothing.

#### 0.3.3 Version-number capacity

The PHY `version` field is four bits. Value `0` is reserved and MUST NOT be
sent. Value `1` is this version. Values `2` through `15` are allocated in
order, one per incompatible format, and never reused. Before value `15` is
allocated, a separate framing decision MUST define how versions beyond 15 are
signalled.

The MAC header version nibble keeps its documented receive leniency (§17.6):
a receiver parses a MAC header whatever its version nibble. This contract
adds no rejection behavior.

Value `2` is allocated (COP-190, revision 6) to the low-rate floor framing:
a separate 16-FSK air format — 50 baud, 16 tones at 600–1350 Hz, 8.0 s
fixed airtime, 40-byte PDU — whose header version nibble is stamped `2`.
Its frozen parameters, receiver search bounds and delivery rules are
normative in `docs/adr/014-cop190-low-rate-floor.md`, implemented as
`coppa_protocol::modem::floor` and guarded by
`crates/coppa-protocol/tests/air_v2_conformance.rs` and
`crates/coppa-protocol/tests/floor_receive.rs`. It changes nothing in this
version-1 contract; every §0.3.5 freeze row still applies to version 1.

Floor-only fragment vectors (complete MAC PDUs, hex; SSID 5, sequence 6,
27-byte transport PDU, CRC-32/ISO-HDLC `7f20f06a`):

| Direction | Type | Complete MAC PDU |
|---|---|---|
| VK3ABC → W1AW | fragment 0 | `1b 5d c0 57 00 00 00 58 b7 81 08 30 00 05 06 00 00 1b 7f 20 f0 6a 01 06 00 00 00 00 00 00 01 02 03 04 05 06 07 08 09 0a` |
| W1AW → VK3ABC | progress 1 | `1c 58 b7 81 08 30 00 5d c0 57 00 00 00 05 06 01 00 1b 7f 20 f0 6a` |
| VK3ABC → W1AW | fragment 1 | `1b 5d c0 57 00 00 00 58 b7 81 08 30 00 05 06 01 00 1b 7f 20 f0 6a 0b 0c 0d 0e 0f 10 11 12 13` |
| W1AW → VK3ABC | final session ACK | `11 58 b7 81 08 30 00 5d c0 57 00 00 00 05 02 00 07 00 00 00 00` |


#### 0.3.4 What is frozen, what may change

- **Required core.** Every row below marked *core* is mandatory for every
  version-1 station.
- **Negotiated optional features.** Rows marked *negotiated* apply only when
  both stations enable them through an existing negotiation mechanism
  (CONNECT capability flags, §20.1, or the CP-switch exchange, §20.4). A
  station that does not negotiate a feature never sees its format.
- **Reserved values stay reserved.** Reserved bits, nibble values and enum
  values listed in this document keep their reserved meaning in version 1.
  Senders MUST keep writing the documented value.
- **Additions without a new version.** A later release MAY add a format and
  keep version 1 only when an existing negotiation mechanism prevents a peer
  that does not know the addition from ever receiving it (for example, a new
  CONNECT capability flag bit). Every other on-air change is incompatible.
- **Outside the freeze.** Receiver tuning (synchronisation thresholds,
  channel estimation, equalisation, LDPC decoder iterations and scheduling),
  local timers and retry policy (§19.6), and any section marked
  **(Informative)** may change in any release. They change how well a
  station receives, not what it sends.

#### 0.3.5 Freeze table

Tests named `air_v1_*` live in
`crates/coppa-protocol/tests/air_v1_conformance.rs`; the vector tests live in
`crates/coppa-protocol/tests/`. Each guard compares the implementation with
literal expected values. The `air_v1_*` tests and the protocol, compression
and golden vector tests name `air protocol v1` in their failure messages;
the older unit and `app_stream_vectors` guards listed below pin the same
literals without that label.

| Frozen item | Kind | Defined in | Executable guard |
|---|---|---|---|
| PHY header bit assignments (version, phy_mode, frame_type, bandwidth, fec_type, speed_level, seq_num, payload_len, codewords) | core | §4.2 | `air_v1_phy_header_bit_layout`; `protocol_vectors::phy_header_over_p04_is_p28` |
| PHY frame types (0-6; 7-15 invalid) | core | §4.2 | `air_v1_phy_frame_type_values` |
| Profile carrier and timing parameters (FFT, sample rate, CP, data and pilot carriers, carrier offset, bandwidth id) | core | §1.1, §2, §3 | `air_v1_profile_parameters`; `golden_vectors` WAVs |
| Preamble, probe and pilot pattern | core | §3 | `golden_vectors::golden_vectors_decode_to_expected_payloads` (committed WAVs) |
| Protected-header coding (48 to 144 bits) | core | §4.3 | `air_v1_protected_header_coding` |
| Payload FEC: NR BG2 mother code, Zc = 176, base graph table | core | §5.1 | `air_v1_bg2_mother_code` |
| Per-level K_used, payload budget, code rate, modulation (levels 1-9; 0 and 10-15 invalid) | core | §5.2, §6 | `air_v1_speed_level_fec_parameters` |
| Shortening and circular-buffer rate matching, redundancy versions RV0-RV3 | core | §5.2, §5.3 | `air_v1_rate_matching_rv0_to_rv3`; retransmission entries in `golden_vectors::golden_vectors_decode_through_the_streaming_receiver` |
| Scrambler sequence and known-pad convention | core | §5.4 | `air_v1_scrambler_sequence` |
| Per-codeword payload CRC-32 | core | §5.5 | unit test `air_v1_payload_crc32_check_value` in `coppa-protocol` `modem::transceiver` (polynomial and trailer length); trailer byte order end to end in `golden_vectors::golden_vectors_decode_to_expected_payloads` |
| Constellation bit order (BPSK, QPSK, 8PSK, 16-QAM, 64-QAM) | core | §6.1 | `air_v1_constellation_bit_order` |
| Intra-codeword block interleaver | core | §7.1 | `air_v1_block_interleaver_permutation` |
| Cross-codeword interleaver and its level gate | core | §7.2, §9.3 | multi-codeword entries `L7_awgn12_cw3`, `L9_awgn12_cw8` in `golden_vectors` |
| Multi-codeword payload splitting | core | §9.1 | `L4_awgn12_cw3`, `L7_awgn12_cw3`, `L9_awgn12_cw8` in `golden_vectors`; unit test `split_payload_across_codewords_matches_800_byte_level6_example` in `coppa-protocol` `modem::transceiver` |
| Payload compression envelope and fixed Huffman table | negotiated (capability flag bit 0) | §15 | `compression_vectors::huffman_vectors_match_spec_15_6`, `compression_vectors::envelope_vector_matches_spec_15_6`, `compression_vectors::sender_rule_vectors_match_spec_15_6`, `protocol_vectors::compression_envelope_over_p04_is_p29` |
| MAC header layout, callsign encoding, SSID | core | §17.1, §17.2 | `air_v1_mac_frame_type_values`; `protocol_vectors::handshake_emits_p01_to_p03_and_establishes` |
| MAC frame types 0-10 (11-15 reserved) | core | §17.3 | `air_v1_mac_frame_type_values` |
| Transport header and types | core | §18 | `air_v1_transport_type_values`; `protocol_vectors::transport_rows_p14_to_p17` |
| ACK semantics: cumulative ACK, selective bitmap, wrap | core | §19.2, §19.3 | `protocol_vectors::data_ack_exchange_is_p04_to_p07`, `protocol_vectors::sack_across_wrap_is_p13` |
| Capabilities blob and every flag bit | core layout; each flag negotiated | §20.1 | `air_v1_capability_bits`; `protocol_vectors::capabilities_are_p23_to_p27` |
| Session messages: CONNECT_REQ/ACK/CFM, Data, Ack, Keepalive, Disconnect, Beacon | core | §17.5, §20.1-§20.3 | `protocol_vectors::handshake_emits_p01_to_p03_and_establishes`, `protocol_vectors::connect_req_with_ssid_5_is_p12`, `protocol_vectors::keepalive_and_disconnect_are_p08_p09`, `protocol_vectors::beacons_are_p10_p11` |
| CP control (short-CP switch) | negotiated (CP-switch exchange) | §20.4 | `protocol_vectors::cp_negotiation_is_p18_to_p22` |
| Datagrams (MAC type 9) | core | §11, §17.3 | `air_v1_mac_frame_type_values` |
| Broadcast file records | core (carried in datagrams) | Broadcast file application, after §21.4 | unit test `fixed_vector` in `coppa-protocol` `broadcast_file` |
| RS(12,6) outer-code session packets (MAC type 10) | negotiated (capability flag bits 2 and 3) | §22 | unit test `known_answer_vector` in `coppa-protocol` `fec::outer_rs`; `air_v1_capability_bits` |
| Chat and application records on stream 1 | negotiated (capability flag bit 4) | §23 | `app_stream_vectors::a01_to_a04_come_from_the_public_encoders`, `app_stream_vectors::spec_23_rows_carry_the_frozen_hex` |
| Golden waveforms (42 entries, every level, multi-codeword, retransmission) | core | §14 | `golden_vectors` and `coppa-cli` `rx_golden`; `testdata/golden/manifest.toml` declares `air_protocol_version = 1` and both readers refuse a manifest without it |

---

## 1. Sample rate, FFT, cyclic prefix, symbol timing

All Coppa-stack parameters are carried per-profile in `CoppaProfile`
(`crates/coppa-codec/src/ofdm/mod.rs:154-176`). A conforming implementation
**MUST** support at least `hf_standard` (§1.1); support for the other
profiles below is **SHOULD**.

Every profile below uses `fft_size = 960` and `sample_rate = 48_000` Hz,
giving a **fixed subcarrier spacing of 50.0 Hz**
(`carrier_spacing_hz() = sample_rate / fft_size`,
`crates/coppa-codec/src/ofdm/mod.rs:298-301`).

### 1.1 Profile table

| Profile | `fft_size` | `sample_rate` | `cp_samples` | `data_carriers` | `pilot_carriers` | `phy_mode` | `bandwidth_id` | `carrier_offset` | symbol duration (incl. CP) |
|---|---|---|---|---|---|---|---|---|---|
| `hf_standard` | 960 | 48000 | 300 | 44 | 4 | 0 | 1 | 6 | 26.25 ms |
| `hf_robust` | 960 | 48000 | 300 | 36 | 12 | 0 | 3 | 6 | 26.25 ms |
| `hf_narrow` | 960 | 48000 | 300 | 8 | 2 | 0 | 0 | 6 | 26.25 ms |
| `hf_wide` | 960 | 48000 | 300 | 46 | 4 | 0 | 2 | 6 | 26.25 ms |
| `hf_standard_short_cp` | 960 | 48000 | 144 | 44 | 4 | 0 | 4 | 6 | 23.0 ms |
| `vhf_narrow` | 960 | 48000 | 60 | 44 | 4 | 1 | 1 | 6 | 21.25 ms |
| `vhf_wide` | 960 | 48000 | 60 | 104 | 8 | 1 | 2 | 6 | 21.25 ms |

Sources for each field: `crates/coppa-codec/src/ofdm/mod.rs:180-296`
(`CoppaProfile::hf_standard`, `hf_robust`, `hf_narrow`, `hf_wide`,
`hf_standard_short_cp`, `vhf_narrow`, `vhf_wide`). Symbol durations are
computed by `symbol_duration_ms() = (fft_size + cp_samples) / sample_rate *
1000` (`crates/coppa-codec/src/ofdm/mod.rs:308-311`) and independently
pinned by unit tests at `crates/coppa-codec/src/ofdm/mod.rs:824-826`
(26.25 ms), `:874-879` (23.0 ms), `:908-913` (21.25 ms).

Notes:

- `hf_robust` carries the same 48 total active carriers as `hf_standard`
  (36 data + 12 pilot vs. 44 data + 4 pilot) — a denser-pilot variant for
  frequency-selective HF multipath, not a different carrier count
  (`crates/coppa-codec/src/ofdm/mod.rs:193-208`, test at `:594-606`).
- `hf_standard_short_cp` is **identical** to `hf_standard` in every field
  except `cp_samples` (144 vs. 300) and `bandwidth_id` (4 vs. 1)
  (`crates/coppa-codec/src/ofdm/mod.rs:243-268`).
- `bandwidth_id` values are guaranteed pairwise-distinct **within each
  `phy_mode`** (test `crates/coppa-codec/src/ofdm/mod.rs:882-900`), but
  `vhf_narrow`'s `bandwidth_id` (1) collides numerically with
  `hf_standard`'s (1) — this is not a bug: profile identity on the wire is
  determined by the **pair** `(phy_mode, bandwidth_id)`, not `bandwidth_id`
  alone. See §1.3 for why this pair is not, in fact, used by the reference
  implementation to auto-select a profile.
- `carrier_offset` is `6` on **every** profile
  (`crates/coppa-codec/src/ofdm/mod.rs:189,206,220,239,266,280,294`).

### 1.2 Derived quantities

- Useful (data) symbol duration: `fft_size / sample_rate` = 20.0 ms for
  every profile above (`crates/coppa-codec/src/ofdm/mod.rs:314-316`).
- Symbols per second: `sample_rate / (fft_size + cp_samples)`
  (`crates/coppa-codec/src/ofdm/mod.rs:318-321`).
- First active FFT bin: `carrier_offset + 1` = bin **7** on every profile
  (`crates/coppa-codec/src/ofdm/mod.rs:323-326`).
- Active-carrier frequency band `[lo, hi]`:
  `lo = first_active_bin * carrier_spacing_hz`,
  `hi = (carrier_offset + total_active_carriers) * carrier_spacing_hz`
  (`crates/coppa-codec/src/ofdm/mod.rs:328-335`). For `hf_standard` this is
  **350–2700 Hz**; `hf_wide` is **350–2800 Hz**; `hf_narrow` is
  **350–800 Hz**; `vhf_wide` is **350–5900 Hz**. These HF bands are chosen
  to sit clear of a typical SSB radio's audio passband filters
  (`crates/coppa-codec/src/ofdm/mod.rs:170-174`), verified directly by test
  `crates/coppa-codec/src/ofdm/mod.rs:952-975` (lower edge ≥ 300 Hz, upper
  edge ≤ 2750 Hz for `hf_standard`/`hf_robust`/`hf_narrow`, ≤ 2850 Hz for
  `hf_wide`).

### 1.3 Profile selection is out-of-band, not signaled in-band

A conforming receiver **MUST** already know which `CoppaProfile` (i.e.
`fft_size`, `cp_samples`, carrier layout) the transmitter is using *before*
it can locate the preamble at all — the whole sync/demod pipeline is
parameterized by a `CoppaProfile` supplied at construction
(`CoppaModem::new`, `crates/coppa-codec/src/ofdm/coppa_modem.rs:293-318`;
`CoppaTransceiver::new`, `crates/coppa-protocol/src/modem/transceiver.rs:533-582`).
The header's `phy_mode`/`bandwidth` fields (§4) **MUST** be treated as
self-describing metadata only: this reference implementation does not
contain a `(phy_mode, bandwidth_id) → CoppaProfile` lookup that a receiver
consults to auto-select a profile at demodulation time. Profile agreement
between sender and receiver is an out-of-band (e.g. session-negotiation or
fixed-configuration) concern outside this spec's scope.

---

## 2. Carrier map and Hermitian packing

Coppa's OFDM signal is real-valued (transmitted as audio through an SSB
radio or sound card), produced by an IFFT with **Hermitian symmetry**: every
active positive-frequency bin `k` has its complex conjugate placed at bin
`fft_size - k`.

- Active carrier `i` (`i` in `0..total_active_carriers`) maps to FFT bin
  `first_active_bin() + i = carrier_offset + 1 + i`
  (`crates/coppa-codec/src/ofdm/mod.rs:323-326`,
  `crates/coppa-codec/src/ofdm/coppa_modem.rs:414-432` `build_ofdm_symbol`).
- For each active carrier, `freq[bin] = value` and
  `freq[fft_size - bin] = conj(value)`, **except** the Nyquist bin
  (`bin == fft_size/2`), which **MUST** carry only a real value
  (`crates/coppa-codec/src/ofdm/coppa_modem.rs:423-432`).
- A conforming implementation **MUST** keep `carrier_offset +
  total_active_carriers < fft_size / 2` (checked by `debug_assert!` at
  `crates/coppa-codec/src/ofdm/coppa_modem.rs:418-421`); every profile in
  §1.1 satisfies this with margin.
- The time-domain OFDM symbol is `IFFT(freq)`, taking the real part, with a
  cyclic prefix of `cp_samples` prepended (the *last* `cp_samples` samples
  of the IFFT output, copied to the front)
  (`crates/coppa-codec/src/ofdm/coppa_modem.rs:434-441`).

Within the active carrier range, positions are split between **pilot**
carriers (known values, for channel estimation) and **data** carriers
(payload/header bits); see §3.3 for the pilot placement pattern.

---

## 3. Preamble, probe symbol, and pilot pattern

Every Coppa frame begins with three fixed-content OFDM-symbol-lengths
before the header: a 2-symbol Newman-phase preamble, then one full-comb PN
probe symbol. `data_start = timing_offset + 3 * symbol_len` where
`symbol_len = fft_size + cp_samples`
(`crates/coppa-codec/src/ofdm/coppa_modem.rs:621`), confirming this 3-symbol
fixed prefix is structural, not incidental.

### 3.1 Preamble: Newman-phase comb, two identical symbols

The preamble occupies the **even-indexed** FFT bins within the profile's
active band:

```
preamble_comb_bins(profile) = { b in first_active_bin()..=(carrier_offset + total_active_carriers) : b % 2 == 0 }
```

(`crates/coppa-codec/src/ofdm/sync.rs:57-61`). For `hf_standard` this is
bins `{8, 10, 12, ..., 54}` — 24 tones. Even-only placement makes the
symbol body periodic with period `fft_size/2`, which is the property the
Schmidl-Cox two-identical-halves structure and the coarse CFO lag both rely
on (`crates/coppa-codec/src/ofdm/sync.rs:53-56`).

Each comb tone `k` (0-indexed within the comb, `k_tones` = comb length) gets
phase:

```
phi_k = pi * ((k + rotation) mod k_tones)^2 / k_tones
```

where `rotation = version` (the protocol version number)
(`crates/coppa-codec/src/ofdm/sync.rs:63-73`, `newman_phases`). This is a
**Newman phase sequence**, chosen for near-minimal peak-to-average power
ratio for an equal-amplitude comb; the `rotation` cyclically shifts the
phase assignment to **key the preamble by protocol version** without
changing its envelope class — this is the "version rotation for wire-format
identification" mechanism. Test
`crates/coppa-codec/src/ofdm/sync.rs:422-433`
(`preamble_versions_are_distinguishable`) confirms version-1 vs. version-2
combs decorrelate (normalized dot product < 0.5).

Construction (`generate_coppa_preamble`,
`crates/coppa-codec/src/ofdm/sync.rs:84-116`):

1. Place `v = (cos(phi_k), sin(phi_k))` at bin `bin_k` and `conj(v)` at bin
   `fft_size - bin_k` for every comb bin, IFFT.
2. Prepend the cyclic prefix (last `cp_samples` samples), producing one
   `symbol_len`-sample symbol.
3. **Unit-RMS normalize** this one symbol (divide by its own RMS).
4. Emit this normalized symbol **twice** (concatenated) — the 2-symbol,
   two-identical-halves preamble, total length `2 * symbol_len`.

Measured PAPR for `hf_standard`'s 24-tone comb is ~4.9–5.8 dB across
versions 1–4 (`crates/coppa-codec/src/ofdm/sync.rs:398-414`) — note this is
higher than the ~3 dB asymptotic Newman figure that only holds for large
tone counts; the code comment explicitly flags this as a measured,
independently-reverified correction to the design-doc's asymptotic claim.

The PN sequence for the probe symbol (§3.2) uses a **7-bit LFSR**,
polynomial `x^7 + x + 1` (taps at bits 6 and 0), seeded with
`(version + 1) & 0x7F` (never zero), producing `480` (= `fft_size / 2`)
values of `+1.0`/`-1.0`
(`coppa_pn_sequence`, `crates/coppa-codec/src/ofdm/sync.rs:21-51`).

### 3.2 Probe symbol: full-comb PN

Immediately after the 2-symbol preamble, one full OFDM symbol (**not**
just even bins — **every** active carrier, `total_active_carriers` of them)
carries the same version-keyed PN sequence (`coppa_pn_sequence(version)`),
indexed modulo the PN sequence's length, mapped to real BPSK values:

```
probe_carriers[i] = Complex(pn[i mod pn.len()], 0.0)   for i in 0..total_active_carriers
```

(`crates/coppa-codec/src/ofdm/coppa_modem.rs:482-490`). This full-comb probe
serves as a channel-estimation reference the delay-domain estimator
consumes for its per-frame bulk-delay calibration (§ implementation note
below); it is skipped by decode logic that doesn't need it. It replaced an
earlier all-ones symbol whose impulse-like time-domain PAPR (~19.8 dB) was
being clipped into spectral splatter — see the comment at
`crates/coppa-codec/src/ofdm/coppa_modem.rs:482-485`.

**(Informative)** The reference receiver uses this probe symbol to
calibrate a fixed per-frame bulk-delay bias
(`CoppaModem::measure_bulk_bias`/`probe_calibration`,
`crates/coppa-codec/src/ofdm/coppa_modem.rs:320-402`) before payload
equalization. This is a receiver-side estimation strategy, not a wire
requirement — an independent receiver implementation is free to use the
probe symbol differently as long as it correctly demodulates the same
transmitted bits.

### 3.3 Pilot pattern: even/odd alternation, all-`+1` value

Pilots use `CoppaPilotPattern` (`crates/coppa-codec/src/ofdm/pilots.rs:121-227`),
constructed once per `CoppaModem` from `(total_active_carriers,
pilot_carriers)`. **Pilot values are always the constant `Complex(1.0,
0.0)`** — there is no PN scrambling of pilot *values* (only the preamble
and probe symbols use PN/Newman phasing; ordinary payload/header pilots do
not). This has not changed since before Phase 2; the delay-domain estimator
and Kalman tracker work (Phase 2) changed *how pilots are used at RX*, not
their transmitted values.

Placement alternates by **OFDM symbol index parity** (symbol 0, 2, 4, ...
use one pattern; symbols 1, 3, 5, ... use a second, offset pattern), giving
denser effective frequency coverage when pooled across adjacent symbols:

```
spacing       = total_carriers / num_pilots
half_spacing  = spacing / 2
even_indices  = { min(i * spacing, total_carriers - 1) : i in 0..num_pilots }
odd_indices   = { min(i * spacing + half_spacing, total_carriers - 1) : i in 0..num_pilots }
```

(`crates/coppa-codec/src/ofdm/pilots.rs:133-157`). `pilot_indices(symbol_num)`
returns `even_indices` if `symbol_num % 2 == 0`, else `odd_indices`
(`crates/coppa-codec/src/ofdm/pilots.rs:159-166`), confirmed periodic with
period 2 by test `crates/coppa-codec/src/ofdm/pilots.rs:287-295`. For
`hf_standard` (48 total active carriers, 4 pilots): `spacing = 12`,
`even_indices = {0, 12, 24, 36}`, `odd_indices = {6, 18, 30, 42}`.

All non-pilot indices in the active-carrier range for a given symbol are
data carriers (`data_indices`, `crates/coppa-codec/src/ofdm/pilots.rs:169-174`).

---

## 4. Frame header

### 4.1 Symbol ordering

After the 3-symbol preamble+probe prefix (§3), the frame carries, in order:
protected header OFDM symbols, then payload OFDM symbols
(`modulate_mapped`, `crates/coppa-codec/src/ofdm/coppa_modem.rs:470-558`).
Header and payload data are both mapped through the *same* pilot-inserting
`build_ofdm_symbol` path, using the profile's alternating pilot pattern
(§3.3) at the correct running symbol index (header symbols occupy indices
`0..num_header_syms`; payload symbols continue from `num_header_syms`).

### 4.2 48-bit header field layout

`CoppaHeader` (`crates/coppa-codec/src/ofdm/frame.rs:239-276`) packs into
exactly 6 bytes, **MSB-first within each field and each byte**
(`to_bytes`/`from_bytes`, `crates/coppa-codec/src/ofdm/frame.rs:280-317`):

```
byte 0: [version:4]      [phy_mode:4]
byte 1: [frame_type:4]   [bandwidth:4]
byte 2: [fec_type:4]     [speed_level:4]
byte 3: [seq_num:8]
byte 4: [payload_len bits 11..4]
byte 5: [payload_len bits 3..0] [codewords-1:4]
```

Field semantics:

- `version` (4 bits): protocol version, keys the preamble/probe PN (§3).
- `phy_mode` (4 bits): `0` = HF/SSB, `1` = VHF
  (`crates/coppa-codec/src/ofdm/mod.rs:166`). Self-describing only (§1.3).
  The reference engine writes `0` in every header it sends, including on a
  VHF profile (`CoppaCore::encode_bytes_at`,
  `crates/coppa-engine/src/engine.rs:432,482`), so a receiver MUST NOT
  rely on this field to pick the profile.
- `frame_type` (4 bits): `CoppaFrameType` enum — `Data=0, Ack=1, Nak=2,
  Connect=3, ConnectAck=4, Disconnect=5, Beacon=6`
  (`crates/coppa-codec/src/ofdm/frame.rs:186-209`). Values `7..=15` are
  invalid; `from_bytes`/`from_bits` return `None` for them
  (`CoppaFrameType::from_u8`, same file, `:197-208`). This PHY enumeration
  is **not** the MAC frame type of §17.3, which differs at values 2–4. The
  reference transmitter writes only `Data` and `Beacon` (§16.1), and the
  reference receiver never reads this field; it classifies the payload by
  §16.2 instead.
- `bandwidth` (4 bits): `bandwidth_id` (§1.1). Self-describing only (§1.3).
- `fec_type` (4 bits): low 2 bits (`fec_type & 0x03`, `RV_MASK`,
  `crates/coppa-protocol/src/modem/transceiver.rs:243`) are the IR-HARQ
  redundancy version `rv` (0–3, §5.3); high 2 bits are reserved, always `0`
  in this codec (`crates/coppa-codec/src/ofdm/frame.rs:249-258`).
- `speed_level` (4 bits): wire-encoded MCS/speed level, 1-9. Values 0 and 10-15
  are invalid; see §6 for the HF restriction. `CoppaTransceiver::transmit`
  rejects them with `TransmitError::InvalidSpeedLevel`.
- `seq_num` (8 bits): sequence number, 0–255. The reference engine always
  writes `0` (`engine.rs:437,487`); ARQ sequence numbers are carried in
  the transport header (§18.1), not here.
- `payload_len` (12 bits, max 4095): **total** application-payload length in
  bytes, summed across **all** codewords for a multi-codeword frame (§9) —
  not any single codeword's share
  (`crates/coppa-codec/src/ofdm/frame.rs:263-269`). When §15's compression
  applies, this field counts **envelope bytes** (`0xFE` marker + LZ4 prefix
  + block, §15.1), not plaintext bytes; the per-level payload budget (§9)
  — which the transmitter checks against the post-compression length —
  remains the effective size limit, far below the field's 4095 maximum.
- `codewords` (4-bit wire nibble, decoded value `1..=16`): the wire nibble
  stores `codewords - 1`, so `codewords == 1` (the overwhelmingly common,
  pre-multi-codeword-era case) encodes to nibble `0` — byte-for-byte
  identical to the pre-Task-5 wire format's `reserved: 0`
  (`crates/coppa-codec/src/ofdm/frame.rs:220-238,283`). Only `1..=8` are
  produced/accepted by `CoppaTransceiver` today (`MAX_CODEWORDS = 8`,
  `crates/coppa-protocol/src/modem/transceiver.rs:205`); `9..=16` round-trip
  on the wire but are rejected by `transmit`
  (`TransmitError::TooManyCodewords`,
  `crates/coppa-protocol/src/modem/transceiver.rs:662-668`) — see §9.

Round-trip and boundary behavior verified by tests at
`crates/coppa-codec/src/ofdm/frame.rs:427-588` (all header fields, all
frame types, max payload_len=4095, full codewords range including the
headroom values 9 and 16).

### 4.3 Protected-header FEC framing

The 48 raw header bits are **never** sent unprotected. `header_fec`
(`crates/coppa-codec/src/ofdm/header_fec.rs`) wraps them:

```
48 header bits + 16-bit CRC + 8-bit zero pad = 72 info bits
  -> 6 x Golay(24,12) codewords = 144 coded bits
  -> stride-5 bit interleave
  -> BPSK (bit 0 -> +1, bit 1 -> -1)
```

(`crates/coppa-codec/src/ofdm/header_fec.rs:6-33,76-107`). Constants:
`PROTECTED_HEADER_CODED_BITS = 144`
(`crates/coppa-codec/src/ofdm/header_fec.rs:26`), `INFO_BITS = 72`, `N_WORDS
= 6`, `INTERLEAVE_STRIDE = 5` (`:28-33`).

- **CRC-16**: computed over the raw 6 header bytes (`hb = header.to_bytes()`)
  using `CRC_16_IBM_SDLC` (the `crc` crate's named constant for that
  polynomial family), appended MSB-first as 16 info bits
  (`crates/coppa-codec/src/ofdm/header_fec.rs:23,79,88-90`).
- **Zero pad**: 8 bits, always `0`, appended after the CRC to reach 72 info
  bits total (`crates/coppa-codec/src/ofdm/header_fec.rs:91`). A decoder
  **MUST** reject (drop) any candidate whose decoded pad bits are nonzero
  (`crates/coppa-codec/src/ofdm/header_fec.rs:117-120`).
- **Golay(24,12) generator**: systematic `G = [I_12 | A]`, with `A`'s 12
  row masks (12-bit, MSB = column 0) given by

  ```
  A_ROWS = [0x7FF, 0xEE2, 0xB71, 0xDB8, 0xADC, 0x96E,
            0x8B7, 0xC5B, 0xE2D, 0xF16, 0xB8B, 0xDC5]
  ```

  (`crates/coppa-codec/src/ofdm/golay.rs:13-15`). `golay24_encode(info)`
  builds the 24-bit codeword as `[info(12 bits) | parity(12 bits)]`, info in
  bit positions 23..12
  (`crates/coppa-codec/src/ofdm/golay.rs:22-32`). Each of the 6 12-bit info
  chunks is packed MSB-first from the 72 info bits
  (`crates/coppa-codec/src/ofdm/header_fec.rs:95-104`). The minimum distance
  is 8, correcting up to 3 errors per 24-bit word (verified offline per the
  module doc, `crates/coppa-codec/src/ofdm/golay.rs:5-7`; correction-radius
  test at `crates/coppa-codec/src/ofdm/header_fec.rs:262-271`).
- **Stride-5 interleave**: `interleave(coded)[(i * 5) mod 144] = coded[i]`
  (coded bit `i` is placed at output position `(i * 5) mod 144`) is applied
  to the concatenated 144 coded bits before BPSK mapping
  (`crates/coppa-codec/src/ofdm/header_fec.rs:35-41`), a bijection since
  `gcd(5, 144) = 1` (round-trip test at `:254-259`). This spreads each
  Golay word's 24 bits across the header's OFDM symbols so a persistent
  single-carrier or single-symbol fading null does not concentrate errors
  in one word beyond its 3-error correction budget.
- **BPSK mapping**: coded bit `0` → `Complex(+1, 0)`, bit `1` → `Complex(-1,
  0)` (`crates/coppa-codec/src/ofdm/coppa_modem.rs:494-503`) — the same
  convention as `BpskMapper` (§6.1).

A receiver **MUST** implement (or an equivalent of) the soft decoder used on
the live RX path, `decode_header_soft`
(`crates/coppa-codec/src/ofdm/header_fec.rs:164-223`): deinterleave 144
received LLRs, soft-ML-decode each of the 6 Golay words to its 2
best-scoring candidate info words (`golay24_decode_soft`,
`crates/coppa-codec/src/ofdm/golay.rs:121`), then search combinations (all
best-guesses first, then each single word flipped to its runner-up, then
all pairs flipped — at most `1+6+15=22` CRC-16 checks) for the first
combination whose zero-pad and CRC-16 both pass. This is a receiver
strategy choice (an independent implementation could instead attempt only
the hard-decision `decode_header`, `crates/coppa-codec/src/ofdm/header_fec.rs:143-162`,
at a real robustness cost); the **wire format** (Golay generator, CRC
polynomial, pad, interleave stride) in this section is what is normative.

`num_header_syms = PROTECTED_HEADER_CODED_BITS.div_ceil(data_carriers_per_symbol)`
(`crates/coppa-codec/src/ofdm/coppa_modem.rs:637`); for `hf_standard` (44
data carriers/symbol) this is `144.div_ceil(44) = 4` OFDM symbols. The last
header symbol is padded with `Complex(1,0)` (BPSK-zero) past the 144 real
coded bits (`crates/coppa-codec/src/ofdm/coppa_modem.rs:505-513`).

---

## 5. Forward error correction (payload)

### 5.1 Mother code: 3GPP NR BG2, Zc = 176

Every speed level's payload FEC is **one shared** 5G-NR-style LDPC base
graph 2 (BG2) mother code, auto-transcribed from **3GPP TS 38.212 §5.3.2
Table 5.3.2-3**, lifting-size family `i_LS = 5` fixed at `Zc = 176`
(`crates/coppa-protocol/src/fec/ldpc/nr_bg2.rs:1-24`; generator provenance
documented in `tools/gen_nr_bg2/src/main.rs`). Key constants:

| Constant | Value | Source |
|---|---|---|
| `ZC` (lifting factor) | 176 | `nr_bg2.rs:14` |
| `BASE_ROWS` | 42 | `nr_bg2.rs:16` |
| `BASE_COLS` | 52 | `nr_bg2.rs:18` |
| `KB` (info columns) | 10 | `nr_bg2.rs:20` |
| `CORE_PARITY_COLS` | 4 | `nr_bg2.rs:22` |
| `PUNCTURED_INFO_COLS` | 2 | `nr_bg2.rs:24` |
| Non-zero base-graph entries | 197 | `nr_bg2.rs:26-79` |
| `NrLdpc::INFO_LEN` (`KB*ZC`) | 1760 | `ldpc/mod.rs:96` |
| `NrLdpc::MOTHER_LEN` (`(BASE_COLS-PUNCTURED_INFO_COLS)*ZC`) | 8800 | `ldpc/mod.rs:98` |

`NrLdpc::encode(info: [u8; 1760]) -> [u8; 8800]` produces
`[info[2*ZC..], parity]`: the leading `2*ZC = 352` systematic bits are
**punctured** (never transmitted, standard NR practice), followed by all
parity bits (`crates/coppa-protocol/src/fec/ldpc/mod.rs:100-110`).

**Note on a superseded legacy codec:** `crates/coppa-protocol/src/fec/ldpc/codes.rs`
defines a *different*, older set of six per-rate QC-LDPC codes (IEEE
802.11-2012 Annex F base matrices, `Z = 81`, `N = 1944`) and a `CodeRate`
enum. Per `crates/coppa-protocol/src/fec/ldpc/mod.rs:67-70`: "kept for
reference/back-compat but **no longer used by `CoppaTransceiver`**." A
conforming implementation **MUST NOT** use this legacy codec's base
matrices — only the NR BG2 mother code above is on the wire. See §11 for a
labeling inconsistency this legacy enum causes.

### 5.2 Shortening + rate matching (per-speed-level rate realization)

Every speed level uses the **same** mother code; its nominal code rate is
realized by *shortening*: only the first `k_used` of the mother code's 1760
systematic info bits actually carry payload+padding; the remaining
`1760 - k_used` are known zero-pad, never transmitted, and reconstructed
(pinned) at RX (§5.4). `k_used_for_level`
(`crates/coppa-protocol/src/modem/speed_levels.rs:61-75`):

| Wire level | Modulation | `k_used` | Nominal rate | Notes |
|---|---|---|---|---|
| 1 | BPSK | 486 | 1/4 | |
| 2 | BPSK | 972 | 1/2 | |
| 3 | QPSK | 972 | 1/2 | |
| 4 | QPSK | 1458 | 3/4 | |
| 5 | 8PSK | 1296 | 2/3 | |
| 6 | 16QAM | 972 | 1/2 | |
| 7 | 16QAM | 1458 | 3/4 | |
| 8 | 64QAM | 1296 | 2/3 | |
| 9 | 64QAM | 1620 | **5/6** | wire-format-breaking change from a pre-Task-4 7/8 (1701) — see §0.1 |

(`k_used_for_level` match arms, `crates/coppa-protocol/src/modem/speed_levels.rs:62-74`;
audited-ladder round-trip test at `crates/coppa-protocol/src/fec/ldpc/mod.rs:245-255`.)

`CODED_BLOCK_LEN = 1944` is the fixed number of coded bits selected out of
the rate-matching circular buffer for **every** speed level, regardless of
`k_used` (`crates/coppa-protocol/src/modem/transceiver.rs:173`; matches the
legacy codec's `CODED_BITS` value by coincidence of both independently being
1944, not by sharing implementation).

Rate matching follows **3GPP TS 38.212 §5.4.2**'s circular-buffer procedure
(`crates/coppa-protocol/src/fec/ldpc/rate_match.rs:1-29`):

```
buffer(k_used) = mother_info[0 .. k_used - 2*ZC]  ++  mother_parity[..]
```

i.e. the transmitted (non-punctured, non-shortened) info prefix followed by
*all* parity bits — the buffer is never further truncated
(`rate_match.rs:16-24`). `E = 1944` coded bits are then read **circularly**
starting at offset `k0(rv)`:

```
k0(rv) = floor( raw(rv) / ZC ) * ZC,  where raw(rv) = 0, buf_len/4, buf_len/2, 3*buf_len/4  for rv = 0,1,2,3
```

(`k0_offset`, `crates/coppa-protocol/src/fec/ldpc/rate_match.rs:78-87`) —
`k0` is always rounded down to a `Zc`-multiple boundary, since a QC-LDPC
circular-buffer read must start on a lifted-block boundary. `rate_match`
(`:95-100`) and its LLR-domain mirror `rate_match_llr` (`:115-120`) both
select `buf[(k0+i) mod buf_len]` for `i in 0..E`.

### 5.3 Redundancy versions and IR-HARQ

`fec_type & RV_MASK` (§4.2) carries `rv in 0..=3`. A fresh (non-retransmitted)
frame **MUST** use `rv = 0` (`k0 = 0`, i.e. the buffer's start). On
retransmission, the sender **SHOULD** cycle RV in the order
`rv_for_attempt(attempt) = [0, 2, 3, 1][attempt mod 4]`
(`crates/coppa-protocol/src/arq.rs:164-167`) — standard LTE/5G-NR IR-HARQ
order (RV2 first, maximizing new parity coverage since RV0/RV2 sample very
different regions of the buffer), cycling back to RV0 (Chase-combining) on
the 4th retransmission. A receiver combines soft LLRs across retransmissions
of the same `seq` by rate-dematching each transmission's LLRs at its own
`rv` into the shared mother-length buffer and **summing** overlapping
positions (`rate_dematch`'s doc, `crates/coppa-protocol/src/fec/ldpc/rate_match.rs:122-140`).

The reference daemon does not exercise RV cycling. Its retransmissions are
re-encoded through the engine, which writes `fec_type = 0` and `seq_num = 0`
on every frame (`engine.rs:435,437`), so every on-air frame is RV0 and
`rv_for_attempt` has no production caller. Data retransmissions are byte-identical
at the MAC and transport layers; CP-control retries refresh their ACK fields
(§19.4). A receiver MUST still decode any
`rv` correctly, because a conforming transmitter MAY cycle it.
An RV1-RV3 frame is not self-decodable at every level: measured on a clean
channel, a lone RV1, RV2 or RV3 frame fails to converge at L4, L5 and L7-L9,
and a lone RV2 frame fails at L2, L3 and L6. Such a frame decodes by
combining with the earlier transmission of the same `seq`, and the §14
retransmission vectors test exactly that.

### 5.4 Scrambling and known-pad LLR pinning

Before LDPC encoding, the 1760-bit info block (payload + CRC-32 trailer +
zero padding out to `k_used`, further zero-padded to 1760) is **XORed with
a PRBS scrambler**: polynomial `x^15 + x^14 + 1` (DVB-S2-style), fixed seed
`0x4A80`, self-inverse (`crates/coppa-protocol/src/fec/scrambler.rs:1-16`).
The keystream bit at index `i` depends only on the LFSR's own running state
(not on the data being scrambled), which is what lets a receiver compute
the exact scrambled value of any all-zero padding region without knowing
the real payload (`prbs_bits`, `crates/coppa-protocol/src/fec/scrambler.rs:18-33`).

A receiver **SHOULD** pin known-zero padding LLRs to a high-confidence value
before LDPC decoding rather than trusting the (noisy or entirely absent)
channel observation there: `pin_known_pad`
(`crates/coppa-protocol/src/fec/ldpc/mod.rs:186-210`) sets every info-bit
position in `payload_bits..KB*ZC` (both the shortened-but-transmitted pad
`payload_bits..k_used` and the never-transmitted shortened tail
`k_used..KB*ZC`) to `±pin` according to the PRBS keystream's expected value
at that index, leaving genuine payload bits inside the always-punctured
leading `2*ZC` region untouched.

### 5.5 Payload integrity: per-codeword CRC-32

Each codeword's payload chunk gets its own 4-byte trailer:
`CRC_32_ISO_HDLC` checksum, appended **big-endian**
(`checksum.to_be_bytes()`), before LDPC info-bit packing
(`crates/coppa-protocol/src/modem/transceiver.rs:4,185,700-703`).
`PAYLOAD_CRC_LEN = 4` (`transceiver.rs:192`). A receiver **MUST** verify
this CRC-32 after LDPC decoding and descrambling and **MUST** reject the
codeword's payload on mismatch.

### 5.6 Non-normative: reference decoder algorithm

**(Informative)** The reference LDPC decoder is a layered normalized
min-sum belief-propagation decoder with scale `NR_DEFAULT_SCALE = 0.75` and
iteration cap `NR_DEFAULT_MAX_ITERATIONS = 30`
(`crates/coppa-protocol/src/fec/ldpc/decoder.rs:365,371,414`). This is a
receiver implementation choice, not a wire requirement — any decoder that
correctly decodes NR BG2 codewords built per §5.1–§5.2 is conformant. (Do
not confuse this `0.75` with the *legacy* per-rate codec's unrelated
`DEFAULT_SCALE = 0.8` / `DEFAULT_MAX_ITERATIONS = 50`,
`crates/coppa-protocol/src/fec/ldpc/decoder.rs:32,35` — that decoder
belongs to the superseded codec of §5.1 and is not used by
`CoppaTransceiver`.)

---

## 6. Constellation mapping and speed-level table

`SPEED_LEVELS` (`crates/coppa-codec/src/ofdm/coppa_modem.rs:37-101`) and
`speed_level_components` (`crates/coppa-protocol/src/modem/speed_levels.rs:6-28`)
together define, per wire level:

| Level | Mapper | `bits_per_symbol` | PAPR target (dB) |
|---|---|---|---|
| 1 | BPSK | 1 | 6.0 |
| 2 | BPSK | 1 | 6.0 |
| 3 | QPSK | 2 | 7.0 |
| 4 | QPSK | 2 | 7.0 |
| 5 | 8PSK | 3 | 8.0 |
| 6 | 16QAM | 4 | 9.5 |
| 7 | 16QAM | 4 | 11.0 |
| 8 | 64QAM | 6 | 11.0 |
| 9 | 64QAM | 6 | 14.0 |

(`SPEED_LEVELS` array, `crates/coppa-codec/src/ofdm/coppa_modem.rs:37-101`;
mapper selection, `crates/coppa-protocol/src/modem/speed_levels.rs:15-27`).
PAPR targets are consumed by `papr_clip` (§7) at TX.

A transmitter on an HF profile (`phy_mode` 0) **MUST NOT** send level 9;
it is defined for `vhf_wide` only. HF engines expose levels 1-8 through
`CoppaCore::available_speed_levels`, and reject level 9 in both
`set_speed_level` and `encode_bytes_at_level`.

### 6.1 Per-mapper bit conventions (`coppa-codec`)

- **BPSK** (`BpskMapper`, `crates/coppa-codec/src/bpsk.rs:6-64`): bit `0` →
  `+1`, bit `1` → `-1`.
- **QPSK** (`QpskMapper`, `crates/coppa-codec/src/qpsk.rs:31-49`): 2 bits
  `(b0, b1)` map to `SCALE*(1-2*b1, 1-2*b0)` with
  `SCALE = 1/sqrt(2)` — `b0` sets the imaginary (Q) sign, `b1` the real (I)
  sign. Constellation table:
  `00→(S,S), 01→(-S,S), 10→(S,-S), 11→(-S,-S)`
  (`crates/coppa-codec/src/qpsk.rs:35-39`).
- **8PSK** (`Psk8Mapper`, `crates/coppa-codec/src/psk8.rs:1-40`): 3 bits
  Gray-coded via `GRAY_ORDER = [0,1,3,2,6,7,5,4]`
  (`crates/coppa-codec/src/psk8.rs:13`) into one of 8 equally-spaced unit
  circle points at angle `2*pi*index/8`.
- **16QAM** (`Qam16Mapper`, `crates/coppa-codec/src/qam16.rs:1-40`): I axis
  uses bits `[b0,b1]`, Q axis uses bits `[b2,b3]`. Per-axis Gray mapping
  `idx=(b_msb<<1)|b_lsb` into `LEVEL=[3,1,-1,-3]` (00→+3, 01→+1, 11→-1,
  10→-3), normalized by `NORM = 1/sqrt(10)` (`crates/coppa-codec/src/qam16.rs:15-25`).
- **64QAM** (`Qam64Mapper`, `crates/coppa-codec/src/qam64.rs:1-45`): I axis
  uses bits `[b0,b1,b2]`, Q axis uses `[b3,b4,b5]`. 3-bit Gray table
  `GRAY_TO_IDX=[0,1,3,2,7,6,4,5]` into `LEVEL=[7,5,3,1,-1,-3,-5,-7]`,
  normalized by `NORM = 1/sqrt(42)` (`crates/coppa-codec/src/qam64.rs:14-27`).

---

## 7. Interleavers

Coppa uses two interleaving stages, layered:

### 7.1 Intra-codeword block interleaver (`BlockInterleaver`)

For every codeword, the `CODED_BLOCK_LEN = 1944` coded bits are written
row-wise across `carriers = profile.data_carriers` columns and read
column-wise (spreading adjacent coded bits across both time and frequency):

```
rows = ceil(block_size / carriers)
write: grid[row * carriers + col] = bits[row * carriers + col]   (row-major fill)
read:  output = [ grid[row*carriers+col] for col in 0..carriers for row in 0..rows if row*carriers+col < block_size ]
```

(`BlockInterleaver::new`/`interleave`,
`crates/coppa-codec/src/ofdm/interleaver.rs:11-37`). **Pad cells (grid
positions ≥ `block_size`) are skipped, never emitted** — this is a
deliberate, tested fix for a historic puncture bug where 35 of 1944 bits
were silently dropped for the `1944/44`-carrier case (regression tests at
`crates/coppa-codec/src/ofdm/interleaver.rs:87-125`). A soft-LLR mirror,
`interleave_soft`, applies the identical index permutation for `f32` values
(`:46-62`).

### 7.2 Intra-frame cross-codeword interleaver (`CrossFrameInterleaver`, reused)

For multi-codeword frames (§9) at speed level ≥ 5, an additional
interleaving stage spreads each codeword's 1944 coded bits evenly across
all `codewords` time-slots **within the same frame**, so a single faded
region damages only `1/codewords` of every codeword rather than
concentrating damage in one codeword.

This reuses `CrossFrameInterleaver`
(`crates/coppa-codec/src/ofdm/cross_frame_interleaver.rs`) — despite its
name and module doc describing spreading "across `N` **frames**"
(`:1-5`), `CoppaTransceiver::transmit` invokes it with `codewords` playing
the role of "`N` frame-blocks" and 1 frame's `codewords` codewords playing
the role of "`N` codewords", i.e. the *same permutation math* is
reinterpreted as "N codeword time-slots within one frame" instead of its
originally-described cross-frame use
(`crates/coppa-protocol/src/modem/transceiver.rs:720-739`, explicit comment
at `:721-728`). See §9 for the gating condition.

For `num_frames = N` (here, `codewords`) and `coded_bits_per_codeword = C`
(= 1944), with `Cn = C / N` (even stripe size):

```
even = Cn * N
for input = k*C + i  (codeword k, position i):
  if i < even:
    g = i / Cn; b = i % Cn; f = (k + g) mod N
    output = f*C + (k*Cn + b)
  else:                                  # remainder region, only if N does not divide C
    r = i - even; f = (k + r) mod N
    output = f*C + even + r
```

(`CrossFrameInterleaver::new`, `crates/coppa-codec/src/ofdm/cross_frame_interleaver.rs:17-51`).
This is a proven bijection (round-trip tests at
`crates/coppa-codec/src/ofdm/cross_frame_interleaver.rs:78-131`), including
the non-exact-division remainder branch.

### 7.3 Deleted component: no protocol-side generic interleaver

docs/LIMITATIONS.md states the old `coppa-protocol::fec::interleaver`
was deleted as dead code in Phase 3 Task 9. This spec confirms that by
direct inspection: `crates/coppa-protocol/src/fec/` contains only
`ldpc/`, `mod.rs`, `outer_rs.rs` and `scrambler.rs` — **no**
`interleaver.rs`. The interleaving described in §7.1–§7.2 lives entirely in
`coppa-codec`, not `coppa-protocol`.

---

## 8. Header FEC A_ROWS / CRC / interleave — see §4.3

(Kept as a single combined section above rather than duplicated, since
header FEC and payload FEC use unrelated mechanisms — Golay(24,12) +
CRC-16 for the header vs. NR BG2 LDPC + CRC-32 for the payload.)

---

## 9. Multi-codeword framing

A single frame **MAY** carry `codewords` (1–8 in production; see §4.2 for
the full 1–16 wire-representable range) independent LDPC codewords
back-to-back in its payload, each with its own CRC-32 trailer (§5.5).
`MAX_CODEWORDS = 8` (`crates/coppa-protocol/src/modem/transceiver.rs:205`);
`CoppaTransceiver::transmit` **MUST** reject `header.codewords >
MAX_CODEWORDS` with `TransmitError::TooManyCodewords`
(`crates/coppa-protocol/src/modem/transceiver.rs:662-668`).

### 9.1 Payload splitting

`header.payload_len` (§4.2) is the **total** payload length across all
codewords. `split_payload_across_codewords(total_len, codewords)` computes
each codeword's `(start, len)` byte range:

```
base      = total_len / codewords          (integer division)
remainder = total_len % codewords
chunk[k].len = base + 1  if k < remainder else base
```

(`crates/coppa-protocol/src/modem/transceiver.rs:515-530`) — the `+1` goes
to the **first** `remainder` chunks, guaranteeing (given the caller's
oversize check) no single chunk ever exceeds
`max_payload_for_level(level)`. TX (`transmit`,
`crates/coppa-protocol/src/modem/transceiver.rs:687`) and RX
(`receive_core`, `crates/coppa-protocol/src/modem/transceiver.rs:1204`)
**MUST** use this identical algorithm — they must never diverge, or a
receiver would slice a sender's codewords at the wrong byte boundaries.

`max_multi_payload_for_level(level, codewords) = codewords *
max_payload_for_level(level)`, where `max_payload_for_level(level) =
k_used_for_level(level)/8 - PAYLOAD_CRC_LEN` (integer division)
(`crates/coppa-protocol/src/modem/speed_levels.rs:87-102`).

### 9.2 Per-frame pipeline

For each codeword `k` in order: append CRC-32 trailer → pack into a
1760-bit NR BG2 info block (payload+CRC bits, zero-padded to `k_used`, then
to 1760) → scramble → LDPC-encode → rate-match to 1944 coded bits at the
frame's `rv` (§5.2–§5.4)
(`crates/coppa-protocol/src/modem/transceiver.rs:696-718`). All `codewords`
codewords' 1944-bit blocks are concatenated codeword-major
(`all_coded`, length `codewords * 1944`).

### 9.3 Cross-codeword interleave gate

`CROSS_CODEWORD_INTERLEAVE_MIN_LEVEL = 5`
(`crates/coppa-protocol/src/modem/transceiver.rs:26`). The §7.2 interleave
is applied **iff** `codewords > 1 && speed_level >= 5`
(`cross_codeword_interleave_enabled`,
`crates/coppa-protocol/src/modem/transceiver.rs:614-616,734`); otherwise
each codeword's 1944 bits are transmitted as their own contiguous
time-slot, unpermuted. A single-codeword frame always skips this stage.

### 9.4 Per-slot mapping

Each of the `codewords` 1944-bit time-slots (post-interleave-gate, §9.3) is
independently passed through the §7.1 `BlockInterleaver` and then the
speed level's constellation mapper (§6); the resulting per-slot symbol
streams are concatenated in slot order into one flat payload-symbol stream
for `modulate_mapped`, which has no notion of codewords — it just packs
symbols into consecutive OFDM symbols
(`crates/coppa-protocol/src/modem/transceiver.rs:741-755`).

### 9.5 Known scope cuts (not implemented)

Per docs/LIMITATIONS.md and `docs/adr/007-multi-codeword-frames.md`
(decisions 4–5): ACK addressing, turbo re-estimation, and persistent IR-HARQ
LLR combining are **not** extended to the per-codeword level. A
multi-codeword frame is retransmitted, if at all, as a whole (same `seq`,
cycling `rv` via the mechanism in §5.3) rather than per
`(seq, codeword-index)`; turbo re-estimation and IR-HARQ combining are only
active for `codewords <= 1`, taking the exact pre-multi-codeword decode
path otherwise.

---

## 10. TX conditioning

After OFDM-modulating the preamble + probe + header + payload symbol
sequence (§3–§6, §9), `modulate_mapped`
(`crates/coppa-codec/src/ofdm/coppa_modem.rs:527-557`) applies, in order:

1. **Section RMS leveling.** The frame is split into 3 sections —
   `[0, 2*sym)` (preamble), `[2*sym, 3*sym)` (probe), `[3*sym, end)`
   (header+payload body), where `sym = fft_size + cp_samples` — and each
   section's RMS is independently scaled to match the body section's RMS
   (`crates/coppa-codec/src/ofdm/coppa_modem.rs:545-550`). This is
   **mandatory for every profile** (HF and VHF), not HF-specific: without
   it, the preamble's unit-RMS normalization (§3.1) leaves it ~30–34 dB
   hotter than the body's naturally quiet sparse-bin IFFT output, starving
   the header/payload of virtually all injected noise budget under a
   whole-frame-mean-power SNR convention (documented failure mode,
   `crates/coppa-codec/src/ofdm/coppa_modem.rs:527-544`).
2. **Raised-cosine inter-symbol taper (`rc_overlap`).** Every symbol
   boundary is cross-faded over `RC_OVERLAP = 24` samples (0.5 ms @ 48 kHz)
   (`crates/coppa-codec/src/ofdm/coppa_modem.rs:109-110,1479-1493`), a
   raised-cosine taper worth ~15–20 dB of out-of-band sidelobe suppression
   per its doc comment.
3. **PAPR clip** at the speed level's `papr_target_db` (§6 table)
   (`papr_clip`, `crates/coppa-codec/src/ofdm/mod.rs:421-450`): samples
   whose magnitude exceeds `RMS * 10^(target_db/20)` are hard-clipped to
   that threshold, sign preserved.
4. **TX bandpass filter — HF profiles only** (`phy_mode == 0`): a
   **601-tap, linear-phase, Blackman-windowed-sinc bandpass**, passband
   **250–2850 Hz** at the profile's sample rate, except `bandwidth_id 0`
   (`hf_narrow`), which uses **300–850 Hz**
   (`crates/coppa-codec/src/ofdm/coppa_modem.rs:299-306`;
   `design_bandpass`, `crates/coppa-dsp/src/fir.rs:1-24`, window
   `0.42 - 0.5*cos(x) + 0.08*cos(2x)`). **Not applied** to VHF profiles
   (`phy_mode == 1`) — their carrier band (up to ~5.9 kHz) and shorter CP
   (60 samples) are incompatible with this filter's passband/group delay
   (`crates/coppa-codec/src/ofdm/coppa_modem.rs:183-203`). Note this 601-tap
   filter's 250–2850 Hz passband is a *TX/RX conditioning* parameter,
   distinct from (and deliberately wider than) the *carrier placement*
   band computed in §1.2 (e.g. 350–2700 Hz for `hf_standard`) — the two
   numbers serve different purposes and are not expected to match.
5. **Peak normalize** to `TX_PEAK = 0.5` (fraction of full scale)
   (`crates/coppa-codec/src/ofdm/coppa_modem.rs:117,1495-1504`): the whole
   frame's samples are scaled so the single largest-magnitude sample equals
   exactly `0.5`.

A conforming transmitter **MUST** apply steps 1, 2, 3, and 5 for every
profile, and step 4 for HF profiles only. A conforming receiver is not
required to replicate any specific TX-side conditioning internally, only to
correctly demodulate its result — an RX-side bandpass filter matching step
4's passband is used by the reference receiver
(`crates/coppa-protocol/src/modem/transceiver.rs:535-542`) but this is a
receiver strategy choice (**SHOULD**, not **MUST**).

---

## 11. Byte/bit orders — cross-reference

Negotiated outer-coded session framing is specified in §22, and session
application records (stream 1) in §23.

| Structure | Order | Source |
|---|---|---|
| `CoppaHeader` 6-byte packing | MSB-first per field and per byte | `crates/coppa-codec/src/ofdm/frame.rs:280-292` |
| Header CRC-16 (`CRC_16_IBM_SDLC`) | appended MSB-first as 16 info bits | `crates/coppa-codec/src/ofdm/header_fec.rs:79,88-90` |
| Header FEC info-bit packing (bytes → bits) | MSB-first (`(byte >> shift) & 1`, `shift` from 7 down to 0) | `crates/coppa-codec/src/ofdm/header_fec.rs:83-86` |
| Golay(24,12) codeword packing | MSB-first (bit 23 down to 0) | `crates/coppa-codec/src/ofdm/header_fec.rs:101-104` |
| Payload CRC-32 (`CRC_32_ISO_HDLC`) trailer | appended **big-endian** (`to_be_bytes()`) | `crates/coppa-protocol/src/modem/transceiver.rs:700-703` |
| Payload info-bit packing (bytes → bits, pre-LDPC) | MSB-first | `crates/coppa-protocol/src/modem/transceiver.rs:706-710` |
| `Callsign::encode` (8 chars × 6 bits → 6 bytes) | packed MSB-first, 6-bit codes concatenated big-endian across byte boundaries (§17.2) | `crates/coppa-protocol/src/mac.rs:109-132` |
| `MacPdu::to_bytes` | byte 0 = `[version:4][frame_type:4]` (MSB-first), then dest (6B), src (6B), ssid (1B, low nibble), payload (§17.1) | `crates/coppa-protocol/src/mac.rs:219-238` |
| `TransportPdu::to_bytes` | byte 0 = `[session_id:4][type:4]`, seq, ack, `ack_bitmap` u32 **big-endian**, payload (§18.1) | `crates/coppa-protocol/src/transport.rs:238-258` |
| `LinkCapabilities::to_bytes` | `max_payload_size` u16 **big-endian**, then single bytes (§20.1) | `crates/coppa-protocol/src/session.rs:81-93` |
| PRBS scrambler LFSR | `x^15 + x^14 + 1`, seed `0x4A80`, self-inverse XOR | `crates/coppa-protocol/src/fec/scrambler.rs:6-16` |
| Preamble PN LFSR (`coppa_pn_sequence`) | 7-bit, `x^7 + x + 1`, seed `(version+1) & 0x7F` | `crates/coppa-codec/src/ofdm/sync.rs:21-51` |

The MAC, transport, ARQ and session layers are carried as the OFDM
payload's application bytes (§5.5's "payload"), not as PHY-layer
structures. They are specified normatively in §16–§20, with frozen vectors
in §21.

**Session framing (COP-38, 0.3.0).** Inside an established session, a MAC
`Data` frame's payload is a `TransportPdu` (`crates/coppa-protocol/src/transport.rs`)
of type `Reliable`: a 7-byte header `[session_id:4 | type:4][seq][ack][bitmap:4]`
followed by the host bytes. The transport `session_id` is 0 and ignored on
receipt (session ids are local slot numbers), and the ACK fields are zero, so
a retransmission is byte-identical to the first send. The receiver answers
every such frame, duplicates included, with a MAC `Ack` frame (type 1)
whose payload is `TransportPdu::new_ack(0, ack_num, bitmap)` from its
`ArqRx`. The window is 1 (stop-and-wait) on both sides. A `Data` payload
that does not parse as a `Reliable` `TransportPdu` (a pre-0.3.0 sender) is
dropped without delivery and without an ACK. Handshake, `Disconnect`,
`Keepalive` and `Beacon` frames were unchanged by COP-38; COP-69 later
defined capability flag bit 1 (`multi_frame_ack`, §20.1). §17–§20 are the
full, current specification of these layers; this note is history.

**Datagram framing (COP-138).** One KISS data frame becomes one uncompressed
MAC `Datagram` PDU in a PHY `Data` frame, using the fewest codewords that fit
from 1 through 8 at the current speed level. MAC byte 0 is `0x19` (version 1,
frame type 9); bytes 1–6 are all zero for the broadcast destination; bytes
7–12 hold the transmitting station's 6-bit packed source callsign; byte 13
is SSID 0; bytes 14 onward contain the KISS data unchanged. There is no
fragmentation, acknowledgement or retry. Receivers deliver broadcast
Datagram payloads only to their KISS clients. Older stations do not recognise
type 9 and forward the entire PDU raw to their host data clients.

---

## 12. Discrepancy note: stale `CodeRate` label for speed level 9

`speed_level_components(9)` returns `CodeRate::Rate7_8`
(`crates/coppa-protocol/src/modem/speed_levels.rs:24`, confirmed by test
`crates/coppa-protocol/src/modem/speed_levels.rs:249`), a legacy-codec
label (§5.1) that no longer matches level 9's *real* rate. Per §5.2,
level 9's actual `k_used = 1620` is rate **5/6**, not 7/8 — the 7/8→5/6
change was a deliberate wire-format break (§0.1, §5.2). Tracing the call
site (`CoppaTransceiver::new`,
`crates/coppa-protocol/src/modem/transceiver.rs:554-567`) confirms this
`CodeRate` return value is destructured as `_code_rate` and **discarded** —
it has no effect on the actual rate-matching pipeline (which uses only
`k_used_for_level`, §5.2). This is dead/stale metadata, not a wire-format
bug: it affects no transmitted bit. An implementer should use §5.2's
`k_used` table as the source of truth for level 9's rate, not this enum
label. `SPEED_LEVELS[8]`'s `ldpc_rate_num`/`ldpc_rate_den`
(`coppa_codec::ofdm::coppa_modem`) carries the same stale 7/8;
`coppa_protocol::modem::code_rate_for_level` derives the real rate from
`k_used`, and `coppa profiles` shows that rate.

### CLI payload-budget mapping

`coppa profiles` (and its deprecated `coppa config` alias) reports
`max_payload_bytes` with `max_payload_scope: "encoded_bytes_per_codeword"`
in profile and level JSON records. This is the one-codeword budget from §5.2
and §9: bytes after compression and before FEC, including any transport headers
but excluding the per-codeword CRC. Here `encoded` means the prepared payload,
not encoded audio samples. The level JSON air-time fields (`hf_airtime_ms` and
`vhf_airtime_ms`) describe a single-codeword frame, including frame overhead.

This budget is not a cap on a daemon host write. Larger stream writes are chunked;
how much raw input fits depends on compression and transport headers. See §9 for
multi-codeword frames, §15 for compression and
[ADR-010](adr/010-cop38-session-arq.md) for session transport/ARQ. KISS datagrams have their own refusal limit, documented
in [RETICULUM.md](RETICULUM.md).

---

## 13. Conformance checklist

A conforming **transmitter** MUST:

- [ ] Use one of the `CoppaProfile`s in §1.1 (at minimum `hf_standard`),
      with `carrier_offset = 6` and the exact FFT/CP/carrier-count values
      listed.
- [ ] Emit a 2-symbol Newman-phase comb preamble (§3.1) on even in-band FFT
      bins, phase-rotated by the protocol version, unit-RMS normalized,
      repeated identically twice.
- [ ] Emit one full-comb version-keyed PN probe symbol immediately after
      the preamble (§3.2).
- [ ] Emit the 48-bit header (§4.2) protected exactly as specified in §4.3
      (CRC-16, zero pad, Golay(24,12) with the `A_ROWS` generator, stride-5
      interleave, BPSK).
- [ ] Encode payload via the NR BG2 mother code (§5.1), shortened to the
      speed level's `k_used` (§5.2), scrambled with the specified PRBS
      (§5.4), CRC-32-protected per codeword (§5.5), rate-matched to 1944
      coded bits per codeword at the frame's declared `rv` (§5.2–§5.3).
- [ ] Apply the §7.1 block interleaver per codeword, and (for
      `codewords > 1 && speed_level >= 5`) the §7.2 cross-codeword
      interleaver, before constellation mapping (§6).
- [ ] For multi-codeword frames, split payload bytes per §9.1's exact
      algorithm and never exceed `MAX_CODEWORDS = 8`.
- [ ] Apply all of §10's TX conditioning steps (section leveling, RC
      taper, PAPR clip at the level's target, HF-only 601-tap bandpass (300–850 Hz on `hf_narrow`,
      250–2850 Hz otherwise), peak-normalize to `TX_PEAK = 0.5`).
- [ ] Use the pilot pattern of §3.3 (even/odd alternating positions, `+1`
      pilot values) on every header and payload OFDM symbol.
- [ ] If it compresses at all (§15.5's gating is each station's own
      configuration), send the envelope for every payload whose first byte
      is `0xFE`, and send any other payload raw when the envelope is not
      shorter (§15.5's sender rule). For the frames of a negotiated
      session, a transmitter applies this rule only when the session's
      negotiated `compression` bit is set (§20); when the bit is clear the
      session frame is sent raw, whatever the transmitter's own
      configuration. Handshake frames are sent before the negotiated value
      exists and sessionless frames have none, so for those the own
      configuration alone decides (§15.5 consequence 1). Whenever it sends
      the envelope, apply §15.2's exact transform order: Huffman encode
      (§15.3, table of §15.3.1), then LZ4 compress (§15.4), then prepend
      the `0xFE` marker. Count envelope bytes in the header's
      `payload_len` (§15.1).
- [ ] To interoperate with coppad's connected sessions: build MAC frames
      per §17, transport PDUs per §18 and capabilities per §20.1; run the
      three-way handshake of §20.1; send session data as MAC `Data` +
      transport `Reliable` with window 1 and byte-identical
      retransmissions (§19.4); and send `version = 1` with reserved bits
      and the SSID high nibble zero. §21's vectors are the byte-level check.

A conforming **receiver** MUST:

- [ ] Be configured (out-of-band) with the same `CoppaProfile` and protocol
      `version` the transmitter used (§1.3) — this codec does not
      negotiate or auto-detect the profile in-band.
- [ ] Correctly demodulate a real-valued Hermitian-symmetric OFDM signal at
      the profile's exact FFT size, cyclic prefix, and active-carrier
      layout (§1–§2).
- [ ] Tolerate at least a ±50 Hz carrier frequency offset (the coarse
      two-stage Moose estimate's unambiguous range at `fft_size=960`,
      `sample_rate=48000`: `±sample_rate/fft_size`,
      `crates/coppa-codec/src/ofdm/sync.rs:202-206`) — beyond this the
      ambiguity-resolution itself wraps (documented limitation, see
      docs/LIMITATIONS.md).
- [ ] Correctly decode the protected header per §4.3 (at minimum the hard
      Golay(24,12)+CRC-16 path; soft/LLR decoding is recommended for real
      HF-fading robustness but not required for wire conformance).
- [ ] Correctly decode NR BG2 payload codewords per §5.1–§5.4 (any correct
      LDPC decoder for this base graph/lifting suffices; the specific
      normalized-min-sum decoder in §5.6 is not required).
- [ ] Verify each codeword's CRC-32 trailer (§5.5) and reject on mismatch.
- [ ] Correctly invert both interleaving stages (§7.1–§7.2) using the exact
      permutations specified, and correctly recover per-codeword payload
      byte ranges via §9.1's split algorithm using the header's
      `payload_len`/`codewords` fields.
- [ ] If its compression is enabled (§15.5's gating is each station's own
      configuration), invert §15.2's transform order exactly — strip `0xFE`
      → LZ4 decompress (§15.4) → Huffman decode (§15.3) — and treat a
      payload whose first byte is not `0xFE` as raw application bytes.
- [ ] To interoperate with coppad's connected sessions: classify payloads
      in §16.2's order, match session frames on (`src`, `dest`, `ssid`)
      (§20.2), deliver in order and answer every data segment, duplicates
      included, with an ACK (§19.3), and decode §21's vectors to the
      fields given there.

A conforming implementation MAY:

- [ ] Omit support for profiles beyond `hf_standard` (§1.1's other rows are
      SHOULD, not MUST).
- [ ] Use a different internal channel-estimation strategy than this
      reference implementation's delay-domain/Kalman estimators (§3.2's
      informative note) — only the demodulated bits must match.
- [ ] Choose not to implement redundancy-version cycling / IR-HARQ transmit
      logic (§5.3) as long as it correctly decodes `rv=0` single-shot
      frames and (if it supports retransmission at all) uses the specified
      RV values on the wire.
- [ ] Choose not to support multi-codeword frames (§9) beyond decoding
      `codewords=1` correctly, though it MUST still parse the `codewords`
      header field correctly (§4.2) to know how many codewords follow.
- [ ] Omit compression entirely (§15): such an implementation never emits
      the `0xFE` envelope of §15.1 and simply treats every payload as raw
      application bytes.
- [ ] Omit the optional sessionless ARQ (§19.5) and CP-switch negotiation
      (§20.4), which are off by default in coppad.

---

## 14. Executable conformance vectors

`testdata/golden/manifest.toml` is a set of **frozen, committed reference
vectors** for exactly this spec's wire format. Each entry names a
48 kHz/16-bit-PCM WAV file (`testdata/golden/<id>.wav`), encoded per this
spec and then passed through a documented channel condition (`clean`, AWGN,
a 25 dB "poor" Watterson-fading preset, or a 20 dB SSB +15 Hz-CFO
condition), plus the exact application payload (`payload_hex`) the WAV
**MUST** decode back to. The `channel` key names the condition type; for the
AWGN entries the operating point is `snr_db`: 12 dB for levels 1-6, 24 dB
for levels 7-9, and for the retransmission entries a point where the first
frame alone fails (3 dB at L4, 19 or 20 dB at L9).

The manifest holds 42 entries in three families (COP-129):

- **Speed levels (34):** levels 1-8 × channel conditions `{clean, awgn12,
  poor25, ssbcfo}`, plus level 9 on `{clean, awgn12}` only. Level 9 is
  VHF-only (`docs/adr/009-cop24-speed-ladder-renumber.md`), so it has no
  HF fading or SSB vector. Each WAV holds one single-codeword RV0 frame
  with a full-capacity payload.
- **Multi-codeword (3):** `L4_awgn12_cw3`, `L7_awgn12_cw3` and
  `L9_awgn12_cw8`. Each WAV holds one frame with `codewords > 1` (§9), and
  no payload length is a multiple of the codeword count, so each exercises
  §9.1's `+1` split. L4 sits below and L7 and L9 above the cross-codeword
  interleave gate (§9.3).
- **Retransmission (5):** `L9_awgn12_rtx_rv1`, `_rv2` and `_rv3` (IR-HARQ),
  `L9_awgn12_rtx_rv0` (Chase, the form the reference daemon sends, §5.3)
  and `L4_awgn12_rtx_rv2` (an HF level). Each WAV holds two frames, as
  described below.

The manifest's top-level `air_protocol_version = 1` key (COP-178) names
the air-protocol version (§0.3) every vector was encoded with. Both readers
refuse a manifest without it, or with another value, and every failure
message names `air protocol v1`.

Two optional keys describe the newer entries; an entry without them has
the default:

- `codewords` (default 1): the frame's LDPC codeword count (§4.2, §9).
- `rv_sequence` (default `[0]`): the RV (§5.3) of each frame in the WAV,
  one element per frame, in on-air order.

A retransmission entry's WAV is 100 ms of silence, the RV0 frame, 100 ms of
silence, the retransmission frame, then 100 ms of silence (4,800 samples
per gap). Both frames carry the same payload and `seq_num` 0. AWGN covers
the whole WAV, gaps included, referenced to the first frame's mean power.
The first frame alone decodes to nothing, and a lone RV1-RV3 frame is not
self-decodable at L4 or L9 (§5.3). A conforming receiver **MUST** combine
the two frames' soft values (§5.3) and deliver exactly one frame, carrying
the payload and the last RV in `rv_sequence`.

`crates/coppa-protocol/tests/golden_vectors.rs` is the executable check
(run via `cargo test -p coppa-protocol --test golden_vectors`, or as part
of `cargo test --workspace`):

- `golden_manifest_covers_the_full_grid` asserts the 42-entry shape above.
- `golden_manifest_requires_air_protocol_version_1` asserts the manifest
  declares air-protocol version 1 and that a manifest missing the key, or
  declaring another version, is refused.
- `golden_vectors_decode_to_expected_payloads` checks every single-frame
  entry: it constructs a `CoppaTransceiver` for that level's profile, calls
  `receive()` on the WAV samples, and asserts the recovered `speed_level`,
  `codewords` and payload bytes exactly match the manifest. It skips
  retransmission entries, because the batch `receive()` is single-frame by
  design.
- `golden_vectors_decode_through_the_streaming_receiver` checks every
  entry, retransmissions included: a `StreamingReceiver` fed the WAV in
  100 ms chunks must deliver exactly one frame with the exact payload and
  `codewords`, and for a retransmission entry that frame must carry the
  last RV in `rv_sequence`.

`crates/coppa-cli/tests/rx_golden.rs` runs `coppa rx --raw` on every entry
and requires its output to be exactly the payload, one line. All 42
entries have `expected_decode_ok = true`.

An independent implementer **SHOULD** treat this manifest + WAV set as the
primary interoperability conformance suite: correctly demodulating all 42
WAVs to their exact `payload_hex` is strong evidence of wire-format
compatibility with this reference implementation. Vectors are generated
(not hand-authored) via `cargo run -p coppa-bench --release --example
golden_vectors_gen` (`crates/coppa-bench/diagnostics/golden_vectors_gen.rs`).
The generator is additive: it keeps every entry already in the manifest and
appends only missing ones, because regenerating on another machine does not
reproduce the committed WAVs bit for bit.

These WAVs carry random payload bytes, not MAC or transport frames. The
byte-level vectors for §16–§20 are in §21, and those for §15 in §15.6.

---

## 15. Payload compression envelope

This section documents the optional Huffman + LZ4 payload compression the
engine applies between the application payload and the §4 frame header, so
that the full TX chain a receiver must invert is specified in one public
document. Its regulatory purpose is 47 CFR 97.309(a)(4) (US): a station
transmitting a data emission "may use any technique whose technical
characteristics have been documented publicly" — this section is that
public documentation for coppa's compression. Nothing here changes the
waveform: the envelope is layered on top of the same wire format (§0.1's
addition category, not a break), and compression is already on the air
(the daemon's default profile compresses by default, §15.5).

The layering is: application payload bytes → this section's envelope
(§15.1) → the §4.2 header's `payload_len` counts **envelope bytes, not
plaintext bytes** when the sender rule of §15.5 chooses the envelope.
Station-ID/beacon and Datagram frames are never compressed (§15.5), and
the header itself is never compressed.

### 15.1 Envelope byte layout

`CoppaCore::compress_payload` (`crates/coppa-engine/src/engine.rs:224-240`)
builds, byte for byte, whenever §15.5's sender rule chooses the envelope:

```
+--------+----------------------------------------------------+
| 0xFE   | compression marker (1 byte)                        |
+--------+----------------------------------------------------+
| u32 LE | original size N of the Huffman-encoded byte string |
| 4 bytes| (lz4_flex `compress_prepend_size` prefix)          |
+--------+----------------------------------------------------+
| LZ4    | standard lz4.org block, encoding exactly N bytes   |
| block  | of Huffman-stream bytes                             |
+--------+----------------------------------------------------+
```

Source: `crates/coppa-engine/src/engine.rs:compress_payload` (marker
constant `COMPRESSION_MARKER = 0xFE`, `crates/coppa-engine/src/engine.rs:20`;
LZ4 prefix and block from `crates/coppa-protocol/src/compression/lz4.rs:11-13`,
§15.4). A compression-disabled transmitter sends the application payload
bytes unchanged — no marker, no envelope. So does a compression-enabled
transmitter for a payload the sender rule sends raw.

### 15.2 Transform order (fixed, not negotiated)

TX, when the envelope is chosen (§15.5): plaintext → Huffman encode
(§15.3) → LZ4 compress (§15.4) → prepend `0xFE`
(`crates/coppa-engine/src/engine.rs:224-240`).

RX: strip `0xFE` → LZ4 decompress → Huffman decode
(`crates/coppa-engine/src/engine.rs:458-470`).

A conforming transmitter that compresses **MUST** apply exactly this
transform order, and a conforming receiver with compression enabled
**MUST** invert it in exactly this order. The order is fixed by the
implementation and is not negotiated on air.

### 15.3 Huffman layer

The LZ4 block's decompressed content (length N from the §15.1 prefix) is a
Huffman bitstream produced by `HuffmanCodec::encode`
(`crates/coppa-protocol/src/compression/huffman.rs:389-437`) with the fixed
64-entry table of §15.3.1:

- Byte 0 is the **padding count** P, 0–7: the number of zero bits padding
  the final byte of the bitstream (`huffman.rs:421-424`).
- The bitstream occupies bytes 1.., packed **MSB-first within each byte**;
  the final byte is right-padded with P zero bits (`huffman.rs:426-434`).
- Any byte **not** in the table is emitted as the escape code `11111111`
  followed by the byte's 8 raw bits, MSB-first (`huffman.rs:409-417`).
- A **literal `~` (0x7E) always takes the escape branch** despite being in
  the table with code `11111111`: on the wire it is `11111111 01111110`
  (`huffman.rs:396-403`). The decoder treats the `11111111` code as "next
  8 bits are a raw byte" and never emits `~` as a symbol
  (`huffman.rs:478-490`).
- `encode(b"")` produces exactly one byte, `0x00` (padding count 0, empty
  bitstream).

The shipped decoder is the lossy `decode()` (`huffman.rs:443-509`): it
stops at the first bit position that matches no code ("likely padding or
corruption") rather than erroring, so bit-level corruption in this layer
never surfaces as an error. A strict `try_decode()` (`huffman.rs:515-585`,
`Err` on corrupt bitstreams / truncated escapes / padding > 7) exists but
is called by no production path; conforming receivers are NOT required to
implement it.

#### 15.3.1 The fixed Huffman table (64 entries)

`HAM_RADIO_TABLE` (`crates/coppa-protocol/src/compression/huffman.rs:25-353`)
is a canonical Huffman code: bit-length distribution exactly 1×2-bit, 1×3,
2×4, 4×5, 8×6, 16×7, 32×8 codes (64 symbols), and each length group's
first code equals the previous group's last code + 1 shifted left by the
length delta. Codes are written most-significant bit first.

| Sym | Char | Code | Len |
|------|------|------|-----|
| 0x20 | space | `00` | 2 |
| 0x45 | E | `010` | 3 |
| 0x54 | T | `0110` | 4 |
| 0x41 | A | `0111` | 4 |
| 0x4F | O | `10000` | 5 |
| 0x49 | I | `10001` | 5 |
| 0x4E | N | `10010` | 5 |
| 0x53 | S | `10011` | 5 |
| 0x52 | R | `101000` | 6 |
| 0x48 | H | `101001` | 6 |
| 0x4C | L | `101010` | 6 |
| 0x44 | D | `101011` | 6 |
| 0x43 | C | `101100` | 6 |
| 0x55 | U | `101101` | 6 |
| 0x4D | M | `101110` | 6 |
| 0x57 | W | `101111` | 6 |
| 0x46 | F | `1100000` | 7 |
| 0x47 | G | `1100001` | 7 |
| 0x59 | Y | `1100010` | 7 |
| 0x50 | P | `1100011` | 7 |
| 0x42 | B | `1100100` | 7 |
| 0x56 | V | `1100101` | 7 |
| 0x4B | K | `1100110` | 7 |
| 0x4A | J | `1100111` | 7 |
| 0x58 | X | `1101000` | 7 |
| 0x51 | Q | `1101001` | 7 |
| 0x5A | Z | `1101010` | 7 |
| 0x30 | 0 | `1101011` | 7 |
| 0x31 | 1 | `1101100` | 7 |
| 0x32 | 2 | `1101101` | 7 |
| 0x33 | 3 | `1101110` | 7 |
| 0x34 | 4 | `1101111` | 7 |
| 0x35 | 5 | `11100000` | 8 |
| 0x36 | 6 | `11100001` | 8 |
| 0x37 | 7 | `11100010` | 8 |
| 0x38 | 8 | `11100011` | 8 |
| 0x39 | 9 | `11100100` | 8 |
| 0x2E | . | `11100101` | 8 |
| 0x2C | , | `11100110` | 8 |
| 0x3F | ? | `11100111` | 8 |
| 0x2F | / | `11101000` | 8 |
| 0x2D | - | `11101001` | 8 |
| 0x3A | : | `11101010` | 8 |
| 0x0A | LF | `11101011` | 8 |
| 0x0D | CR | `11101100` | 8 |
| 0x21 | ! | `11101101` | 8 |
| 0x40 | @ | `11101110` | 8 |
| 0x23 | # | `11101111` | 8 |
| 0x24 | $ | `11110000` | 8 |
| 0x28 | ( | `11110001` | 8 |
| 0x29 | ) | `11110010` | 8 |
| 0x2B | + | `11110011` | 8 |
| 0x3D | = | `11110100` | 8 |
| 0x61 | a | `11110101` | 8 |
| 0x65 | e | `11110110` | 8 |
| 0x69 | i | `11110111` | 8 |
| 0x6F | o | `11111000` | 8 |
| 0x6E | n | `11111001` | 8 |
| 0x74 | t | `11111010` | 8 |
| 0x73 | s | `11111011` | 8 |
| 0x72 | r | `11111100` | 8 |
| 0x5F | _ | `11111101` | 8 |
| 0x2A | * | `11111110` | 8 |
| 0x7E | ~ | `11111111` | 8 — **ESCAPE** |

The `~` row's code doubles as the escape prefix (§15.3): a decoder reading
`11111111` consumes 8 more raw bits and emits them as one byte, so `~`
itself never appears as a decoded symbol.

### 15.4 LZ4 layer

The Huffman-encoded byte string is compressed as a **standard lz4.org
block** via `lz4_flex` 0.14's `compress_prepend_size`
(`crates/coppa-protocol/src/compression/lz4.rs:11-13`) — the block format
plus lz4_flex's one addition, a **4-byte little-endian u32 of the
decompressed size prepended to the block** (the N of §15.1).
Decompression (`lz4_decompress`, `lz4.rs:19-32`) rejects any input whose
claimed decompressed size exceeds `MAX_DECOMPRESS_SIZE = 16_384` bytes
(`lz4.rs:8`) and surfaces corrupt or truncated blocks as an error. On the
RX path that error surfaces to the caller — as the `Err` return of
`CoppaCore::decode_bytes` (`crates/coppa-engine/src/engine.rs:386-401`)
or as the per-frame `Err` in `StreamFrame::payload` of `push_samples`
(`engine.rs:417-434`, field at `:47-48`) — and consumers drop the frame
(the FFI drops it without consuming a `seq`,
`crates/coppa-ffi/src/lib.rs:98-105`).

### 15.5 Signaling and gating (asymmetric by configuration, negotiated per session)

Compression is gated by each station's **own** configuration, and for the
frames of a negotiated session (§20) by the session's negotiated
`compression` capability, flags byte bit 0: a station MUST NOT apply the
§15.1 envelope to a session frame when the negotiated bit is clear. There
is no per-frame compression flag anywhere in the §4.2 header:

- Station-ID/beacon frames and Datagram MAC PDUs bypass compression. A
  Datagram starts with `0x19`, so a compression-enabled receiver passes it
  through unchanged.
- For other payloads, a transmitter whose own `compression_enabled` is set
  (`crates/coppa-engine/src/config.rs:43`; library default `false`,
  `config.rs:93`; profile override `config.rs:115`) chooses per payload,
  under this sender rule (COP-274):
  - If the payload's first byte is `0xFE`, it **MUST** send the §15.1
    envelope, whatever its length. Sent raw, such a payload would be
    misread as compressed by a compression-enabled receiver.
  - Otherwise it **SHOULD** send the payload raw when the envelope is not
    shorter than the payload. The reference transmitter sends the envelope
    only when it is strictly shorter, so a tie goes raw
    (`crates/coppa-engine/src/engine.rs:compress_payload`).

  No header bit records the choice. A transmitter that always sends the
  envelope, as every release before COP-274 did, stays conforming, because
  every receiver applies the first-byte rule below to each payload.

  For the frames of a negotiated session, a transmitter applies this rule
  only when the session's negotiated `compression` bit is set (§20); when
  the bit is clear the session frame is sent raw, whatever the
  transmitter's own configuration (COP-300). Handshake frames are sent
  before both stations hold the negotiated value and sessionless frames
  have none, so for those the own configuration alone decides
  (consequence 1 below). coppad and the library `Link` treat an absent
  negotiated value as clear, so their CONNECT_REQ and CONNECT_ACK go raw;
  CONNECT_CFM is too short for the envelope to shrink, so the sender rule
  sends it raw too (consequence 3).
  A session frame sent raw starts with its MAC version/type byte (`0x1n`,
  §17), so a compression-enabled receiver never misreads it.
- A receiver decompresses iff its own `compression_enabled` is set **and**
  the payload's first byte is `0xFE`
  (`crates/coppa-engine/src/engine.rs:458-470`). A receiver whose
  compression is disabled passes any payload through untouched, whatever
  its first byte.

Profile defaults (`crates/coppa-engine/src/profiles.rs:29-78`): HF_STANDARD
and VHF_FAST compress; HF_ROBUST and EMERGENCY do not; the library default
(`EngineConfig::default()`) does not. The daemon ships HF_STANDARD, so a
default `coppad` compresses on air.

Three consequences of this asymmetry, stated rather than hidden:

1. A **compression-disabled receiver** of a compressed peer's frame
   recovers the still-compressed envelope bytes (marker `0xFE` + LZ4
   prefix + block) with no error — it has no way to know they were
   compressed.
2. A **raw payload that legitimately begins with `0xFE`**, sent by a
   compression-disabled transmitter, is misread as compressed by a
   compression-enabled receiver (which will then fail or garble LZ4
   decompression). No marker escaping exists; this collision is a
   documented hazard of the shipped format. A compression-enabled
   transmitter never sends such a payload raw (sender rule above), so the
   collision needs a compression-disabled sender.
3. Short or incompressible frames, including the §20.1 CONNECT handshake,
   go raw under the sender rule, so a compression-disabled station
   completes a session with a compression-enabled peer. When the
   compressing station honors the negotiated bit (COP-300), every session
   frame it sends in that session is raw, so the session delivers host
   bytes intact. A compression-enabled transmitter that ignores the
   negotiated bit (every release before COP-300) still hands the peer's
   host the envelope bytes of every frame the envelope shrank
   (consequence 1), so a mixed-profile pair needs the compressing station
   to be the updated one. Stations MUST still share a profile (§1.3). See
   `docs/LIMITATIONS.md`.

Station-ID/beacon frames are **never compressed**: they are built by
`encode_bytes_at_level` (`crates/coppa-engine/src/engine.rs:309-332`),
which passes its data through uncompressed by design
(`crates/coppa-engine/src/engine.rs:299-302`), unlike `encode_bytes`
(`engine.rs:254-282`), which compresses per this section. Because
compression changes payload size, a sending stack that must fit a speed
level's per-level payload budget measures the **post-compression**
envelope length (`encoded_payload_len`, `engine.rs:244-246`).

### 15.6 Frozen conformance vectors

`crates/coppa-protocol/tests/compression_vectors.rs` (run via `cargo test
-p coppa-protocol --test compression_vectors`, or as part of `cargo test
--workspace`) locks the exact wire bytes of §15.1–§15.3 and of §15.5's
sender rule, following §14's convention that spec vectors carry an
executable check. Hexadecimal, one byte per two hex digits:

Huffman layer (byte 0 = padding count P, then the MSB-first bitstream):

```
""                  → 00
"CQ CQ CQ DE W1AW"  → 01b3496692cd2568bf63de
"A~B"               → 057ff7ec80        (escape path: literal ~)
0x7F (DEL)          → 00ff7f            (escape path: byte not in table)
```

Full §15.1 envelope for `"CQ CQ CQ DE W1AW K"`
(`0xFE` marker, `0c000000` = u32 LE 12 = Huffman-stream length, then the
LZ4 block):

```
fe0c000000c000b3496692cd2568bf63de66
```

Since COP-274 the reference transmitter sends this 18-byte input raw,
because its 18-byte envelope is not shorter (§15.5's sender rule). The
vector stays as the exact envelope a receiver inverts, and the envelope a
transmitter produces whenever it does envelope this input.

Sender rule (§15.5): what a compression-enabled reference transmitter sends.

```
"CQ CQ CQ DE W1AW K"               → 43512043512043512044452057314157204b
                                     raw: its 18-byte envelope above is not shorter
"CQ CQ CQ DE W1AW W1AW W1AW PSE K" → fe15000000f00605b3496692cd2568bf63de5fb1ef2fd8f798e68cc0
                                     envelope: 28 bytes, shorter than 32
0xFE                               → fe030000003000fffe
                                     envelope although 9 > 1: the first byte is 0xFE
0x7F                               → 7f
                                     raw: the envelope would be 9 bytes
""                                 → (no bytes)
                                     raw: the envelope would be 7 bytes
```

`compression_vectors::sender_rule_vectors_match_spec_15_6` checks these
outputs against a mirror of the rule built from `coppa-protocol`'s
primitives, and inverts each one back to its input. The engine's own test
`cop274_sender_rule_matches_spec_15_6_vectors` in
`crates/coppa-engine/src/engine.rs` checks that `compress_payload` emits
the same bytes.

The LZ4 block's bytes pin `lz4_flex` 0.14's output for these inputs; LZ4
encoding is deterministic here, but a dependency upgrade that changes
compressed bytes will fail these tests — at that point the vectors above
and their tests MUST be regenerated together, deliberately and publicly.

### 15.7 Discrepancy note: `AppPdu`'s unused 2-bit compression field

`AppPdu` carries a 2-bit `Compression` enum — `None=0, Deflate=1, Lz4=2,
Reserved=3` (`crates/coppa-protocol/src/app.rs:50-74`), packed into byte 0
bits 3–2 of that PDU's header (`app.rs:333-337`) — that is **dead on the
wire**: no production caller sets it, no DEFLATE implementation exists
anywhere in the workspace, and it is not the compression of §15.1.
Implementers MUST NOT build it expecting interop; the engine-layer `0xFE`
envelope of §15.1 is the only compression on the air. This note follows
§12's precedent for stale unused definitions.

`AppPdu` itself is on the air in two places: the COP-124 broadcast-file
application ("Broadcast file application", after §21.4) and the session
stream 1 records of §23 (COP-121). Both send the compression field as 0
(`None`), so it stays dead there too.

---

## 16. Layering and payload classification

§16–§21 specify the link layers that ride inside the §4–§9 PHY payload:
the MAC frame (§17), the transport PDU (§18), the ARQ rules that drive the
transport fields (§19) and the connected-session handshake and control
exchanges (§20). §21 freezes byte-level vectors for all of them. The bytes
these sections describe are the **application payload** of §5.5: the bytes
before the §15 compression envelope is applied on transmit, and after it is
removed on receive. They are not whole audio frames, and they carry no
PHY CRC (the PHY's per-codeword CRC-32, §5.5, protects them).

### 16.1 Transmit stack

A connected session (the default coppad path, `docs/adr/010-cop38-session-arq.md`)
builds every frame from the inside out:

```
host bytes (one chunk, sized so the whole frame fits the level's budget)
  → transport PDU, type Reliable, 7-byte header (§18)
  → MAC frame, type Data, 14-byte header (§17)
  → optional §15 envelope over the whole MAC frame (only when the
    session's negotiated `compression` bit is set, §15.5)
  → PHY frame, §4 header + §5–§10 FEC and waveform
```

Handshake, `Disconnect`, `Keepalive` and `Beacon` frames are a MAC frame
with no transport PDU inside. The session ACK is a MAC `Ack` frame carrying
a transport `Ack` PDU. Because the §15 envelope wraps the entire MAC frame,
the MAC and transport headers are compressed with the payload, and the
PHY `payload_len` counts envelope bytes (§4.2, §15.1).

The reference daemon emits the following payload shapes
(`crates/coppa-daemon/src/event_loop.rs`):

| Shape | Outer → inner | Default coppad | Spec |
|---|---|---|---|
| Session data | MAC `Data` + transport `Reliable` (`session_data_frame`, `:263`) | yes | §17, §18, §19 |
| Session ACK | MAC `Ack` + transport `Ack`, 21 bytes; 22 with the suggested level that coppad 0.22.0 and later add when answering an OFDM frame (`session_ack_frame`, `:276`) | yes | §17, §18, §18.3, §19 |
| Session application records | MAC `Data` + transport `Reliable` with `session_id` 1, only with `app_messages` negotiated | no (both stations need the WebSocket API on, §23.1) | §23 |
| Handshake | MAC `ConnectReq`/`ConnectAck`/`ConnectCfm` + 7-byte capabilities | yes | §20.1 |
| Teardown, liveness | MAC `Disconnect`/`Keepalive`, empty payload, 14 bytes | yes | §20.3 |
| Station ID | MAC `Beacon` + station-ID payload (`build_beacon_mac_pdu`, `:5338`) | yes, at the first transmission and every `id_interval_secs` | §17.5 |
| Sessionless data, ARQ off | raw host bytes, no MAC or transport header | no (`sessionless_tx_enabled = false`) | out of scope |
| Sessionless data, ARQ on | bare transport `Reliable` | no (`arq_enabled = false`) | §18, §19.5 |
| Sessionless ACK | bare transport `Ack` with a 1-byte suggested level, 8 bytes | no | §18.3, §19.5 |
| CP-switch control | bare transport `CpControl` | no (needs `arq_enabled` and `cp_negotiation_enabled`) | §20.4 |

Every PHY header the reference stack writes carries `version = 1`,
`phy_mode = 0`, `fec_type = 0` (RV0) and `seq_num = 0`
(`CoppaCore::encode_bytes_at`, `crates/coppa-engine/src/engine.rs:415-446`).
`frame_type` is `Data` for every shape above except the station ID, which
`encode_bytes_at_level` (`engine.rs:471-498`) sends as PHY `Beacon` at speed
level 1 and never compresses. ARQ sequence numbers live in the transport
header (§18), not in the PHY `seq_num`.

### 16.2 Receive classification

Nothing on the wire says which shape a PHY payload is. After the §15
envelope is removed (when the receiver's own compression is enabled,
§15.5), the reference receiver classifies the bytes in this fixed order
(`decode_and_dispatch_audio`, `event_loop.rs:4342`, MAC attempt at `:4514`,
transport attempt at `:4521`):

1. Try the MAC parser (§17.6). If it succeeds, the frame is a MAC frame and
   is dispatched by MAC type (§17.3). Nothing else is tried.
2. Otherwise, if sessionless ARQ is enabled locally, try the transport
   parser (§18.4). On success, dispatch by transport type (§18.2).
3. Otherwise, deliver the bytes to the host as raw data.

The receiver ignores the PHY header's `frame_type` (§4.2): a MAC
`ConnectReq` arrives in a PHY `Data` frame. A conforming transmitter MUST
still write the PHY `frame_type` values of §16.1, and a conforming receiver
MUST classify by this order, not by the PHY `frame_type`.

### 16.3 Discrepancy note: bare transport PDUs can parse as MAC frames

The classification order has no discriminator. A bare transport PDU of 14
bytes or more parses as a MAC frame whenever its first byte's low nibble is
0–9 and bytes 1–12 decode as two valid callsigns. Vector N03 (§21.4) is a
real example: `TransportPdu::new_reliable(0, 0, 0, b"ABCDEFGHIJ")` parses
as a MAC `Ack` with version 0, an empty destination, source `PTICQDUF` and
SSID 7, so step 1 claims it and the sessionless data is dropped. Every
sessionless `Reliable` PDU passes the MAC type check, because its first
byte `0x01` reads as MAC version 0, type `Ack`. Its MAC `dest` field is
the bytes `seq_num, 0, 0, 0, 0, 0`, which decode as a callsign for 118 of
the 256 sequence numbers (0–3, and 4–155 except those with both low bits
set). Its MAC `src` field is the first six payload bytes, so whether a
given PDU is misclassified depends on its payload. Retransmissions
are byte-identical (§19.4), so a misclassified PDU fails the same way every
time. Only the opt-in sessionless ARQ mode is affected. Connected-session
traffic is always MAC-framed, and bare transport PDUs shorter than 14 bytes
(ACKs, CP control) cannot be misclassified. See `docs/LIMITATIONS.md`.

### 16.4 Out of scope

These are not part of the OFDM link wire format and an implementer MUST NOT
expect them on the air: `AppPdu` outside the two places that carry it,
§23's session stream 1 records and the broadcast-file application (§15.7;
the module comments at `mac.rs:4` and `transport.rs:2-4` that show an
`[App PDU]` inside every transport PDU are stale, a stream 0 payload is
opaque host bytes); the
AX.25 codec and the AFSK 1200 TNC (`docs/TNC.md`); and the host interfaces
(VARA-style TCP, KISS, WebSocket, ARDOP), which are local APIs, not
over-the-air formats. Raw sessionless data (ARQ off) is host bytes with no
header and needs no specification.

---

## 17. MAC frame format

Source: `crates/coppa-protocol/src/mac.rs`. All multi-bit fields are
MSB-first. Offsets are zero-based from the first MAC byte.

### 17.1 Header layout (14 bytes)

| Offset | Width | Field | Value |
|---|---|---|---|
| 0, bits 7–4 | 4 bits | `version` | MUST be transmitted as `1` (`MAC_VERSION`, `mac.rs:13`) |
| 0, bits 3–0 | 4 bits | `type` | `MacFrameType`, §17.3 |
| 1–6 | 6 bytes | `dest` | destination callsign, §17.2 |
| 7–12 | 6 bytes | `src` | source callsign, §17.2 |
| 13, bits 3–0 | 4 bits | `ssid` | 0–15; the high nibble MUST be transmitted as 0 |
| 14– | rest | `payload` | every remaining byte; there is no length field |

`HEADER_SIZE = 14` (`mac.rs:186`). Encoder: `MacPdu::to_bytes`
(`mac.rs:219-238`). Decoder: `MacPdu::from_bytes` (`mac.rs:241-271`).

### 17.2 Callsign encoding (6 bytes)

A callsign is 0 to 8 characters from this alphabet, each mapped to a 6-bit
code (`char_to_code`/`code_to_char`, `mac.rs:369-387`):

| Characters | Codes |
|---|---|
| padding (end of text) | 0 |
| `A`–`Z` | 1–26 |
| `0`–`9` | 27–36 |
| `/` | 37 |
| `-` | 38 |
| (invalid) | 39–63 |

The transmitter uppercases the text, writes one code per character and pads
with code 0 to exactly eight codes, then packs the eight 6-bit codes
MSB-first into 48 bits, 6 bytes, crossing byte boundaries
(`Callsign::encode`, `mac.rs:109`). Character `i` occupies bits
`47 - 6i` down to `42 - 6i` of the 48-bit big-endian value.

Worked example: `VK3ABC` is codes 22, 11, 30, 1, 2, 3, 0, 0, which is
`010110 001011 011110 000001 000010 000011 000000 000000`, regrouped into
bytes `58 b7 81 08 30 00`. `W1AW` is 23, 28, 1, 23, 0, 0, 0, 0, giving
`5d c0 57 00 00 00`.

The receiver unpacks eight codes and stops at the first code 0, ignoring
any codes after it. A code of 39 or more before that point is an error that
fails the whole MAC parse (`Callsign::decode`, `mac.rs:135`). Six zero
bytes are the empty callsign, which the reference uses as broadcast or
wildcard (§20.1). Callsign comparison is on the decoded text.

There is no SSID suffix syntax in the callsign field. `VK3ABC-1` is an
eight-character callsign whose `-` and `1` are codes 38 and 28
(`58 b7 81 08 39 9c`), and it is a different station from `VK3ABC` with
`ssid = 1`. The separate `ssid` field (§17.1) is the only sub-station
identifier the session layer matches on (§20.2).

### 17.3 MAC frame types

| `type` | Name | Payload | Production sender |
|---|---|---|---|
| 0 | `Data` | transport `Reliable` PDU (§18) | session link |
| 1 | `Ack` | transport `Ack` PDU (§18), 7 bytes | session link |
| 2 | `ConnectReq` | 7-byte capabilities (§20.1) | `Session::initiate` |
| 3 | `ConnectAck` | 7-byte capabilities | `Session::handle_connect_req` |
| 4 | `ConnectCfm` | 7-byte negotiated capabilities | `Session::handle_connect_ack` |
| 5 | `Disconnect` | empty | `Session::disconnect` |
| 6 | `Beacon` | station-ID payload (§17.5) | `build_beacon_mac_pdu` |
| 7 | `Keepalive` | empty | `Session::keepalive` |
| 8 | `Relay` | none defined | none |
| 9 | `Datagram` | KISS data unchanged (§11) | KISS datagram path |
| 10 | `OuterData` | 4-byte outer header + RS shard (§22.2) | session link, fade protection (§22) |
| 11 | `FloorFragment` | 8-byte fragment header plus 1–18 bytes (§0.3.3) | coppad floor only |
| 12 | `FloorFragmentAck` | 8-byte progress header (§0.3.3) | coppad floor only |
| 13–15 | invalid | | parse error |

The version-1 MAC parser still rejects 11–15. Only `MacPdu::from_floor_bytes` admits 11 and 12 after floor framing has validated the payload CRC.

`MacFrameType` is `mac.rs:24-44`. This enumeration is **not** the PHY
header's `CoppaFrameType` (§4.2): the two disagree at values 2–4 and the
MAC adds 7–12. `Relay` is recognized by the parser, but no code builds
one and the reference receiver only logs it ("Unhandled MAC frame type",
`event_loop.rs:6267`). An implementer MUST NOT send `Relay` expecting any
effect.

### 17.4 Addressing

A unicast frame carries the receiving station in `dest` and the sending
station in `src`. A station-ID `Beacon` carries the sender's own callsign in
both fields. Session frames are matched to a session by (`src`, `dest`,
`ssid`), §20.2. The reference daemon dials with `ssid = 0`, and the
responder copies the `ConnectReq`'s `ssid` into every frame of that session.

### 17.5 Station-ID payload (`Beacon`)

`StationIdPayload` (`mac.rs:287-365`), plain bytes, not 6-bit packed:

| Offset | Width | Field |
|---|---|---|
| 0 | 1 | `callsign_len` = C |
| 1 | C | callsign, UTF-8 |
| 1+C | 1 | `grid_len` = G; 0 means no grid |
| 2+C | G | Maidenhead grid locator, UTF-8 |
| 2+C+G | 1 | `level`, the speed level the frame was sent at |

The reference daemon sends `dest = src = ` its own callsign, `ssid = 0`,
`level = 1`, at PHY speed level 1, PHY `frame_type = Beacon`, uncompressed
(§16.1). A receiver decodes it as above. An empty payload, a payload that
ends before the `grid_len` byte or before the `level` byte, and invalid
UTF-8 are errors; bytes after `level` are ignored (`StationIdPayload::from_bytes`,
`mac.rs:331`). The reference receiver decodes a received beacon
(`handle_beacon_rx`, `event_loop.rs:6431`) and records the station -- callsign,
grid, level, SNR and the time heard -- in its 32-entry heard list, with no
session or state-machine effect (a beacon is not directed at the receiving
station). A beacon whose payload fails to decode is recorded under its MAC
source callsign.

### 17.6 Parse rules and receiver tolerance

`MacPdu::from_bytes` (`mac.rs:241-271`) fails, and the frame is not a MAC
frame (§16.2 then tries the next shape), when:

- the input is shorter than 14 bytes (`MacPduTooShort`, vector N04);
- the `type` nibble is 11–15 (`UnknownMacFrameType`, vector N01);
- either callsign contains a code of 39 or more before its first padding
  code (`InvalidCallsignCode`, vector N05).

The reference parser is lenient in three places, and an independent
receiver that wants to interoperate with it SHOULD be equally lenient:

- `version` is read but not checked. A frame with `version = 15` parses
  (vector N02). Transmitters MUST still send 1.
- Only the low nibble of byte 13 is used as `ssid`; the high nibble is
  ignored (vector N08).
- The payload is every byte after offset 13, so trailing bytes become
  payload. There is no per-frame length or checksum at this layer.

The MAC frame has no authentication. Anyone who can transmit can send a
`Data`, `Ack` or `Disconnect` with another station's callsigns (ADR-010,
"Limits"; `docs/LIMITATIONS.md`).

---

## 18. Transport PDU format

Source: `crates/coppa-protocol/src/transport.rs`.

### 18.1 Header layout (7 bytes)

| Offset | Width | Field | Value |
|---|---|---|---|
| 0, bits 7–4 | 4 bits | `session_id` | on a session that negotiated `app_messages`, the segment's stream (§23.2): 0 host bytes, 1 application records; otherwise transmitted as 0 by the reference stack and ignored on receive |
| 0, bits 3–0 | 4 bits | `type` | `TransportType`, §18.2 |
| 1 | 1 byte | `seq_num` | segment sequence number, mod 256 (§19.1) |
| 2 | 1 byte | `ack_num` | exclusive cumulative ACK boundary (§19.2) |
| 3–6 | 4 bytes | `ack_bitmap` | u32 big-endian; bit N set means `ack_num + N + 1` was received; bits 0–30 used, bit 31 unused |
| 7– | rest | `payload` | every remaining byte |

`TRANSPORT_HEADER_SIZE = 7` (`transport.rs:82`). Encoder:
`TransportPdu::to_bytes` (`transport.rs:238-258`). Decoder:
`TransportPdu::from_bytes` (`transport.rs:261-284`).

The `session_id` nibble does not identify a connected session. The
reference daemon sends 0 inside session frames (`event_loop.rs:263-287`),
except a `Reliable` segment of stream 1 on a session that negotiated
`app_messages` (COP-121, §23.2), which carries 1. Session ACKs carry 0
whatever stream they acknowledge. Its sessionless and CP-control state
(`arq_session_id`) is also always 0; replies copy the received nibble. A
receiver reads the nibble as a stream only when `app_messages` was
negotiated; otherwise it ignores it, as before. Session identity on the wire
is the MAC (`src`, `dest`, `ssid`) triple (§20.2).

### 18.2 Transport types

| `type` | Name | `seq_num` | `ack_num`, `ack_bitmap` | Payload | Reference sender |
|---|---|---|---|---|---|
| 0 | `Unreliable` | set | 0, 0 | host bytes | none; the receiver treats it exactly like `Reliable` |
| 1 | `Reliable` | segment seq | 0, 0 from both reference senders | host bytes | session data; sessionless data (opt-in) |
| 2 | `Ack` | 0 | receiver's ACK state | empty, or 1 byte suggested level (§18.3) | session ACK; sessionless ACK (opt-in) |
| 3 | `Nak` | 0 | as `Ack` | as `Ack` | none; the receiver treats it exactly like `Ack` |
| 4 | `Reset` | 0 | 0, 0 | empty | none; a receiver rebuilds its sessionless and CP-control ARQ state and returns to the long CP (§20.4) |
| 5 | `CpControl` | segment seq (content) or 0 (bare ack) | piggybacked ACK state | 2 bytes (content) or empty (bare ack), §20.4 | CP-switch negotiation (opt-in) |
| 6–15 | invalid | | | | parse error |

`TransportType` is `transport.rs:22-40`. A `Reliable` PDU's `ack_num` and
`ack_bitmap` are always zero from the reference senders, so a
retransmission is byte-identical to its first transmission (§19.4).

### 18.3 Suggested level on an ACK

An `Ack` PDU MAY carry one payload byte: the receiver's recommended speed
level for the peer's next transmissions (`new_ack_with_rate`,
`transport.rs:124`). Both reference session senders put it on every
session ACK that answers an OFDM frame, taken from that frame's
`StreamFrame::recommended_level`, and send no byte when answering a floor
frame or a reassembled or repeated floor fragment: coppad 0.22.0 and later
(`session_ack_frame` in `event_loop.rs`) and the library `Link` 0.24.0 and
later (`session_ack_frame` in `link.rs`, whether or not the Link adapts its
own level). The sessionless ACK carries it as before. A receiver reads the
first payload byte of any `Ack` as advice (`suggested_rate`,
`transport.rs:229`), clamps it into its own speed-level ladder, and MUST NOT
treat a missing byte as a recommendation. Receivers that ignore the byte
(coppad before 0.22.0, the library `Link` before 0.24.0 or with
`LinkConfig::adaptive_speed_level` off) stay compatible because
`TransportPdu::from_bytes` keeps trailing bytes as payload (§18.4).

### 18.4 Parse rules

`TransportPdu::from_bytes` fails when the input is shorter than 7 bytes
(`TransportPduTooShort`, vector N07) or the `type` nibble is 6–15
(`UnknownTransportType`, vector N06). It does not check `session_id`, and
it does not check that `seq_num`, `ack_num`, `ack_bitmap` or the payload
length fit the type. Inside a MAC `Data` frame, a payload that does not
parse as a transport `Reliable` PDU (for example from a pre-0.3.0 peer) is
dropped with no delivery and no ACK (`handle_session_data`,
`event_loop.rs:6555`).

---

## 19. ARQ semantics

Source: `crates/coppa-protocol/src/arq.rs` (`ArqTx`, `ArqRx`) and
`TransportPdu::is_acked` (`transport.rs:206-225`). §19.1–§19.4 are
normative wire behaviour. §19.6 is informative reference policy.

### 19.1 Sequence numbers

`seq_num` is a u8 that increments by 1 per new segment and wraps from 255
to 0. All comparisons are modulo 256. Each ARQ stream starts at 0: a
connected session's data stream at establishment, the sessionless stream at
daemon start or `Reset`, and the CP-control stream (§20.4) separately. A
sender never reuses a sequence number for a different segment.

### 19.2 Cumulative ACK and selective bitmap

An `Ack` reports the receiver's state with an **exclusive** cumulative
boundary: `ack_num` is the lowest sequence number not yet delivered, so
every segment before it is acknowledged and `ack_num` itself is not. Bit N
of `ack_bitmap` (bit 0 = least significant bit of the big-endian u32)
reports that segment `ack_num + N + 1` is buffered out of order. Bits 0–30
are used (`SACK_RANGE = 31`, `arq.rs:72`); bit 31 is transmitted as 0 and
ignored.

A sender decides whether segment `s` is acknowledged as follows, with
`d = (s - ack_num) mod 256`:

| `d` | Acknowledged |
|---|---|
| 0 | no (`ack_num` is exclusive) |
| 1–31 | bit `d - 1` of `ack_bitmap` |
| 32–127 | no |
| 128 | see below |
| 129–255 | yes (cumulative: `s` is before `ack_num`) |

The reference code is inconsistent at `d = 128`. `TransportPdu::is_acked`
counts it as ahead (not acknowledged), but the sender's window update
(`ArqTx::process_ack`, `arq.rs:450`) advances `send_base` toward
`ack_num` across any distance of 1–128, so it treats `d = 128` as
acknowledged. With windows of at most 32 (§19.4) a valid ACK never lands
there; only a stale or zero ACK does (§19.5). A conforming sender SHOULD
treat `d` in 128–255 as acknowledged, as `process_ack` does, and SHOULD
NOT let 128 or more segments be outstanding. Example across the wrap: `ack_num = 252, ack_bitmap = 0x0000001b`
acknowledges 250, 251, 253, 254, 0 and 1, and not 252 or 255. Vector P13
(§21.3) carries those bytes with a worked decode.

### 19.3 Receiver rules

A receiver with window W keeps `recv_base`, the next sequence number to
deliver (`ArqRx::receive`, `arq.rs:793`):

1. If `(seq - recv_base) mod 256 >= W`, the segment is a duplicate or too
   far ahead. It MUST NOT be delivered again.
2. Otherwise it is buffered; the first copy wins.
3. The contiguous run starting at `recv_base` is delivered to the host in
   order, and `recv_base` advances past it.

Its ACK state (`ArqRx::ack_info`, `arq.rs:829`) is `ack_num = recv_base`
and a bitmap with bit N set when `recv_base + N + 1` is buffered. With
W = 1 the bitmap is always 0.

A receiver MUST answer **every** received data segment with an ACK,
including duplicates and out-of-window segments (`handle_session_data`,
`event_loop.rs:6526`). This is what lets stop-and-wait recover from a lost
ACK: the sender's retransmission draws a fresh ACK.

### 19.4 Sender rules

- At most W segments may be unacknowledged. In connected sessions W = 1
  (`SESSION_ARQ_WINDOW`, `event_loop.rs:139`): stop-and-wait. Sessionless
  ARQ uses W = 8 (`event_loop.rs:985`) and CP control W = 2 (`:1055`).
  These are fixed constants on both ends. The `arq_window` capability
  (§20.1) is advertised and negotiated but does not change them.
- A data retransmission MUST be byte-identical to the first transmission at
  the MAC and transport layers. It MAY be sent at a different PHY speed
  level, so the PHY frame need not be identical.
- A CP-control content retransmission preserves its transport sequence
  number and payload, but refreshes `ack_num` and `ack_bitmap` from the
  current CP-control receive state (`check_arq_retransmits`,
  `event_loop.rs:5717-5728`). For example, receiving a crossed Propose can
  advance that state while the station's own Propose remains outstanding.
  The retry's transport header therefore need not be byte-identical.
- Every on-air frame of the reference stack is RV0 with PHY `seq_num` 0
  (§16.1, §5.3). Retransmissions do not cycle the redundancy version.
- A connected-session sender ignores an `Ack` whose `ack_num` is beyond its
  next unsent sequence number (`event_loop.rs:6621`), and ignores the ACK
  fields of incoming `Data` frames.

### 19.5 Sessionless ARQ (optional)

With `arq_enabled`, host data sent outside a session is a bare transport
`Reliable` PDU (§16.1) and the receiver answers with a bare transport `Ack`
that carries a suggested level (§18.3). The rules of §19.1–§19.4 apply with
W = 8. A `Reset` PDU tells the receiver to rebuild its sessionless and
CP-control ARQ state, restart its sequence numbers at 0 and drop back to
the long-CP profile (§20.4).

**Discrepancy note: sessionless data PDUs move the sender's window.** The
reference receiver passes the `ack_num` and `ack_bitmap` of every inbound
sessionless `Reliable` PDU to its own sender's ACK processing
(`event_loop.rs:4556-4564`), but data PDUs always carry `ack_num = 0,
ack_bitmap = 0` (§18.2). By §19.2, the reference sender treats
`ack_num = 0` as cumulatively acknowledging segments 128 to 255. Once the
receiving station's own `send_base` reaches 128, an inbound data PDU
acknowledges segments that were never received. Reproduced through `ArqTx` for COP-130:
after 130 acknowledged sends with segment 130 in flight, processing
`ack=0, bitmap=0` reports segment 130 as newly acknowledged and moves the
window base back to 0, leaving 131 segments counted in flight, so the
sender can no longer send. This needs bidirectional sessionless ARQ traffic
and is listed in `docs/LIMITATIONS.md`. Connected sessions are not affected
(§19.4). An independent implementation SHOULD NOT process ACK fields on
data PDUs whose `ack_num` and `ack_bitmap` are both zero.

### 19.6 Retransmission policy (informative)

Timer values are local policy and invisible to a peer. An implementation
MAY choose its own; the reference values are:

| Item | Reference value | Source |
|---|---|---|
| Initial RTO | 5 s (`DEFAULT_RTO_SECS`) | `arq.rs:75` |
| RTO estimator | RFC 6298 form, floored by airtime plus turnaround (`rto_floor`) | `arq.rs:131` |
| Backoff | doubles per timeout, capped at 60 s | `arq.rs` |
| Retransmissions before giving up | 5 (`DEFAULT_MAX_RETRANSMIT`) | `arq.rs:78` |
| Worst case, no ACK ever | retransmit at 5, 15, 35, 75 and 135 s (5 + 10 + 20 + 40 + 60), then fail | `cp_negotiator.rs:262-270` |
| Connected-session fade hold | COP-68: falls back in level and keeps retrying instead of giving up | `event_loop.rs:151,159` |
| Connected-session rate adaptation | COP-305: optional, `[session] adaptive_speed_level` (default off). New segments follow the peer's ACK suggestion (§18.3); one step down per unanswered window before the budget is spent, only to a level that holds the segment at its codeword count | `crates/coppa-ml/src/session_rate.rs` |

ADR-010 D7's "one more RTO, then DISCONNECT" is superseded by the COP-68
fade hold (`docs/LIMITATIONS.md`).

---

## 20. Session establishment and control

Source: `crates/coppa-protocol/src/session.rs` and the daemon's MAC
handlers (`handle_mac_pdu`, `crates/coppa-daemon/src/event_loop.rs:6244`).
Session states are `Idle`, `Connecting`, `Accepting`, `Established` and
`Disconnecting` (`session.rs:27`).

### 20.1 Three-way handshake

| Step | Frame, direction | Fields | Effect at the receiver |
|---|---|---|---|
| 1 | `ConnectReq`, initiator → responder | `dest` = responder, `src` = initiator, `ssid` = session SSID, payload = initiator's capabilities | responder moves to `Accepting` and replies |
| 2 | `ConnectAck`, responder → initiator | `dest` = REQ's `src`, `src` = responder, `ssid` copied from REQ, payload = responder's capabilities | initiator computes `negotiate(local, remote)`, sends step 3 and is `Established` |
| 3 | `ConnectCfm`, initiator → responder | as step 1, payload = negotiated capabilities | responder validates and is `Established` |

Builders: `Session::initiate` (`session.rs:235`),
`Session::handle_connect_req` (`:288`), `Session::handle_connect_ack`
(`:254`), `Session::handle_connect_cfm` (`:314`). Vectors P01–P03 are a
complete exchange.

**Capabilities (`LinkCapabilities`, 7 bytes, `session.rs:45-141`):**

| Offset | Width | Field | Library default | coppad |
|---|---|---|---|---|
| 0–1 | u16 BE | `max_payload_size` | 200 | 200 |
| 2 | 1 | `fec_rate_num` | 1 | 1 |
| 3 | 1 | `fec_rate_den` | 2 | 2 |
| 4 | 1 | `arq_window` | 8 | 8 |
| 5 | 1 | flags: bit 0 `compression`, bit 1 `multi_frame_ack`, bits 2–3 outer-code capability (§22.1, COP-119), bit 4 `app_messages` (§23.1, COP-121), bit 5 `windowed_arq` (COP-168), bit 6 `robust_floor`, bit 7 `floor_fragments` (COP-222) | `0x00` | `0xc7`; `0xd7` with the WebSocket API on; `0xc3` with `fade_protection = "off"`. Bit 0 follows the engine's compression (clear on HF_ROBUST and EMERGENCY, so `0xc6`, `0xd6`, `0xc2`). Bits 6 and 7 are clear while a numbered speed level is pinned |
| 6 | 1 | `mcs_index` | 0 | 0 |

The library default encodes as `00c80102080000` (P24). coppad sets
`multi_frame_ack` (`event_loop.rs:207-212`); a 0.6.0 station, and a 0.9.0
station with `[session] fade_protection = "off"`, sends `00c80102080200`
(P23), while a 0.9.0 coppad at the default `accept` also sets bit 2 and
sends `00c80102080600` (§22.1). A 0.11.0 coppad sets bit 4 as well when it
was built with the `websocket` feature and `[host] websocket_enabled = true`
(row A03, §23.7); with the default configuration it still sends the 0.9.0
bytes. Before COP-300 coppad left bit 0 clear even while it compressed;
from COP-300 coppad and the library `Link` set bit 0 iff their engine's
`compression_enabled` is set, so a default coppad (HF_STANDARD, floor on)
sends `00c8010208c700` (P31), `00c8010208d700` with the WebSocket API on,
and `00c80102080300` with `fade_protection = "off"` and a pinned speed
level. P23 stays the pre-COP-300 bytes; a compression-off coppad with that
configuration still sends them. Bit 5, `windowed_arq` (COP-168), names the windowed session ARQ
capability. Its rules are not specified yet, so a transmitter MUST send it
as 0 until a later revision adds them; no coppad release sets it. A receiver
parses it and ANDs it like bit 4. Transmitters MUST send reserved flag bits as 0. Receivers ignore them, ignore bytes after offset 6, and reject fewer
than 7 bytes (`CapabilitiesTooShort`). A zero `fec_rate_den` parses; the
reference treats that rate as 0 when comparing.

**Negotiation** (`LinkCapabilities::negotiate`, `session.rs:115`), field by
field: the minimum of `max_payload_size`, `arq_window` and `mcs_index`;
the lower of the two FEC rates, taken as the (num, den) pair, with a tie
keeping the initiator's own pair; and the logical AND of each flag. The
outer-code bits 2–3 follow §22.1 instead: receive is ANDed, and the
request bit is set when receive holds and either side requests. Bit 4,
`app_messages`, is ANDed like the others (§23.1), and so is bit 5,
`windowed_arq`; CONNECT_CFM must carry exactly the AND of bit 5
(`WindowedArqMismatch`). P25 and P26 negotiate to P27 in either order.

**Responder validation** (`handle_connect_cfm`, `session.rs:314-357`): the
responder recomputes `negotiate(local, remote)` and rejects the `ConnectCfm`
if its `max_payload_size`, `arq_window`, `mcs_index` or FEC rate exceeds
that bound, if it sets `compression` when the bound does not, if its
outer-code bits differ from the bound (`OuterCodeMismatch`, §22.1), or if
its `app_messages` bit differs from the bound (`AppMessagesMismatch`,
§23.1), or if its `windowed_arq` bit differs from the bound
(`WindowedArqMismatch`, COP-168). It does not check `multi_frame_ack`. On rejection the reference responder silently
drops the session; it sends nothing.

**What the negotiated values do.** The outer-code bits enable §22 and
`app_messages` enables §23's stream 1; outside those sections, only
`multi_frame_ack` changes on-air behaviour: when both stations set it, a session `Data` frame MAY use more
than one PHY codeword (up to `min(max_codewords_per_frame, 8)`); otherwise
every session `Data` frame is one codeword (`event_loop.rs:2405-2421`). It
does not change the ACK format. A receiver decodes a multi-codeword frame
from the PHY header alone (§4.2, §9). `arq_window` does not change the
window (§19.4); `windowed_arq` (bit 5), which would make it the session
window, is sent as 0 until its rules are specified. `max_payload_size`, the FEC rate and `mcs_index` are parsed
and validated but not used. `compression` gates the §15 envelope on
session frames: a station MUST NOT apply it to a session frame when the
negotiated bit is clear (§15.5, COP-300), and coppad and the library
`Link` advertise the bit truthfully from their engine's configuration, so
a compressing station and a compression-off station negotiate it clear and
exchange every session frame raw. There is no capability
for speed levels, profiles or the CP mode; the session ACK's suggestion
byte needs none (§18.3).

**Responder admission.** The reference responder answers a `ConnectReq`
only when it is listening, has a local callsign, and the request's `dest`
is either empty or any of up to five host-configured MYCALL callsigns
(`handle_incoming_connect`,
`event_loop.rs:6286`). The empty `dest` is accepted, but a handshake that
uses it does not complete with the reference initiator: the `ConnectAck`
comes back with the responder's real callsign in `src`, which does not
match the initiator's empty remote (§20.2), so it is dropped. An initiator
SHOULD put the responder's callsign in `dest`. The reference responder
supports one session. While any session exists,
it does not answer a new `ConnectReq`, and there is no reject frame
(ADR-010 D2). Two exceptions apply to the current peer on the same SSID.
A repeat `ConnectReq` replaces a session still in `Accepting` (COP-44). A
`ConnectReq` that arrives 30 s or more after the session reached
`Established` ends that session without a `Disconnect` frame and is
answered as a new call (ADR-015). A `ConnectReq` carries no nonce, so the
reference responder treats one inside those 30 s as a late copy of the
request that opened the session and ignores it. A
`ConnectReq` whose payload is shorter than 7 bytes is dropped. An initiator
that receives a `ConnectAck` with fewer than 7 capability bytes sends no
`ConnectCfm` and stays in `Connecting` until the handshake timeout
(`handle_connect_ack_rx`, `event_loop.rs:6396`). `ConnectAck` and
`ConnectCfm` are matched to the pending session by (`src`, `dest`, `ssid`)
like every session frame (§20.2).

**Timing (informative).** The reference initiator and responder remove a
session still in `Connecting` or `Accepting` after 30 s
(`HANDSHAKE_TIMEOUT_SECS`, `session.rs:197`). On HF_NARROW, coppad holds a
`Connecting` session from the key-up of its last `ConnectReq`, and an
`Accepting` session from the key-up of its `ConnectAck`, for its narrow answer
window plus one turnaround and 1 s, and never less than 30 s (COP-279,
COP-359). The window covers the longest level 1 reply with both station IDs,
and counts the local PTT delays for both stations. coppad as initiator does not
retry a lost `ConnectCfm`: it is already `Established`, and the responder
stays in `Accepting` until that timeout (ADR-010, "Limits";
`docs/LIMITATIONS.md`). The library `Link` as initiator re-sends its cached
`ConnectCfm` up to three times at its `ConnectReq` retry interval while
nothing is in flight, and before each data retransmission, until it hears
the responder. A responder that is already `Established` ignores it
(COP-272).

### 20.2 Established session

In `Established`, data flows as MAC `Data` + transport `Reliable` and is
acknowledged by MAC `Ack` + transport `Ack` (§16.1, §19, vectors P04–P07).
Both directions start at sequence number 0. A frame belongs to the session
only when its `src` is the remote callsign, its `dest` is the local
callsign, and its `ssid` matches (`session_id_for_frame`,
`event_loop.rs:2637`). Frames that match no session are dropped.

### 20.3 Keepalive and teardown

- `Keepalive` (MAC type 7, empty payload, 14 bytes, P08): sent by a station
  that has transmitted nothing in its established session for 30 s
  (`DEFAULT_KEEPALIVE_SECS`; 40 s on a floor-negotiated session). Receiving
  a keepalive does not reset the receiver's own keepalive timer, so both
  stations of an idle session send one (ADR-015). There is no reply and no
  miss counter.
- `Disconnect` (MAC type 5, empty payload, 14 bytes, P09): sent once, best
  effort, with no reply (`Session::disconnect`, `session.rs:362`). The
  receiver removes the session immediately. On a local host disconnect
  request, the daemon enters `Disconnecting`, stops accepting new host data
  for that session and stops its keepalives. It continues sending queued
  data and receiving, delivering and ACKing peer data. It waits until the
  backlog is empty, all in-flight data is acknowledged and the transmitter
  is unkeyed before sending the final `Disconnect`
  (`finish_drained_disconnect`, `event_loop.rs:3288`). It removes the local
  session after that send attempt (`end_local_disconnect`, `:3307`), with
  no post-send wait for a reply.
- The reference drain timeout is 10 s without activity
  (`DEFAULT_DISCONNECT_TIMEOUT_SECS`). Sending data and waiting within the
  retry budget refresh the drain's activity timer, so a progressing backlog
  may take longer than 10 s. If the drain stalls or the retry budget is
  exhausted, the daemon drops the remaining queued and unacknowledged data,
  attempts the final `Disconnect` once and removes the session. A transmit
  gate that blocks data can also block that final frame
  (`touch_draining_session`, `check_session_retransmits`,
  `reap_timed_out_sessions`). This timeout bounds a stalled drain, not a
  wait after transmitting `Disconnect`.
- A station ends an idle established session (nothing in flight, nothing
  queued) when it has decoded no frame from the peer for 180 s: it sends
  one `Disconnect` and removes the session (ADR-015). It waits at least
  375 s after the peer's last data frame, because a peer whose data stopped
  getting through may still be in its fade hold. With data in flight, the
  COP-68 fade hold applies instead. The 120 s
  `DEFAULT_SESSION_TIMEOUT_SECS` timer remains, but a station's own
  keepalives refresh it, so it does not end an established session.

These timer values are reference policy (informative).

### 20.4 Optional CP-switch negotiation

Off by default. It runs only between stations that both enable
`arq_enabled` and `cp_negotiation_enabled`; proposing also needs
`cp_gate_enabled`. Nothing on the wire advertises support, so both
operators must configure it. The messages are bare transport `CpControl`
PDUs (§18.2), not MAC-framed, with their own ARQ stream: W = 2 and a
sequence space separate from data (`event_loop.rs:1050-1055`). This is the
only in-band profile change. Which profile family a station starts on is
still configured out of band (§1.3), and a frame the engine routes to
`vhf_wide` ignores the CP mode (`select_ofdm_profile`,
`crates/coppa-engine/src/engine.rs:198`).

A content PDU carries a 2-byte payload `[kind, mode]`
(`crates/coppa-protocol/src/cp_negotiator.rs:252-259,352-383`):

| `kind` | Name | Sent by |
|---|---|---|
| `0x01` | Propose | proposer |
| `0x02` | Confirm | responder |
| `0x03` | Switched | responder |

| `mode` | CP mode | Profile |
|---|---|---|
| `0x00` | LongCp | `hf_standard`, 300-sample CP |
| `0x01` | ShortCp | `hf_standard_short_cp`, 144-sample CP |

A receiver reads any `mode` byte other than `0x01` as LongCp, and Confirm
and Switched echo the normalized mode. A payload of any other length, or
with any other `kind`, is ignored. A bare ack is a `CpControl` PDU with
`seq_num = 0`, an empty payload and the sender's CP-control ACK state.

The exchange, using the CP-control stream's own sequence numbers
(vectors P18–P22):

1. Proposer sends Propose(mode) under the old profile.
2. Responder sends Confirm(mode) under the old profile, piggybacking the
   ACK of the Propose. It does not switch yet. A responder with its own
   negotiation in flight drops the Propose silently.
3. Proposer, on the Confirm, sends a bare ack under the **old** profile,
   then switches its transmit and receive profile and starts a 180 s
   probation (`SWITCH_PROBATION_SECS`, `cp_negotiator.rs:277`).
4. Responder, on that ack, switches and sends Switched(mode) under the
   **new** profile.
5. Proposer, on the Switched, ends probation and sends a bare ack under the
   new profile.

Give-up (reference policy): if the Propose, Confirm or Switched exhausts its
retransmissions, or the proposer's probation expires before Switched
arrives, that station reverts to the mode it had before the negotiation
began. The module documentation's G1–G4 table (`cp_negotiator.rs:89-103`)
lists each case. A received transport `Reset` (§18.2) also ends any
negotiation and puts the receiving station back on LongCp
(`decode_and_dispatch_audio`'s `Reset` arm, `event_loop.rs:4637-4672`),
whatever mode the peer is on; nothing tells the peer. Note that
`cp_negotiator.rs` calls the proposer "B" and the responder "A"; this spec
uses the wire roles only.

---

## 21. Golden protocol vectors

These vectors freeze the §16–§20 wire bytes. They are documentation first:
a reader can decode every row from the tables above. They are also
executable. `crates/coppa-protocol/tests/protocol_vectors.rs` (run with
`cargo test -p coppa-protocol --test protocol_vectors`, or as part of
`cargo test --workspace`) asserts that the public encoders and session
transitions produce each hex string, decodes every field again with an
independent test-only unpacker, and reads this section to check that each
row ID below still carries the same hex, and that every row ID here has a
vector in the test. Changing a row here or in the test without the other
fails the suite. The daemon's own session builders and capabilities are
pinned to P04–P07 and P23 by `session_builders_emit_spec_21_vectors`
(`crates/coppa-daemon/src/event_loop.rs`).

All rows are application payload bytes (§16): after §15 decompression and
before PHY framing, except P28 (a PHY header) and P29 (a §15 envelope).
Hex is one byte per two digits. The two stations are `VK3ABC` (initiator)
and `W1AW` (responder), `ssid = 0`, with coppad's capabilities.

### 21.1 Connected conversation

| ID | Frame | Direction | Bytes | Hex |
|---|---|---|---|---|
| P01 | `ConnectReq` | VK3ABC → W1AW | 21 | `125dc05700000058b7810830000000c80102080200` |
| P02 | `ConnectAck` | W1AW → VK3ABC | 21 | `1358b7810830005dc0570000000000c80102080200` |
| P03 | `ConnectCfm` | VK3ABC → W1AW | 21 | `145dc05700000058b7810830000000c80102080200` |
| P04 | `Data`, seq 0, `HELLO` | VK3ABC → W1AW | 26 | `105dc05700000058b781083000000100000000000048454c4c4f` |
| P05 | `Ack`, ack 1 | W1AW → VK3ABC | 21 | `1158b7810830005dc0570000000002000100000000` |
| P06 | `Data`, seq 1, `73` (its retransmission is identical) | VK3ABC → W1AW | 23 | `105dc05700000058b78108300000010100000000003733` |
| P07 | `Ack`, ack 2 | W1AW → VK3ABC | 21 | `1158b7810830005dc0570000000002000200000000` |
| P30 | `Ack`, ack 1, suggested level 4 (coppad 0.22.0 and later answering an OFDM frame, §18.3) | W1AW → VK3ABC | 22 | `1158b7810830005dc057000000000200010000000004` |
| P08 | `Keepalive` | VK3ABC → W1AW | 14 | `175dc05700000058b78108300000` |
| P09 | `Disconnect` | VK3ABC → W1AW | 14 | `155dc05700000058b78108300000` |
| P10 | `Beacon`, grid `QF22`, level 1 | VK3ABC | 27 | `1658b78108300058b7810830000006564b33414243045146323201` |
| P11 | `Beacon`, no grid, level 1 | W1AW | 21 | `165dc0570000005dc0570000000004573141570001` |
| P12 | `ConnectReq`, `ssid = 5` | VK3ABC → W1AW | 21 | `125dc05700000058b7810830000500c80102080200` |

### 21.2 Worked decode

**P04, session data.** Byte 0 `10`: `version` 1, `type` 0 (`Data`).
Bytes 1–6 `5d c0 57 00 00 00` are bits `010111 011100 000001 010111 000000
...`, codes 23, 28, 1, 23 then padding: `dest = W1AW`. Bytes 7–12
`58 b7 81 08 30 00` are codes 22, 11, 30, 1, 2, 3, 0, 0: `src = VK3ABC`.
Byte 13 `00`: `ssid` 0. The MAC payload is the transport PDU `01 00 00 00 00
00 00 48 45 4c 4c 4f`: `session_id` 0, `type` 1 (`Reliable`), `seq_num` 0,
`ack_num` 0, `ack_bitmap` 0, payload `48 45 4c 4c 4f` = `HELLO`. Length
14 + 7 + 5 = 26.

**P05, session ACK.** `11`: `version` 1, `type` 1 (`Ack`). `dest = VK3ABC`,
`src = W1AW`, `ssid` 0. Transport `02 00 01 00 00 00 00`: `type` 2 (`Ack`),
`seq_num` 0, `ack_num` 1 (segment 0 delivered, 1 is next), bitmap 0, no
payload. Length 14 + 7 = 21.

**P30, session ACK with a suggestion.** P05 plus payload byte `04`:
suggested speed level 4 for the peer's next transmissions (§18.3). A
receiver that reads only `ack_num` and `ack_bitmap` sees P05. Length
14 + 7 + 1 = 22.

**P06/P07.** The second segment has `seq_num` 1 and payload `37 33` = `73`.
A retransmission of it is the same 23 bytes (§19.4). The receiver answers
the first copy and every duplicate with P07, `ack_num` 2.

**P01, capabilities.** `12`: `version` 1, `type` 2 (`ConnectReq`),
`dest = W1AW`, `src = VK3ABC`, `ssid` 0. Payload `00 c8 01 02 08 02 00`:
`max_payload_size` `0x00c8` = 200, FEC rate 1/2, `arq_window` 8, flags
`0x02` = `multi_frame_ack` only, `mcs_index` 0. P02 is the same with the
callsigns swapped and `type` 3. P03 is `type` 4 carrying the negotiation of
two identical sets, which is the same 7 bytes. P12 differs from P01 only in
byte 13, `05`.

**P10, beacon.** `16`: `type` 6 (`Beacon`), `dest = src = VK3ABC`, `ssid` 0.
Payload `06 56 4b 33 41 42 43 04 51 46 32 32 01`: callsign length 6, `VK3ABC`,
grid length 4, `QF22`, level 1. P11's payload `04 57 31 41 57 00 01` has a
zero grid length, so no grid.

### 21.3 Transport, ARQ and capability rows

| ID | Content | Bytes | Hex |
|---|---|---|---|
| P13 | `Ack`, `ack_num` 252, `ack_bitmap` `0x0000001b` | 7 | `0200fc0000001b` |
| P14 | `Ack`, `ack_num` 1, suggested level 5 | 8 | `0200010000000005` |
| P15 | `Reliable`, `seq_num` 7, payload `HI` (codec example) | 9 | `010700000000004849` |
| P16 | `Nak`, `ack_num` 9, `ack_bitmap` 5 (codec only, never sent) | 7 | `03000900000005` |
| P17 | `Reset` (codec only, never sent) | 7 | `04000000000000` |
| P18 | `CpControl` Propose ShortCp, seq 0, proposer → responder | 9 | `050000000000000101` |
| P19 | `CpControl` Confirm ShortCp, seq 0, ack 1, responder → proposer | 9 | `050001000000000201` |
| P20 | `CpControl` bare ack, ack 1, proposer → responder (old profile) | 7 | `05000100000000` |
| P21 | `CpControl` Switched ShortCp, seq 1, ack 1, responder → proposer (new profile) | 9 | `050101000000000301` |
| P22 | `CpControl` bare ack, ack 2, proposer → responder (new profile) | 7 | `05000200000000` |
| P23 | capabilities, coppad 0.6.0 / 0.9.0 with fade protection off | 7 | `00c80102080200` |
| P24 | capabilities, library default | 7 | `00c80102080000` |
| P31 | capabilities, default coppad 0.22.0 and later (COP-300): HF_STANDARD compression on, floor on, fade protection `accept` | 7 | `00c8010208c700` |
| P25 | capabilities A: 200, 3/4, window 8, both flags, mcs 5 | 7 | `00c80304080305` |
| P26 | capabilities B: 120, 1/2, window 4, `multi_frame_ack`, mcs 3 | 7 | `00780102040203` |
| P27 | `negotiate(A, B)` and `negotiate(B, A)` | 7 | `00780102040203` |
| P28 | PHY header (§4.2) over P04 at level 2, `hf_standard` | 6 | `1001020001a0` |
| P29 | §15 envelope over the 26 bytes of P04 | 46 | `fe2b000000a002ff10ff5dffc0bffc030200e147fdbffc0ff846bff00ff00ff01f0600a00ff00ff00ff00a555540` |

**P13, selective ACK across the wrap.** A sender with W = 8 sent 250 to
255, 0 and 1; the receiver got all except 252 and 255. `ack_num` is 252
(`fc`), and `0x1b` is bits 0, 1, 3 and 4: segments 253, 254, 0 and 1
(252 + 1, + 2, + 4, + 5, mod 256) are buffered. By §19.2, 250 (d = 254)
and 251 (d = 255) are acknowledged cumulatively, 252 (d = 0) and 255
(d = 3, bit 2 clear) are not. For `is_acked`, segment `ack_num - 128`
(d = 128) is not acknowledged and `ack_num - 127` (d = 129) is; see §19.2
for the sender's different treatment of d = 128.

**P18–P22.** All five have `session_id` 0 and `type` 5. P18 is seq 0 with
nothing to acknowledge; P19's `ack_num` 1 acknowledges the Propose; P20
acknowledges the Confirm; P21 is the responder's second segment; P22
acknowledges it.

**P28.** `10`: `version` 1, `phy_mode` 0. `01`: `frame_type` 0 (`Data`),
`bandwidth` 1. `02`: `fec_type` 0, `speed_level` 2. `00`: `seq_num` 0.
`01 a0`: `payload_len` `0x01a` = 26, `codewords - 1` = 0.

**P29.** `fe` is the §15.1 marker and `2b000000` is the u32 little-endian
length 43 of the Huffman stream; the rest is the LZ4 block. The whole MAC
frame, headers included, is inside the envelope (§16.1). Like §15.6, this
row pins `lz4_flex` 0.14's output; it is not the only valid LZ4 encoding.
A dependency upgrade that changes it MUST regenerate this row and the test
together. P29 (46 bytes) is not shorter than P04 (26 bytes), so since
COP-274 the reference transmitter sends P04 raw (§15.5). That matches
P28's `payload_len` of 26. P29 stays the exact envelope a transmitter
produces whenever it does envelope P04.

### 21.4 Error and tolerance rows

Each row states which parser it describes and what the reference returns.

| ID | Input | Bytes | Hex | Reference result |
|---|---|---|---|---|
| N01 | P04 with `type` 11 | 26 | `1b5dc05700000058b781083000000100000000000048454c4c4f` | MAC parse fails, `UnknownMacFrameType { value: 11 }` |
| N02 | P04 with `version` 15 | 26 | `f05dc05700000058b781083000000100000000000048454c4c4f` | MAC parse succeeds, `version` 15, `Data` (§17.6) |
| N03 | bare transport `Reliable`, seq 0, `ABCDEFGHIJ` | 17 | `010000000000004142434445464748494a` | transport parse succeeds; MAC parse **also** succeeds as `Ack`, `version` 0, `dest` empty, `src = PTICQDUF`, `ssid` 7, so §16.2 classifies it as MAC (§16.3) |
| N04 | first 13 bytes of P08 | 13 | `175dc05700000058b781083000` | MAC parse fails, `MacPduTooShort` |
| N05 | P08 with `dest` replaced by `fc 00 00 00 00 00` (first code 63) | 14 | `17fc000000000058b78108300000` | MAC parse fails, `InvalidCallsignCode { code: 63 }` |
| N06 | transport `type` 6 | 7 | `06000000000000` | transport parse fails, `UnknownTransportType { value: 6 }` |
| N07 | 6-byte transport input | 6 | `010000000000` | transport parse fails, `TransportPduTooShort` |
| N08 | P08 with SSID byte `f3` | 14 | `175dc05700000058b781083000f3` | MAC parse succeeds, `Keepalive`, `ssid` 3 (§17.6) |

### Broadcast file application

COP-124 file broadcasts use unchanged MAC Datagram frames and complete
AppPDUs. The canonical four-byte AppPdu header is `30 00 00 01` in hex:
FileTransfer, no compression, Complete, ID/index zero and total one.
Application fragmentation fields do not group file chunks.

The inner header repeats in every packet. All integers are big-endian:

| Field | Bytes |
|---|---:|
| Magic ASCII CPBF | 4 |
| Version, currently 1 | 1 |
| Complete content CRC64 | 8 |
| Complete file length | 4 |
| Zero-based chunk index | 2 |
| Chunk count | 2 |
| Chunk data | 0 to 384 |

Files are bounded to 1048576 bytes. Count is max(1, ceil(length/384)).
All chunks except the last have exactly 384 bytes; the last has the
remaining bytes. An empty file has one empty chunk. Maximum AppPdu size
is 409 bytes, below the level-1 KISS capacity of 434. No filename is sent.

CRC-64/ECMA-182 has polynomial 0x42F0E1EBA9EA3693, init 0, xorout 0,
refin false and refout false. It covers the complete content in file order
and is both transfer identity and final integrity check. It is not
authentication. The fixed packet for ASCII `123456789` is:

```text
30 00 00 01 43 50 42 46 01 6c 40 df 5f 0b 49 73 47
00 00 00 09 00 00 00 01 31 32 33 34 35 36 37 38 39
```

Receivers validate the wrapper, version, file bound, derived count, index
and exact data length before allocating or selecting a transfer. They
retain one file and its bitmap, ignore other identities and identical
duplicates, and reject conflicting duplicates without replacing data.
They emit a file once, only after all chunks and the complete CRC match.
No response is transmitted. Finite repeated copies repair loss only if
enough chunks remain on air. See [BROADCAST.md](BROADCAST.md) for operation.

---

## 22. Session fade protection: RS(12,6) outer code

### 22.1 Capability negotiation

CONNECT capabilities remain seven bytes. In flags byte 5, bit 0 is compression,
bit 1 is multi-frame ACK, bit 2 is `outer_code_rx` and bit 3 is `outer_code_req`.
Bit 4 is `app_messages` (§23.1, COP-121). Bit 5 is `windowed_arq` (COP-168),
which transmitters MUST send as zero until a later revision specifies its rules.
Bit 6 is `robust_floor` and bit 7 is `floor_fragments` (COP-222); both are
negotiated as the "Negotiated low-rate floor session policy" section specifies.
An `off` station advertises neither outer-code bit, `accept` advertises
bit 2 only, and `request` advertises both. The negotiated receive bit MUST be
`a.rx AND b.rx`; the request bit MUST be `rx AND (a.req OR b.req)`. The mode is
active only when both negotiated bits are true. CONNECT_CFM MUST carry those
exact negotiated bits; the responder MUST reject a mismatch. An older peer
with both bits clear never enables this mode. Default `accept` pairs therefore
retain the ordinary Data format.

### 22.2 OuterData packets

Each packet MUST use MAC type nibble 10 (`OuterData`), with the ordinary session
source, destination and SSID checks. Its MAC payload is:

| Offset | Length | Meaning |
|---|---|---|
| 0 | 1 byte | High nibble format 1; low nibble shard index 0 through 11 |
| 1 | 1 byte | ARQ segment sequence number |
| 2 | 2 bytes | Unpadded segment length, unsigned big-endian |
| 4 | S bytes | Shard |

`S` is the single-codeword maximum PHY payload for the selected speed level
minus the 14-byte MAC header and 4-byte outer header. At level 2, S is 99.
The segment MUST be a serialized Reliable TransportPdu, including its seven
header bytes, with sequence equal to the outer sequence. Its length MUST be
between 1 and `6*S`, inclusive, and fit u16. It is padded with zeros to `6*S`
and split consecutively into six source shards of S bytes. All twelve packets
of a block MUST have equal S and segment length. Receivers MUST reject invalid
format, index, zero or excessive length, short input, or inconsistent metadata.

### 22.3 Erasure code

Arithmetic is GF(256), with primitive polynomial `x^8+x^4+x^3+x^2+1` (0x11d)
and primitive element 2. Addition is XOR. Generator rows 0 through 5 are the
6-by-6 identity. For rows r = 6 through 11 and columns i = 0 through 5,
`G[r][i] = inverse(r XOR i)` in that field. Shard r byte b is the XOR over i
of `G[r][i] * source[i][b]`. Any six distinct CRC-valid shards reconstruct
the source by inversion of their six generator rows, for example with
Gauss-Jordan elimination. Fewer than six shards MUST NOT be delivered.
After concatenating recovered source shards in index order, remove bytes
beyond the declared segment length. For source one-byte shards
`01 02 03 04 05 06`, parity shards are `f2 bb b8 8a 33 2c`.

The receiver retains one block across retries. A new accepted sequence resets
that block; inconsistent lengths on the same sequence MUST be rejected.
Only the current receive-base sequence or its immediately preceding duplicate
is accepted by a session. Reconstructed transport bytes feed normal Reliable
ARQ delivery and MUST NOT cause duplicate host delivery.

### 22.4 PHY keys, transmission and ACK timing

The sender MUST transmit all twelve independently framed packets in index
order, back to back in one keying, without compression. Packet i uses PHY
`seq_num = 0x10 + (segment_seq modulo 20)*12 + i`. Retransmissions reuse the
same shard bytes, level and keys. On delivery, the receiver evicts HARQ keys
for the delivered sequence and its predecessor; teardown evicts all keys
0x10 through 0xff.

After accepting packet i, the receiver extends the estimated burst end to at
least reception time plus `(11-i)*single_packet_airtime`. It MUST defer its
own data and ACK transmission until burst end plus the configured turnaround.
When the block has been delivered, or is a duplicate of the last delivered
block, the receiver sends two copies of the ordinary session ACK back to back
in one keying. An incomplete block receives no ACK. Sender timeout floor MUST
cover keyed burst duration, two turnarounds, and two ACK frame durations. If the peer ACK rate is unknown,
use the slowest supported HF ACK duration as the bound. After
newly acknowledging an outer block, the sender MUST hold its transmitter for
at least one further ACK frame duration plus turnaround, to avoid colliding
with the second copy. Duplicate ACKs do not extend this extra hold. If only
the second copy decoded, this rule conservatively waits one extra frame.

If twelve packet durations plus a due station ID and a one-second margin
exceed the configured maximum transmit duration, the sender uses an ordinary
Data frame for that segment. Receivers in outer-code mode MUST also accept
ordinary Data frames. The in-flight block level remains fixed across retries.

### 22.5 Conformance checklist

- Verify all 924 subsets of six shards reconstruct exactly.
- Verify the known-answer vector in §22.3 and reject malformed packets.
- Verify the nine `off`/`accept`/`request` pairs and legacy flags.
- Verify twelve adjacent frames, six erasures, retained retry shards and lost ACKs.
- Verify HARQ key isolation, burst-end turnaround, fixed retry level and length guard.
- Verify default pairs retain ordinary frame bytes.

Source: `crates/coppa-protocol/src/outer_code.rs`, `fec/outer_rs.rs`,
`session.rs`, `mac.rs`; daemon integration in
`crates/coppa-daemon/src/session_outer.rs` and `event_loop.rs`.

---

## 23. Application messages on a session

COP-121 (0.11.0) adds a second byte stream inside the connected-session ARQ
of §19 and §20, used for operator chat. Host bytes keep their format byte
for byte. The decisions behind this section, with the alternatives that
were rejected, are in `docs/adr/013-cop121-session-app-messages.md`.

### 23.1 Capability

CONNECT capabilities remain seven bytes (§20.1). Flags byte 5 bit 4 is
`app_messages`. The negotiated value MUST be `a.app_messages AND
b.app_messages`. CONNECT_CFM MUST carry exactly that AND, and the responder
MUST reject a CONNECT_CFM whose bit 4 differs from it
(`ProtocolError::AppMessagesMismatch`, `Session::handle_connect_cfm`,
`crates/coppa-protocol/src/session.rs`); like every §20.1 rejection, the
reference responder then drops the session and sends nothing. A mismatch
would make one station read stream 1 records as host bytes. An older peer
sends bit 4 as a reserved zero and never enables this section. The library
`Link` advertises `LinkCapabilities::default()`, so it never enables it
either.

coppad sets bit 4 only when it was built with the `websocket` feature and
`[host] websocket_enabled = true` (`local_link_caps`,
`crates/coppa-daemon/src/event_loop.rs`), so a delivered message always
reached a station whose dashboard can show it. A default-configuration
coppad sends the same capability bytes as 0.9.0 (row A04).

### 23.2 Streams

With `app_messages` negotiated, the transport `session_id` nibble (§18.1) of
a session `Reliable` segment names its stream. This holds for a segment in a
MAC `Data` frame and for one reconstructed from a §22 RS(12,6) block, which
carries the whole transport PDU.

| Nibble | Stream | Contents |
|---|---|---|
| 0 | host | host bytes, unchanged from §16.1 |
| 1 | application | records (§23.3) |
| 2–15 | reserved | a transmitter MUST NOT send them; a receiver MUST acknowledge them like any segment (§19) and drop their payload |

Without `app_messages`, the nibble keeps its §18.1 meaning: a transmitter
MUST send 0, and a receiver MUST ignore it and deliver every segment as host
bytes. A 0.10.0 receiver already does exactly that, which is why stream 1
MUST NOT be sent unless both stations negotiated it.

Both streams share one ARQ sequence space: each segment has one `seq_num`,
whatever its stream, and the session `Ack` (which carries `session_id` 0)
acknowledges by sequence number only (§19.2). A segment carries bytes of one
stream only. A retransmission is byte-identical to the first transmission,
nibble included (§19.4). A receiver MUST keep each segment's stream while it
buffers out-of-order segments, and delivers each stream's bytes in sequence
order. There is no ordering between the two streams.

**(Informative)** The reference sender cuts the next segment from queued
stream 1 bytes before queued stream 0 bytes, so a chat message waits for at
most the segment already in flight (`drain_session_link`,
`try_send_outer_block`, `event_loop.rs`). File DATA records (§23.9) are
pulled just in time and alternate with host bytes (§23.9.3).

### 23.3 Record format

The stream 1 payloads, concatenated in sequence order, form a byte stream of
records. A record MAY span segments, and a segment MAY hold several records.

| Offset | Width | Field | Value |
|---|---|---|---|
| 0 | 2 bytes | `length` | u16 big-endian, the `AppPdu` length in bytes; at least 4 |
| 2 | 1 byte | `AppPdu` byte 0 | protocol (bits 7–4), compression (bits 3–2), fragment flags (bits 1–0) |
| 3 | 1 byte | `frag_id` | 0 |
| 4 | 1 byte | `frag_index` | 0 |
| 5 | 1 byte | `frag_total` | 1 |
| 6 | `length` − 4 bytes | payload | per protocol |

The `AppPdu` layout is `crates/coppa-protocol/src/app.rs` (`AppPdu::to_bytes`,
`AppProtocol`). On stream 1 a transmitter MUST send compression 0 (§15.7),
fragment flags 0 (`Complete`), `frag_id` 0, `frag_index` 0 and
`frag_total` 1; a receiver ignores the fragment fields. Encoder:
`encode_record`; reader: `RecordReader`
(`crates/coppa-protocol/src/app_stream.rs`).

### 23.4 Chat records

A record with protocol `AppProtocol::Text` (0) is one chat message. Its
`AppPdu` header is always the four bytes `00 00 00 01`. Its payload is UTF-8
text of 1 to 512 bytes with at least one non-whitespace character
(`check_chat_text`, `chat_record`, `CHAT_MAX_BYTES`). A receiver MUST NOT
fail the stream on invalid UTF-8; the reference replaces each invalid
sequence with U+FFFD.

### 23.5 Receiver rules

1. Acknowledge every session `Reliable` segment exactly as §19 requires,
   whatever its stream.
2. When `app_messages` was negotiated, route each delivered segment by its
   stream: 0 to the host, exactly as before; 1 to the record reader;
   2–15 dropped.
3. Skip a record whose protocol is not one the receiver handles, including
   the unassigned nibbles 8–15, by its `length`, and continue with the next
   record. The reference handles `Text` (§23.4) and `FileTransfer` (§23.9).
4. A `length` below 4 makes the rest of that session's stream 1 unreadable.
   The receiver MUST discard every later stream 1 byte of the session (it
   still acknowledges the segments). The reference warns once.
5. Record state is per session. A partial record at teardown is discarded.
6. A `Text` record whose payload is longer than 512 bytes, or has no
   non-whitespace character, is skipped like an unhandled protocol (the
   reference logs it at debug). It is still acknowledged, so the sender
   reports it delivered.

### 23.6 Delivery

A message is **delivered** when the sender's ARQ acknowledges the segment
that holds the last byte of its record. There is no receipt frame. The
reference sender counts the stream 1 bytes each ACK newly covers
(`DeliveryTracker`), which relies on one segment in flight
(`SESSION_ARQ_WINDOW = 1`, §19.4). Delivered means the peer's stack accepted
the record; it does not mean a person read it.

A message whose last byte is still unacknowledged when the session ends, for
any reason (§20.3, or the link failing), has **failed**. It is not resent in
a later session.

**(Informative)** Reference limits and reasons. coppad holds at most 32
unacknowledged messages per session (`CHAT_MAX_WAITING`). A host
`DISCONNECT` waits for queued stream 1 bytes to be acknowledged, as it does
for host bytes. Stream 1 bytes are not counted in the VARA `BUFFER` or the
WebSocket `buffer` value. The local API reports these reasons verbatim
(`chat_reason`, `app_stream.rs`): `No session: call a station first`,
`The session is closing`, `The peer's coppad does not accept chat: it needs
coppad 0.11.0 or later with its WebSocket API enabled`, `The session ended
before the peer acknowledged the message`, `Too many messages are waiting to
be delivered (32)`, `Message is empty` and `Message is <n> bytes; the limit
is 512`. They are not on the air.

### 23.7 Vectors

The stations and conventions are §21's: `VK3ABC` is the initiator, `W1AW`
the responder, `ssid = 0`.

| ID | Content | Bytes | Hex |
|---|---|---|---|
| A01 | chat record, text `73` | 8 | `0006000000013733` |
| A02 | `Data`, seq 0, stream 1, carrying A01, VK3ABC to W1AW | 29 | `105dc05700000058b78108300000110000000000000006000000013733` |
| A03 | capabilities, coppad 0.11.0, WebSocket API on, fade protection `accept` | 7 | `00c80102081600` |
| A04 | A03 negotiated with a coppad 0.10.0 at `accept` (chat off) | 7 | `00c80102080600` |

**A01.** `00 06`: `length` 6. `00`: protocol 0 (`Text`), compression 0,
`Complete`. `00 00 01`: `frag_id` 0, `frag_index` 0, `frag_total` 1.
`37 33` = `73`.

**A02.** Bytes 0–13 are P04's MAC header (§21.2). Transport byte 0 `11`:
`session_id` 1 (stream 1), `type` 1 (`Reliable`); `seq_num` 0, `ack_num` 0,
`ack_bitmap` 0. The payload is A01. Length 14 + 7 + 8 = 29.

**A03 and A04.** Flags `0x16` are `multi_frame_ack`, `outer_code_rx` and
`app_messages`. A 0.10.0 peer at `accept` sends flags `0x06`, so the AND
clears bit 4.

`crates/coppa-protocol/tests/app_stream_vectors.rs` (`cargo test -p
coppa-protocol --test app_stream_vectors`) builds each row with the public
encoders and reads this section to check that each row still carries the
same hex.

### 23.8 Conformance checklist

- Verify bit 4 is ANDed in both orders and that a mismatched CONNECT_CFM is
  rejected.
- Verify a session without `app_messages` sends nibble 0 and delivers a
  nibble-1 segment as host bytes.
- Verify records split at every byte boundary reassemble, and several
  records in one segment come out in order.
- Verify an unknown protocol is skipped, a `length` below 4 stops stream 1,
  and an unknown stream is acknowledged and dropped.
- Verify a message is delivered only after the ACK covering its last byte,
  and fails when the session ends first.
- Verify a retransmitted stream 1 segment is byte-identical, and that a
  stream 1 segment survives a §22 RS(12,6) block.

Source: `crates/coppa-protocol/src/app_stream.rs`, `app.rs`, `app_file.rs`, `session.rs`;
daemon integration in `crates/coppa-daemon/src/event_loop.rs`
(`deliver_session_segment`, `drain_session_link`, `handle_chat_send`) and
`session_outer.rs`.

Informative reference behaviour (COP-172): inbound sessions use the dialled
MYCALL as their local callsign. A host may set RETRIES n, from 0 to 20, to
send 1+n ConnectReq frames separated by max twice request airtime plus two
turnarounds, or five seconds. Repeats stop at 300 s. This changes no wire field.
Unset, coppad sends 1+3 while its speed level is automatic.

### 23.9 File transfer

COP-280. A station sends one file of 1 to 65,536 bytes to its session peer
with five records of protocol `AppProtocol::FileTransfer` (3) on stream 1.
Their `AppPdu` header is always `30 00 00 01`. No capability bit is added:
all eight are allocated, and a receiver that does not handle these records
skips them by `length` (§23.5 rule 3). The only sign of such a peer is that
nobody answers the offer (§23.9.2).

#### 23.9.1 Records

Every payload starts with `kind: u8` and `transfer_id: u8`.

| Kind | Name | Sent by | Fields after `kind`, `transfer_id` | Payload length |
|---|---|---|---|---|
| 1 | OFFER | file sender | `size: u32 BE`, `sha256: [u8; 32]`, `name_len: u8`, `name: [u8; name_len]` | 39 + `name_len` |
| 2 | ACCEPT | file receiver | none | 2 |
| 3 | DECLINE | file receiver | `reason: u8` (0 declined, 1 busy, 2 refused: outside the receiver's limits) | 3 |
| 4 | DATA | file sender | `offset: u32 BE`, then 1 or more data bytes to the end of the payload | 6 + data |
| 5 | CANCEL | either | `role: u8` (0: the CANCEL's sender is the file's sender; 1: it is the file's receiver), `reason: u8` (0 cancelled, 1 unanswered, 2 data refused, 3 SHA-256 mismatch) | 4 |

- A transmitter MUST send `name_len` 1 to 64 with an already-sanitised
  UTF-8 name, `size` 1 to 65,536, 1 to 256 data bytes per DATA record, and
  DATA offsets contiguous from 0.
- A receiver MUST ignore bytes after the defined fields of kinds 1, 2, 3
  and 5, MUST skip kinds 0 and 6 to 255 by the record length, and MUST
  treat an unknown DECLINE or CANCEL reason as 0.
- `transfer_id` is chosen by the file's sender. Each station counts its own
  ids from 1, wrapping 255 to 1. `role` tells the two directions apart when
  both stations' ids collide.
- A payload too short for its kind is skipped (the reference logs it at
  debug).

#### 23.9.2 Sender and receiver rules

A station has at most one outgoing and one incoming transfer per session.

- **Receiver, OFFER.** An OFFER outside the limits gets DECLINE 2. An OFFER
  while an incoming transfer is waiting or running gets DECLINE 1. Neither
  is shown to the user. Otherwise the receiver shows the offer and starts a
  120 s timer. At its end the receiver tells its user and sends nothing.
- **Receiver, DATA.** DATA is accepted only for the accepted transfer, at
  exactly the offset received so far, and within `size`. Any other DATA
  fails a waiting or accepted transfer with one CANCEL (role 1, reason 2).
  DATA for an unknown id gets one CANCEL (role 1, reason 2). Later DATA for
  a refused id is dropped silently. A receiver MUST NOT answer a CANCEL with
  a CANCEL.
- **Receiver, last byte.** At `size` bytes the receiver checks the SHA-256.
  A mismatch fails the transfer and sends CANCEL (role 1, reason 3).
- **Receiver, CANCEL.** CANCEL with role 0 for the live incoming transfer
  ends it as cancelled. Reason 1 means the sender withdrew an unanswered
  offer.
- **Sender.** ACCEPT for the waiting offer starts DATA. DECLINE ends it.
  ACCEPT or DECLINE for any other id is ignored. CANCEL with role 1 for the
  live outgoing transfer ends it: reason 0 as cancelled, reasons 2 and 3 as
  failed. The sender's 120 s offer timer starts when the ARQ acknowledges the
  OFFER's last byte; at its end the sender sends CANCEL (role 0, reason 1).
  The receiver's timer starts when it reads the OFFER, so it ends first.
- **Delivered.** The sender reports the file delivered when the ARQ
  acknowledges the last DATA byte (§23.6). There is no receipt record.
- **Session end.** A session that ends with a transfer live fails it on both
  stations. No CANCEL is sent, and file records received while a station
  drains for a disconnect are dropped.
- **Names.** A receiver MUST sanitise the OFFER name before it shows it, and
  a sender sanitises before it sends: decode lossy UTF-8; keep the text after
  the last `/` or `\`; remove control characters and U+061C, U+200B to
  U+200F, U+2028 to U+202E, U+2060 to U+2064, U+2066 to U+206F and U+FEFF;
  trim whitespace, then strip
  leading dots and whitespace; cut to at most 64 UTF-8 bytes on a character
  boundary and trim trailing whitespace; use `file` if nothing is left
  (`sanitize_file_name`). A station MUST NOT use the name as a path.
- **SHA-256.** The digest detects accidental corruption. It does not
  authenticate the sender, as §20's CRC-64 does not.

#### 23.9.3 Link sharing (informative)

The reference queues OFFER, ACCEPT, DECLINE and CANCEL with chat, ahead of
everything. It never queues DATA ahead: when the next segment is file data's
turn, it appends DATA records until stream 1 holds that segment's raw byte
budget. When stream 1 holds only DATA, host bytes and file data both wait,
and the last data segment was file data, the next segment carries host
bytes, and the other way round; a new session starts with host bytes. Chat
therefore waits for the segment in flight plus a few DATA bytes. File bytes
are not counted in the host `BUFFER`. File data gets no session-compression
gain (`session_files.rs`, `event_loop.rs`).

#### 23.9.4 Vectors

| ID | Content | Bytes | Hex |
|---|---|---|---|
| A05 | OFFER, id 1, size 3, SHA-256 of `abc`, name `abc.txt` | 52 | `003230000001010100000003ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad076162632e747874` |
| A06 | ACCEPT, id 1 | 8 | `0006300000010201` |
| A07 | DECLINE, id 1, reason 0 | 9 | `000730000001030100` |
| A08 | DATA, id 1, offset 0, `abc` | 15 | `000d30000001040100000000616263` |
| A09 | CANCEL, id 1, role 0, reason 0 | 10 | `00083000000105010000` |
| A10 | SHA-256 of `abc` (FIPS 180-4 known answer) | 32 | `ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad` |
| A11 | OFFER as a hostile peer sends it: id 2, size 3, SHA-256 of `abc`, raw name `../../etc/passwd` + U+0007 | 62 | `003c30000001010200000003ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad112e2e2f2e2e2f6574632f70617373776407` |

**A05.** `00 32`: `length` 50. `30 00 00 01`: protocol 3 (`FileTransfer`),
`Complete`. `01 01`: kind 1 (OFFER), `transfer_id` 1. `00 00 00 03`: size 3.
The next 32 bytes are A10. `07`: `name_len` 7, then `abc.txt`.

**A11.** The same layout with `transfer_id` 2 and the 17-byte raw name
`../../etc/passwd` followed by `07`. A conforming sender never emits it; a
receiver shows the name as `passwd`.

`crates/coppa-protocol/tests/app_stream_vectors.rs` rebuilds A05 to A11 from
`FileRecord::to_record` and `app_file::sha256`.

#### 23.9.5 Conformance checklist

- Verify each kind round-trips, a short payload is skipped and kinds 0 and 6
  to 255 are skipped.
- Verify a 65,537-byte OFFER gets DECLINE 2 and a second OFFER gets
  DECLINE 1, neither shown to the user.
- Verify DATA out of order, beyond `size` or not accepted fails the transfer
  with exactly one CANCEL, and a CANCEL is never answered with a CANCEL.
- Verify the receiver checks the SHA-256 and sanitises the name.
- Verify an unanswered offer ends after 120 s on both stations, and a
  session end fails a live transfer on both.

Source: `crates/coppa-protocol/src/app_file.rs`; daemon integration in
`crates/coppa-daemon/src/session_files.rs` and
`crates/coppa-daemon/src/event_loop/files.rs`.

### Negotiated low-rate floor session policy

Capability flags byte 5 bit 6 advertises `robust_floor`. Its default is false
and negotiation is the intersection. CONNECT_CFM must carry exactly that
intersection; disagreement is rejected. The seven-byte layout and all
previous flag allocations remain unchanged. Bit 5 is allocated to
`windowed_arq` (COP-168). Transmitters MUST send bit 5 as zero until a later
revision specifies its rules (see §20.1).
Bit 7 advertises `floor_fragments`; it defaults to false and is selected only
if both peers advertised bits 6 and 7 and their negotiated MAC capacity is at
least 40 bytes. CONNECT_CFM must carry exactly that selection.

The library Link enables discovery by default. Disabling
`LinkConfig.robust_floor` preserves OFDM-only operation. Discovery starts on
OFDM. After two complete unanswered request windows, an enabled caller may
send a floor CONNECT_REQ. A listener accepts floor bootstrap only from a
floor-capable peer. Handshake replies use the received waveform, and data
requires mutual confirmed support. Both detectors remain available.

The library Link advertises bit 7 whenever it advertises bit 6. While a
floor-capable library session is on the floor or probing, and for the whole
session when bit 7 was not negotiated, it cuts each data segment so its plain
reliable MAC PDU fits one 40-byte floor frame (including the 14-byte MAC and
seven-byte transport headers, so at most 19 application bytes, also bounded
by negotiated payload) and its encoded payload fits one level-1 codeword.
Otherwise it cuts at the current speed level's budget. Sequences remain
unchanged through fallback. When a session that negotiated bit 7 falls back
with a larger segment in flight, the library sends that segment's transport
PDU as floor fragments under its original sequence, as described below. Five
newly acknowledged floor exchanges permit one OFDM level-1 data probe bound to
its outstanding sequence. Only its matching OFDM ACK selects OFDM. Timeout
restores the floor and resets the count; retries preserve the segment and
receivers suppress duplicate delivery. (COP-293)

The library reserves two frame airtimes, two turnarounds and two seconds for
streaming delivery in a floor handshake response window. Floor-capable ARQ
uses the floor response window plus one second as its initial and per-segment
RTO floor. With a 500 ms turnaround this is 20 seconds. Keepalives wait 60 seconds,
capped at one third of the configured session timeout, to
leave room for probe timeout and an eight-second recovery frame. Simultaneous
call retries stagger by the local callsign; the lexically higher station
accepts the lower station's request. These deterministic rules do not imply a
measured connection probability.

Reference daemon behaviour (COP-202, informative): coppad advertises
robust_floor while its speed level is automatic and runs the same
FloorController policy as the library Link for the handshake. It starts
discovery on OFDM, sends a floor CONNECT_REQ after two unanswered request
windows, and answers each handshake frame in the waveform it arrived on. In
Auto its request windows add the airtime of any station ID it prepended and of
one level-1 OFDM station-ID frame for the peer's reply. It accepts floor session frames once both sides confirm bit 6. Session data,
ACKs, keepalives and DISCONNECT then follow the same controller: while it is on
the floor or probing, a data segment is cut so its MAC PDU fits one floor frame
and its encoded payload fits one level-1 codeword, with no outer code, and a
floor key-up's retransmission timeout is at least the floor RTO floor plus the
station-ID allowance. Two unanswered data windows return a floor-negotiated
session to the floor, also after a successful probe or when it was established
on OFDM. A lost probe returns it at once (COP-211). A fitting in-flight segment is retried as ordinary floor Data even if its first send used RS(12,6). For a larger segment, two peers that negotiated bit 7 exchange floor fragments of the original transport PDU under its original sequence. A peer without bit 7 keeps the OFDM retry. RS block ACKs stay on OFDM.

The fragment MAC payload starts with sequence (1 byte), index (1 byte), total transport length (u16 BE) and CRC-32/ISO-HDLC of the whole transport PDU (u32 BE). Requests carry up to 18 consecutive bytes. Lengths 27–4103 are valid, yielding at most 228 fragments. The receiver accepts only the expected sequence, exact per-index length and matching metadata. It replies with the next index after a valid prefix, index zero when the prefix is absent or whole-PDU validation fails, and the ordinary session ACK after full reliable-PDU delivery. A fragment of the sequence delivered last gets the ordinary ACK again, whether that sequence arrived as plain Data, a rebuilt RS(12,6) block or fragments; any delivery also discards a partial fragment prefix. A receiver keeps accepting fragments on a session that negotiated bit 7 when its speed level is pinned mid-session. The sender waits for each progress reply, retries the same index on timeout and retires the ARQ slot only on the ordinary session ACK.

Reference daemon fragment timing (informative): coppad keys a fragment only with PTT released, never chained onto a transmission already keyed, and keeps the index while it waits. Its response timer starts at that key-up and covers the floor RTO floor (both eight-second floor frames, two turnarounds and the delivery margin), the peer's station-ID allowance, any ID it prepended, and PTT pre-delay and tail for both key-ups. If the retry budget runs out during the exchange, the fade-hold level for any later OFDM retry is sized from the real plain frame and its codeword count.

It
keeps the 30 s inbound handshake timeout and does not replay a lost
CONNECT_CFM.

Reference library fragment timing (informative, COP-293): the library Link keys a fragment after its normal turnaround hold and times the reply from that key-up with the floor RTO floor, which it doubles after each unanswered fragment, to at most four times that window and at most 60 seconds. A re-key after an expired window and an accepted restart each count as one retransmission of the segment; when the last allowed one goes unanswered, the session ends with retries exhausted. While an exchange is active it sends no keepalive.

<<<<<<< HEAD
Reference library two-way timing (informative, COP-298; v1 sessions since COP-384; OFDM peer data on a floor session since COP-389): on an established session, the library Link serializes the two data directions so two stations with data queued do not keep keying over each other on the half-duplex channel. On a session that negotiated the floor (bit 6) the hold window follows the waveform that carried the peer's last data: after a floor fragment or data decoded on the floor it is the floor RTO floor (20 s at the default 500 ms turnaround); after a data frame decoded on OFDM it is `ofdm_peer_data_hold(level, codewords, ack_level, turnaround, profile)`: one OFDM response window `2 × airtime + 2 × max(turnaround, 1.5 s)` at the decoded frame's level and codeword count, plus the time this station's one-codeword ACK at `ack_level` outlasts that frame (`max(0, ack_airtime − airtime)`, COP-405), capped at the floor RTO floor (about 5.73 s for one level 2 codeword at the default turnaround). The 1.5 s is the top of the turnaround range the COP-298 sweep tested: a station cannot learn its peer's turnaround, and the window must outlast the gap between two consecutive peer data frames (this station's ACK, the peer's turnaround and its next frame). The Link answers on the waveform it received, so its `ack_level` is the decoded frame's level and the ACK term is zero. The Link sizes the OFDM window for one codeword, since it advertises no `multi_frame_ack` and so its peers send single-codeword frames. A v1 session fixes its hold window when it is established. On a v1 (OFDM-only) session it is `rto_floor(1, level, level, turnaround, profile) + max(0, 1.5 s − turnaround) + 1 s`: two single-codeword frame airtimes at the session's level and profile, plus the local turnaround, plus the larger of the local turnaround and 1.5 s (an allowance for a slower peer, whose turnaround the Link cannot learn), plus 1 s (about 5.73 s at level 1 and 4.58 s at level 4 at the default turnaround). R1: while the peer's last data frame or floor fragment was decoded less than the hold window ago, the Link keys only replies (ACK, fragment progress reply, CONNECT_CFM) and, once a local disconnect has nothing left to send, its DISCONNECT; it keeps its own data, fragments and keepalives queued (except for one R4 turn frame), cuts no new segment, and its retransmission timer neither fires nor backs off, so the pause spends none of its retransmission budget. A held retry becomes eligible from the first instant the hold has ended, and still waits for its own retransmission timeout. A hold that would outlast the session timeout (the session would time out no later than one turnaround after the hold ends, which only a `session_timeout` of at most the hold window plus one turnaround allows: 20.5 s on a floor session at the defaults) lets a queued keepalive key; own data and fragments stay held. R2: the station whose callsign sorts after its peer's (the one `answers_simultaneous_call` makes the answerer) waits an extra time past every data retransmission timeout, every fragment-exchange deadline and the matching give-up checks, on every backoff step including the 60 s cap: `8 s + 2 × turnaround + 1 s` (10 s at the default turnaround) on a floor session, and the v1 hold window on a v1 session, which fits the other station's CONNECT_CFM replay and data frame. The first transmission of a segment is not delayed, and the other station's timers are unchanged. R3, floor sessions only: no keepalive keys while a segment is in flight or data is queued, unless the session timeout is no longer than the wait for the next retry (the retransmission timeout plus any R2 yield). A v1 session keeps its keepalive schedule outside the R1 hold. R4 (both session kinds, COP-385): when the Link decodes a peer data frame on OFDM while its own data waits (it can cut a new segment, or its in-flight segment's retry, including any R2 yield, is already due), it keys one data frame, that retry or a new segment, in the slot where R1 would key its ACK, and keeps the ACK queued. It then keys nothing until it decodes any frame from the peer or `ofdm_peer_data_hold(level, 1, 1, turnaround, profile)` has passed since the turn frame keyed, at that frame's level. The turn frame is OFDM, since the Link takes no turn on the floor and declines a retry that would select it. It then keys the deferred ACK and holds under R1 again, counted from that moment, so the peer's next frame is not keyed over. It takes no turn after floor-carried peer data, while its own floor controller transmits on the floor, or during a fragment exchange. A turn frame counts as a transmission. Its retransmission timer stays paused, as under R1, until the turn's answer decodes or the reply deadline passes, so a lost answer ends nothing before that deadline. A due retry is charged only in the reply slot that keys it as the turn, so a declined turn spends no retransmission budget; if that retry's own timeout would select the floor, R4 keys the OFDM ACK instead and leaves the retry, its attempt count and its RTO untouched until R1 ends. That ACK is the ordinary R1 reply: it arms no reply deadline, and the R1 hold still counts from the peer data it answers. Once the hold ends, the retry fires in the ordinary slot, where normal floor fallback applies. A peer needs no change: it sees its data acknowledged one frame later, and its own R1 hold, started by the turn frame, pauses its retransmission timer meanwhile. R4 is the one exception to R1's hold on own data. The Link picks the floor or the v1 terms by the negotiated floor capability, not by the current waveform, so a floor-negotiated session running on OFDM keeps the floor terms, except that its R1 window after OFDM peer data is the OFDM window above. coppad applies these rules only on a floor-negotiated session, as the next paragraph describes; on a v1 session between coppad and the Link only the Link side holds and yields.
Reference daemon two-way timing (informative, COP-383, COP-389): coppad applies R1, R2 and R3 on the same terms, through the shared `floor_rto_floor`, `ofdm_peer_data_hold` and `answers_simultaneous_call`, so either pairing of coppad and the library Link serializes its two data directions the same way. Both adapters gate the rules on the negotiated floor capability, not on the current waveform, so they also apply while a floor-negotiated session runs on OFDM. The R1 window follows the waveform of the peer's last data, as for the Link: `ofdm_peer_data_hold` at the decoded frame's level and codeword count (one OFDM response window at the greater of the local turnaround and 1.5 s, capped at the floor RTO floor) after a data frame decoded on OFDM. Its `ack_level` is the level coppad keys its ACK at, the pinned level or else the engine's, recorded when the data decodes (COP-405). A level 1 coppad that decodes one level 8 codeword with 1.5 s turnarounds holds about 4.76 s, not 3.79 s, since its turnaround, its 1.365 s ACK and the peer's turnaround take 4.37 s before the peer's next frame can start. After data decoded on the floor or of unknown waveform the window is the floor RTO floor. coppad takes the codeword count as the fewest codewords whose budget holds the decoded payload, which never under-counts, since a compressed frame is sent only when it is shorter. While another OFDM frame is being received (a sync-confirmed candidate whose header decoded, with the time left before its last sample), the R1 window does not end before that frame finishes arriving, bounded by the frame's own airtime; the library Link needs no such extension, since its peers send single-codeword frames. On a floor-negotiated session still on OFDM a host's answer to short peer data therefore keys about 5.7 s after the data's decode at the defaults, not about 20 s. R1 starts on a peer `Data` or `OuterData` frame whose session, address and payload validate (a valid duplicate included) and on a validated floor fragment; an ACK, a keepalive or a header-only decode refreshes only the COP-68 evidence clock. It applies to an established session and to one draining before a local DISCONNECT, whose drain stays alive through the hold. During the hold coppad still keys ACKs, block ACKs, fragment progress replies and, once its drain is complete, its DISCONNECT. A held fragment continuation keeps its index, spends no retransmission and starts its response clock only when it keys after the hold. R2 also extends coppad's COP-68 fade-hold give-up: the yielding station ends the session `8 s + 2 × turnaround + 1 s` after the usual no-evidence bound. R3 defers a due keepalive while R1 holds, unless the session would time out no later than one turnaround after the hold ends, and while data is queued or in flight, unless the session timeout is no longer than the RTO plus any R2 yield; with both gates active both exceptions must hold. coppad's existing fragment and block ACK window exclusions stay. A deferred keepalive keys nothing but still refreshes local session activity, as a keyed one does, and on a floor-negotiated session each keyed data retransmission refreshes it too, so deferral never lets the local session time out; the COP-68 fade hold still bounds a session whose data never gets through. coppad has no R4 yet (COP-408). It keys its ACK when the data decodes, so a coppad whose peer keeps its backlog full still holds its own data until that backlog drains. A Link held by a streaming coppad takes its turns, since R4 needs nothing from the peer.
=======
Reference library two-way timing (informative, COP-298; v1 sessions since COP-384; OFDM peer data on a floor session since COP-389): on an established session, the library Link serializes the two data directions so two stations with data queued do not keep keying over each other on the half-duplex channel. On a session that negotiated the floor (bit 6) the hold window follows the waveform that carried the peer's last data: after a floor fragment or data decoded on the floor it is the floor RTO floor (20 s at the default 500 ms turnaround); after a data frame decoded on OFDM it is `ofdm_peer_data_hold(level, codewords, ack_level, turnaround, profile)`: one OFDM response window `2 × airtime + 2 × max(turnaround, 1.5 s)` at the decoded frame's level and codeword count, plus the time this station's one-codeword ACK at `ack_level` outlasts that frame (`max(0, ack_airtime − airtime)`, COP-405), capped at the floor RTO floor (about 5.73 s for one level 2 codeword at the default turnaround). The 1.5 s is the top of the turnaround range the COP-298 sweep tested: a station cannot learn its peer's turnaround, and the window must outlast the gap between two consecutive peer data frames (this station's ACK, the peer's turnaround and its next frame). The Link answers on the waveform it received, so its `ack_level` is the decoded frame's level and the ACK term is zero. The Link sizes the OFDM window for one codeword, since it advertises no `multi_frame_ack` and so its peers send single-codeword frames. A v1 session fixes its hold window when it is established. On a v1 (OFDM-only) session it is `rto_floor(1, level, level, turnaround, profile) + max(0, 1.5 s − turnaround) + 1 s`: two single-codeword frame airtimes at the session's level and profile, plus the local turnaround, plus the larger of the local turnaround and 1.5 s (an allowance for a slower peer, whose turnaround the Link cannot learn), plus 1 s (about 5.73 s at level 1 and 4.58 s at level 4 at the default turnaround). R1: while the peer's last data frame or floor fragment was decoded less than the hold window ago, the Link keys only replies (ACK, fragment progress reply, CONNECT_CFM) and, once a local disconnect has nothing left to send, its DISCONNECT; it keeps its own data, fragments and keepalives queued, cuts no new segment, and its retransmission timer neither fires nor backs off, so the pause spends none of its retransmission budget. A held retry becomes eligible from the first instant the hold has ended, and still waits for its own retransmission timeout. A hold that would outlast the session timeout (the session would time out no later than one turnaround after the hold ends, which only a `session_timeout` of at most the hold window plus one turnaround allows: 20.5 s on a floor session at the defaults) lets a queued keepalive key; own data and fragments stay held. R2: the station whose callsign sorts after its peer's (the one `answers_simultaneous_call` makes the answerer) waits an extra time past every data retransmission timeout, every fragment-exchange deadline and the matching give-up checks, on every backoff step including the 60 s cap: `8 s + 2 × turnaround + 1 s` (10 s at the default turnaround) on a floor session, and the v1 hold window on a v1 session, which fits the other station's CONNECT_CFM replay and data frame. The first transmission of a segment is not delayed, and the other station's timers are unchanged. R3, floor sessions only: no keepalive keys while a segment is in flight or data is queued, unless the session timeout is no longer than the wait for the next retry (the retransmission timeout plus any R2 yield). A v1 session keeps its keepalive schedule outside the R1 hold. The Link picks the floor or the v1 terms by the negotiated floor capability, not by the current waveform, so a floor-negotiated session running on OFDM keeps the floor terms, except that its R1 window after OFDM peer data is the OFDM window above. coppad applies these rules only on a floor-negotiated session, as the next paragraph describes; on a v1 session between coppad and the Link only the Link side holds and yields.
Reference daemon two-way timing (informative, COP-383, COP-389): coppad applies R1, R2 and R3 on the same terms, through the shared `floor_rto_floor`, `ofdm_peer_data_hold` (coppad calls it as `ofdm_peer_data_hold_acked`) and `answers_simultaneous_call`, so either pairing of coppad and the library Link serializes its two data directions the same way. Both adapters gate the rules on the negotiated floor capability, not on the current waveform, so they also apply while a floor-negotiated session runs on OFDM. The R1 window follows the waveform of the peer's last data, as for the Link: `ofdm_peer_data_hold` at the decoded frame's level and codeword count (one OFDM response window at the greater of the local turnaround and 1.5 s, capped at the floor RTO floor) after a data frame decoded on OFDM. Its `ack_level` is the level coppad keys its ACK at, the pinned level or else the engine's, recorded when the data decodes (COP-405). A level 1 coppad that decodes one level 8 codeword with 1.5 s turnarounds holds about 4.76 s, not 3.79 s, since its turnaround, its 1.365 s ACK and the peer's turnaround take 4.37 s before the peer's next frame can start. After an `OuterData` packet coppad answers with its block ACK, two ACK codewords in one key-up at the burst's estimated end, so the window is `ofdm_peer_data_hold_acked` (COP-406): the ACK term counts both copies (`max(0, 2 × ack_airtime − airtime)`), and the window adds the wait from the packet's decode to the burst's estimated end, recorded at the decode; the cap is unchanged. A level 1 coppad that decodes the last of twelve level 8 outer packets with 1.5 s turnarounds holds about 6.12 s, against the 5.73 s its turnaround, both 1.365 s ACK copies and the peer's turnaround take. After data decoded on the floor or of unknown waveform the window is the floor RTO floor. coppad takes the codeword count as the fewest codewords whose budget holds the decoded payload, which never under-counts, since a compressed frame is sent only when it is shorter. While another OFDM frame is being received (a sync-confirmed candidate whose header decoded, with the time left before its last sample), the R1 window does not end before that frame finishes arriving, bounded by the frame's own airtime; the library Link needs no such extension, since its peers send single-codeword frames. On a floor-negotiated session still on OFDM a host's answer to short peer data therefore keys about 5.7 s after the data's decode at the defaults, not about 20 s. R1 starts on a peer `Data` or `OuterData` frame whose session, address and payload validate (a valid duplicate included) and on a validated floor fragment; an ACK, a keepalive or a header-only decode refreshes only the COP-68 evidence clock. It applies to an established session and to one draining before a local DISCONNECT, whose drain stays alive through the hold. During the hold coppad still keys ACKs, block ACKs, fragment progress replies and, once its drain is complete, its DISCONNECT. A held fragment continuation keeps its index, spends no retransmission and starts its response clock only when it keys after the hold. R2 also extends coppad's COP-68 fade-hold give-up: the yielding station ends the session `8 s + 2 × turnaround + 1 s` after the usual no-evidence bound. R3 defers a due keepalive while R1 holds, unless the session would time out no later than one turnaround after the hold ends, and while data is queued or in flight, unless the session timeout is no longer than the RTO plus any R2 yield; with both gates active both exceptions must hold. coppad's existing fragment and block ACK window exclusions stay. A deferred keepalive keys nothing but still refreshes local session activity, as a keyed one does, and on a floor-negotiated session each keyed data retransmission refreshes it too, so deferral never lets the local session time out; the COP-68 fade hold still bounds a session whose data never gets through.
>>>>>>> 3c58eb50862dc1d7df0927d5eb4b881c715cfa68

Reference daemon simultaneous calls (COP-210, informative): coppad uses the
library Link's tie break and stagger, through the shared
`floor_controller::answers_simultaneous_call` and `calling_retry_stagger`.
When coppad is dialing a station and hears that station's CONNECT_REQ
addressed to the callsign it dials from, and its own callsign sorts after the
caller's, it drops its own dial and answers the request, even while it is not
listening. The other station keeps its dial and ignores the crossed request.
While its floor is enabled and its last request was not a floor frame, the
lexically higher caller waits one more retry interval plus one floor response
window before each repeat, so it hears the lower station's two OFDM requests
and first floor request. The host of the answering station sees no `PENDING`:
the session completes as its own outgoing call (`CONNECTED`), and a crossed
handshake that fails ends with `DISCONNECTED`, not `CANCELPENDING`.

Host waveform reporting (COP-210, informative): coppad reports the session
waveform pair to WebSocket hosts as `status.phy_mode` and a reliable
`phy_mode` push (`docs/HOST-API.md`). `tx` is the waveform of the last session
frame keyed. `rx` is the waveform of the last session frame a session handler
accepted: frames for other stations, stale ACKs and replayed handshakes leave
it unchanged. Each is `null`, `"floor"` or `"ofdm:<level>"`, and both clear to
`null` when the session ends. This host field is unrelated to the 4-bit PHY
header `phy_mode` field (§4); it carries nothing on air.
