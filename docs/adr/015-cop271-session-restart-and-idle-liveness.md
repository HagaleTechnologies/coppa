# ADR-015: A restarted peer's connect request and idle-session liveness

## Status

Accepted, COP-271, 2026-12-22.

## Context

[ADR-010](010-cop38-session-arq.md) D2 holds one session per daemon. While a
session exists, every CONNECT_REQ gets no answer, the current peer's
included. Its Limits section records the cost: an idle Established session
never times out while keepalives are sent, so a station whose peer vanished
refuses every caller until its host sends DISCONNECT, and a peer that
restarted cannot reconnect until then. `docs/LIMITATIONS.md` (COP-172 notes)
records a gateway pair that stayed up for a whole 400 s test limit.

Three measured behaviours of coppad before this change (paused-clock probes on
the daemon's own event loop):

- Only one station of an idle session keyed keepalives. Receiving a keepalive
  called `Session::touch`, which reset the receiver's own keepalive timer, so
  the station that keyed first kept keying every 30 s and the other never
  keyed. Over 1800 s: A keyed 60 keepalives, B keyed 0, and A's evidence age
  reached 1800 s.
- A station whose peer went silent kept keying a keepalive every 30 s for as
  long as it ran (30 keepalives in 900 s) and never told its host anything.
  `Session::is_timed_out` (120 s) never fired, because sending a keepalive
  counts as activity.
- A CONNECT_REQ from the connected peer itself was decoded and refused
  (`CONNECT_REQ refused: another session is active`), with nothing keyed and
  no host line.

A CONNECT_REQ carries no session nonce, so a delayed copy of the request that
opened a session and a real restart of the caller look the same on the air.

## Decision

1. **Restart rule.** In `handle_incoming_connect`, after the crossed-call
   check (COP-210), the listening gate, the callsign gate and the COP-44
   replacement, and before the one-session refusal: a CONNECT_REQ that
   `session_id_for_frame` matches to an `Established` session (same
   callsigns, same SSID) is a restart when no host DISCONNECT is draining that
   session, the session's link is at least `SESSION_RESTART_GUARD` old, and
   its capability payload parses (`restartable_session`). Every other request
   keeps ADR-010 D2's handling. A station with `LISTEN OFF` still ignores it,
   because the listening gate runs first.
2. **Guard: 30 s from establishment.** `SessionLink::established_at` is set
   when the link is built, which on both ends is establishment
   (`reset_session_link` on the initiator's CONNECT_ACK and the responder's
   CONNECT_CFM). Nothing refreshes it. `SESSION_RESTART_GUARD` is
   `HANDSHAKE_TIMEOUT_SECS` (30 s). The reasoning:
   - The caller stops repeating its CONNECT_REQ when it hears the first
     CONNECT_ACK, and the responder is established only after the later
     CONNECT_CFM. On a half-duplex channel frames arrive in the order they
     were keyed, so every copy of the request reaches the responder before it
     is established. After that, a copy can arrive late only through the
     responder's own receive lag. The guard is a margin against that lag.
   - The caller's whole retry schedule is the wrong bound. Measured at a
     0 ms turnaround, it is 4 requests over 35.5 s for the default dial
     (automatic speed level, `RETRIES` unset), 21 over 100 s for a pinned
     level with `RETRIES 20`, and 17 over 289 s for an automatic level with
     `RETRIES 20`. A guard past 289 s would refuse the restart the ticket
     needs accepted 60 s after connection.
   - 30 s is shorter than the default dial's 35.5 s, so a caller that
     restarts at once is still answered on its last request.
   - Each error is bounded. If a late copy were taken for a restart, the
     responder would drop a healthy session and wait for a CFM that never
     comes, and the initiator would lose its session through the COP-68 hold
     within minutes. If a real restart is refused, the idle rule (4) frees
     the gateway within 180 s.
   - `Session::created_at` is not used: on the responder it starts when the
     request arrives, which would shorten the guard by the handshake time.
     `last_peer_evidence` is not used: every peer frame refreshes it.
3. **Restart teardown is silent and keeps the request's waveform.** The old
   session is removed, its unsent data discarded (`BUFFER` is reported as at
   every session end) and the host told `DISCONNECTED`; then the request
   takes the existing create-and-answer path, which tells the host `PENDING`
   before it keys the CONNECT_ACK. No DISCONNECT frame is sent, because the
   restarted peer's `handle_incoming_disconnect` removes whatever session
   matches, its new dial included. `notify_session` resets the floor and
   clears `phy_rx` once no session is live, so the waveform the request
   arrived on is saved and restored, and a request heard on the floor is
   answered on the floor.
4. **Idle rule.** `end_idle_session_without_peer` runs at the end of
   `reap_timed_out_sessions`, which the run loop calls every 5 s. It ends the
   session when it is `Established`, no host DISCONNECT is draining it, the
   link has no fade hold, nothing in flight, no backlog and no fragment
   transmission, and coppad has decoded nothing from the peer for
   `SESSION_FALLBACK_NO_EVIDENCE` (180 s, the COP-68 clock). A session with
   data in flight stays with the COP-68 fade hold. After the peer's last data
   frame (`Data`, `OuterData` or a validated floor fragment) the rule also
   waits `SESSION_PEER_HOLD_BOUND` (375 s): a peer whose data stopped getting
   through in a two-way fade may still be in its retransmit budget and fade
   hold, which end at worst ~195 s + 180 s after it last heard us, and ending
   sooner would drop a transfer that recovers inside that hold. No
   host-visible setting is added.
5. **Idle end keys one DISCONNECT.** It goes through `end_session`, which
   drops the link, keys a best-effort DISCONNECT with the closing CW ID when
   that is on, removes the session and tells the host `DISCONNECTED`. A peer
   that is alive but unheard ends at once too.
6. **A received keepalive does not reset the receiver's keepalive timer.**
   `handle_keepalive_rx` no longer calls `Session::touch`. The keepalive is
   still peer evidence (`handle_mac_pdu` stamps it before dispatch). Received
   data and ACKs still touch the session. Each station of an idle session now
   keys its own keepalive every 30 s (40 s on a floor-negotiated session), so
   each hears the other well inside 180 s. Without this change, rule 4 would
   end healthy sessions at 180 s.

The tests in `crates/coppa-daemon/src/event_loop.rs`
(`cop271_session_liveness`) pin each rule:
`a_restarted_caller_gets_back_in`, `an_idle_session_with_a_silent_peer_ends`,
`a_healthy_idle_session_stays_up_for_30_minutes`,
`a_late_copy_of_the_opening_request_does_not_reset_the_session`,
`receiving_a_keepalive_does_not_defer_our_own`,
`the_restart_guard_runs_from_establishment`,
`the_old_rules_still_refuse_a_restart`,
`a_restart_on_the_floor_is_answered_on_the_floor`,
`the_idle_rule_leaves_data_in_flight_to_the_fade_hold` and
`the_idle_rule_waits_out_the_peers_fade_hold_after_its_data`.
`floor_connect::floor_daemon_duplicate_handshake` asserts that its replayed
floor CONNECT_REQ reaches the responder inside the guard (measured 23.62 s
after the link was built).

## Rejected options

- **Evidence since connection.** Accept a restart only when the peer has been
  heard since establishment. It fails when the caller sends data in its first
  seconds, because that data is evidence before a late copy arrives.
  `handle_mac_pdu` stamps evidence before dispatch, so the request itself
  always reads as fresh evidence, and header-only decodes from any station
  count as evidence. Under the old one-way keepalives, the quiet station never
  sent anything after the handshake.
- **A guard longer than the caller's retry schedule.** Up to 289 s, against
  the 60 s at which a restarted caller must get back in.
- **A DISCONNECT frame before answering.** The restarted peer would apply it
  to its new dial and cancel it.
- **A new capability bit or a keepalive reply.** Both are wire changes, which
  COP-271 rules out.
- **A host-visible idle timer.** Out of COP-271's scope.

## Consequences

- Idle keepalive traffic doubles. Each station keys about 1.37 s of audio
  (65,520 samples at OFDM level 2) every 30 s, about 4.5% of the time, and
  every 40 s on a floor session.
- Mixed versions. A peer that still resets its timer on receipt stays quiet
  while this station keys keepalives, so this station ends an idle session
  with it after about 180 s. That covers coppad built before this change, and
  the library `Link`, which touches its session on every peer frame and keys
  a keepalive only when its own timer runs out. No wire change can fix it: no
  frame solicits a reply to a keepalive. **COP-272 update (2026-12-25):** the
  library `Link` follows decisions 1 to 6 (ADR-011), so it keys its own
  keepalives and a current coppad keeps an idle session with it.
- A one-way fade longer than 180 s now ends an idle session from the side
  that cannot hear, where COP-68 alone would have held it on the sending
  side. That is the same bound COP-68 applies to a sender with data in
  flight.
- Decodable header-only traffic from a third station delays the idle end,
  because COP-68 counts it as evidence.
- A peer that dies within 375 s of its last data frame is detected after
  375 s, not 180 s.
- Both stations now key keepalives on their own 30 s timers, and nothing
  re-phases them. The busy-channel gate serializes two keepalives that start
  apart, but two that start within the channel detector's latency collide,
  and their phases can stay close period after period. If that persists for
  180 s, the idle rule ends a session that works both ways. Tick jitter in
  the live loop moves a period between 30 and 35 s, which breaks such a lock
  in practice, but this was not measured.
- A restart request inside the first 30 s is ignored as a late copy. A dial
  that keys one request (a pinned speed level with `RETRIES` unset) and lands
  inside 30 s must be dialled again by its host.
- The idle end's DISCONNECT can cancel a redial the peer starts at that
  moment; the peer dials once more.
- None of this has run on air, on the live `run()` loop with real tick
  jitter, or in the bpq-loop and pat-loop harnesses. In the live loop, jitter
  can stretch a keepalive period to 35 s; 180 s still covers at least five
  periods (4.5 on a floor session).
