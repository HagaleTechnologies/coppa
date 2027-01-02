# The library Link against coppad: interop record (COP-273)

This records how CI runs the library link (`coppa_engine::link::Link`) against coppad's event
loop, what those tests leave out, and the one-sided wire change that proves they name the side
that broke. Every failure message starts with the direction whose transfer broke,
`link to coppad:` or `coppad to link:`.

## What runs where

| Test | File | CI job | What it proves |
|---|---|---|---|
| `the_library_calls_the_daemon` | `crates/coppa-daemon/tests/link_interop.rs` | ci-full `daemon-integration` (`--test '*'`) | The Link dials a listening coppad and sends 2,048 bytes; coppad's VARA data port delivers them; `Link::disconnect` ends both sides cleanly (`DISCONNECTED`, `Disconnected { Local }`). |
| `the_daemon_calls_the_library` | same | ci-full `daemon-integration` | A host tells coppad to dial a listening Link and writes 2,048 bytes; the Link returns them; coppad's `BUFFER` reaches 0; the host's `DISCONNECT` gives `Disconnected { Remote }`. |
| `optional_features_negotiate_down` | same | ci-full `daemon-integration` | coppad with the WebSocket API, `fade_protection = "request"` and automatic speed dials a Link with `robust_floor = false`. The handshake on the cable shows coppad offering floor, fragments, multi-codeword frames, the outer code and (in a `websocket` build) app messages, and both the Link's CONNECT_ACK and coppad's CONNECT_CFM carry flags `0x00`. Then 1,024 bytes go each way, one direction after the other. |
| `event_loop::tests::link_interop::link_and_coppad_exchange_bytes_both_ways` | `crates/coppa-daemon/src/event_loop/tests/link_interop.rs` | ci-full `daemon-unit`; ci.yml `test-features` and the three `platform` jobs | The Link dials coppad, 64 bytes go up and 48 bytes come down, coppad's buffered bytes reach 0, and the Link's disconnect is clean. It has no feature gate. |
| `event_loop::tests::link_interop::cop307_link_and_coppad_climb_both_ways` | same | same | COP-307: a Link with `adaptive_speed_level` on and coppad with `session.adaptive_speed_level` on, both at HF_STANDARD level 2 with matching compression and turnaround, send 2,048 seeded bytes each way, one direction at a time (exact delivery and zero pending bytes before the reverse, 300 virtual seconds per direction). Each receiver's data starts at level 2 and later arrives above 2; neither side falls back to the floor or ends the session. |
| `event_loop::tests::link_interop::cop307_link_with_legacy_coppad_stays_fixed` | same | same | COP-307: a Link with adaptation on against coppad with its `legacy_session_acks` test switch (bare session ACKs, as before COP-305) keeps every data frame at level 2 with no floor. |
| `event_loop::tests::link_interop::cop383_daemon_and_link_deliver_once_through_ofdm_loss_coppad_lower` and `_coppad_higher` | same | same | COP-383: on a floor-negotiated session each side queues 600 bytes on the tick the session comes up, and OFDM is erased in both directions from 6 s after connection while floor audio passes. Both byte streams arrive exactly once and in order, both send buffers drain, and the original sessions stay established, with no further event, for 120 s after the last ACK. coppad is the lower callsign in one case and the higher in the other. |
| `event_loop::tests::link_interop::cop385_link_takes_turns_against_a_streaming_coppad` | `crates/coppa-daemon/src/event_loop/tests/link_interop.rs` | ci-full `daemon-unit`; ci.yml `test-features` and the three `platform` jobs | COP-385 AC7: coppad's host writes 2,048 bytes at connection and every 30 s, and the Link writes 600 incompressible bytes 60 s after connection. On a floor-negotiated session and on a v1 one (the Link with `robust_floor = false`), coppad's host gets exactly the Link's 600 bytes, in order, within 120 s of the write; the Link retransmits nothing after the write, raises no `Disconnected` and ends `Connected`. |
| `event_loop::tests::link_interop::cop408_coppad_gets_its_data_through_a_streaming_link` | `crates/coppa-daemon/src/event_loop/tests/link_interop.rs` | ci-full `daemon-unit`; ci.yml `test-features` and the three `platform` jobs | COP-408 AC1: on a floor-negotiated session the Link keeps its backlog at 4,096 bytes or more, and coppad's host writes 600 bytes on the connection tick and, in a second run, 60 s after it. In both runs the Link gets exactly those 600 bytes, in order, within 90 s of the write while its own backlog is still not empty; coppad takes at least one turn; neither side disconnects. The 60 s run also checks that the Link retransmits nothing and the two stations never transmit in the same 20 ms block after the write. |
| `event_loop::tests::link_interop::cop408_lost_turn_frame_or_answer_is_retried` | same | same | COP-408 AC4: as the 60 s run above, with coppad's first turn frame muted on the cable in one run and the Link's answer to it muted in the other. The 600 bytes arrive exactly once within 120 s of the write, coppad retransmits its segment once and never twice, the Link retransmits nothing, no 20 ms block overlaps, and the Link ends `Connected`. |
| `event_loop::tests::link_interop::cop408_full_backlogs_both_ways_share_a_floor_session` | same | same | COP-408 AC5: both sides keep 4,096 bytes or more queued for 300 s on a floor-negotiated session. Each direction delivers at least 2,000 bytes, coppad takes at least 20 turns, and the Link ends `Connected`. |
| `event_loop::tests::floor_connect::cop383_two_daemons_deliver_once_through_ofdm_loss_lower_dials`, `_higher_dials` and `cop383_two_daemons_deliver_once_on_clean_cable` | `crates/coppa-daemon/src/event_loop.rs` | same | The same scenario between two coppads, with either callsign dialing, and the clean-cable control with the same two writes. |

