# coppa Python binding

A standard-library-only (`ctypes`) binding for coppa's C library. It drives a
connected, reliable coppa link (`coppa_link_*`, the coppad session protocol
without the daemon) from Python. Added in COP-139.

Not published; see `docs/LIMITATIONS.md`. Tested on Linux with Python 3.12.

## Setup

Build the C library, then point Python at this directory:

```bash
cargo build -p coppa-ffi --release
export PYTHONPATH=bindings/python
```

The package finds the library in this order: `$COPPA_LIB`, then
`target/release`, then `target/debug` of this repository, then the system
search path. Set `COPPA_LIB` to the library's full path to choose one.

## Example

```python
import coppa

print(coppa.version(), coppa.abi_version())   # '0.21.0' (1, 3)
print(coppa.air_protocol_version(), coppa.host_api_version())  # 1 1

link = coppa.Link("N0AAA")                    # profile=None, speed_level=0, turnaround_ms=0
link.connect("N0BBB", now_ms=0)
rx = b""                                      # float32 samples captured since the last call
tx, active = link.process(20, rx, tx_len=960) # play tx; key the transmitter while active > 0
while (event := link.poll_event()) is not None:
    print(event.kind.name, event.remote, event.reason.name)
```

A failed call raises `coppa.CoppaError` with the library's message:

```text
coppa.CoppaError: [-7] coppa_link_send: link is not connected (state IDLE)
```

`Link` methods: `listen(on=True)`, `connect(remote, now_ms)`, `send(data)`,
`disconnect(now_ms)`, `process(now_ms, rx, tx_len=None)`, `recv(max_bytes=65536)`,
`poll_event()`, `close()`, and the context-manager protocol. Properties:
`state`, `pending_bytes`, `stats` and `channel_busy`.

`stats` (COP-308) returns a `coppa.LinkStats`. Its `last_frame` is a
`coppa.FrameSignal` (`snr_db`, `cfo_hz`, `speed_level`) for the last frame the
link decoded, or `None` until it decodes one. Its `frames_retransmitted` and
`frames_failed` count since the session started and stay readable after it
ends. A new link reads
`LinkStats(last_frame=None, frames_retransmitted=0, frames_failed=0)`.

## Waiting for a clear channel

`Link(callsign, profile=None, speed_level=0, turnaround_ms=0, *, busy_wait_ms=0)`
(COP-309). `channel_busy` is `True` while the link's detector hears another
station in the receive audio you pass to `process`. It starts `False`, needs
about 250 ms of disagreeing audio to change, and keeps its last reading while
the link transmits or gets no receive samples. It works with the wait off.

`busy_wait_ms` is off (`0`) by default: a CONNECT request keys at the first
`process` call the turnaround allows, busy or not. A positive bound, an int up
to 4294967295, holds the opening CONNECT request and its retries while the
channel reads busy, and after a busy-to-clear reading until it has read clear
for the turnaround plus 500 ms (1 s at the default turnaround), so
`channel_busy` can be `False` while the call still waits. A channel that never
read busy adds no delay. The bound counts from the `now_ms` you pass to
`connect`:

```python
link = coppa.Link("N0AAA", busy_wait_ms=60_000)
# ... after process() has heard another station:
print(link.channel_busy)                       # True
link.connect("N0BBB", now_ms=dial_ms)          # state stays CONNECTING; nothing keys
# If the first request is still held at dial_ms + 60_000:
event = link.poll_event()
print(event.kind.name, event.remote, event.reason.name)  # DISCONNECTED N0BBB CHANNEL_BUSY
```

If a retry (after the first request keyed) is held when the bound runs out,
the reason is `HANDSHAKE_FAILED`. Replies to the peer never wait. A value
outside 0..4294967295 raises `ValueError`; a non-int (including `bool`)
raises `TypeError`. What the detector misses is in `docs/OPERATING.md`
("BUSY lines on the command port").

## Two processes over a socketpair

```bash
COPPA_LIB=target/release/libcoppa_ffi.so python3 bindings/python/examples/two_process_link.py
```

The parent makes a `socket.socketpair()` and starts two processes, one per
end. Each sends 960 float32 samples (20 ms) plus one status byte per tick and
reads the peer's block. The sender connects, sends 24 bytes and disconnects;
the listener prints the bytes it received.

## Rules

- **Time.** `now_ms` is a monotonic millisecond count from any epoch you
  choose. It must never decrease for one link; a smaller value raises
  `CoppaError` with code -6.
- **Threads.** A `Link` may be called from several threads (the library locks
  inside the handle). Feed one audio stream from one thread only, and call
  `close()` only after every other thread is done with the link.
- **Profiles.** Both ends must use the same profile (OFDM band and compression).
- **ABI.** Loading checks `coppa_abi_version()`. The binding needs ABI 1.x
  with minor 3 or newer (COP-309 added `coppa_link_set_busy_wait` and
  `coppa_link_channel_busy`; COP-308 added `coppa_link_stats`). An ABI 1.0,
  1.1 or 1.2 library is refused with a readable error before any symbol it
  lacks is looked up. A library built before COP-139 has no `coppa_abi_version` and is
  refused as too old.
- **Versions.** `version()` is the crate semver, `air_protocol_version()` the
  on-air protocol (docs/SPEC.md §0.3), `host_api_version()` the host-API
  contract (docs/HOST-API.md "Version discovery"), and `abi_version()` the C
  ABI. They change independently.

## Tests

```bash
cargo build -p coppa-ffi
COPPA_LIB=$PWD/target/debug/libcoppa_ffi.so python3 -m unittest discover -s bindings/python/tests -v
```
