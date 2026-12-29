---
id: audio-device-loss
title: What will bite you when changing how coppad handles a lost sound card?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-audio/src/cpal_backend.rs
  - crates/coppa-daemon/src/audio_input.rs
  - crates/coppa-daemon/src/audio_output.rs
  - docs/OPERATING.md
verified:
  commit: 10ed023
  date: 2026-12-25
links:
  - cpal-feature-gate
  - paused-clock-timers
---
COP-304 makes coppad exit with status 1 when an audio stream fails after
`Daemon ready`, so its service manager restarts it. What the operator sees
is in [OPERATING.md](../../docs/OPERATING.md#when-the-sound-card-disappears).
These are the traps in the code behind it.

- One classifier, `is_terminal_stream_error`, serves both directions: only
  `Xrun` and `RealtimeDenied` are non-terminal. cpal's `ErrorKind` is
  `#[non_exhaustive]`, so a new kind is fatal until someone decides otherwise.
- `CpalSource`'s constructors install a placeholder ring whose producer is
  already dropped. `read_capture` only treats an abandoned ring as a lost
  callback while a stream is running, or every read before `start` would
  fail.
- The output worker calls `on_failure` before `sink.stop()`. A pause on a
  vanished device is not known to return, and the report must not wait on it.
- Dropping the tokio runtime waits, with no timeout, for every
  `spawn_blocking` task, and both audio workers are such tasks. That is why
  `report_audio_failure` gives up on a full channel once the shutdown flag is
  set, and why `run_daemon` arms `arm_exit_backstop` (5 s) when the loop
  returns an error.
- COP-292 rule: a capture read that blocks until audio arrives must also wake
  on the stream's failure flag and on the ring producer's abandonment, or an
  unplug leaves the input worker blocked forever.
- COP-292's capture reader waits at most 100 ms on the ring between failure
  checks. A ring write wakes a sleeping reader only once the ring holds the
  count it waits for (20 ms of audio for the capture reader), and producer
  drop always wakes it. Keep the bounded timeout while shutdown is an atomic
  flag rather than a ring event.
- The input ring's async notifier gets `notify_one` on every write. With no
  task waiting, tokio keeps it as one stored permit, so a write the event
  loop has already read can still end its next wait. `run` drops that permit
  before it checks the ring. Dropping it after the check would lose a write
  that lands between the two (COP-344).
- The end-to-end tests run the real workers with `spawn_blocking` under a
  plain `#[tokio::test]`, not `start_paused`: the workers sleep on real
  threads, so a paused clock would not move them.
- The KISS TNC shares `audio_input::pump_input` but reports a loss through its own `AudioLoss` channel, not `DaemonEvent` (COP-330). Its loop arm calls `shut_down_tnc` and returns the error. The exit bound lives in the binaries (`coppad`'s `run_tnc` arms `arm_exit_backstop`; `coppa tnc` calls `Runtime::shutdown_timeout`), never in `run_tnc_mode`: tests call `run_tnc` and expect an `Err` back, and a `process::exit` there would end the test binary.
