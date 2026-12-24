---
id: tnc-g3ruh-9600
title: What will bite you about the 9600 baud G3RUH TNC?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-codec/src/g3ruh.rs
  - crates/coppa-daemon/src/tnc.rs
  - docs/TNC.md
  - docs/testing/tnc-direwolf-g3ruh-9600.md
verified:
  commit: 6c317cb
  date: 2026-12-24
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
Channel access waits on the spectral busy detector, which did not see G3RUH packets
of 63 ms or 113 ms at all and needs about 237 ms to flag longer ones. Most 9600 traffic
is shorter than about 250 ms, so channel access does little at 9600 until COP-299
adds a faster detector. The rules are in
[TNC.md](../../docs/TNC.md#channel-access).
