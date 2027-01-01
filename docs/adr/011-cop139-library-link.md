# ADR-011: A sans-IO library link in coppa-engine, exposed to C and Python

## Status

Accepted, COP-139, 2026-11-03.

## Context

Before COP-139 the C library exposed frame encode and decode only. The code
that turns `Session`, `ArqTx` and `ArqRx` into a connected link (the CONNECT
handshake, stop-and-wait ARQ, retransmission, keepalive and disconnect) was
private to coppad, in `crates/coppa-daemon/src/event_loop.rs` (`SessionLink`,
`session_data_frame`, `session_ack_frame` and the handshake, data and ACK
handlers). A C or Python program could send frames but could not hold a
reliable link without running coppad. H-124 and H-125 (COP-89) ask for that,
and COP-139's first scenario is two Python processes holding a link.

The building blocks are public, synchronous and clock-free in `coppa-protocol`
(COP-90 made `Session` take `now: Instant`). A spike over public APIs alone
delivered 100 bytes with the first data frame dropped, and 1,000 bytes in 30
frames, over a 960-sample-per-20-ms lockstep cable.

## Decision

1. **`coppa_engine::link::Link` lives in `coppa-engine` and reads no clock
   (D5).** It needs `CoppaCore`, and `coppa-engine` must compile for
   `wasm32-unknown-unknown`. Every method that needs the time takes
   `now: Instant`. `crates/coppa-engine/clippy.toml` bans `Instant::now` and
   `Instant::elapsed`, as `crates/coppa-protocol/clippy.toml` does.
2. **The C API maps `now_ms` onto an `Instant` captured at `coppa_link_new`
   (D6).** C has no `Instant`; `base + Duration::from_millis(now_ms)` serves
   real time and virtual (test) time with the same calls. A decreasing
   `now_ms` is rejected with `COPPA_ERR_INVALID_PARAM`.
3. **`Link::process(now, rx, tx) -> usize` is shaped like an audio callback
   (D7).** It ignores `rx` while it has samples to transmit, as a half-duplex
   radio does, writes its signal as a prefix of `tx`, zero-fills the rest and
   returns the signal length, which the caller uses as its PTT signal. At most
   one frame is keyed per call.
4. **The wire frames copy coppad's exactly (D8).** Data is
   `MacPdu::new_data(remote, local, ssid, TransportPdu::new_reliable(0, seq, 0, chunk))`,
   ACK is `MacPdu::new(Ack, remote, local, ssid, TransportPdu::new_ack(0, ack_num, bitmap))`,
   the REQ ssid is 0 and the responder echoes it, a duplicate reliable frame
   is re-ACKed, and `Beacon`, `Relay` and frames for other stations are
   ignored. A library station and coppad use the same frames (ADR-010).
5. **The link adds sender-side handshake recovery that coppad lacks but
   answers correctly (D9).** CONNECT_REQ is re-sent every `initial_rto` up to
   `connect_retries` times (default `MAX_CONNECT_RETRIES` = 3), then the link
   ends with `HandshakeFailed`. Until the first ACK the initiator sends its
   cached CONNECT_CFM before each data retransmission. coppad as responder
   re-ACKs a repeat REQ while `Accepting` and ignores a repeat CFM.

   **COP-272 update (2026-12-25):** the initiator also replays its cached
   CONNECT_CFM on a timer. While it has heard nothing from the answerer since
   the CONNECT_ACK, has nothing in flight and has nothing queued, it re-sends
   the CFM at its CONNECT_REQ retry interval, up to
   `session::MAX_CFM_RETRIES` (3) copies. A data, ACK, keepalive or floor
   fragment frame from the answerer stops it. A lost CFM with nothing to send
   therefore no longer leaves the answerer to time out its handshake after
   30 s. `Session::maybe_retry_cfm` was not used: it waits 2 x RTO, which is
   40 s on a floor-negotiated session (RTO floor 20 s), after the listener's
   30 s handshake timeout. An answerer that re-sends its ACK while
   `Accepting` was rejected too: it only helps two `Link`s. The initiator's
   replay also helps a `Link` calling coppad, and coppad ignores a repeat CFM
   once it is established.
