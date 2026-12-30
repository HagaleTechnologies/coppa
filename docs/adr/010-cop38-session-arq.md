# ADR-010: Connected-session ARQ and the 0.3.0 session wire break

## Status

Accepted, COP-38, 2026-10-27.

## Context

A connected (Pat/Winlink-style) session sent each host chunk as a bare
`MacPdu::Data` frame and forgot it. The receiver forwarded the payload to its
host and never acknowledged it. A frame lost on the air was never delivered
and never retransmitted; the sending host was told `BUFFER 0` at PTT release
anyway, and both sessions stayed `CONNECTED`. One lost frame silently
corrupted a multi-frame B2F transfer.

The COP-38 plan reproduced this on unmodified `main` twice: at the
`decode_and_dispatch_audio` level (with `arq_enabled = true` on both
stations, which did not help, because session data bypassed `ArqTx`/`ArqRx`)
and through two real `run()` loops over the half-duplex cable simulator with
the data frame zeroed. In both, the data was never delivered, nothing was
retransmitted and the session stayed up. A keepalive also refreshes the
session's idle timer, so a session whose peer is gone never times out.

`ArqTx`/`ArqRx` were real and already used by the sessionless raw path and
by the CP-control pair.

## Decision

1. **Session reliability is unconditional (D1).** It does not depend on
   `[engine] arq_enabled`, which keeps governing only sessionless traffic and
   `RateLoop`. The session retransmit pass runs on `run()`'s 500 ms
   retransmit tick.
