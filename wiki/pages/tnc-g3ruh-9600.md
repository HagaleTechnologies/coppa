---
id: tnc-g3ruh-9600
title: What will bite you about the 9600 baud G3RUH TNC?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-codec/src/g3ruh.rs
  - crates/coppa-codec/src/hdlc.rs
  - crates/coppa-daemon/src/tnc.rs
  - docs/TNC.md
  - docs/testing/tnc-direwolf-g3ruh-9600.md
verified:
  commit: b5698cc73fef0c6117f1a43d9632e47fba8c5bfa
  date: 2026-12-30
links:
  - tnc-direwolf-benchmark
  - overview
---
Select `coppa tnc --baud 9600`; the default remains 1200.
The radio needs a discriminator or 9600-capable direct-FSK connection.
See [TNC.md](../../docs/TNC.md) for wiring and the
[measurement record](../../docs/testing/tnc-direwolf-g3ruh-9600.md) for the fixture,
settings, counts and reproduction steps.

The receiver merges phase-bank copies within 150 ms, so identical real repeats
inside that window can also be suppressed. Fixed phases have no clock tracking.
The pinned synthetic fixture is an offline acceptance test, not an RF benchmark.

Since COP-276 a host that never sends KISS TXDELAY gets 600 flags (500 ms) of lead-in
at 9600 baud, not the 30 ms older versions sent; TXDELAY 3 restores the old timing.
Since COP-299 the receivers' carrier detect flags a G3RUH packet 6 ms into its
lead-in (24 ms as the TNC publishes it in 1024-sample blocks), so channel access
works for short 9600 traffic. A lead-in shorter than 7 flags is not seen because
the descrambler needs 17 bits to lock. The rules are in
[TNC.md](../../docs/TNC.md#channel-access).