6. **Retry exhaustion ends the link (D10)** with `RetriesExhausted` and one
   best-effort DISCONNECT frame, as coppad's `fail_session_link` does. There is
   no fade hold.
7. **Defaults match coppad (D11)**: turnaround 500 ms, `max_retransmit` 5,
   `initial_rto` 5 s, `connect_retries` 3, keepalive 30 s and session timeout
   120 s, all in `LinkConfig`. The C config exposes `turnaround_ms`.

   **COP-272 update (2026-12-25):** no default changed and `LinkConfig`
   gained no field. Its fields are public and it is not `#[non_exhaustive]`,
   so a new field is a semver break and the C config could not carry it
   without an ABI addition. `session_timeout` keeps its role: the link's own
   keepalives refresh it, so it ends an established link only when they are
   slower than it, and it caps a floor session's keepalive interval at a
   third of its value. The idle rule uses fixed bounds instead: 180 s with no
   frame from the peer, and 375 s after the peer's last data frame. They
   mirror coppad's `SESSION_FALLBACK_NO_EVIDENCE` and
   `SESSION_PEER_HOLD_BOUND` (ADR-015). Raising `session_timeout` to 180 s
   was rejected, because it would move a floor session's keepalive from 40 s
   to 60 s. A bound of `max(180 s, 3 x keepalive_interval)` was rejected as a
   rule coppad does not have; the `keepalive_interval` doc says to keep it at
   60 s or less instead.
8. **Python uses `ctypes` and the standard library only**, through the C API,
   with an ABI check at load (`docs/DECISIONS/2026-11-03-c-abi-versioning.md`).
