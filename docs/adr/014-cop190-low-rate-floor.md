# ADR-014: COP-190 low-rate floor — air-protocol version 2 framing

## Status

Accepted, COP-190, 2026-11-12.

## Context

COP-169 specified a robust low-rate floor below the OFDM ladder's lowest
level. COP-187/COP-189 built and measured a 16-FSK candidate inside
`coppa-bench` (`floor_candidate.rs`) but left it measurement-only: no
production crate could send or detect it, there was no allocated air
version, and COP-189's recheck mirrored that residual as COP-190
(`docs/LIMITATIONS.md`, COP-169 section). The measured facts carried over:
0/10 frame errors at −6 dB AWGN and headroom to −10 dB on the dev seeds;
header sync dominating near the Poor crossing, which stays an open RF
question recorded in BENCHMARKS.md's COP-169 sections.

## Decision

The floor becomes a production format at **air-protocol version 2**, the
second allocation under SPEC §0.3.3 (value 0 reserved, value 1 the OFDM
contract). It is a separate air format: no version-1 constant, vector,
serializer or C-ABI field changes.

The modulation lives in `coppa-codec` (`floor.rs`), the framing and
receiver in `coppa-protocol` (`modem/floor.rs`). The frozen parameters:

- 48 kHz sample rate; 50 baud (960-sample symbols); 16 orthogonal tones
  spaced 50 Hz from 600 Hz to 1350 Hz, inside the 300–2700 Hz SSB passband.
- 16-symbol sync alphabet `[0, 9, 4, 15, 2, 13, 6, 11, 1, 14, 7, 10, 3,
  12, 5, 8]`.
