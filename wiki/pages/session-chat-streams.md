---
id: session-chat-streams
title: What will bite you about session chat streams?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/SPEC.md
  - docs/adr/013-cop121-session-app-messages.md
  - docs/adr/015-cop280-session-file-transfer.md
  - crates/coppa-protocol/src/app_stream.rs
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-daemon/src/session_files.rs
  - crates/coppa-daemon/src/web/index.html
verified:
  commit: eb4f0aed5be690aa6138f7e8344afb49b59a0f5a
  date: 2026-12-23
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
`DISCONNECT` still waits for queued chat to drain. File bytes (COP-280)
stay out of both counts too.

Every byte appended to stream 1 must be registered in the delivery tracker
at the same moment and in the same order. The tracker is now
`DeliveryTracker<AppItem>`, field `app_tx` (it was `chat_tx`). One
untracked record shifts every later offset, and a probe while planning
COP-280 saw a chat receipt fire before the peer had the message. The
32-message chat limit counts only `AppItem::Chat` entries.

File DATA is never queued ahead. It is pulled just in time into
`app_backlog`, only when the next segment is file data's turn, and only
while `app_backlog` holds nothing but DATA, so DATA is always a prefix
(`app_backlog_data`). Chat and file control records (OFFER, ACCEPT,
DECLINE, CANCEL) go first. When host bytes and file data both wait, they
alternate one segment each. Change one of `drain_session_link` or
`try_send_outer_block` and you must change the other. SPEC §23.9.3 and
ADR-015 D3 hold the rule; `next_segment_source` in `session_files.rs` is
the code.

The sender's per-segment stream and its delivery count assume one segment in
flight. A compile-time assertion on `SESSION_ARQ_WINDOW` fails the build if
someone raises the window without revisiting the receipt code.

On the dashboard page, `main { display: grid; }` overrides the browser's
`[hidden]` rule. The tab panels need their own
`[role="tabpanel"][hidden] { display: none; }` rule, or a hidden panel still
shows.