9. **An opt-in busy-channel wait for the call (COP-309, 2026-12-27).** The
   link feeds the receive audio `process` already gets to one
   `coppa_ml::BusyGate`, built at the engine sample rate, before decoding; the
   gate survives across sessions. `Link::channel_busy()` (C
   `coppa_link_channel_busy`, Python `Link.channel_busy`) returns its current
   reading whether or not a wait is set. It starts clear, needs about 250 ms
   of disagreeing audio to change, and keeps its last reading while the link
   transmits or gets no receive samples.

   `LinkConfig::busy_wait` (C `coppa_link_set_busy_wait`, Python
   `busy_wait_ms`) is `Duration::ZERO` by default: the wait is off, and a
   CONNECT_REQ keys at the first tick the turnaround allows, as before. A
   positive bound, snapshotted at a successful `connect` and counted from the
   dial time, holds the opening CONNECT_REQ and its retries while the gate
   reads busy, and after a busy-to-clear reading until it has read clear for
   the turnaround plus 500 ms; a fresh busy reading restarts that hold. Before
   any busy reading a clear channel adds no delay. `channel_busy` can
   therefore be clear while the hold still delays the call. If the bound
   expires while the first request is still held, the call ends with one
   `Disconnected { ChannelBusy }` and no TX; if a retry is held at the bound
   after a request keyed, the reason is `HandshakeFailed`. While the first
   request is held its handshake timeout is deferred, so it gets the usual
   handshake time from key-up (the rule COP-248 set for coppad). Replies
   (CONNECT_ACK, CFM, ACKs) never wait; nor do retransmits and keepalives
   inside an established session. `Link::set_busy_wait` changes the bound for
   the next successful `connect` only.

   The wait is opt-in so existing embedders key exactly as before and an ABI
   1.2 Python binding never sees a reason it cannot decode. ABI 1 freezes
   `coppa_link_config_t` (decision 3 of
   `docs/DECISIONS/2026-11-03-c-abi-versioning.md`), so C gets a setter at ABI
   1.3 rather than a new config field; the Rust field is a source break for
   struct literals, released as 0.21.0. The detector's limits (quiet
   SSB-shaped audio can latch it busy; a steady broadband signal can read
   clear while on the air) are in `docs/OPERATING.md` ("BUSY lines on the
   command port"); tuning them is COP-135.
10. **Opt-in session speed adaptation (COP-307, 2027-01-01).**
    `LinkConfig::adaptive_speed_level` (default `false`, as coppad's
    `session.adaptive_speed_level`) gives each session a
    `coppa_ml::SessionRateControl`, the controller coppad's session uses,
    with a one-step raise per recommendation. It engages on the first
    in-window ACK from the peer that newly acknowledges the in-flight
    segment and carries the SPEC §18.3 byte, steps down once per unanswered
    ordinary OFDM window after that, and yields to the floor and its probe.
    The ladder is the configured level's OFDM profile, because the Link never
    rebuilds its profile mid-session. The link picks the level before it cuts
    a segment, cuts and keys at that level, and steps a retry down only where
    the same bytes still fit one codeword. Item 4's ACK now carries the
    answered OFDM frame's recommendation (`new_ack_with_rate`), adapting or
    not, and stays bare for floor frames and fragments, as coppad's does, so
    a Link and coppad adapt against each other. `Link::tx_speed_level` reads
    the last OFDM data level. C gets it at ABI 1.4 through a new record,
    `coppa_link_config_v2_t`, which embeds `coppa_link_config_t` as `base`
    and appends the flag, and a new constructor, `coppa_link_new_v2`, plus
    `coppa_link_tx_speed_level`. Appending to `coppa_link_config_t` would
    change a frozen layout (ABI 2.0), and reusing `coppa_link_new` would let
    an old caller that over-reports `struct_size` opt in by accident. The
    Rust field is a source break for struct literals, released as 0.24.0.

## Rejected alternatives

- **Moving `tx_chunker` into `coppa-engine` now.** Open PR #204 (COP-110)
  edits `tx_chunker.rs`. `Link` carries a private copy of `next_chunk_len`'s
  single-codeword algorithm instead; unify after #204 lands.
- **Making coppad run its session on `Link` now.** That touches a
  22,000-line event loop with fade hold, PTT and host notices, and neither
  COP-139 scenario needs it.
- **A per-handle error string.** Handle-less failures (`NULL` from
  `coppa_link_new` or `coppa_engine_new_with`, a `NULL` handle) need a slot
  that is not on a handle, so the error is thread-local (`coppa_last_error`).

## Consequences

- C and Python programs can hold a connected, reliable link without coppad.
- The link is a subset of coppad's session: no fade hold (COP-68), one
  codeword per frame (COP-69), no busy-channel wait, PTT, beacon or CW ID.
  `docs/LIMITATIONS.md` lists these, and that it has not run against a live
  coppad.
- **COP-309 update (2026-12-27):** the link has an opt-in busy-channel wait
  for its CONNECT request (decision 9). It still has no fade hold, PTT,
  beacon or CW ID, and nothing inside an established session waits for a
  clear channel.
- **COP-273 update (2026-12-25):** the link now runs against coppad's event
  loop in CI (`crates/coppa-daemon/tests/link_interop.rs`,
  `event_loop::tests::link_interop`), and its frame builders are pinned to
  the SPEC §21 vectors. `docs/testing/link-interop.md` lists what those tests
  leave out.
- Both ends must use the same profile, because a receiver with compression
  off cannot parse a compressed frame.
- Link tests are slower under `cargo test` than in release (before COP-272,
  the 39 link unit tests took 3.97 s in release and 26.49 s under
  `cargo test`), so they keep payloads at 24 to 100 bytes and shorten timers
  through `LinkConfig`. Two of them (handshake failure and retry exhaustion)
  use `initial_rto = 4 s`, because B's ACK lands about 3.3 s after the REQ
  starts and a 3 s REQ retry would key over it. In the lost-data test the
  initiator sends 5 frames, not 4: no ACK has arrived yet, so the cached CFM
  goes out before the data retransmission.
- **COP-272 update (2026-12-25):** the link follows ADR-015 decisions 1 to 6.
  A listening link answers its connected peer's CONNECT_REQ 30 s or more after
  establishment and ends the old session with `Disconnected { Remote }`, each
  end keys its own keepalives, and an idle link ends with
  `Disconnected { Timeout }` after 180 s with no frame from the peer (375 s
  after the peer's last data). The timed CFM replay has a cost on a clean
  connection: when neither side sends in the first 15 s, the caller keys up
  to three extra CFM frames of 1.365 s each at level 1, once per connection.
  When the listener sends first, it keys none. The restart guard and the idle
  bounds are constants, not `LinkConfig` fields, so their tests run the real
  30 s and 180 s in virtual time. Timed on a prototype, the new link tests
  add about 35 s of CPU under `cargo test`, the longest about 9 s.
- **COP-298 update (2026-12-31):** on a floor-negotiated session the link
  serializes the two data directions (SPEC §23, "Reference library two-way
  timing"). While the peer's data or fragment arrived less than 20 s ago it
  keys only replies and pauses its retransmission timer (R1); the station
  whose callsign sorts after its peer's waits `8 s + 2 × turnaround + 1 s`
  past every retransmission timeout, fragment deadline and give-up (R2); and
  no keepalive keys while data is in flight (R3). Before this, two floor links
  with data queued both ways collided every round on identical,
  jitter-free retry ladders and one ended with `RetriesExhausted` at about
  260 s. A startup hold (wait one RTO after establishment) was measured and
  rejected: it added 18.7 s to every clean one-way send and did not break the
  opening tie. v1 sessions and coppad are unchanged; the v1 pair's two-way
  failure and the coppad side are follow-up work.
- **COP-384 update (2026-12-31):** this supersedes the COP-298 note's
  "v1 sessions are unchanged" for the library link. A v1 (OFDM-only)
  session now applies R1 and R2 as well (SPEC §23, "Reference library
  two-way timing"), sized from its own frames rather than the 8 s floor
  frame: the hold window and the yield are both
  `arq::rto_floor(1, level, level, turnaround, profile)
  + max(0, 1.5 s − turnaround) + 1 s`: two single-codeword frame airtimes,
  the local turnaround, the larger of that turnaround and 1.5 s, and 1 s
  (about 5.73 s at level 1 and 4.58 s at level 4 at the default
  turnaround). That covers the peer's data and ACK cycle for the hold, and
  the other station's CONNECT_CFM replay plus data frame for the yield. The
  1.5 s allowance is for a slower peer, whose turnaround the link cannot
  learn: sized from the local turnaround alone, a 1.5 s caller against a
  250 ms called station lost a level 1 session at 248.84 s
  (`cop384_v1_two_way_asymmetric_turnarounds`). The window is
  fixed when the session starts, and the floor or v1 terms follow the
  negotiated capability, not the current waveform. R3 stays floor-only, so a
  v1 session keeps its keepalive schedule outside the hold. Before this,
  two v1 links with 30 bytes queued each way collided on their opening data
  frames and on every rung of their identical retry ladders, and both ended
  with `RetriesExhausted` about 137 s after connection. Now both directions
  arrive exactly once at levels 1 and 4 in both callsign orders
  (`cop384_v1_two_way_30_bytes`, `cop384_v1_two_way_multichunk`), and a
  clean one-way send keeps its timing (`cop384_v1_clean_one_way_timing`).
  A fixed 3 s hold was too short for some level 1 multichunk runs, and a
  yield without the hold failed a staggered level 1 run, so both rules are
  kept. coppad's v1 path is unchanged.