- Header: 4 bytes — version nibble pair `2`, length, CRC-16/IBM-SDLC over
  the first two bytes — repeated 4 times independently; decoded jointly
  over the legal length/CRC combinations with positive-evidence and
  runner-up requirements (COP-189's repair).
- Payload: NR BG2 LDPC (ADR-005), information length K = 352 bits,
  rate-matched to E = 1408 bits, one 4-bit tone per symbol with a fixed
  `(symbol*4+bit)*31 mod E` bijection; the information word carries the
  payload, zero padding to 40 bytes and a CRC-32/ISO-HDLC check. The
  non-punctured information tail is known zero (no scrambler).
- Capacity: `MAX_PAYLOAD = 40` bytes — the CONNECT Req/Ack/Cfm MAC PDUs
  fit one frame. Airtime is exactly 8.0 s (384 000 samples): sync + 32
  header symbols + 352 payload symbols.
- Retry budget: at most 7 floor frames inside a 60 s connect window.
- Receiver: sliding matched-filter bank over 43 bins (450–1500 Hz, 25 Hz
  steps) at all eight symbol phases; sync search over 13 CFO hypotheses
  (±150 Hz in 25 Hz steps, zero first), at most 16 separated sync
  candidates per hypothesis; delivery only after LDPC convergence, CRC-32
  match and zero-padding check. `FloorStream` decodes one window per
  second and retains at most `CAPTURE_LIMIT` = frame + 2 s of audio.
- CPU/memory bounds: the oscillator bank is ~43 × 1920 complex templates
  plus 16 real render waveforms (~0.72 MB), built once; a decode attempt
  is one matched-filter pass over the retained window plus 13 hypothesis
  views of it.
- COP-286 amendment (2026-12-23): the bank is now block-partial. Each
  120-sample block is correlated once against all 43 bins from one
  phase-major 1920 × 43 table (same ~0.66 MB), and an energy row is the sum
  of eight consecutive block results, squared. `FloorStream` keeps the block
  results (~1.4 MB) and rows (~0.7 MB) of its retained window across calls,
  adding one block and one row per 120 samples and dropping whole seconds on
  a drain, so a decode attempt computes the bank for only the newest second.
  Hypotheses read their 16 tones from the 43 bins in place (no view copies),
  and each row's 16-tone sum is computed once per hypothesis. Rows differ
  from the old in/out recurrence only by f32 rounding; the locked COP-191
  sweeps reproduce byte for byte. Idle cost on the x86-64 container class
  fell from 73.5 to 2.0 ms of CPU per audio second, and steady-state idle
  allocation from 47.3 MB to 0 per 10 s (`docs/LIMITATIONS.md`, COP-286).

## Consequences

- `coppa-codec::floor` and `coppa_protocol::modem::floor` are the
  production floor surface (`FloorFrame`, `FloorStream`, `FloorError`,
  `FLOOR_AIR_PROTOCOL_VERSION = 2`). The workspace takes a minor bump for
  the public addition.
- The experimental `coppa-bench` copy retains its historical measurements.
  Production development sweeps cover batch and streaming reception, but
  do not pass sync share. COP-191 records final-seed sweeps, which also
  fail sync share (see `docs/LIMITATIONS.md` and BENCHMARKS, COP-190
  and COP-191 sections).
- The engine `CoppaCore` constructs separate batch and streaming floor
  receivers alongside OFDM. The library Link negotiates capability bit 6,
  starts on OFDM and falls back after two unanswered windows. Five newly
  acknowledged floor exchanges allow one sequence-bound OFDM level-1 probe.
  A failed probe retries the bounded segment on the floor.
- COP-202 amendment: coppad reuses the same `FloorController` and the shared
  policy helpers in `coppa_protocol::floor_controller` for its handshake; it
  does not embed Link or keep a second controller. The floor is enabled while
  the speed level is automatic. An unset VARA `RETRIES` means three repeats in
  Auto. Floor request windows add one level-1 station-ID frame. The daemon
  keeps its 30 s inbound handshake timeout and replays no lost CONNECT_CFM.
  COP-202 shipped without a discovery stagger; that claim is superseded by the
  COP-210 amendment below. Both adapters meet the −6 dB connect bar in the
  recorded direction (`results/cop-190/connect/`). A floor-negotiated daemon
  session carries data on the floor: segments are floor-sized only while the
  controller is on the floor or probing, so good-channel frames keep their
  multi-codeword size, and (COP-211) two unanswered data windows return a
  floor-negotiated session to the floor mid-session, as in Link. COP-222 lets
  a fitting RS segment use ordinary floor Data and lets two bit-7 peers
  exchange an oversized original transport PDU as floor fragments. A peer
  without bit 7 keeps the oversized OFDM fade hold; see `docs/LIMITATIONS.md`.
- COP-210 amendment: coppad reports the active waveform to hosts. The
  WebSocket `status` reply gains an optional `phy_mode` object (`tx`, `rx`,
  each `null`, `"floor"` or `"ofdm:<level>"`), a reliable `phy_mode` push
  reports each change within one 500 ms tick, and at once when the session
  ends, and the dashboard's Speed level card shows `floor`.
  RX counts only frames a session handler accepted, as `Link::phy_mode()`
  does, and both values clear when the session ends. Host API stays version
  1; the `coppa-host` type additions take the workspace to 0.17.0. The
  simultaneous-call tie break and retry stagger move into
  `coppa_protocol::floor_controller` (`answers_simultaneous_call`,
  `calling_retry_stagger`) and both adapters call them: a daemon that hears
  the station it is dialing call it back answers when its callsign sorts
  higher, even with `LISTEN OFF`, and its host sees the call complete as its
  own `CONNECTED`.
- COP-293 amendment (2026-12-24): the library Link now follows coppad's cut
  rule and fragment path. A floor-negotiated Link cuts floor-sized segments
  only while the controller is on the floor or probing, so good-channel
  frames keep their speed level's size. It advertises bit 7 whenever it
  advertises bit 6, and an OFDM-sized segment in flight at fallback travels
  as floor fragments under its original sequence. Against a peer without
  bit 7 it keeps the old whole-session floor-sized cut. The fragment codec
  moved from coppad to `coppa_protocol::floor_fragments`
  (`crates/coppa-protocol/src/floor_fragments.rs`), shared by both adapters.
- Version 2 spends one of the fourteen remaining version values; the next
  incompatible format allocates 3.
