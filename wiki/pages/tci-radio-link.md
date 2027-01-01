---
id: tci-radio-link
title: What will bite you when changing coppad's TCI radio link?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-radio/src/tci/client.rs
  - crates/coppa-radio/src/tci/queue.rs
  - crates/coppa-radio/src/tci_protocol.rs
  - crates/coppa-daemon/src/tci_audio.rs
  - crates/coppa-daemon/src/audio_output.rs
  - crates/coppa-audio/src/resampler.rs
  - crates/coppa-daemon/tests/support/fake_tci.rs
  - docs/OPERATING.md
verified:
  commit: d09651d
  date: 2027-01-01
links:
  - audio-device-loss
  - phase4-field-readiness
  - daemon-test-ports
---
COP-282 gives coppad one WebSocket to a TCI server for RX audio, TX audio,
PTT and frequency. What the operator sees is in
[OPERATING.md](../../docs/OPERATING.md#connecting-to-an-sdr-over-tci).
These are the traps in the code behind it.

- **The audio adapters never `Err` on a drop.** While the link is down,
  `TciRxAudio::read` returns 0 samples once its buffer is empty, and
  `TciTxAudio::write` accepts and drops the samples. The loss reaches the
  event loop as `RadioLinkLost`. An adapter `Err` is a lost sound card to
  the daemon: it enters COP-304's audio-failure path and coppad exits with
  status 1 (see [[audio-device-loss]]). Only a stopped client, which will
  not reconnect, returns `Err`. Test: `tx_write_drops_instead_of_blocking_while_down_or_starved`.
- **Accepted audio is either sent or counted through `discard_buffered`.**
  `TxQueue::discard` returns the queued samples plus the samples already
  accepted and dropped. Which number the output worker credits depends on
  the link. When the negotiated rate is the engine rate, the worker's
  discard call reaches `TciSink::discard_buffered` and gets the queue's
  count. On a resampled 8, 12 or 24 kHz link it reaches
  `ResamplingSink::discard_buffered` instead, which drops the resampler's
  not-yet-converted input and the queue's buffer together and answers in
  engine samples, matching what `write` accepted: every accepted engine
  sample that has not yet earned playback progress, including input the
  resampler still holds, converted audio the queue has not consumed, and
  conversion blocks only partly consumed. The queue's own hardware-rate
  count is folded into that mapping, not reported. Either way the worker
  adds the returned count to cumulative progress. Without it, a cancelled
  transmission never reaches its sample target. COP-356 rule: `write` drops
  when the link is down, or when a full queue has no accepted key from
  coppad or has sent no real sample for over 1 s. A full queue that is
  keyed and draining answers with a short write instead, which is
  backpressure, not loss. Tests: `tx_queue_accounts_every_sample_as_consumed_or_discarded`,
  `a_keyed_full_tx_queue_pushes_back_then_drops_once_starved_for_1_s`,
  `discard_drops_blocked_converted_audio_before_next_transmission`,
  `partial_block_discard_and_inner_write_errors_are_visible`.
- **`ResamplingSink::finish_input` has a 5 s deadline.** When the server
  confirms 8, 12 or 24 kHz, coppad resamples, and `finish_input` waits up
  to 5 s for the converted tail to be accepted. If writes keep coming back
  short, it returns an error, which latches an output failure and ends
  coppad. The output worker's own 5 s no-progress watchdog (`STALL_TIMEOUT`)
  only cancels the transmission. This is why a refused or idle key must
  make the queue drop rather than push back (COP-356). Test:
  `a_refused_tci_key_on_a_24_khz_stream_does_not_stop_coppad`.
- **Watch the `losses` counter, not `connected`.** The link watch channel
  keeps only its latest value, so a quick reconnect can hide the
  `connected = false` step entirely. coppad's watcher in `main.rs` compares
  `TciLink::losses` with the last value it saw and emits `RadioLinkLost`
  when it grows. The counter also names the connection session, so a
  reconnect request for an older session is ignored. Test: `link_watch_counts_each_loss`.
- **Unkey first on reconnect.** If the old session may have keyed, the
  client sends `TRX:0,false;` as the first message on the new socket and
  again after `READY;`, because some servers ignore commands sent before
  `READY;`. `may_be_keyed` survives the reconnect and clears only when the
  server confirms the unkey. A keyed reconnect that sent this unkey and then
  fails, on an unsupported audio setting, a `capture_initial` overflow or a
  failed write, closes through `close_gracefully` before it returns the
  error (COP-395): `negotiate` owns the socket and `setup_session` only
  borrows it. Tests: `reconnect_sends_transmit_off_first_when_it_may_have_keyed`,
  `a_dropped_tci_connection_fails_the_transmission_and_unkeys_first_on_reconnect`,
  `failed_keyed_reconnect_closes_after_sending_unkey`.
- **Close only after the server's Close.** `close_gracefully` sends Close
  and then reads until the server's Close, the end of the connection or
  1 s. Closing a socket with unread data makes Linux reset the connection
  and drop what the client has not sent yet. With Nagle on, that can be the
  `TRX:0,false;` `stop_connected` just wrote, although `send` returned
  `Ok` (COP-378). A connected stop, a requested reconnect, abandoned
  startup, a reconnect that changed the audio rate, a failed `negotiate`
  that may have keyed and the stop-time unkey connection all close through
  it (COP-395). Three paths still drop a socket without it: a failed
  startup or unkeyed `negotiate`, a WebSocket upgrade that failed (there is
  no WebSocket to close), and a lost link (the heartbeat timeout, a send or
  read error, the server's Close or the end of the stream), whose socket
  stays in `ws` until a reconnect replaces it or the client stops. None can
  lose an unkey: `close_gracefully` never sends `TRX:0,false;` itself, an
  unkeyed `negotiate` sent none, a failed upgrade sent nothing, and a lost
  socket has already failed, gone silent or been closed by the server.
  `may_be_keyed` survives all of them, so the next socket sends
  `TRX:0,false;` first (see "Unkey first on reconnect" and "A stop while
  the link is down dials once"). Tests:
  `closing_with_unread_server_data_ends_in_an_orderly_close_not_a_reset`,
  `closing_stops_waiting_for_a_server_that_never_answers_close`,
  `dropping_the_client_unkeys_if_it_may_be_keyed_and_stops_audio`,
  `failed_keyed_reconnect_closes_after_sending_unkey`.
- **A stop while the link is down dials once.** `TciClient::shutdown`, or
  dropping the last handle, sets a sticky stop that the socket task checks
  before the backoff timer (COP-395). If `may_be_keyed` is set,
  `unkey_on_stop` opens one WebSocket, within the smaller of
  `connect_timeout` and 2 s, sends `TRX:0,false;` at once, repeats it if
  `READY;` arrives within a shared 750 ms, and closes through
  `close_gracefully`. It never negotiates audio, never becomes a live
  session and leaves `may_be_keyed` set. After a confirmed unkey it dials
  nobody. `shutdown` waits up to 5 s for the socket thread to end. coppad
  awaits it in `run_daemon` after the event loop returns, because the audio
  and PTT adapters still hold the client then and dropping it alone would
  not stop the task; a second stop signal still forces the exit. A stop
  that arrives during a reconnect `negotiate` waits for it, which can use
  up those 5 s. An unreachable server, or one that ignores the command,
  leaves the radio keyed. Tests:
  `stopping_during_keyed_backoff_makes_one_unkey_connection`,
  `stopping_during_keyed_backoff_bounds_a_stalled_upgrade`,
  `stopping_during_confirmed_unkey_backoff_skips_the_dial`,
  `sigterm_during_keyed_tci_backoff_waits_for_the_unkey`.
- **The heartbeat finds a peer that vanished without an error.** A server
  that loses power or network never errors the read. The ping period and
  the silence limit are in
  [OPERATING.md](../../docs/OPERATING.md#connecting-to-an-sdr-over-tci); any
  inbound message, not only a pong, refreshes the timer. The interval's
  first tick fires at once, so a ping can go out immediately. A fake server
  therefore has to keep reading and answering pings while it shuts down
  (COP-376, test `fake_reads_audio_stop_after_pong_io_fails`). A fake's
  send to a client that drops the connection on purpose, as on an
  oversized message, can fail with `BrokenPipe` or `ConnectionReset`; send
  it with `send_to_departing_client` (COP-393).
- **Little-endian is an assumption.** The TCI PDF does not state byte
  order. A big-endian server would send stream types such as `0x01000000`
  and `0x03000000`, which miss the client's binary dispatch, so RX audio and
  `TX_CHRONO` would be lost silently rather than refused. Real-radio status
  is under "COP-282 TCI client" in
  [LIMITATIONS.md](../../docs/LIMITATIONS.md#cop-282-tci-client).
- **The daemon's fake server is independent on purpose.**
  `crates/coppa-daemon/tests/support/fake_tci.rs` builds and reads header
  fields at explicit offsets with its own little-endian conversions instead
  of calling `tci_protocol`. That way a layout error in the production
  parser fails the `tci_radio` tests. It shares the client's byte-order
  assumption, so only real hardware checks that. Its listener follows the
  port rules in [[daemon-test-ports]].

The four wire parsers are fuzzed by `fuzz_tci` (COP-354). Field readiness
for the rest of the radio path is in [[phase4-field-readiness]].
