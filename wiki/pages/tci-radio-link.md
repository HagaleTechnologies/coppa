---
id: tci-radio-link
title: What will bite you when coppad uses a TCI radio link?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-radio/src/tci/client.rs
  - crates/coppa-radio/src/tci_protocol.rs
  - crates/coppa-daemon/src/tci_audio.rs
  - docs/OPERATING.md
verified:
  commit: 9914d5e
  date: 2026-12-28
links:
  - audio-device-loss
  - phase4-field-readiness
---
The TCI client uses one WebSocket for audio, PTT and frequency. The operational
contract is in [OPERATING.md](../../docs/OPERATING.md#connecting-to-an-sdr-over-tci).

- The audio adapters must return `Ok(0)` while disconnected. An `Err` enters
  COP-304's fatal audio-device path and exits coppad.
- The TX queue accepts writes even when it has to drop samples. Those samples
  must be accounted through `discard_buffered`, or output progress drifts.
- `ResamplingSink::finish_input` has a five-second progress deadline. The
  TCI sink must keep accepting writes and report stalled progress honestly.
- Watch the link loss counter, not just `connected`: a quick reconnect can
  hide a loss between observations.
- If TCI may have keyed the rig, send transmit off first on reconnection.
- The PDF does not state byte order. The client assumes little-endian.
- The fake server in process tests builds headers independently of the parser.
