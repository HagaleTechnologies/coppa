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
  - crates/coppa-daemon/tests/dashboard_touch.rs
verified:
<<<<<<< HEAD
  commit: eb4f0aed5be690aa6138f7e8344afb49b59a0f5a
  date: 2026-12-23
=======
  commit: 4b84e10
  date: 2026-12-28
>>>>>>> 2bac012bf24a9a67dcbca1e932e977c9d37495b2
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

The dashboard's Files tab (COP-281) is written against COP-280's planned
file-transfer API: the `file_*` requests and pushes and `status.files`.
coppad does not have that API yet. Until it lands, coppad answers each file
request with an `unknown variant` error, the tab shows "Not sent: …", and no
offer can arrive. The browser tests replay COP-280's planned messages.

The tab keeps two kinds of state apart. The daemon's transfer snapshot says
what is live. Consent is local: only an Accept pressed in this page, then
acknowledged by coppad, makes a `file_complete` a download. Another client's
accept shows as "Accepted in another client." and never downloads here. A
socket loss or session change drops every transfer, consent and Blob URL;
the next `status` brings back only live offers, and never a completion,
because COP-280's plan sends `file_complete` once. Async file reads and
request replies carry a generation number, so one begun before a reset
changes nothing. `files_recovers_from_transfer_and_connection_errors` in
`crates/coppa-daemon/tests/dashboard_touch.rs` pins this.

The planned pushes carry no request id, so the page tells its own offer from
another client's by size and by name, as sent or as COP-280's rule renames
it. Two clients offering files of the same name and size at once still look
alike. `files_ignores_another_clients_offer_of_the_same_size` pins this.
