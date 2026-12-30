---
id: tnc-key-down-cap
title: What will bite you about the packet TNC's key-down cap?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-daemon/src/tnc.rs
  - crates/coppa-daemon/src/audio_output.rs
  - docs/TNC.md
  - docs/LIMITATIONS.md
verified:
  commit: 7458b8e
  date: 2026-12-30
links:
  - overview
---
COP-317 adds the 30 s TNC key-down cap (`MAX_KEY_DOWN`) and rejects host frames
over 1024 bytes without FCS (`MAX_HOST_FRAME_LEN`). COP-331 rejects digipeater
repeats over 1024 bytes without FCS using the same limit. Both length checks
live in `crates/coppa-daemon/src/tnc.rs`.
Five things about how those caps are wired:

- `PlayoutWatch::poll` checks `played >= target` **before** its watchdog, so a
  frame whose last sample lands exactly at the 30 s mark reports `Played` and
  is never cut. The tail entered on completion is clipped to the key-down
  deadline both arms carry (`TncPhase::Playing`/`Nominal` hold it), so PTT
  releases at the mark, not 50 ms later. Only a frame still short of its
  target at 30 s takes `Failed(Watchdog)`. A test that asserts a cut needs a
  frame longer than 30 s of playout, not merely 30 s long.
- The no-output-device path never touches `PlayoutWatch`: `TncPhase::Nominal`
  carries its own `until` and `cut` (nominal duration capped at
  `MAX_KEY_DOWN`). A cap changed in one arm does not cap the other; both arms
  log the same `TNC key-down reached the 30 s limit` ERROR line.
- The 1024-byte check lives in two places: `HostTx::accept` for host frames
  and `Digipeater::on_air_frame` for repeats (COP-331), both before encoding.
  `TxMode::encode` has no check, so a new path into `TncTx::submit` needs its
  own.
- `MAX_KISS_FRAME_LEN` (64 KiB, closes the connection) in
  `coppa-host/src/kiss.rs` is a different limit shared with the OFDM datagram
  port, which has its own per-level size limit. Do not lower it to 1024 to
  "fix" the key-down problem.
- Every release path (tail end, cancel, 30 s cut, zero-tail completion) goes
  through `TncTx::release_ptt`. A refused release sets `release_pending`,
  which `is_busy` reports, so the 5 ms tick keeps running and nothing keys
  until a retry is accepted (COP-319). The 30 s ERROR no longer says "PTT
  released"; the release ERROR follows it when rigctld refuses. See
  `docs/TNC.md` ("PTT failures") and the COP-319 bullet in
  `docs/LIMITATIONS.md`.
