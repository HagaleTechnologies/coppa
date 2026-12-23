# ADR-015: one-file transfers over the session application stream

## Status

Accepted, COP-280, 2026-12-23. Version: 0.19.0.

## Context

COP-121 gave coppad chat with its session peer on stream 1 of the session
ARQ (ADR-013, SPEC §23). Host-app developers then asked to send that peer a
small file from the WebSocket API and to see it arrive whole. ADR-013 D4 had
left `AppProtocol::FileTransfer` free for this. A coppad from 0.11.0 to
0.18.0 skips any stream 1 record that is not `Text`, by its length, without
telling anyone. All eight CONNECT capability bits are allocated. The
normative wire definition is SPEC §23.9. The host contract is in
`docs/HOST-API.md` and `docs/OPERATING.md` ("Files").

## Decisions

1. D1: wire records. Five records carry `AppProtocol::FileTransfer` on
   stream 1, with the `AppPdu` header `30 00 00 01`: OFFER (size, SHA-256,
   name), ACCEPT, DECLINE (reason 0 declined, 1 busy, 2 outside the
   receiver's limits), DATA (offset, then 1 to 256 bytes) and CANCEL (role,
   reason 0 cancelled, 1 unanswered, 2 data refused, 3 SHA-256 mismatch).
   Each payload starts with `kind` and an 8-bit `transfer_id` that the
   file's sender picks, counting from 1 and wrapping 255 to 1. `role` tells
   the two directions apart when both stations' ids collide. A receiver
   ignores bytes after the known fields, skips unknown kinds by length and
   reads an unknown reason as 0, so the records can grow. No capability bit
   is added. Vectors A05 to A11 freeze the bytes.
2. D2: station rules. A session holds at most one outgoing and one incoming
   transfer. A receiver answers an OFFER outside its limits with DECLINE 2
   and a second OFFER with DECLINE 1, and shows neither to its clients. It
   accepts DATA only for the accepted transfer, at exactly the next offset
   and within the offered size. Any other DATA fails the transfer with one
   CANCEL, and the receiver remembers the id so later DATA is dropped
   silently. It never answers a CANCEL with a CANCEL. At the last byte it
   checks the SHA-256. The sender starts DATA on ACCEPT, ends on DECLINE,
   and ignores answers for any other id.
3. D3: link sharing. Chat and the file control records (OFFER, ACCEPT,
   DECLINE, CANCEL) join `app_backlog` at once and go ahead of everything,
   as chat did. File DATA is never queued ahead. When the next segment is
   file data's turn, coppad appends DATA records until stream 1 holds that
   segment's raw byte budget. `app_backlog_data` counts the DATA prefix. The
   pure function `next_segment_source` picks the source: stream 1 when chat
   or control waits, otherwise host bytes and file data alternate one
   segment each while both wait, and a new link starts with host bytes. The
   same rules run in `drain_session_link` and `try_send_outer_block`. File
   bytes stay out of `BUFFER` and the WebSocket `buffer`. `has_backlog()`
   also counts an accepted outgoing file with bytes not yet pulled.
4. D4: delivery tracking. `DeliveryTracker` becomes generic,
   `DeliveryTracker<T = u64>`, with `pending_ids()`. The daemon's field is
   `app_tx: DeliveryTracker<AppItem>`, where `AppItem` is `Chat`,
   `FileOffer`, `FileData` or `FileControl`. Every byte appended to stream 1
   is registered at the same moment and in the same order. On release,
   `Chat` gives the chat receipt, `FileOffer` starts the sender's offer
   timer and `FileData` advances the acknowledged count. One ACK gives at
   most one `file_progress`, and the last byte gives `delivered`. The
   32-message chat limit counts only `Chat` items.
5. D5: timers. The sender's 120 s offer timer starts when the ARQ
   acknowledges the OFFER's last byte. The receiver's starts when it reads
   the OFFER, so it ends first. At the sender's expiry coppad reports
   `unanswered` and sends CANCEL (role 0, reason 1). At the receiver's
   expiry coppad reports `unanswered` to its own clients and sends nothing.
   A late ACCEPT that crosses the CANCEL is ignored. There is no timer
   during DATA: the ARQ retry budget and the fade hold end a dead session,
   as ADR-013 D6 does for chat.
6. D6: session end. A session that ends with a transfer live fails it on
   both stations with `The session ended before the transfer finished`. A
   host `DISCONNECT` fails live files before the drain starts and stops the
   DATA pull. No CANCEL is sent, because the session's end fails the peer's
   side with the same reason and the drain waits for no extra segment.
   During a drain, received file records are dropped and `file_offer` is
   refused with `The session is closing`.
