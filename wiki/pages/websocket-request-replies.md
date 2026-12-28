---
id: websocket-request-replies
title: What will bite you adding a WebSocket request the daemon can refuse?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/HOST-API.md
  - crates/coppa-host/src/websocket.rs
  - crates/coppa-daemon/src/event_loop.rs
verified:
  commit: f3db7cb
  date: 2026-12-24
links:
  - session-chat-streams
  - overview
---
The WebSocket task sends a request's `ack` before the daemon sees the event.
Each request `id` gets exactly one reply, so a refusal that carries the `id`
must come from the task itself, read off the daemon's status snapshot
(`WsStatus::check_tune`, `check_chat`, `check_connect`). By the time the
event loop runs its own check, the `ack` has already gone out.

The daemon still re-checks, because the snapshot can be stale. It can reach
one WebSocket client only through `WsPush::push_to`, and only without the
`id`: `HostEvent` carries no request id. COP-270's busy-link `connect`
refusal works this way: an `error` with the `id` from the task, or, in the
race, an `ack` and then an id-less `error` from the daemon. A VARA-style reply
addressed to a WebSocket client id is dropped without a log line.

The snapshot must mirror the daemon's real rule, or the task refuses requests
the daemon would accept. `dial_blocker` leaves out a session draining before a
host `DISCONNECT` (COP-43), because the dial path ends that drain before its
busy check, and any session already `Disconnecting`, which the daemon removes
once its DISCONNECT frame has keyed. Publishing `active_session_remote()`
instead would refuse a Call made right after Disconnect, or while a failed
link keys its DISCONNECT and CW ID.

`docs/HOST-API.md` "Requests" has the contract.
