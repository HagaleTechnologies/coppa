---
id: hf-narrow-sessions
title: What will bite you when running HF_NARROW sessions?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/OPERATING.md
  - docs/LIMITATIONS.md
  - BENCHMARKS.md
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-engine/src/engine.rs
verified:
  commit: 0667b6183d28faabaf93123a5bf389e810705ebd
  date: 2026-12-28
links:
  - overview
  - low-rate-floor
---
HF_NARROW uses the frozen version 1 narrow waveform. The carrier grid spans
350–800 Hz audio, while the TX filter is 300–850 Hz. `occupied_bandwidth_hz`
is 500 for the band gate; the VARA `CONNECTED` token is 450 for the carrier
span. Both stations must choose the profile in their own configuration.

The automatic speed ladder stops at level 4. The floor, short CP and outer
fade code stay off. Host bandwidth commands do not select the waveform.
A level 1 frame takes 6.93 seconds, so retry timers and the codeword cap
must use narrow airtime. The daemon refuses a TX duration limit that cannot
fit a level 1 station ID plus PTT delays. A due ID can require its own key-up.
See `docs/OPERATING.md` ("TX level calibration (TUNE)") for the
profile-specific calibration tones and current operator guidance. See
`BENCHMARKS.md` for measured performance and its limits.