7. D7: ids. The WebSocket `transfer_id` is a station-local `u64`, counted
   from 1 per daemon start, with one counter for both directions. The daemon
   maps it to the 8-bit wire id. This mirrors chat's `message_id`.
8. D8: shared `FileBoard`. `coppa_host::websocket::FileBoard` is a
   `std::sync::Mutex` handle that holds at most one outgoing and one
   incoming transfer. The daemon updates it before every file push, as it
   does `ChatLog` (ADR-013). The WebSocket task reads it for `status.files`
   and to check `file_offer`, `file_accept`, `file_decline` and
   `file_cancel`. A client that answers the moment it gets a push finds the
   offer there. The daemon checks every request again, and an answer that
   loses a race is ignored.
9. D9: names. Both stations run `app_file::sanitize_file_name`: lossy UTF-8,
   the text after the last `/` or `\`, no control, bidirectional,
   zero-width or line and paragraph separator characters (the exact list is
   in SPEC §23.9.2), no leading dots or surrounding whitespace,
   at most 64 UTF-8 bytes, and `file` if nothing is left. coppad logs only
   the sanitised name, and no file-transfer code touches the file system.
10. D10: SHA-256. `sha2` 0.10.9 (`MIT OR Apache-2.0`, no default features)
    supplies `app_file::sha256`. Version 0.11 needs Rust 1.88, above the
    1.85.0 MSRV. The hash detects accidental corruption. It does not
    authenticate the sender, as COP-124 states for CRC-64.
11. D11: code placement. `coppa-protocol`'s `app_file.rs` holds the records,
    the name rule, the hash, the `IncomingFile` assembler and the reason
    strings, with no clock and no I/O, so it builds for wasm32. coppa-daemon's
    `session_files.rs` holds the pure link state and scheduler, and
    `event_loop/files.rs` the request handlers, record handling, timers and
    pushes. The pushes are behind the `websocket` feature. Without it
    `app_messages` is never negotiated, so no file can start.
12. D12: versions. The new `HostEvent`, `WsClientMessage` and
    `WsServerMessage` variants and the `Status.files` field break
    `coppa-host`'s public API, so the workspace goes from 0.18.0 to 0.19.0.
    Air-protocol version 1 and host-API version 1 stay, because older
    receivers skip the new records and the WebSocket API only gains
    messages and an optional field. The C ABI does not change. The library
    `Link` and the C FFI never advertise `app_messages`, so they get no
    files.

## Rejected alternatives

- **A capability bit for files.** None is free: all eight CONNECT flag bits
  are allocated. The cost is that a 0.11.0 to 0.18.0 peer shows only as an
  unanswered offer after 120 s.
- **Strict host-first or file-first link sharing.** File-first is what
  happens if DATA joins the chat backlog. A probe while planning COP-280
  queued 300 host bytes and a 1,414-byte file, and every file segment went
  before the host bytes. Host-first lets a long Winlink transfer hold a file back for
  as long as it runs. Alternating one segment each bounds both delays.
- **Untracked file bytes.** If file bytes on stream 1 skipped the delivery
  tracker, its offsets would fall behind the bytes actually sent. Another
  planning probe reproduced it: a chat receipt fired before the peer had
  the message. Every stream 1 byte is tracked.
- **A hand-written SHA-256.** A reviewed crate with the FIPS 180-4 known
  answer as a vector is less risk than new code. `sha2` 0.10.9 added one
  lockfile package.
- **A seventh receipt record.** The ticket set five records. A record that
  confirms the receiver's SHA-256 check would cost a reverse-direction
  segment per file. With a CRC
  and ARQ underneath, a mismatch means a bug, not noise. `delivered` means
  the peer's coppad acknowledged every byte, as chat's does.
- **Keeping completed files in memory.** 100 files of 64 KiB would hold
  6.4 MB. `file_complete` goes once, to the clients connected at that
  moment, and coppad keeps no copy.

## Consequences

- Host apps can send one file of up to 65,536 bytes each way per session,
  with progress, a final state and a SHA-256 check, and no change for chat
  or host data.
- Waiting chat still goes in the next segment during a transfer. File data
  gets no session-compression gain, because the DATA pull matches the
  uncompressed segment budget.
- The sender's `delivered` comes before the receiver's SHA-256 check. A
  mismatch shows only on the receiving station.
- A client that connects after an offer arrived can still answer it through
  `status.files`. Any connected client can answer it.
- The dashboard panel for files, saving to disk, resuming after a dropped
  session and more than one file each way are left for later tickets. The
  gaps are listed in `docs/LIMITATIONS.md` (COP-280).
