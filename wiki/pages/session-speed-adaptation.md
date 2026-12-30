---
id: session-speed-adaptation
title: What will bite you about connected-session speed adaptation?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/SPEC.md
  - docs/OPERATING.md
  - docs/LIMITATIONS.md
  - docs/adr/010-cop38-session-arq.md
  - crates/coppa-ml/src/session_rate.rs
  - crates/coppa-daemon/src/event_loop.rs
verified:
  commit: 20dac8f6cb833c354a79039cd7929ce5a9809d8d
  date: 2026-12-29
links:
  - low-rate-floor
  - session-fade-protection
  - hf-narrow-sessions
---
COP-305 lets a coppad session follow the receiver's recommended level,
behind `[session] adaptive_speed_level` (off by default). Operator behaviour
is in [Session speed level](../../docs/OPERATING.md#session-speed-level),
the wire rule in SPEC §18.3, the choices in ADR-010's COP-305 update, and
the open gaps in
[LIMITATIONS](../../docs/LIMITATIONS.md#cop-305-connected-session-speed-level).

Precedence, highest first: pin, low-rate floor, fade hold (COP-68), session
controller, engine level. A pin turns off the floor and the controller, yet
fade-hold retransmissions still use fade hold's level. While the floor or
fade hold owns the level, the controller gets no timeouts and its level is
not applied; keep both guards when changing `check_session_retransmits`.

The controller changes the engine level only between segments. Fade hold's
entry level and the narrow retry path read the engine level while a segment
is in flight, so a mid-segment change feeds them the wrong input. A
retransmission steps down only through `SessionRateControl::retry_level`:
at or above the controller's level, below the first-send level, and with a
budget that holds the segment at its first codeword count. The count never
grows on a retry (COP-69), so a segment cut at level 7 can drop only to 4.

There is no capability bit. The byte is the optional `Ack` payload §18.3
already allowed, the flags byte is full, and every reader keeps trailing
transport bytes as payload (§18.4). Each ACK shows whether a suggestion
came, so the controller engages on the first one and a bare-ACK peer (the
library `Link`, older coppad) changes nothing, timeouts included. The
receiver sends the byte whatever its own key or pin says; do not gate it.
ACKs to floor frames and fragments stay bare.

A test that builds a session ACK itself passes `None` to
`session_ack_frame` for the 7-byte P05 shape. One that reads a real
receiver's ACK to an OFDM frame sees 8 payload bytes, and the channel
monitor reports `payload_bytes` 8. Peers that emulate an older coppad use
the `legacy_session_acks` test seam.
