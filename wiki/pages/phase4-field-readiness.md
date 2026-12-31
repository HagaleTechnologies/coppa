---
id: phase4-field-readiness
title: What will bite you in the daemon's real-radio TX/RX path?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-daemon/src/**
  - crates/coppa-radio/src/**
  - crates/coppa-ffi/src/lib.rs
  - docs/OPERATING.md
  - docs/SPEC.md
verified:
  commit: 49f8a42
  date: 2026-12-27
links:
  - overview
  - coppa-engine
  - coppa-protocol
  - cpal-feature-gate
  - tci-radio-link
---
Phase 4 made the daemon field-ready: real serial (DTR/RTS) and Linux GPIO PTT,
a busy-channel gate, station-ID timer and beacon mode, a two-tone TUNE command,
a WebSocket spectrum stream, live `coppa rx`, an FFI v2 binary API, and the
normative `docs/SPEC.md`. The invariants below were each established by fixing
a real bug — breaking them will reintroduce that bug.

## Invariants to preserve

- **Host data keys TX only inside an established session (COP-29).** The
  `DataReceived` arm drops data-port/WebSocket bytes when no session is
  established, unless `[host] sessionless_tx_enabled` is set. The key defaults
  to off; a `Connecting` session does not count. The sessionless raw/ARQ path
  behind that key is the daemon's only path for ARQ-tracked host data
  (RateLoop/probing feedback), so don't delete it as dead code.
- **Replies wait out the peer's PTT tail (COP-60).** `transmit_samples` holds
  any key-up until `[radio] turnaround_ms` after the last decoded frame and
  drains the input ring while it waits, since a plain sleep overflowed the
  8,192-sample ring. Don't move the wait out of the chokepoint or replace the
  drain with a sleep. The same rule now covers the PTT pre-delay and every
  transmit encode: COP-258 moved the encodes onto blocking jobs and made the
  pre-delay a draining wait for the same reason (see the COP-258 entry in
  `docs/LIMITATIONS.md`). COP-321 caps the pre-delay at the keyed
  interval's `max_tx_duration_s` deadline, like the tail; it stays a draining
  wait (rule: `docs/OPERATING.md`, "PTT safety when coppad stops"). See
  `docs/OPERATING.md` and `docs/testing/cable-loop-turnaround.md`.
- **The first transmission after startup identifies (COP-61).**
  `last_id_time` is `None` until the first ID, and `id_due` treats `None` as
  due. Seeding it with `Instant::now()` sent every transmission in the first
  `id_interval_secs` without an ID. Tests about something else call
  `mark_identified`.
- **Every transmission goes through `transmit_samples`** — it is the single
  chokepoint applying PTT lead/tail, busy-defer, and station-ID accounting.
  ARQ retransmits and session keepalives once bypassed it via a direct
  `handle_audio_out` call; harmless with stub PTT, but with real PTT they would
  silently never key the radio. Any new TX call site must route through it.
- **TX audio is paced, never dropped, and PTT follows playback (COP-22).**
  Frames are larger than every ring on the path (65,520-sample OFDM frame vs.
  the 8,192-sample audio-out and `CpalSink` rings; 94k-110k-sample AFSK frames
  vs. the TNC's 65,536), so each producer retains its unwritten suffix
  (`audio_output::PendingOutput`, `OutputWorker`, the CLI's `play_keyed`) —
  a one-shot `write` once silently dropped ~87% of every frame. PTT is
  released from `CpalSink::playback_progress` (consumed count plus CPAL's
  predicted presentation time), not from a nominal duration, and only by the
  newest transmission's generation-tagged `TxComplete`. Output failure, 5 s
  without playback progress, or `max_tx_duration_s` cancels and unkeys; no
  hardware/on-air test has validated the timing yet.
- **PTT is released on every exit path (COP-31).** Four layers: backend
  `Drop` (rigctld, serial, GPIO, CM108), an explicit release at shutdown and
  at startup, an in-loop backstop on the 500 ms tick, and an out-of-process
  `coppad --ptt-guardian` for rigctld/GPIO/CM108 that releases after a SIGKILL
  or crash. The guardian hears `K` from `EventLoop::set_ptt` and `R` from
  `EventLoop::release_ptt_backend`, the RX path shared by `set_ptt(false)` and
  the running loop's 500 ms retries of a refused release (COP-316), so `R`
  comes only after the backend accepts. Any new direct `self.ptt.set_ptt` call
  must report to it too, or the guardian will miss a key or fire a duplicate
  release. Situation table and residuals: `docs/OPERATING.md`, "PTT safety
  when coppad stops".
- **Every ARQ retransmission must call `ArqTx::mark_retransmitted`.** Before
  this was wired, `get_retransmits`'s expiry check never advanced: every
  unacked segment retransmitted every 500 ms forever, and the `max_retransmit`
  give-up cap never fired (pre-existing since Phase 3, found at Phase 4's final
  review).
- **Decoded payloads are raw bytes end-to-end.** The streaming decode path once
  forced UTF-8 on every payload, silently dropping all binary/compressed MAC
  PDUs — i.e. all real over-the-air session/ARQ traffic (the Phase 3 benches
  never caught it because they drive `ArqTx`/`ArqRx` directly, bypassing the
  audio path). See [[coppa-engine]].
- **The busy-wait loop must not run full protocol dispatch.** While deferring
  TX on a busy channel, the daemon pumps audio only into `busy_gate.observe()`
  (accumulating traffic for later dispatch); feeding full dispatch from inside
  the wait once allowed a decoded CONNECT_REQ to trigger a nested transmit,
  bypassing the single-in-flight guard.
- **One TCP read is not one over-the-air frame (COP-41).** Every
  `DataReceived` is chunked to pieces that encode at their target level
  (session/raw: current level; ARQ: the ladder-minimum budget, so segments
  survive rate drops); the ARQ window's overflow waits in a backlog counted by
  `BUFFER`. Don't re-introduce a whole-event send on any TX path.

## Configuration gotchas

- **GPIO PTT has two forms (COP-85).** `gpio:<chip>:<line>` goes through the
  GPIO character device (`gpiocdev`, chip by path, name or label; a label two
  chips share is refused). The old `gpio:<number>` is a sysfs number, not a
  BCM pin: it still opens through `/sys/class/gpio` with a deprecation warning,
  and is a startup error where the kernel has no sysfs GPIO. Once a chardev
  request is dropped the line's level is up to the driver, so the release
  before drop matters. Details: `crates/coppa-radio/src/ptt_gpio.rs` module
  docs and `docs/tutorials/raspberry-pi-install.md` step 7.
- PTT config uses extended syntax: `serial:/dev/ttyUSB0:dtr`,
  `gpio:pinctrl-bcm2711:17`, `cm108:/dev/hidraw0[:3]` (COP-52), or the flat
  `none`/`vox`/`rigctld`. Unrecognized values hard-error at startup —
  bare `"serial"` is NOT valid. `[radio] ptt_invert` flips the line levels
  for gpio and cm108. With serial PTT it is a startup error (COP-144):
  closing the port deasserts DTR/RTS, which an active-low rig reads as TX.
  `rigctld` unreachable at startup still falls back to NullPtt, but since
  COP-32 it logs at ERROR and the daemon logs `Daemon running degraded` instead
  of `Daemon ready`. With no reconnect, PTT stays lost for that run. A backend
  live at startup that later refuses key-down drops the frame, and three in a
  row fault `/health` (COP-322: `docs/OPERATING.md`, `docs/LIMITATIONS.md`).
- TCI output can accept and discard samples while the radio link is down.
  See [[tci-radio-link]] for the queue and reconnect rules.
- **The guardian must know the line polarity (COP-52).** It reopens the
  device and writes RX, so it needs `ptt_invert` too, or it "releases" an
  active-low rig to its keyed level. A CM108 latches its pin until something
  writes it again, so closing the hidraw file never unkeys the rig; only an
  RX report does. See `docs/OPERATING.md`, "The PTT guardian".
- Busy-defer is deliberately independent of callsign (channel courtesy ≠
  identification); station-ID and beacon do gate on callsign.
- Hardware audio still needs `cpal-backend` (see [[cpal-feature-gate]]), and
  the daemon's spectrum module needs `websocket`.
- **Hardware and on-air tests have a run book (COP-136).**
  `docs/testing/hardware-matrix.md` covers the IONOS matrix through a
  hardware channel simulator, a VHF-FM two-rig test and an HF NVIS test with
  Pat. No stage has run yet; read its status line before citing a result.

## CI gotcha for contributors

CI's Clippy job runs `cargo clippy --workspace --all-targets -- -D warnings`
with NO feature flags; feature-gated code referenced only from gated call
sites will fail it as dead code. Verify clippy both bare and with
`--features cpal-backend,websocket` before pushing.