Both sides' builders are also pinned to the SPEC §21 vectors P04 to P07:
`builders_emit_spec_21_vectors` in `crates/coppa-engine/src/link/tests.rs` for the Link, and
`session_builders_emit_spec_21_vectors` in `crates/coppa-daemon/src/event_loop.rs` for coppad.
When an interop test goes red, the side whose vector test also fails disagrees with
`docs/SPEC.md`.

## Settings both ends share

- Profile `HF_STANDARD` (level 2, compression on). `LinkConfig::new` defaults to level 1 with
  compression off, so the tests set `config.engine = EngineConfig::from_profile(&HF_STANDARD)`.
  A receiver with compression off cannot read a compressed frame (SPEC §15.5).
- Turnaround 500 ms. The tests assert that the Link's turnaround equals
  `DaemonConfig::default().radio.turnaround_ms`, so a default changed on one side fails setup
  instead of failing a transfer in a confusing way.
- One clock. coppad reads tokio's clock (`event_loop::clock_now`), and the tests pass the same
  clock to `Link::process`, so `start_paused` moves both ends' timers together.

## Rules the tests follow

- **Watch the floor.** On a clean cable neither side should fall back to the floor. The tests
  read the Link's `phy_mode()` every 20 ms tick and fail at once, naming the direction, if
  either waveform is ever `Floor`. Floor fragments carry no MAC frame type, so without this
  watch a one-sided data frame type change can still deliver through the floor.
- **Fail early on an ended session.** A `Disconnected` event during a connect or delivery wait
  fails the test at once. Without it, a Link that gave up left the test waiting 300 s of
  virtual time.
- **One direction at a time.** The clean-cable tests above (all but the COP-383 rows)
  send one direction at a time. Simultaneous writes stalled the stop-and-wait session before
  COP-383: two coppad stations whose hosts each wrote 2,048 bytes at the same moment delivered
  0 bytes either way in 600 s of virtual time (planning probe, `vara_loop`). That is the
  collision ADR-010 records, not a Link and coppad mismatch, so `docs/LIMITATIONS.md` (COP-38
  bullet) records it. It remains on an OFDM-only session.
- **The COP-383 rows test both directions at once on purpose.** They drive the cable with
  20 ms blocks and the production 500 ms and 5 s poll cadences, zero coppad PTT delays and the
  default 500 ms turnaround. The eraser replaces a block with silence when its sender's last
  keyed frame was not floor (coppad's `phy_tx`, the Link's `phy_mode().0`), and the tests check
  that it removed OFDM and passed floor audio in both directions. They expect a floor
  fallback, so they replace the floor watch with these checks.
