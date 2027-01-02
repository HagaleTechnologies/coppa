---
id: library-link-against-coppad
title: What will bite you when testing the library Link against coppad?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-daemon/tests/link_interop.rs
  - crates/coppa-daemon/src/event_loop/tests/link_interop.rs
  - docs/testing/link-interop.md
verified:
  commit: c574510
  date: 2027-01-02
links:
  - paused-clock-timers
  - low-rate-floor
  - c-ffi-and-python-link
  - full-ci-tests
---
COP-273 runs `coppa_engine::link::Link` against coppad's event loop on a
simulated cable. The setup, commands, timings and the one-sided mutation
check are in [the interop record](../../docs/testing/link-interop.md). These
are the traps.

- Watch the floor. Floor fragments carry no MAC frame type, so a session
  that falls back can still deliver after a bad data frame type. On a clean
  cable a fallback is itself the failure.
- Move data one direction at a time in the clean OFDM tests. Their floor
  watch fails any fallback, and two hosts that write at the same moment can
  still stall an OFDM-only (v1) session, even between two coppads.
- Test both directions at once on a floor session instead. Since COP-383
  coppad applies the Link's COP-298 two-way timing (SPEC §23), and the
  `cop383_*` cable tests queue 600 bytes each way and erase OFDM 6 s after
  connecting, for two coppads and for coppad with a Link, in both callsign
  orders. Those runs take hundreds of virtual seconds because one direction
  waits out the other's 20 s data hold after floor data. The interop record
  lists them.
- Expect the R1 hold to follow the waveform. Since COP-389 both adapters
  hold for one OFDM response window after peer data decoded on OFDM
  (`ofdm_peer_data_hold`, about 5.73 s at level 2) and 20 s only after
  floor data, so a request and its answer on a floor session still on OFDM
  take about 7.5 s a turn (SPEC §23; the interop record's COP-389 table).
  Since COP-405 coppad also adds the time its ACK outlasts the peer's frame
  when it answers at a slower level; the Link answers at the level it
  heard, so its window is unchanged. coppad also keeps the hold open while
  another OFDM frame is still arriving (`rx_in_progress`), which the Link
  does not need. The spare before that frame's header decodes is thinnest
  at level 8 with 1.5 s turnarounds, as the LIMITATIONS COP-38 bullet and
  the interop record give (COP-397). Since COP-407 coppad's OFDM window
  also keeps a 350 ms latency allowance past the peer's next header
  decode (SPEC §23 gives the floor); the Link's window does not, so a
  coppad/Link pair at level 5 to 8 with 1.5 s turnarounds holds longer on
  the coppad side.
- Expect a held Link to take turns (COP-385). When OFDM peer data arrives
  while its own data waits, the Link keys one data frame in its ACK slot,
  so a test that streams from one side sees the other side's data
  interleave one frame at a time. If its due retry would switch to the
  floor, it sends the OFDM ACK and waits until R1 ends to retry (COP-409).
  Since COP-408 coppad takes turns too on a floor-negotiated session, so
  a test streaming from either side sees the other side's data interleave
  one frame at a time. coppad's R1 hold also covers an OFDM frame still
  arriving before any peer data decoded. On a v1 session coppad has no R1
  hold and takes no turn, so a coppad held there still starves.
  See [SPEC §23](../../docs/SPEC.md#23-application-messages-on-a-session) R4 and the
  [library-link limitation](../../docs/LIMITATIONS.md).
- Pin `ofdm_band = OfdmBand::Hf` when a test mixes a level 5 to 9 Link with
  a level 1 to 4 one. Under the default `LevelDerived` band the faster Link
  runs `vhf_wide`, the two cannot decode each other, and the pair connects
  on the floor (COP-405 measured 37.5 to 85.5 s).
- Match the profile on both ends. `LinkConfig::new` uses level 1 with
  compression off, and coppad's `HF_STANDARD` compresses text frames.
- `PatVara::open` sends `LISTEN OFF`. A test where the Link dials sends
  `LISTEN ON` after it.
- `app_messages` is only advertised by a `websocket` build, so assert it
  against `cfg!(feature = "websocket")`.
- Drive the Link with tokio's clock, as coppad's `clock_now()` does, so the
  paused runtime moves both ends' timers together. Keep idle stretches well
  short of coppad's 180 s idle end.