2. **One session link per daemon (D2).** `EventLoop::session_link` holds the
   established session's `ArqTx`/`ArqRx`, a byte backlog and a give-up
   deadline. It is rebuilt at establishment on both sides, so a new session
   starts at seq 0, and dropped when the session ends. Because a rebuild
   would drop another session's backlog and in-flight segment, the daemon
   holds one session at a time: while a session exists, every CONNECT_REQ
   (the current peer's included) gets no answer, and a host CONNECT is
   answered `DISCONNECTED` to the dialling client alone.
   A session frame (data, ACK, CONNECT_ACK/CFM, DISCONNECT, KEEPALIVE)
   belongs to a session only when its `src`, `dest` and SSID all match it.
   **COP-271 update (2026-12-22):** a CONNECT_REQ from the current peer on the same SSID, 30 s or more after establishment, now ends the session without a frame and is answered, and an idle session ends after 180 s with no frame from the peer. See [ADR-015](015-cop271-session-restart-and-idle-liveness.md).
3. **Wire shape (D3).** See the table below. ACK fields in data frames are
   zero, so a retransmission is byte-identical to the first send.
   **COP-305 update (2026-12-29):** a coppad 0.22.0 session ACK that answers
   an OFDM frame carries one payload byte, the receiver's recommended level
   for that frame; an ACK to a floor frame or fragment carries none (SPEC
   §18.3). The byte is the optional suggestion §18.3 already allowed on any
   `Ack`, so no `LinkCapabilities` bit is added: the flags byte is full,
   older receivers keep the byte as payload and ignore it, and the sender
   sees in each ACK whether a suggestion came. The receiver always sends it,
   whatever its own pin or `[session] adaptive_speed_level`. The sender acts
   on it only with that key on (`coppa_ml::SessionRateControl`), with this
   precedence: a pinned level, then the floor, then fade hold (COP-68), then
   the session controller, then the engine level. The key ships `false`: the
   fading-channel benchmark that would decide the default is deferred to a
   follow-up, so adaptation is unmeasured (`docs/LIMITATIONS.md`).
   **COP-368 update (2026-12-30):** the fading-channel benchmark ran (BENCHMARKS.md, COP-305 section); Decision D8 failed, so the key ships `false`.
4. **Window 1, stop-and-wait (D4).** With one ACK per frame and a
   receive-side-only turnaround hold, a second in-flight frame would collide
   with the peer's ACK.
5. **Retransmission and link failure (D7).** `ArqConfig::default()`'s budget
   (5 retransmissions, 5 s initial RTO, 60 s cap) with the RTO floor computed
   from the engine's level and `turnaround_ms + ptt_pre_delay_ms +
   ptt_tail_delay_ms`. An attempt counts even when its encode fails. A
   refusing wideband gate skips the pass without spending backoff or budget.
   Once the in-flight frame has used its last retransmission, one more RTO
   is allowed for a late ACK; then the daemon sends a best-effort
   DISCONNECT, reports `BUFFER 0` and then `DISCONNECTED`.
   **UPDATE (COP-69, COP-111):** a session transmission longer than one
   codeword, or one carrying our station ID, also gets a per-transmission
   floor (`ArqTx::set_segment_floor`): its keyed audio, both turnarounds and
   one ACK. The floor is replaced at the next transmission.
6. **`BUFFER` is ACK-driven (D6):** backlog plus unacknowledged bytes.
7. **The wire break is documented, with a minor version bump and no
   negotiation (D11).** The workspace goes from 0.2.0 to 0.3.0, following
   ADR-009's rule and the ADR-003/005 no-negotiation precedent.

| Frame | Before (0.2.0) | After (0.3.0) |
|---|---|---|
| Session data | `MacPdu{Data}` with the host chunk as payload | `MacPdu{Data}`, payload = `TransportPdu::new_reliable(0, seq, 0, chunk)`: 7-byte header `[0x0 session_id \| 0x1 Reliable][seq][ack=0][bitmap=0×4]` + chunk |
| Session ACK | none | `MacPdu{Ack (type 1)}`, payload = `TransportPdu::new_ack(0, ack_num, bitmap)` (7 bytes) |
| CONNECT_REQ/ACK/CFM, DISCONNECT, KEEPALIVE, BEACON | unchanged | unchanged |

The MAC header `version` stays 1.

## Rejected options

- **A window above 1.** The peer's per-frame ACK would collide with our next
  frame, because the turnaround hold is receive-side only
  (`docs/OPERATING.md`, "Half-duplex turnaround"). A burst/block-ACK design
  is a follow-up.
- **Gating session ARQ on `arq_enabled`.** The flag defaults off, and a Pat
  user has no reason to know about it; the ticket asks that connected
  sessions retransmit.
- **Negotiating the format through `LinkCapabilities`.** It has no spare
  capability bit, and adding one would itself break the handshake.
- **Leaving `BUFFER` PTT-driven.** It reported bytes as gone before the peer
  had them, which COP-30's "decremented on ACK" contract never intended.

## Limits

- Verified in-process only: daemon-to-daemon dispatch tests and the
  two-`run()`-loop cable simulator. No live two-radio test and no run of real
  Pat.
- Clean-link throughput falls to about 0.57-0.67x of the unacknowledged
  stream (simulated and analytic, see BENCHMARKS.md's COP-38 section).
- The RTO margin over a real RTT is computed, not measured on air; a
  spurious retransmission is a harmless duplicate.
- Simultaneous bidirectional session writes can still put one station's
  data frame on top of the other's ACK.
- An Established session with nothing in flight still never times out while
  keepalives are sent; COP-38 detects a dead link only while data is in
  flight.
  **COP-271 update (2026-12-22):** a CONNECT_REQ from the current peer on the same SSID, 30 s or more after establishment, now ends the session without a frame and is answered, and an idle session ends after 180 s with no frame from the peer. See [ADR-015](015-cop271-session-restart-and-idle-liveness.md).
- A lost CONNECT_CFM is still unhandled (`Session::maybe_retry_cfm` is
  unwired).
- One session at a time, and nothing ends a session nobody closes: an idle
  Established session never times out (above), so a station whose peer
  vanished refuses every caller until its host sends DISCONNECT, and a peer
  that restarted cannot reconnect until then. A host that lost track of a
  session must send DISCONNECT before it can dial. VARA `ABORT` does nothing,
  so a host that gave up on a dial is refused for up to the 30 s handshake
  timeout if it dials again. Session ACKs carry the receiver's
  recommendation; the sender acts on it only with
  `[session] adaptive_speed_level` (COP-305).
  **COP-368 update (2026-12-30):** the fading-channel benchmark ran (BENCHMARKS.md, COP-305 section); Decision D8 failed, so the key ships `false`.
  **COP-271 update (2026-12-22):** a CONNECT_REQ from the current peer on the same SSID, 30 s or more after establishment, now ends the session without a frame and is answered, and an idle session ends after 180 s with no frame from the peer. See [ADR-015](015-cop271-session-restart-and-idle-liveness.md).
- `DataOut` is still `try_send`: a full host channel drops bytes that were
  already ACKed (COP-39).
- A speed-level change mid-flight can leave a retransmission that no longer
  encodes; it then fails the link after the budget. The COP-305 session
  controller applies its level between segments. The exception is an unpin
  mid-flight (D12), which applies an engaged controller's level at once.
  A controller-chosen retry of the in-flight segment then stays at or below
  the segment's first-send level, and fade hold searches up to that level,
  so both still hold the segment.