- **Send a compressible half.** The slow tests' payloads are half xorshift noise (several
  segments) and half repeated text, so both raw and compressed frames cross the cable. In a
  planning probe, the same coppad-to-Link transfer with the Link's compression off fell back
  to the floor after 17 frames, which shows the text half travels compressed.
- **No idle stretch near coppad's 180 s idle end.** The tests never sit idle long enough for
  coppad's COP-271 idle timeout to end the session.

## What they leave out

A simulated cable only: no noise, no fading, no lost CONNECT_CFM and no restart CONNECT_REQ.
Simultaneous writes and a floor session are tested only in the COP-383 rows, on a noiseless
cable with OFDM erased, not under fading or on the air, and not on an OFDM-only session, where
the collision remains. Fairness under continuous peer load is tested only on the noiseless cable (the `cop385_*` and `cop408_*` rows), and a coppad held on a v1 session still starves. The C and Python
bindings are not run against coppad.

## COP-383 results

2026-12-31, `cargo test -p coppa-daemon --lib cop383 -- --nocapture` in the `test` profile with
default features. Times are virtual and counted from the 20 ms tick both ends report connected.

| Test | Connected | Both ACKed after connection |
|---|---|---|
| two coppads, lower callsign dials, OFDM erased | 7.86 s | 1,207.64 s |
| two coppads, higher callsign dials, OFDM erased | 7.86 s | 1,181.14 s |
| two coppads, clean cable | 7.86 s | 9.08 s |
| coppad (N0GW, lower) and a Link (N1LIB), OFDM erased | 6.5 s | 1,167.48 s |
| coppad (W1AW, higher) and a Link (N1LIB), OFDM erased | 6.5 s | 1,353.48 s |

In every erased case both hosts received 600 bytes, both took bytes off the floor after the
cutoff, and nothing was disconnected or reconnected in the 120 s that followed. A one-off run
with coppad's default 50 ms PTT pre-delay and 200 ms tail (the two zero-delay lines removed
from the test setup, then restored) passed all four erased cases too: 1,191.14 s after
connection for two coppads with either callsign dialing, and 1,171.78 s and 1,219.78 s for
coppad as the lower and the higher callsign against a Link. The ten
`cop383` tests (these five and the five direct timing tests) took 48.3 s with the default test
threads. Before the COP-383 rules, temporary planning probes of the same cable delivered too
(647.5 s for two coppads, 1,206.5 s for the mixed pair, measured from the start of each trial),
so the cable cases guard compatibility. The direct timing tests are the proof of each rule:
each fails when its rule is switched off.

## COP-389 results

2027-01-01, `cargo test -p coppa-daemon --lib cop389 -- --nocapture` in the `test` profile with
default features. Level 2 on `HF_STANDARD`, default 500 ms turnaround, zero PTT delays, the
noiseless 20 ms cable, a floor-negotiated session that stays on OFDM, 30-byte incompressible
messages, each host answering on the tick the other's message arrives. A turn is one answer,
from the message's arrival to the answer's arrival. Times are virtual.

| Test | R1 window | Answer keyed after the decode | Per turn | Request and three answers |
|---|---|---|---|---|
| two coppads, before COP-389 (research baseline, 20 s hold) | 20 s | 19.62 s | 21.50 s | about 66 s |
| two coppads, no floor negotiated (research baseline) | none | | 3.42 s | |
| two coppads (`cop389_ping_pong_answers_within_one_ofdm_response_window`) | 5.73 s | 6.10 to 6.12 s | 7.48 to 7.50 s | 24.02 s |
| coppad (N0GW or W1AW) and a Link (N1LIB) (`cop389_mixed_pair_ping_pong_turn_time`) | 5.73 s | | 6.88 to 7.62 s | 23.38 s |

The answer keys at the first 500 ms held-drain poll after the window ends, so coppad's answers
key 0.37 to 0.39 s after it. The Link's turn is the longest of the mixed three (7.62 s): it keys
on its own 20 ms tick once the window ends, and coppad then decodes a full level 2 frame. The
first request of each run takes about 1.5 to 1.9 s, as no peer data has been heard yet. Both
callsign orders of the mixed pair measured the same times.

