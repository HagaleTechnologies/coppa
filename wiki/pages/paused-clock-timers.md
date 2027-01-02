---
id: paused-clock-timers
title: What will bite you when a paused-clock test drives the daemon's timers?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-daemon/src/audio_output.rs
  - crates/coppa-daemon/clippy.toml
  - crates/coppa-daemon/src/event_loop/tests/chat.rs
verified:
  commit: c858833
  date: 2027-01-02
links:
  - overview
---
Under `start_paused`, only tokio's clock is virtual. DSP compute burns real
time. A session timer on the std clock therefore races a test's virtual
waits, so CPU load can decide whether an ACK arrives before a retransmit.
COP-142 reproduced this under load after about one failure in 100 CI runs.

The event loop reads time through `clock_now()`. The crate-local
`clippy.toml` enforces that rule in production event-loop code. Its one
deliberate std read is the `PlayoutWatch` base, because `wait_for_playout`
already maps tokio elapsed time onto that base. Converting the base too
would count virtual time twice.

In paused tests, move timers with `tokio::time::advance`, never
`std::thread::sleep`. On a runtime that has never paused the clocks agree.
Tokio keeps the advanced time on `resume()`: its clock ticks on from the
advanced instant, so after a scoped pause it stays ahead of the std clock
by every advance so far.

COP-239 moved the default-feature tests that let a session RTO pass with a
real sleep onto `start_paused` and `advance_past_session_rto`. A converted
test must read `clock_now()` wherever it compares against or seeds a daemon
time: a std `Instant::now()` follows real time and drifts from the paused
clock. `header_only_decode_counts_as_evidence` failed for exactly this
reason in planning, until its two reads changed.

To expose a load-dependent failure, build once, copy the binary so a later
build cannot replace it, and oversubscribe the cgroup CPU quota eightfold.
Require every copy of each test to pass. Use a session-private scratch
directory in place of the example's `/tmp/cop142-*` paths when sharing a host.

```bash
cargo test -p coppa-daemon --lib --features ardop --no-run 2>&1 | grep Executable
BIN=target/debug/deps/coppa_daemon-<hash>          # path from the line above
cp "$BIN" /tmp/cop142-bin                          # a later build must not replace it mid-run
Q=$(awk '{print ($1=="max") ? 2 : int($1/$2)}' /sys/fs/cgroup/cpu.max); COPIES=$((8*Q))
for T in ardop_session_data_flows_and_buffer_falls_on_peer_ack \
         ardop_dial_maps_onto_the_connect_path \
         ardop_disconnect_tears_down_and_newstate_follows; do
  NAME="event_loop::tests::ardop_host::$T"; OUT=/tmp/cop142-$T; mkdir -p "$OUT"
  for i in $(seq 1 "$COPIES"); do
    ( /tmp/cop142-bin --exact "$NAME" > "$OUT/$i.log" 2>&1; echo "exit=$?" >> "$OUT/$i.log" ) &
  done; wait
  echo "$T: $(grep -l '^exit=0' "$OUT"/*.log | wc -l) of $COPIES passed"
done
```

The quota calculation falls back to two CPUs for an unlimited cgroup.
On an unthrottled host, set `COPIES` to eight times `nproc` instead.

A test that reads a real WebSocket cannot run paused. A paused clock
auto-advances while the runtime waits on real TCP, so `next_of`'s 5 s and
the host-event 3 s deadlines fire at once. COP-396 still needs virtual time
in the websocket chat tests, because on a floor-negotiated session the R1
peer-data hold (SPEC §23) keeps a station's answer unkeyed for about 5.7 s
to 19 s after it decodes peer data. `pump_until_idle_advancing_clock` in
`crates/coppa-daemon/src/event_loop/tests/chat.rs` scopes the pause to one
call: `pause`, `advance` the hold left plus 5 ms, then `resume` at once. It
advances only for a station with queued bytes that could send. It releases
PTT, decodes audio and reads sockets with the clock running, after the
resume. `an_older_peer_that_does_not_answer_times_out` uses the same scoped
pause for its 120 s file timeout.

In the daemon-pair harness a station's RX-to-TX turnaround wait
(`wait_for_rx_turnaround`) sleeps inline. The paused clock therefore jumps
by the whole turnaround inside one `step_stations` call, while no audio
moves and the other station is not stepped. A time taken at the top of the
tick reads one turnaround early for anything keyed after that wait. Time a
key-up with the daemon's own stamps (`last_peer_data`) or with `clock_now()`
after the step. COP-397's planning probe first read the peer's burst 1.5 s
early this way.

COP-216 runs `host_data_while_connecting_is_not_transmitted` and
`host_data_without_a_session_is_not_transmitted` on a paused clock. Neither
test decodes audio, so synchronous DSP work cannot consume its virtual quiet
window. The VARA command server disables Nagle, allowing real TCP socket
wakeups to deliver any actual transmission inside the window. Tokio advances
to the window's quiet timer before the later connect retry deadline, regardless
of runner load.
