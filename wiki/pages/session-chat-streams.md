---
id: session-chat-streams
title: What will bite you about session chat streams?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/SPEC.md
  - docs/adr/013-cop121-session-app-messages.md
  - crates/coppa-protocol/src/app_stream.rs
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-daemon/src/web/index.html
  - crates/coppa-daemon/tests/dashboard_touch.rs
verified:
  commit: 4b84e10
  date: 2026-12-28
links:
  - coppa-protocol
  - session-fade-protection
  - overview
---
The transport `session_id` nibble means "stream" only after both stations
negotiated `app_messages`. A 0.10.0 receiver, or any session without the bit,
ignores it and hands a stream 1 segment to the host as data. Never send stream
1 on a session that did not negotiate it. SPEC §23 has the wire rules and
ADR-013 the choices.

Chat bytes stay out of `BUFFER` and the WebSocket `buffer` count. Pat waits
for `BUFFER 0`, so counting chat there would stall its flush. A host
`DISCONNECT` still waits for queued chat to drain.

The sender's per-segment stream and its delivery count assume one segment in
flight. A compile-time assertion on `SESSION_ARQ_WINDOW` fails the build if
someone raises the window without revisiting the receipt code.

On the dashboard page, `main { display: grid; }` overrides the browser's
`[hidden]` rule. The tab panels need their own
`[role="tabpanel"][hidden] { display: none; }` rule, or a hidden panel still
shows.

The dashboard's Files tab (COP-281) keeps two kinds of state apart. The
daemon's transfer snapshot (`status.files` and the `file_*` pushes) says what
is live. Consent is local: only an Accept pressed in this page, then
acknowledged by coppad, makes a `file_complete` a download. Another client's
accept shows as "Accepted in another client." and never downloads here. A
socket loss or session change drops every transfer, consent and Blob URL;
the next `status` brings back only live offers, and never a completion,
because coppad sends `file_complete` once. Async file reads and request
replies carry a generation number, so one begun before a reset changes
nothing. `files_recovers_from_transfer_and_connection_errors` in
`crates/coppa-daemon/tests/dashboard_touch.rs` pins this.
