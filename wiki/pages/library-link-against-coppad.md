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
  commit: f5acf4c
  date: 2026-12-25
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
- Move data one direction at a time. Two hosts that write at the same moment
  stall the stop-and-wait session, even between two coppads.
- Match the profile on both ends. `LinkConfig::new` uses level 1 with
  compression off, and coppad's `HF_STANDARD` compresses text frames.
- `PatVara::open` sends `LISTEN OFF`. A test where the Link dials sends
  `LISTEN ON` after it.
- `app_messages` is only advertised by a `websocket` build, so assert it
  against `cfg!(feature = "websocket")`.
- Drive the Link with tokio's clock, as coppad's `clock_now()` does, so the
  paused runtime moves both ends' timers together. Keep idle stretches well
  short of coppad's 180 s idle end.
