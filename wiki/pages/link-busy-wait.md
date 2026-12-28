---
id: link-busy-wait
title: What will bite you about the library link's busy-channel wait?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-engine/src/link.rs
  - crates/coppa-ffi/src/lib.rs
  - bindings/python/coppa/__init__.py
verified:
  commit: aab2a20f9db7d977ad9b80582e9f7a6d7b3f1ec7
  date: 2026-12-27
links:
  - c-ffi-and-python-link
  - coppa-engine
---
COP-309 made the library link hold its first CONNECT request while its
channel detector hears another station. The design is
[ADR-011](../../docs/adr/011-cop139-library-link.md) decision 9; the gaps are
in [LIMITATIONS](../../docs/LIMITATIONS.md). These are the traps.

## The busy wait is a setter in C, and `channel_busy` is not the hold

ABI 1 freezes `coppa_link_config_t`'s layout
([decision 3](../../docs/DECISIONS/2026-11-03-c-abi-versioning.md)), so
COP-309 gave C the wait as `coppa_link_set_busy_wait` at ABI 1.3 instead of a
config field; Rust has the `LinkConfig::busy_wait` field and Python the
`busy_wait_ms` keyword over the setter. The setter applies to the next
successful dial only. The wait is off by default. `channel_busy` returns the
detector's current reading, but after a busy-to-clear reading the call still
holds for the turnaround plus 500 ms, so it can read clear while the call
waits. It keeps its last reading while the link transmits. Reason 6
(`ChannelBusy`) means the first request never keyed; a held retry that hits
the bound ends with `HandshakeFailed`.