The review-round guard `cop389_hold_covers_a_longer_peer_frame_still_arriving` runs on the same
cable: W1AW sends a one-codeword frame, gets its ACK, then drains a 4,096-byte write as
multi-codeword frames, and VK3ABC answers the short frame. Before the guard the answer keyed
15.5 s into the run, over the still-arriving long frame; with the in-progress extension of the
hold (`rx_in_progress`) the long frame was delivered at 65 s and the answer keyed at 77.5 s,
after the long frame's own R1 window (the write drains at level 2 as four 8-codeword frames and
one 4-codeword frame).

Since COP-397 the guard runs through `short_then_long::run`
(`crates/coppa-daemon/src/event_loop/tests/floor_connect/short_then_long.rs`). The helper also
checks that the short frame decodes as one codeword and the next as several, that VK3ABC's hold
is active on every tick until the long write is delivered, and that the answer then keys within
one R1 window of the last decode plus 520 ms and the PTT pre-delay. The hold is sampled before
and after each step, because the 500 ms held-drain poll runs before the decode that re-arms it.
The answer's tick may move the clock by the PTT pre-delay only, so its start time is not read a
turnaround early (see the wiki's paused-clock page). Two more runs switch both
engines to level 8 once the session confirms and use 1.5 s turnarounds at both ends, the
smallest spare inside the 1.5 s peer-turnaround allowance. Since COP-407 coppad's OFDM window also
lasts until the peer's next header could decode plus a 350 ms latency allowance
(`R1_LATENCY_ALLOWANCE`) and twice the PTT pre-delay, so both level 8 runs keep about 0.33 s past
that header decode (187.5 ms and 87.5 ms before COP-407), and two COP-407 runs give W1AW a 1.8 s
turnaround against VK3ABC's 1.5 s, the ticket's slow-peer probe.

| Run | Frames VK3ABC decoded (codewords) | Smallest hold left | Answer after the last decode (window) |
|---|---|---|---|
| level 2, 0.5 s turnarounds, no PTT delays (`cop389_hold_covers_a_longer_peer_frame_still_arriving`) | 1, 8, 8, 8, 8, 4 | 0.98 s | 13.02 s (12.66 s) |
| level 8, 1.5 s turnarounds, no PTT delays (`cop397_level_8_slow_turnarounds_hold_until_the_long_frame`) | 1, 8, 8, 8, 3 | 333.75 ms | 4.62 s (4.575 s) |
| level 8, 1.5 s turnarounds, default 50/200 ms PTT delays (`cop397_level_8_slow_turnarounds_default_ptt_hold_until_the_long_frame`) | 1, 8, 8, 8, 3 | 333.75 ms | 5.07 s (4.575 s) |
| level 8, 1.5 s local and 1.8 s peer turnarounds, no PTT delays (`cop407_level_8_slower_peer_hold_until_the_long_frame`) | 1, 8, 8, 8, 3 | 33.75 ms | 4.82 s (4.575 s) |
| level 8, 1.5 s local and 1.8 s peer turnarounds, default 50/200 ms PTT delays (`cop407_level_8_slower_peer_default_ptt_hold_until_the_long_frame`) | 1, 8, 8, 8, 3 | 33.75 ms | 4.77 s (4.575 s) |

At level 2 the smallest spare is the 1 s in-progress slack at each long frame's end. At level 8
it is the gap between the end of the one-codeword frame's window and the next frame's header
decode, about 0.2 s after that frame's audio starts; since COP-407 that gap is the 350 ms
allowance less the harness's sampling. Before COP-407 the 1.8 s peer let VK3ABC's hold lapse with
no PTT delays, and with the default delays VK3ABC keyed its answer while the long frame was still
arriving. Run them with
`cargo test -p coppa-daemon --lib short_then_long -- --nocapture`.

## COP-385 results

2027-01-02, `cargo test -p coppa-daemon --lib cop385 -- --nocapture` in the `test` profile with
default features. coppad N0GW and a Link N1LIB on `HF_STANDARD` at the default level, default
500 ms turnaround, zero PTT delays, the noiseless 20 ms cable. coppad's host writes 2,048 bytes
on the connection tick and 2,048 more every 30 s, so its backlog never drains. 60 s after the
connection the Link writes 600 incompressible bytes. Times are virtual, from the Link's write
to the last of its bytes at coppad's host.

| Session | Before COP-385 (c858833) | With R4 | Link retransmissions after the write |
|---|---|---|---|
| floor-negotiated | 0 of 600 bytes in 360 s | 57.92 s | 0 |
| v1 (Link `robust_floor = false`) | 0 of 600 bytes in 360 s | 48.62 s | 0 |

The Link is the held station here, and R4 needs nothing from the peer, so an unmodified coppad
answers each turn frame with its ACK and keeps its own stream going. coppad exposes no
retransmission counter to the rig, so its own retransmissions were not counted. The other
pairing, a Link that streams while coppad holds 600 bytes, delivered 0 of 600 bytes in 360 s
until COP-408 gave coppad the same turns; see "COP-408 results" below.

## COP-408 results

2027-01-02, COP-408, in the `test` profile with default features, on the noiseless
20 ms cable. The rig is coppad N0GW against a Link N1LIB on `HF_STANDARD` level 2 with 500 ms
turnarounds and zero PTT delays; the Link dials, and the session negotiates `robust_floor` but
not `multi_frame_ack`. The pair is two coppads, VK3ABC and W1AW, with VK3ABC dialing and both
`robust_floor` and `multi_frame_ack` negotiated. The streaming station writes 4,096 more bytes
whenever its backlog falls below 4,096; the held station's host writes 600 bytes. An overlap
block is a 20 ms tick in which both stations played audio. Times are virtual, from the held
station's write to the last of its bytes at the streamer. The "with turns" column is what the
`cop408_*` tests printed for the shipped rule; the v1 row is from the planning prototype.

| Case | Before COP-408 (`7a5f3c6`) | With turns |
|---|---|---|
| Rig, coppad writes on the connection tick | 0 of 600 bytes in 360 s | 64.12 s; 7 turns; no Link retransmission; 69 overlap blocks, all from both stations keying their first frame at connection, with or without turns |
| Rig, coppad writes 60 s after connection | 0 of 600 bytes in 360 s | 56.98 s; 7 one-codeword turns; no Link retransmission; 0 overlap blocks |
| Pair, VK3ABC streams | 0 of 600 bytes in 360 s | 16.74 s; 1 turn at W1AW; no retransmission at either station; 0 overlap blocks |
| Pair, W1AW streams | 0 of 600 bytes in 360 s | 17.08 s; 1 turn at VK3ABC; 0 overlap blocks |
| Rig, coppad's turn frame muted | not run | 66.50 s; coppad retransmitted once; 8 turns; no Link retransmission; 0 overlap blocks |
| Rig, the Link's answer to the turn frame muted | not run | 66.50 s; coppad retransmitted once; 8 turns; no Link retransmission; 0 overlap blocks |
| Rig, both backlogs full for 300 s | coppad to Link: nothing | coppad to Link 3,135 B, Link to coppad 3,325 B (10.5 and 11.1 B/s, against 25.3 B/s one way); 33 turns; no Link retransmission |
| Rig, v1 session, coppad writes 60 s after connection | 0 of 600 bytes in 300 s | unchanged: 0 of 600 bytes, 0 turns; coppad applies no R1 on v1 |

With the held station writing 4,096 incompressible bytes, its turn frames are 8 codewords long.
Without COP-408's pre-data in-progress hold, VK3ABC streaming keyed its retry over W1AW's first
long turn frame (88 overlap blocks; VK3ABC had decoded no peer data, so no R1 hold covered it).
With it there were 0 overlap blocks and all 4,096 bytes arrived in 172.48 s (172.98 s with
W1AW streaming). Two coppads with both backlogs full were not measured: the pair cable is full
duplex, so it cannot show that case. Run the tests with
`cargo test -p coppa-daemon --lib cop408 -- --nocapture`.

## How to run them

```bash
# The three slow tests, as ci-full's daemon-integration group builds them
RUSTC_BOOTSTRAP=1 cargo test --locked --profile ci -p coppa-daemon \
  --features cpal-backend,websocket,ardop,mdns,kiss-tnc --test link_interop \
  -- --test-threads 2 -Z unstable-options --report-time

# The fast-tier test, as ci-full's daemon-unit group builds it
RUSTC_BOOTSTRAP=1 cargo test --locked --profile ci -p coppa-daemon \
  --features cpal-backend,websocket,ardop,mdns,kiss-tnc --lib link_interop \
  -- -Z unstable-options --report-time
```

`RUSTC_BOOTSTRAP=1` only enables `--report-time`; drop both for a plain run.

## Measured time

2026-12-25, one 32-core Linux container, `ci` profile, features
`cpal-backend,websocket,ardop,mdns,kiss-tnc`, on `f5acf4c` plus this change:

| Test | Time |
|---|---|
| `the_daemon_calls_the_library` | 5.982 s |
| `the_library_calls_the_daemon` | 7.529 s |
| `optional_features_negotiate_down` | 7.872 s |
| `link_and_coppad_exchange_bytes_both_ways` | 1.367 s |
| Sum | 22.750 s |

The integration binary finished in 13.51 s with two test threads. With default features in the
`test` profile (what `cargo test --workspace` builds) the three slow tests took 6.595 s,
7.815 s and 8.486 s, and the fast-tier test 1.401 s.

## The one-sided wire change check

Each patch flips byte 0 of a session data frame on one side only. Byte 0 of a MAC PDU is
`(version << 4) | frame_type` (`crates/coppa-protocol/src/mac.rs`), so the flip turns a `Data`
frame into an `Ack` frame. Editing the shared `MacPdu::new_data` would change both sides and
prove nothing. **These patches are scratch evidence and are never merged.**

M1, the Link only, in `crates/coppa-engine/src/link.rs`, `session_data_frame`:

```diff
     let segment = TransportPdu::new_reliable(0, seq, 0, data.to_vec());
-    MacPdu::new_data(
+    let mut bytes = MacPdu::new_data(
         session.remote.clone(),
         session.local.clone(),
         session.ssid,
         segment.to_bytes(),
     )
-    .to_bytes()
+    .to_bytes();
+    bytes[0] ^= 0x01; // COP-273 scratch M1: Data (0) becomes Ack (1)
+    bytes
 }
```

M2, coppad only, in `crates/coppa-daemon/src/event_loop.rs`, `session_stream_frame` (the
production builder):

```diff
     let segment = TransportPdu::new_reliable(stream, seq, 0, data.to_vec());
-    MacPdu::new_data(
+    let mut bytes = MacPdu::new_data(
         link.remote.clone(),
         link.local.clone(),
         link.ssid,
         segment.to_bytes(),
     )
-    .to_bytes()
+    .to_bytes();
+    bytes[0] ^= 0x01; // COP-273 scratch M2: Data (0) becomes Ack (1)
+    bytes
 }
```

Both were run on 2026-12-25 with the two commands under "How to run them", plus each side's
vector test, then reverted. The first line of each failure message:

| Mutation | Test | Result |
|---|---|---|
| M1 | `the_library_calls_the_daemon` | FAILED: `link to coppad: the session fell back to the floor on a clean cable (link tx/rx (Some(Floor), Some(Ofdm { level: 2 })))` |
| M1 | `optional_features_negotiate_down` | FAILED: `link to coppad: the session ended early; link state IDLE, ... events [Connected { remote: "N0GW" }, Disconnected { remote: "N0GW", reason: RetriesExhausted }]` |
| M1 | `the_daemon_calls_the_library` | ok |
| M1 | `link_and_coppad_exchange_bytes_both_ways` | FAILED: `link to coppad: the session fell back to the floor on a clean cable (link tx/rx (Some(Floor), Some(Ofdm { level: 2 })))` |
| M1 | `builders_emit_spec_21_vectors` (Link) | FAILED: P04 is `115dc057...`, expected `105dc057...` |
| M2 | `the_daemon_calls_the_library` | FAILED: `coppad to link: the session fell back to the floor on a clean cable (link tx/rx (Some(Ofdm { level: 2 }), Some(Floor)))` |
| M2 | `optional_features_negotiate_down` | FAILED: `coppad to link: the link returning 1024 bytes not seen in 300s; ...` |
| M2 | `the_library_calls_the_daemon` | ok |
| M2 | `link_and_coppad_exchange_bytes_both_ways` | FAILED: `coppad to link: the session fell back to the floor on a clean cable (link tx/rx (Some(Ofdm { level: 2 }), Some(Floor)))` |
| M2 | `session_builders_emit_spec_21_vectors` (coppad) | FAILED: P04 is `115dc057...`, expected `105dc057...` |

Every failure names the mutated side, the other direction's slow test passes, and the mutated
side's vector test fails as well.
