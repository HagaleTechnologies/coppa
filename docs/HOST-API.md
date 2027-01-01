# Connecting a host application to coppad

This guide is for anyone writing a program that drives `coppad`: a Winlink client such as Pat, a
dashboard, a script, or your own host. It lists every TCP interface coppad serves, what each
one accepts, what it sends back, and where coppa's VARA-style port differs from VARA. To set up
Pat itself, read [PAT.md](PAT.md) first; it links back here for the protocol details.

coppa is **not** RF- or waveform-compatible with VARA or ARDOP. Its VARA-style and ARDOP ports
implement the TCP command sets those hosts already speak, so existing hosts can drive coppa. The
VARA-style port follows EA5HVK's published command list (see
[How coppa differs from VARA](#how-coppa-differs-from-vara)). Both ends of a radio link must run
coppa, and both stations need coppad 0.3.0 or later
([OPERATING.md](OPERATING.md#connected-sessions-delivery-and-buffer)).

Two things let you embed coppa in a host application or implement its protocol natively. First,
its licensing: coppa's code is MIT OR Apache-2.0, every dependency must pass the licence
allowlist in `deny.toml`, and every contribution follows the
[clean-room and licensing policy](DECISIONS/2026-11-09-clean-room-and-licensing-policy.md).
Second, the [versioned wire specification](SPEC.md) (wire-format version 1, with a revision
table) defines the waveform, FEC and protocol well enough to build an interoperable
implementation without reading the Rust source.

Every table below was checked against coppad 0.3.0 at commit `b9fdb8d` (see
[How this was verified](#how-this-was-verified)).

## Which interface to use

| Interface | Default port | Turn it on | Build feature | Authentication |
|---|---|---|---|---|
| VARA-style command port | 8300 | `[host] vara_enabled = true` | none, always built | none |
| VARA-style data port | 8301 | the same key | none | none |
| ARDOP command / data | 8515 / 8516 | `[host] ardop_enabled = true` | `ardop` | none |
| WebSocket JSON (and the `GET /` page) | 8400 | `[host] websocket_enabled = true` and `websocket_token` | `websocket` | token; browsers also need an allowed `Origin` |
| AGWPE connectionless (AFSK TNC) | opt-in 8000 | `coppa tnc --agw-port 8000` | `kiss-tnc` and `cpal-backend` for audio | none |
| KISS datagram (OFDM modem) | 8100 | `[host] kiss_enabled = true` | `kiss-tnc` | none |
| KISS (AFSK 1200 or G3RUH 9600 TNC mode) | 8001 | `coppad --tnc`, or `coppa tnc --port N --baud 9600` for G3RUH | `kiss-tnc` (and `cpal-backend` for audio) | none |

- Every `[host]` server is off by default and binds `bind_address`, which defaults to
  `127.0.0.1`. The one exception is WebSocket: when `[host] websocket_bind_address` is set
  (COP-303), the WebSocket listener (the dashboard, `/ws` and `/health`) binds that address
  instead, and the VARA-style, ARDOP and OFDM KISS ports stay on `bind_address`. Unset, WebSocket
  uses `bind_address`, so an older config with only `bind_address = "0.0.0.0"` still exposes
  every enabled listener. Both keys are restart-only. The keys and their defaults are in
  [coppad.toml.example](../coppad.toml.example); `coppad --print-default-config` prints them too.
- The packet TNC (`coppad --tnc` and `coppa tnc`) does not read `[host]`. Its AFSK KISS and
  AGWPE listeners share their own address, `coppa tnc --bind-address` (default loopback), and
  it has no WebSocket listener, so `websocket_bind_address` does not apply to it.
- `cargo build -p coppa-daemon` with no features has the VARA-style ports only. A config that
  enables WebSocket, ARDOP or KISS in a build without that feature stops coppad at startup with an
  error naming the feature, for example `[host] websocket_enabled = true is set, but this coppad
  was built without the websocket feature`.
- KISS datagrams on the OFDM modem use port 8100 and `[host] kiss_enabled`. The separate
  AFSK 1200 AX.25 TNC uses port 8001 in `--tnc` mode. Both are sessionless.
- Pick the VARA-style ports for Pat's `varahf` transport or any VARA host; ARDOP for Pat's
  `ardop` transport or an ARDOP host; WebSocket for a dashboard or a program that wants JSON.
  All three drive the same modem and its one session.

## Try it with nc

**Security first.** The VARA-style ports have no authentication. Any program on this machine
can key your transmitter through them. Keep `bind_address = "127.0.0.1"`. A web page in your
browser cannot use them, because coppad closes a connection that starts like a web request
([Security](#security)).

To try it with no radio or sound card, build coppad without `cpal-backend`
(`cargo build -p coppa-daemon --bin coppad`). It moves no audio but still answers commands and
runs the keying steps. (A `cpal-backend` build stops at startup if it finds no sound card.)
Start it with a config file holding only this:

```toml
[host]
vara_enabled = true
```

coppad warns that no callsign is configured; the `MYCALL` below sets one.

Then send a few commands. The `sleep`s give coppad time to answer each one:

```text
$ { echo VERSION; sleep 1; echo "MYCALL N1CALL"; sleep 1; echo "LISTEN ON"; sleep 1;
    echo FOOBAR; sleep 1; echo "CONNECT N1CALL N0CALL"; sleep 135; } \
    | nc -q 1 127.0.0.1 8300 | tr '\r' '\n'
VERSION Coppa 0.17.0
VERSION Coppa 0.17.0
OK
OK
WRONG
OK
PTT ON
PTT OFF
PTT ON
PTT OFF
PTT ON
PTT OFF
PTT ON
PTT OFF
DISCONNECTED
```

- The first line is the greeting coppad sends as soon as you connect. The second answers
  `VERSION`.
- `OK` answers `MYCALL N1CALL` and `LISTEN ON`. `WRONG` answers `FOOBAR`, which coppad does not
  know. `OK` answers `CONNECT`.
- Each `PTT ON` and `PTT OFF` pair brackets one connect request. With `RETRIES` unset and an
  automatic speed level, coppad keys four: two on OFDM, then two on the low-rate floor.
  `DISCONNECTED` arrives about 30 s after the last one, because no station answered.
  N1CALL sorts after N0CALL, so it waits longer after each OFDM request in case N0CALL is
  dialling it at the same moment ([Limits and timing](#limits-and-timing)). Here
  `DISCONNECTED` comes about two minutes (120-125 s) after the first request. A caller whose
  callsign sorts before the target's gets it about 70 s after the first. With `RETRIES 0`, or a
  pinned speed level and `RETRIES` unset, coppad keys one request and `DISCONNECTED` arrives
  about 30 s later.
- coppad also sends `IAMALIVE` every 60 s; the output above leaves those lines out.
- `tr '\r' '\n'` is there because coppad ends every line it sends with a bare `\r`. Without it a
  terminal draws each reply over the last one.
- `-q 1` is the flag of the OpenBSD netcat that Debian, Ubuntu and Raspberry Pi OS install. The
  macOS `nc` has no `-q`; leave it out and press Ctrl-C after `DISCONNECTED`.

To type commands by hand, run `nc 127.0.0.1 8300 | tr '\r' '\n'` and type the same lines.
Enter sends `\n`, which coppad accepts. Commands are case-insensitive.

In a second terminal, `nc 127.0.0.1 8301` opens the data port. Type `hello` and press Enter:
nothing is sent, because no session exists, and coppad logs
`No established session; host data dropped, not transmitted`. coppad does not close an idle
data connection, so press Ctrl-C to leave.

With two coppads (two machines, or one machine with two audio devices; [PAT.md](PAT.md) shows
the configs), run `LISTEN ON` on one and `CONNECT <me> <other>` on the other, then type on
either data port. The [two-station example](#a-two-station-session) shows what both hosts see.

## The VARA-style command port

**Framing.** Send one command per line, ended by `\r`, `\n` or `\r\n`. Empty lines are ignored.
coppad ends every line it sends with a bare `\r`, as VARA does. On connect coppad speaks first,
with `VERSION Coppa 0.17.0`. A line longer than 4096 bytes, or one that is not valid UTF-8,
closes the connection.

**Replies and pushed lines.** Each command gets exactly one reply, sent only to the client that
sent it. Every other line coppad sends (`PTT`, `CONNECTED`, `BUFFER`, ...) goes to every
command-port client, with one exception: the `DISCONNECTED` that refuses a `CONNECT` because a
session already exists goes only to the client that dialled. Replies stay in the order you sent
the commands, but they can queue behind a transmission, so wait for each reply instead of counting
on a fixed delay.

### Commands

| You send | coppad replies | Effect |
|---|---|---|
| `VERSION` | `VERSION Coppa 0.17.0` | none |
| `VERSIONINFO` (coppa extension) | `VERSIONINFO crate_version=0.17.0 air_protocol_version=1 host_api_version=1`; `WRONG` with any argument | none; see [Version discovery](#version-discovery) |
| `MYCALL <call> [<call> ...]` | `OK` for one to five valid callsigns, otherwise `WRONG` | replaces the daemon-wide list; first identifies transmissions, all answer inbound calls; CONNECTED names the dialled call |
| `RETRIES <n>` or `RETRIES=<n>` | `OK` for 0-20, otherwise `WRONG` | per-client count of additional connect requests on later dials; resets on client disconnect. Unset, a dial makes 3 additional requests while the speed level is automatic, so it can fall back to the low-rate floor; with a pinned speed level it makes none |
| `BUSY` | `BUSY ON` or `BUSY OFF` | reliable reply with the current channel state |
| `LISTEN ON` / `LISTEN OFF` | `OK`; `WRONG` for any other argument | answer inbound calls, or stop; coppad starts with listening off unless `[host] listen_on_start = true`. Every WebSocket client gets a `listening` message when the switch changes. A crossed call is still answered (below) |
| `CONNECT <me> <target> [via ...]` | `OK`, then `CONNECTED <caller> <callee> <bw>` or `DISCONNECTED` | dials `<target>`; `<me>` and `via` are ignored, the daemon's own callsign is used; one argument gets `WRONG` |
| `DISCONNECT` | `OK`, then `DISCONNECTED` once queued data is acknowledged | ends the session; with no session, `OK` and nothing else |
| `ABORT` | `OK`, then `DISCONNECTED` at once | ends the session or a pending dial, drops queued data, sends no DISCONNECT frame; with no session, `OK` and nothing else |
| `BW500`, `BW2300`, `BW2750`, `COMPRESSION <anything>` | `OK` | none; `[engine] profile` sets the waveform |
| `TUNE [seconds]` | `OK`, then `PTT ON`, `PTT OFF` | coppa extension: two-tone calibration (450 + 700 Hz on HF_NARROW, 700 + 1900 Hz otherwise), default 10 s; still `OK` when coppad cannot transmit; a failed key-down logs ERROR and sends no `PTT ON` or audio |
| `CWID ON` / `CWID OFF` | `OK`; `WRONG` when `[station_id] cwid` locks the state (`"always"` refuses `OFF`, `"never"` refuses `ON`), or for any other argument | turns the closing Morse ID on or off for the whole daemon; the ID follows the DISCONNECT frame of a session this station ends; [OPERATING.md](OPERATING.md#morse-cw-id-at-session-end) has the exceptions |
| `FREQ` / `FREQ <hz>` | `FREQ <hz>`, a fresh reading from the rig; `WRONG` with no rigctld or TCI frequency source, no clean answer, or a refused set | coppa extension, needs `[radio] ptt_method = "rigctld"` or `"tci"` for reads; `<hz>` (decimal Hz) sets it first. Sets require rigctld and are off unless `[radio] host_rig_control = true`; [OPERATING.md](OPERATING.md#rig-frequency-and-mode-from-a-host-freq-mode) lists every refusal |
| `MODE` / `MODE <name>` | `MODE <token>`, the rig's own token (`USB`, `PKTLSB`, `CW`, ...); `WRONG` as for `FREQ` | coppa extension: reads the rig's mode; `<name>` is `USB`, `LSB`, `PKTUSB` or `PKTLSB` (any case) and sets it first under the same rules as `FREQ <hz>`; any other name gets `WRONG` |
| anything else, including `PUBLIC`, `CHAT`, `CQFRAME`, `WINLINK SESSION`, `P2P SESSION`, `CLEANTXBUFFER`, `BW9999` | `WRONG` | none |

- A `CONNECT` to a valid `<target>` while a session exists (connecting or connected) gets `OK`
  and then `DISCONNECTED`, to the dialling client only. Send `DISCONNECT` first.
- A `CONNECT` with no valid callsign set, or with an invalid `<target>`, gets `OK` and then
  `DISCONNECTED` at once. That `DISCONNECTED` goes to every command-port client, and every
  WebSocket client gets a `session` message with `"state":"disconnected"`. An invalid `<target>`
  is refused this way even while a session exists, and that session stays up.
- When the session is a pending inbound attempt (after `PENDING`), `DISCONNECT` and `ABORT` push
  `CANCELPENDING` before `DISCONNECTED`.
- `LISTEN OFF` ends a pending inbound attempt with `CANCELPENDING` and leaves an established
  session or an outbound dial alone (COP-172). ARDOP `LISTEN FALSE` does the same on the ARDOP
  port, in that port's vocabulary: after the `LISTEN FALSE` echo the host gets `DISCONNECTED`
  and `NEWSTATE DISC ` (COP-247; [ARDOP.md](ARDOP.md)).
- `DISCONNECT` sends what the host already queued, waits for each frame's ACK, and only then
  ends the session ([OPERATING.md](OPERATING.md#ending-a-session-disconnect)).
- A crossed call (COP-210) is the one connect request coppad answers with `LISTEN OFF`. It
  happens when coppad is dialling a station and receives a connect request from that same
  station. If coppad's callsign sorts after the caller's (plain byte order), coppad drops its own
  dial and answers, because the call is its host's own. That host sees no `PENDING`. It gets
  `CONNECTED` for its own `CONNECT`, or `DISCONNECTED`, not `CANCELPENDING`, if the handshake
  fails. The station whose callsign sorts first keeps dialling and ignores the crossed request.

### Version discovery

coppad and `coppa-ffi` report four version numbers, each with its own meaning (COP-178):

| Field | Meaning | Changes when |
|---|---|---|
| `crate_version` | the coppa release, a semver string such as `0.12.0` | every release |
| `air_protocol_version` | the on-air protocol ([SPEC.md §0.3](SPEC.md)); stations interoperate only when it matches | an incompatible change to a frozen frame field, FEC parameter or session message |
| `host_api_version` | the host-facing contract on this page: TCP commands, WebSocket messages and the C FFI's semantics | an incompatible change to an existing command, field or message |
| C ABI (`coppa_abi_version()`) | the C binary interface ([ABI decision](DECISIONS/2026-11-03-c-abi-versioning.md)) | major: an exported function, struct layout or constant changes; minor: an addition |

Host-API version 1 permits additive changes: new commands, new response fields, new message
types. A client must ignore key/value pairs and JSON fields it does not know. An incompatible
change to an existing command, field or message increments `host_api_version`.

On the command port the greeting and `VERSION` keep their old shape; `VERSIONINFO` is an opt-in
query with no arguments. Each line below ends with a bare `\r`:

```text
server greeting: VERSION Coppa 0.17.0\r
client: VERSION\r
server: VERSION Coppa 0.17.0\r
client: VERSIONINFO\r
server: VERSIONINFO crate_version=0.17.0 air_protocol_version=1 host_api_version=1\r
client: VERSIONINFO extra\r
server: WRONG\r
```

Each query gets exactly one reply, with no `OK` after it and no unsolicited version line.
`crate_version` is a semver string; the protocol fields are unsigned decimal integers. A coppad
older than 0.12.0 answers `WRONG` to `VERSIONINFO`: treat that as "detailed version discovery
unavailable", not as a version. The WebSocket `hello` carries the same three fields (see
[Handshake](#handshake)), and the C FFI has `coppa_version()`, `coppa_air_protocol_version()`,
`coppa_host_api_version()` and `coppa_abi_version()`; the two middle ones need C ABI 1.1.

### Lines coppad pushes

| Line | When |
|---|---|
| `VERSION Coppa <version>` | on connect, and in reply to `VERSION` |
| `PENDING` | a listening coppad answered another station's connect request; ends in `CONNECTED` or `CANCELPENDING` ([OPERATING.md](OPERATING.md#inbound-connect-attempts)) |
| `CANCELPENDING` | that inbound attempt ended without `CONNECTED` |
| `CONNECTED <caller> <callee> <bw>` | a session is up, on both stations; the caller is always first; `<bw>` is the profile's occupied bandwidth in Hz (2400 for `HF_STANDARD`) |
| `DISCONNECTED` | the session ended, or a dial failed or was refused |
| `PTT ON` / `PTT OFF` | after accepted key-down and on release, for every transmission, ACKs included; a failed key-down sends no `PTT ON` and no frame audio (see [Health check](OPERATING.md#health-check)) |
| `BUFFER <n>` | bytes the other station has not yet acknowledged; falls on the peer's ACK, not on PTT release ([OPERATING.md](OPERATING.md#connected-sessions-delivery-and-buffer)) |
| `BUSY ON` / `BUSY OFF` | channel occupancy changed and held for 250 ms ([OPERATING.md](OPERATING.md#busy-lines-on-the-command-port)) |
| `SNR <n>` | after each decoded frame |
| `IAMALIVE` | every 60 s, from one daemon-wide timer |

### Limits and timing

- 16 clients at once on each port. A 17th command connection is closed with no greeting.
- On the data port, a connection whose host has closed its sending side (a full close or a
  half-close) keeps its slot and can still receive data until a new connection needs the slot.
  When the port is full, coppad closes the oldest such connection to make room. It may discard
  bytes still queued for that connection if the writer stalls. If all 16 hosts are still
  sending, each excess connection is closed within about 1 s of arrival, even during a burst.
  When the waiting queue fills, further connections close immediately.
- coppad queues up to 1024 lines for each client. Once 64 are waiting it drops `BUSY` and `SNR`
  for that client (the next change sends a fresh value). At 1024 it closes the connection
  ([OPERATING.md](OPERATING.md#host-clients-that-stop-reading)). Every other line reaches a
  client or ends its connection.
- An unanswered `CONNECT` ends in `DISCONNECTED` 30-35 s after the last connect request is
  keyed. The timeout is 30 s and coppad checks for it every 5 s. With `RETRIES` unset and an
  automatic speed level a dial keys four requests. It ends about 70 s after the first request
  when the caller's callsign sorts before the target's. A caller whose callsign sorts after the
  target's staggers its repeats (below), so its dial ends about two minutes (120-125 s) after the
  first request. Both figures come from the [walkthrough](#try-it-with-nc)'s dial, run in both
  directions and timed against a debug coppad with no audio
  ([How this was verified](#how-this-was-verified)).
- `RETRIES` spaces repeats at least the larger of twice the request airtime plus two
  turnarounds, or 5 s (COP-172). With an automatic speed level the spacing also covers the
  station-ID frames, and an unstaggered dial's two OFDM requests go about 8 s apart. In Auto the
  third and later requests go on the low-rate floor, each at least 19 s plus one station-ID frame
  apart at a 500 ms turnaround (COP-202). Repeats stop 300 s after the first request.
- With an automatic speed level, a caller whose callsign sorts after the target's waits one more
  retry interval plus one floor response window (19 s at a 500 ms turnaround) after each request
  it sends on OFDM, on every dial (COP-210). It then hears the target if both dial at once. The
  extra wait stops once a request has gone on the floor. A pinned speed level never staggers.
- coppad logs an unknown command word once per client, for up to 64 different words, and then
  stops logging new ones. Every unknown command still gets `WRONG`.
- [BPQ.md](BPQ.md) covers scanning gateways and their measured limits.
- On the listening side, `PENDING` arrives first and `CONNECTED` a second or two after the
  dialler's `CONNECTED`. Do not expect `CONNECTED` first.

## How coppa differs from VARA

This list compares coppa only with the lines of EA5HVK's "VARA Protocol Native TNC Commands"
(February 2022) quoted in [the 2026-09-05 host-API review](reviews/2026-09-05-dim-C-host-apis.md).
Nobody has run coppa against real VARA. For a command that document does not cover (`PUBLIC`,
`CWID`, `CLEANTXBUFFER`), the table above says what coppa does and claims nothing about VARA.

- **The waveform.** Only the TCP interface is VARA-style. A VARA station cannot hear coppa.
- **`MYCALL`.** VARA documents up to five callsigns (`MYCALL Call1 ... Call5`). coppa answers all listed callsigns. The list is daemon-wide, not per client.
- **`CONNECT Source Destination`.** coppa ignores `Source` and dials from the daemon's callsign.
- **`BW500|BW2300|BW2750` and `COMPRESSION OFF|TEXT|FILES`.** Both get `OK`, as in VARA, but
  change nothing. `[engine] profile` chooses the waveform, so match it on both stations.
- **`CHAT ON|OFF`, `CQFRAME`, `WINLINK SESSION`, `P2P SESSION`.** coppa answers `WRONG` and does
  nothing. Pat treats `WRONG` as a no-op.
- **`CONNECTED Source Destination BW`.** coppa sends the same three fields; `BW` is the coppa
  profile's occupied bandwidth in Hz (2400 for `HF_STANDARD`, 5600 for `VHF_FAST`), not 500, 2300
  or 2750.
- **Signal reports.** VARA documents `SN value`, sent only with `CHAT ON`. coppa never sends it;
  it sends its own `SNR <n>` after each decoded frame.
- **Lines coppa never sends:** `REGISTERED`, `LINK REGISTERED|UNREGISTERED`,
  `MISSING SOUNDCARD`, `CQFRAME`.
- **`TUNE [seconds]`** is a coppa extension for setting TX level. It uses 450 + 700 Hz on `HF_NARROW` and 700 + 1900 Hz on other profiles. The WebSocket `tune` request can select an explicit 300–3000 Hz single tone; its status reply advertises the dashboard default in optional `tune_single_hz` (575 on `HF_NARROW`, 1500 otherwise).

Where the document and coppa agree: `DISCONNECT` waits for the TX buffer to empty, `ABORT` is a
dirty disconnect, `IAMALIVE` comes every 60 s, `BUFFER` falls when bytes are acknowledged,
`PENDING`/`CANCELPENDING`, `BUSY ON|OFF`, `PTT ON|OFF`, and `OK`/`WRONG` replies.

## The data port

- **Raw bytes.** No greeting, no framing, no escaping. A client that connects and reads gets
  nothing until data arrives. (The ARDOP data port, by contrast, is length-prefixed; see
  [ARDOP.md](ARDOP.md#the-data-port).)
- **A write is not a frame.** coppad reads up to 4096 bytes at a time and adds them to the
  session's queue. It cuts the queue into frames that fit the current speed level and sends one
  at a time, each acknowledged by the other station. The command port's `BUFFER` shows the
  bytes not yet acknowledged.
- **No session, no transmission.** Bytes written when no session is established are dropped,
  and coppad logs `No established session; host data dropped, not transmitted`. Setting
  `[host] sessionless_tx_enabled = true` sends them as sessionless frames instead, which lets
  any data-port client key the transmitter.
- **Received data goes to everyone.** Every data-port client and every WebSocket client (as a
  `data` message) gets each received byte once, in order.
- **Connections are not paired.** coppad has one session. Command-port and data-port
  connections are independent, and bytes from any data client join that one session.
- **Slow readers.** coppad keeps every received payload. A client with 1024 payloads waiting is
  disconnected; its command connection stays up
  ([OPERATING.md](OPERATING.md#host-clients-that-stop-reading)).
- **Half-close.** A host that shuts down its sending side still receives data. On a full port
  its connection is the first to be closed (see "Limits and timing").

### A two-station session

Captured with a raw-socket driver on both stations' command and data ports, two release
coppads on the repo's userspace audio loop (`tools/pat-loop`), at `b9fdb8d`. Station A is
N1CALL and dials; station B is N0CALL and has sent `LISTEN ON`. Times are seconds from the
start; `BUSY` and `SNR` lines are left out.

```text
1.7  A -> CONNECT N1CALL N0CALL      1.7  A <- OK     1.8  A <- PTT ON
4.7  B <- PENDING                    4.8  A <- PTT OFF
8.1  A <- CONNECTED N1CALL N0CALL 2400     10.1 B <- CONNECTED N1CALL N0CALL 2400
11.2 A (data) -> "Hello N0CALL, this is N1CALL\r"     11.2 A <- BUFFER 29
12.8 B (data) <- "Hello N0CALL, this is N1CALL\r"     14.8 A <- BUFFER 0   (after B's ACK)
16.9 B (data) -> "73 N1CALL from N0CALL\r"            16.9 B <- BUFFER 22
18.5 A (data) <- "73 N1CALL from N0CALL\r"            20.5 B <- BUFFER 0
20.5 A -> DISCONNECT     20.5 A <- OK     20.7 A <- DISCONNECTED     22.2 B <- DISCONNECTED
```

## Session rules for every interface

- **One session at a time.** While one exists, a dial from any host is refused and other
  stations' connect requests go unanswered (a crossed call from the station being dialled is
  answered; see [Commands](#commands))
  ([OPERATING.md](OPERATING.md#connected-sessions-delivery-and-buffer)). A connect request from
  the connected station itself, 30 s or more after the session connected, means that station
  restarted: the host gets `DISCONNECTED`, then `PENDING`, then `CONNECTED`. An idle session
  ends with `DISCONNECTED` once coppad has heard nothing from the other station for 180 s, and
  no data from it for 375 s ([ADR-015](adr/015-cop271-session-restart-and-idle-liveness.md)).
- **Listening starts off** unless `[host] listen_on_start = true`. VARA `LISTEN ON`, ARDOP
  `LISTEN TRUE` or the WebSocket `listen` request turns it on. It is one switch for the whole
  daemon, and the last host to change it wins. A value set by a host lasts until coppad
  restarts, which returns to `listen_on_start`. Calls are answered only while a callsign is set.
  While listening is off, coppad ignores every connect request except a crossed call
  ([Commands](#commands)).
- **VARA and ARDOP share the session.** A dial from one surface is refused while the other
  holds the link ([ARDOP.md](ARDOP.md#busy-semantics-one-transmitter-two-interfaces)).
- **Delivery.** Connected-session data is acknowledged and resent if lost; the other host gets
  every byte once, in order. Once a frame has used its 5 retransmissions, coppad holds the link
  for as long as the other station stays decodable, and ends the session only after 180 s with
  no sign of it ([OPERATING.md](OPERATING.md#connected-sessions-delivery-and-buffer)). A held
  session shows a `BUFFER` count that does not move.
- **Ending.** `DISCONNECT` drains the queue first; `ABORT` does not
  ([OPERATING.md](OPERATING.md#ending-a-session-disconnect)).
- **Inbound attempts.** `PENDING`, then `CONNECTED` or `CANCELPENDING`
  ([OPERATING.md](OPERATING.md#inbound-connect-attempts)).

## The WebSocket API

The WebSocket port speaks JSON text frames, one message per frame. The message types are
generated from the code into [schema/websocket-protocol-v1.json](schema/websocket-protocol-v1.json),
and a unit test keeps the two in step. Setting the token and the allowed origins is covered in
[OPERATING.md](OPERATING.md#websocket-access); this section covers what a client sees.

### Handshake

Present the token as `Authorization: Bearer <token>` or as `?token=<token>` in the URL (browser
JavaScript can only use the query form). The path is not checked.

| Request | Response |
|---|---|
| Upgrade with no token, or a wrong one | `401 Unauthorized`, `www-authenticate: Bearer` |
| Upgrade with the token given twice, once wrong (`?token=<good>&token=bad`) | `401` |
| Upgrade with the right token and an `Origin` not in `websocket_allowed_origins` | `403 Forbidden` |
| Upgrade with the right token and an `Origin` equal to the address and port the connection reached, with `[host] websocket_allow_address_origin = true` | `101 Switching Protocols` |
| Upgrade with the right token and no `Origin` (a script) | `101 Switching Protocols` |
| Plain `GET /` or `GET /index.html` | `200` with the operator page, no token needed |
| Plain `GET /nope` | `404 Not Found` |
| Plain `POST /` | `405 Method Not Allowed` |

After `101` the first frame is:

```json
{"type":"hello","version":1,"server":"coppa 0.12.0","crate_version":"0.12.0","air_protocol_version":1,"host_api_version":1}
```

`crate_version` (string), `air_protocol_version` and `host_api_version` (unsigned integers) are
the separate versions described in [Version discovery](#version-discovery). `version` is the
legacy alias of `host_api_version`, and `server` is human-readable text, not for parsing. The
`hello` is sent only after a successful handshake: a refused upgrade (`401`, `403`) gets no
`hello`, and there is no unauthenticated discovery route. A coppad older than 0.12.0 sends only
`version` and `server`; a missing field means unknown, not zero. Ignore fields you do not know.

### Requests

Any request may carry an unsigned integer `id`. A request with an `id` gets exactly one reply
with that `id`: `ack`, `status`, `chat_history` or `error`. An `ack` means accepted, not done. A
request without an `id` gets no `ack`. A `status` or `chat_history` request is still answered and
a rejected request still gets an `error`, all without an `id`; every other request is accepted
silently.

| Request | Reply | Notes |
|---|---|---|
| `{"type":"mycall","callsign":"N1CALL","id":1}` | `{"type":"ack","id":1}` | becomes the line `MYCALL N1CALL`; the ack does not mean the callsign is valid (coppad checks it later and only logs a warning) |
| `{"type":"connect","source":"N1CALL","destination":"N0CALL","id":2}` | `ack` | `source` is ignored; the outcome arrives as a `session` message. From 0.20.0, a dial refused because another session holds the link gets an `error` with this `id` in place of the `ack`, naming the station that holds it: `{"type":"error","message":"The link is busy: a session with W1AW holds it; disconnect first","id":2}`. If the link was taken between that check and the dial, the `ack` arrives and then the same `error` without an `id` |
| `{"type":"disconnect","id":3}` | `ack` | then `session` with `"state":"disconnected"` if a session existed; with none, only the `ack` |
| `{"type":"send","data":"hello","id":4}` | `ack` | `encoding` is `utf8` (the default) or `base64`; bad base64 gets `error`; with no session the bytes are dropped after the ack |
| `{"type":"status","id":5}` | `{"type":"status","id":5,"connected":false,"cp_desync_episodes":0}` | `remote_call` appears while a session exists; `snr`, `level` and `cfo` describe the last decoded frame and stay after a session ends; `short_cp_ok` appears when `[engine] cp_gate_enabled` is on; from 0.17.0, `phy_mode` is `{"tx":..,"rx":..}`, each `null`, `"floor"` or `"ofdm:<level>"`: the waveform of the last session frame keyed and of the last session frame a session handler accepted, both `null` with no session; from 0.20.0, `listening` is `true` while coppad answers inbound calls (absent means unknown, not `false`); from 0.22.0, `files` lists live file transfers and is absent when there are none (see [Files](#files)) |
| `{"type":"spectrum","enabled":true,"id":6}` | `ack` | opt in to (or, with `false`, out of) `spectrum` messages |
| `{"type":"audio_level","enabled":true,"id":7}` | `ack` | the same for `audio_level` |
| `{"type":"log","enabled":true,"id":8}` | `ack` | the same for `log` |
| `{"type":"chat","text":"hello","id":9}` | `ack` | 1 to 512 UTF-8 bytes with at least one non-space character; needs a session whose peer accepts chat; the message itself arrives as a `chat` push with `"state":"sending"` |
| `{"type":"chat_history","id":10}` | `{"type":"chat_history","id":10,"messages":[...]}` | the last 100 chat messages since coppad started, oldest first |
| `{"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg==","id":20}` | `ack` | from 0.22.0; `data` is always base64, 1 to 65,536 bytes once decoded (at most 87,384 base64 characters); coppad computes the size and SHA-256 and sanitises `name`; needs a session whose peer accepts chat and no other outgoing transfer; the offer arrives as a `file_offer` push with `"state":"offered"` |
| `{"type":"file_accept","transfer_id":4,"id":5}` | `ack` | from 0.22.0; accepts an incoming offer that is still waiting |
| `{"type":"file_decline","transfer_id":4,"id":6}` | `ack` | from 0.22.0; declines an incoming offer that is still waiting |
| `{"type":"file_cancel","transfer_id":1,"id":7}` | `ack` | from 0.22.0; stops a live transfer in either direction or withdraws this station's own offer; on a waiting incoming offer it acts as `file_decline` |
| `{"type":"monitor","enabled":true,"id":11}` | `ack` | opt in to (or, with `false`, out of) `monitor` messages; from 0.19.0, see [Channel monitor](#channel-monitor) |
| `{"type":"listen","enabled":true,"id":12}` | `ack` | from 0.20.0; turns answering inbound calls on or off for the whole daemon, as VARA `LISTEN ON`/`OFF` does. `false` also ends a pending inbound attempt (VARA hosts get `CANCELPENDING`, ARDOP hosts `DISCONNECTED` and `NEWSTATE DISC `). Every client, the requester included, then gets a `listening` message; repeating the current value gets only the `ack` |

Anything else gets an `error`, with the request's `id` if it had one, for example
`{"type":"error","message":"Invalid message: unknown variant ...","id":9}`. Binary frames are
ignored.

### Messages coppad sends

| Message | When | Delivery |
|---|---|---|
| `hello` | first frame after the handshake | direct |
| `ack`, `status`, `error` | replies to requests | direct |
| `session` | `"state":"connected"` with `remote_call`, or `"state":"disconnected"` | reliable |
| `data` | received session data, with `encoding` `utf8` or `base64`, every byte kept | reliable |
| `ptt`, `busy`, `snr`, `level` | PTT edges, channel occupancy, SNR in dB, speed level | reliable |
| `phy_mode` | from 0.17.0, `tx` or `rx` of `status.phy_mode` changed (within one 500 ms tick, and at once when the session ends), e.g. `{"type":"phy_mode","tx":"floor","rx":null}` | reliable |
| `heard` | a full snapshot of up to 32 recent stations: session peers plus stations whose station-ID beacons were received (with the beacon's grid, when it carried one) | reliable |
| `chat` | a message this station queued (`"direction":"out"`) or received (`"direction":"in"`) | reliable |
| `chat_receipt` | an outgoing message's `"state"` became `delivered` or `failed` (`reason` with `failed`) | reliable |
| `file_offer` | from 0.22.0, this station queued an offer (`"direction":"out"`), refused a `file_offer` request after its `ack` (`"state":"failed"` with `reason`), or received an offer (`"direction":"in"`) | reliable |
| `file_state` | a transfer became `accepted` or reached a final state: `delivered` (sender), `complete` (receiver), `declined`, `unanswered`, `cancelled` or `failed` (`reason` with every final state except `delivered` and `complete`) | reliable |
| `file_progress` | the sender's peer acknowledged more file bytes (`"direction":"out"`), or the receiver got more (`"direction":"in"`); at most one per segment | reliable |
| `file_complete` | the receiver has every byte and the SHA-256 matches; carries the whole file as base64 | reliable |
| `listening` | from 0.20.0, the daemon-wide listening switch changed, by any host (VARA, ARDOP or WebSocket), e.g. `{"type":"listening","state":true}` | reliable |
| `error` without `id` | from 0.20.0, a `connect` this client sent was acked and then refused because the link was taken in between; only that client gets it | reliable |
| `spectrum`, `audio_level`, `log`, `monitor` | only after the client opts in | lossy |
| `decode_fail` | a cumulative count, at most every 500 ms | lossy |

Part of a two-station session driven only over WebSocket: two release coppads on the repo's
audio loop at `b9fdb8d`, with `ptt`, `busy`, `snr`, `level` and `heard` messages left out. B had
sent `LISTEN ON` on its VARA command port first. This run predates the WebSocket `listen`
request (0.20.0); a dashboard-only station now sends `{"type":"listen","enabled":true}` instead.

```text
A -> {"type":"connect","source":"N1CALL","destination":"N0CALL","id":3}
A <- {"type":"ack","id":3}
A <- {"type":"session","state":"connected","remote_call":"N0CALL"}
B <- {"type":"session","state":"connected","remote_call":"N1CALL"}
A -> {"type":"send","data":"Hello N0CALL over WebSocket","id":4}     A <- {"type":"ack","id":4}
B <- {"type":"data","data":"Hello N0CALL over WebSocket","encoding":"utf8"}
A -> {"type":"disconnect","id":7}   A <- {"type":"ack","id":7}
A <- {"type":"session","state":"disconnected"}   B <- {"type":"session","state":"disconnected"}
```

Chat (COP-121) needs coppad 0.11.0 or later with `[host] websocket_enabled = true` on both
stations; `status` carries `"chat":true` while such a session is up. Message ids are per station.
A chat between VK3ABC (A) and W1AW (B):

```text
A -> {"type":"chat","text":"Good morning, 5/9 here","id":12}
A <- {"type":"ack","id":12}
A <- {"type":"chat","message_id":7,"direction":"out","text":"Good morning, 5/9 here","remote_call":"W1AW","timestamp_ms":1762600921000,"state":"sending"}
B <- {"type":"chat","message_id":3,"direction":"in","text":"Good morning, 5/9 here","remote_call":"VK3ABC","timestamp_ms":1762600923400,"state":"received"}
A <- {"type":"chat_receipt","message_id":7,"state":"delivered","timestamp_ms":1762600926700}
A -> {"type":"chat_history","id":17}
A <- {"type":"chat_history","id":17,"messages":[{"message_id":7,"direction":"out","text":"Good morning, 5/9 here","remote_call":"W1AW","timestamp_ms":1762600921000,"state":"delivered"}]}
```

`delivered` means the peer's coppad acknowledged the message, not that someone read it. A message
still unacknowledged when the session ends gets `"state":"failed"` with a `reason`. The refusal
and failure reasons are listed in [OPERATING.md](OPERATING.md#chat).

#### Files

File transfer (COP-280) needs coppad 0.22.0 or later with `[host] websocket_enabled = true` on
both stations, the same condition as chat: `status.chat` is `true`. A station sends one file of
1 to 65,536 bytes to its session peer, and the peer's client accepts or declines it. Transfer ids
are per station, like chat's `message_id`: A's `transfer_id` 1 and B's `transfer_id` 4 below are
the same file. An accepted transfer between VK3ABC (A) and W1AW (B):

```text
A -> {"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg==","id":20}
A <- {"type":"ack","id":20}
A <- {"type":"file_offer","request_id":20,"transfer_id":1,"direction":"out","name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"W1AW","timestamp_ms":1766455200000,"state":"offered"}
B <- {"type":"file_offer","transfer_id":4,"direction":"in","name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"VK3ABC","timestamp_ms":1766455202400,"state":"offered"}
B -> {"type":"file_accept","transfer_id":4,"id":5}
B <- {"type":"ack","id":5}
B <- {"type":"file_state","transfer_id":4,"direction":"in","state":"accepted","timestamp_ms":1766455210000}
A <- {"type":"file_state","transfer_id":1,"direction":"out","state":"accepted","timestamp_ms":1766455213100}
B <- {"type":"file_progress","transfer_id":4,"direction":"in","bytes":13,"size":13}
B <- {"type":"file_complete","transfer_id":4,"name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","data":"NzMgZGUgVkszQUJDCg==","encoding":"base64","remote_call":"VK3ABC","timestamp_ms":1766455216000}
B <- {"type":"file_state","transfer_id":4,"direction":"in","state":"complete","timestamp_ms":1766455216000}
A <- {"type":"file_progress","transfer_id":1,"direction":"out","bytes":13,"size":13}
A <- {"type":"file_state","transfer_id":1,"direction":"out","state":"delivered","timestamp_ms":1766455218500}
```

If a `file_offer` request includes an `id`, the same client sees it as `request_id` on the
outgoing `file_offer` push, including a `failed` push for a refusal after the `ack`. Use it to
find the `transfer_id` for subsequent messages. Other clients and incoming peer offers omit
`request_id`, as do pushes for requests without an `id`.

Every transfer ends with exactly one `file_state` in a final state. `delivered` means the peer's
coppad acknowledged every byte; the SHA-256 check happens on the receiving station only.
`file_complete` goes once, to the clients connected at that moment, and coppad keeps no copy and
writes nothing to disk. The receiver shows the offered name after a fixed sanitising rule (SPEC
§23.9.2), never as a path.

`status` gains an optional `files` array while a transfer is live, so a client that connects
after an offer arrived can still answer it:

```text
B <- {"type":"status","id":9,"connected":true,"remote_call":"VK3ABC","cp_desync_episodes":0,"chat":true,"files":[{"transfer_id":4,"direction":"in","name":"report.txt","size":3000,"sha256":"<64 hex digits>","remote_call":"VK3ABC","state":"offered","bytes":0}]}
```

Limits:

- 65,536 bytes per file once decoded; a `file_offer` with more than 87,384 base64 characters is
  refused before decoding.
- One transfer each way per session at a time.
- An offer nobody answers ends as `unanswered` after 120 s on both stations. A 0.11.0 to 0.21.0
  peer skips file records without a word, so this timeout is the only sign of one.
- Any connected client can answer an offer. The first answer coppad processes wins, and a later
  one gets `No file offer with transfer_id 4 is waiting`.

The request errors, the states and every final-state `reason` are listed in
[OPERATING.md](OPERATING.md#files).

### Channel monitor

From 0.19.0, a client that sends `{"type":"monitor","enabled":true}` gets one `monitor` message
for every coppa frame this station decodes (`"direction":"rx"`) or keys (`"direction":"tx"`).
That includes frames sent between two other stations, so a client can follow a net and tell a
busy frequency from a dead one. Monitoring is per client: a client that has not opted in gets no
`monitor` message, and `{"type":"monitor","enabled":false}` stops the stream for that client only.
coppad transmits nothing because of it.

```text
-> {"type":"monitor","enabled":true,"id":11}
<- {"type":"ack","id":11}
<- {"type":"monitor","direction":"rx","timestamp_ms":1766612531000,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"data","waveform":"ofdm","speed_level":2,"snr_db":26,"payload_bytes":5,"text":"hello"}
<- {"type":"monitor","direction":"rx","timestamp_ms":1766612533400,"source":"W1AW","destination":"VK3ABC","ssid":0,"kind":"ack","waveform":"ofdm","speed_level":2,"snr_db":25,"payload_bytes":7}
-> {"type":"monitor","enabled":false,"id":12}
<- {"type":"ack","id":12}
```

The session `ack` above has 7 payload bytes, the transport `Ack` header, as coppad before 0.22.0
sends it. From 0.22.0 (COP-305), a session ACK that answers an OFDM frame also carries the
receiver's recommended speed level (SPEC §18.3), so it shows `"payload_bytes":8`. An ACK that
answers a floor frame stays at 7.

More examples:

```text
20 bytes that are not UTF-8 (no "text" key):
{"type":"monitor","direction":"rx","timestamp_ms":1766612540000,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"data","waveform":"ofdm","speed_level":2,"snr_db":24,"payload_bytes":20,"base64":"gIGCg4SFhoeIiYqLjI2Oj5CRkpM="}

This station's own station ID, prepended to a transmission:
{"type":"monitor","direction":"tx","timestamp_ms":1766612529000,"source":"N0CCC","destination":"N0CCC","ssid":0,"kind":"beacon","waveform":"ofdm","speed_level":1,"payload_bytes":8}

A floor keepalive between two other stations (no S/N, no level):
{"type":"monitor","direction":"rx","timestamp_ms":1766612600000,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"keepalive","waveform":"floor","payload_bytes":0}

A broadcast KISS datagram:
{"type":"monitor","direction":"rx","timestamp_ms":1766612642000,"source":"KD9XYZ","destination":"","ssid":0,"kind":"datagram","waveform":"ofdm","speed_level":3,"snr_db":18,"payload_bytes":2,"base64":"gsA="}

One of the 12 frames of a fade-protected burst this station sent:
{"type":"monitor","direction":"tx","timestamp_ms":1766612710000,"source":"VK3ABC","destination":"W1AW","ssid":0,"kind":"outer_data","waveform":"ofdm","speed_level":2,"payload_bytes":103}
```

| Field | Meaning |
|---|---|
| `direction` | `rx`: this station decoded the frame. `tx`: this station keyed it. |
| `timestamp_ms` | Unix epoch ms when coppad decoded the frame (`rx`) or keyed the transmission that carries it (`tx`). |
| `source`, `destination` | The MAC header callsigns. `destination` is `""` for a broadcast datagram. A beacon names its sender in both. |
| `ssid` | The MAC header SSID, 0 to 15. |
| `kind` | `data`, `ack`, `connect_req`, `connect_ack`, `connect_cfm`, `disconnect`, `beacon`, `keepalive`, `relay`, `datagram`, `outer_data` (one RS(12,6) fade-protection frame), `floor_fragment` or `floor_fragment_ack`. A client must ignore a kind it does not know. |
| `waveform` | `ofdm` or `floor`. A client must ignore a value it does not know. |
| `speed_level` | OFDM frames only: the level the transmitting station encoded at. Absent for floor frames. |
| `snr_db` | Received OFDM frames only: S/N in whole dB, rounded the way the `snr` push rounds it. Absent for `tx` and for floor frames. |
| `payload_bytes` | The bytes after the 14-byte MAC header. For `data`, the 7-byte transport header is excluded too, so the value equals the bytes the sending host wrote. |
| `text` or `base64` | Only on `data` and `datagram` with a non-empty payload. `text` when the payload is valid UTF-8, otherwise `base64`. Never both. The payload is the same bytes `payload_bytes` counts. |

There is one message per frame on the air. A retransmission is a new message, a fade-protected
burst is 12 `outer_data` messages, and this station's own station ID shows as a `tx` `beacon`
before the frames it was prepended to. For a fade-protected frame the message reports the frame
only; coppad does not rebuild another pair's block.

Not listed: frames with no MAC header (sessionless ARQ data and ACKs, CP-control frames, raw
non-ARQ chunks, TUNE and CW-ID tones) and frames whose payload failed to decode.

Delivery is lossy, like `spectrum`: a slow client skips messages and is never disconnected for
it. A client sees only frames decoded or keyed after it opts in; there is no history. A coppad
older than 0.19.0 answers the request with an `error` whose message starts with
`Invalid message:`.

In Rust (`coppa-host`, feature `websocket`) the request is `WsClientMessage::Monitor { enabled }`
and the message is `WsServerMessage::Monitor(MonitorFrame)`. `MonitorFrame` uses
`MonitorDirection`, `MonitorFrameKind` (non-exhaustive) and `MonitorWaveform` (non-exhaustive).
`MonitorFrame::set_content` fills `text` or `base64` from payload bytes. The schema is in
`docs/schema/websocket-protocol-v1.json`.

### Delivery and limits

- **Reliable** messages go through a queue of 256 for each client. A client that lets it fill is
  disconnected; it never silently misses a state or data message. After a reconnect, send
  `status`.
- **Lossy** messages share a 64-message broadcast channel that skips them for a slow client.
- A fade-protected burst is 12 `monitor` messages at once, and they share the 64-message
  broadcast channel with `spectrum`, `audio_level` and `log`. A client that also takes
  `spectrum` should read promptly, or it may skip some of a burst.
- `busy` and `snr` are reliable here but may be dropped on the VARA command port.
- 16 clients at once; 1 MiB per message; 256 KiB per frame.
- A file is at most 65,536 bytes (87,384 base64 characters in `file_offer`), one transfer each way
  per session; an unanswered offer ends after 120 s. See [Files](#files).

The field-by-field description, with more examples, is in
[OPERATING.md](OPERATING.md#dashboard-protocol-v1).

## KISS datagrams (OFDM modem)

Build with `kiss-tnc` and set `[host] kiss_enabled = true`. The `kiss_port` default
is 8100 on `bind_address`. One KISS port-0 data frame is one uncompressed OFDM
broadcast frame, received by peer KISS clients only. There is no ACK or retry.
See [RETICULUM.md](RETICULUM.md) for setup, size limits, timing and security.

## KISS (AFSK 1200 TNC mode)

`coppad --tnc` (always port 8001) or `coppa tnc --port N` runs a 1200-baud AFSK AX.25 TNC behind
a KISS TCP port. `coppa tnc --baud 9600` selects G3RUH with the same KISS contract.
This TNC mode is for bring-up and testing, and Pat's
VARA path does not use it. [TNC.md](TNC.md) covers building and running it.

- Standard KISS framing: `FEND` (`0xC0`) around each frame, `FESC TFEND` and `FESC TFESC` for
  escaped bytes.
- Only command byte `0x00` (port 0, data) carries frames. Commands `0x01` (TXDELAY), `0x02`
  (persistence), `0x03` (slot time) and `0x05` (full duplex) set the TNC's channel access for
  port 0; the most recent value from any client wins. See
  [TNC.md](TNC.md#channel-access). The OFDM datagram port (`[host] kiss_enabled`) accepts and
  ignores them.
- Send complete AX.25 frames without FCS. Ordinary AX.25 adds it on transmit,
  checks and strips it on receive. IL2P never adds or strips AX.25 FCS.
- AX.25 and Direwolf 1.7 IL2P are received automatically. `coppa tnc --il2p`
  selects maximum-FEC IL2P TX; the default and `coppad --tnc` transmit AX.25.
- Ordinary AX.25 supports the standard 256-byte information field. IL2P supports
  up to 1023 information bytes in lossless type-1 UI frames, or 1023 total AX.25
  bytes in transparent type 0. Invalid or oversized IL2P requests are dropped
  before PTT with `TNC frame cannot be encoded as IL2P; dropping frame`.
- If the KISS decoder passes a data frame to the TNC, the TNC drops it before PTT when it
  exceeds 1024 AX.25 bytes without FCS. This drop logs
  `TNC host frame is longer than 1024 bytes; dropped before PTT` and leaves the KISS
  connection open. A two-address type-1 UI frame uses 16 bytes for addresses, control and
  PID, leaving up to 1008 information bytes. The IL2P figures above are the codec's own
  limits. AGWPE counts its request body differently; see
  [its limits](#agwpe-connectionless-afsk-tnc).
- PTT stays keyed for at most 30 s per frame, the PTT tail included. A frame still playing
  at 30 s is cut with
  `TNC key-down reached the 30 s limit; rest of frame dropped` at ERROR and a PTT release
  attempted at the deadline, and one that finishes playing at the deadline attempts the
  release then. A refused release is logged at ERROR and retried every 5 ms; frames wait
  until it is accepted (COP-319, see [TNC.md](TNC.md#ptt-failures)).
- Direwolf 1.7 IL2P has Reed-Solomon FEC but no trailing CRC. Beyond-bound
  corruption is not always detectable. See [the interop record](testing/tnc-direwolf-il2p.md).
- Every client gets each decoded frame, unless it falls more than 64 frames behind: then it
  silently skips the oldest. Up to 16 clients.
- A frame whose pending bytes exceed 64 KiB is disconnected.
- No authentication. Keep it on loopback. A connection that starts like a web request is
  closed ([Security](#security)).

TCP read boundaries do not delimit KISS frames. The streaming server decoder holds a partial
frame, including an escape sequence split across reads, and forwards it only after its closing
`FEND` arrives (COP-138, COP-148). Unfinished input at EOF is discarded. The standalone
`kiss_decode` function likewise returns only frames closed by `FEND` (COP-148).

**Known defect** (see [LIMITATIONS.md](LIMITATIONS.md)):

- **Frames on a KISS port other than 0 are dropped**, even when they are data frames. A host
  that numbers its ports from 1 sends nothing.

## ARDOP and the C FFI

- **ARDOP:** command port 8515, length-prefixed data port 8516, its own command subset and busy
  rules. See [ARDOP.md](ARDOP.md).
- **C FFI:** to embed the modem in your own program instead of talking to coppad, link
  `coppa-ffi` (a cdylib and staticlib with streaming decode). The header is
  [crates/coppa-ffi/coppa.h](../crates/coppa-ffi/coppa.h); the
  [getting-started tutorial](tutorials/getting-started.md) has a C example.
  `coppa_air_protocol_version()` and `coppa_host_api_version()` (C ABI 1.1) return the same
  numbers as `VERSIONINFO` and the WebSocket `hello`, without a handle.

## Security

- The VARA-style, ARDOP, AGWPE and both KISS ports have **no authentication**. Anything that can open a TCP
  connection to them can key your transmitter. `bind_address` defaults to `127.0.0.1`; change it
  only on a trusted, firewalled network. To reach the dashboard from another host, set
  `websocket_bind_address` instead and leave `bind_address` on loopback (COP-303). The AFSK KISS
  and AGWPE ports use the packet TNC's own `--bind-address`.
- A web page cannot use these ports (COP-269). Each one closes a connection whose first bytes
  are `GET `, `HEAD `, `POST ` or `OPTIONS ` followed by a space, or `0x16 0x03` (a TLS
  handshake), before coppad acts on any byte of it, and logs
  `Refused a web request; closing the connection` with the port's name. These are the only
  requests a browser sends to a server that has not answered it.
- The WebSocket port needs the token on every handshake, whatever address it binds
  (`websocket_bind_address`, else `bind_address`). Over `ws://` on a non-loopback address the
  token crosses the network in clear text; coppad has no TLS.

A browser sends `GET`, `HEAD` or `POST` without the server's permission. For any other method
it first sends an `OPTIONS` preflight. These ports refuse `OPTIONS`, so no preflight succeeds
and `PUT`, `DELETE` or `PATCH` never arrives. A page's WebSocket opens with `GET`. An `https://`
URL pointed at a port sends a TLS handshake, which starts `0x16 0x03`.

The check reads only the first bytes of a connection, at most 8. It never sets a timer, so a
host can stay silent as long as it likes. A method must be uppercase and followed by a space.
`CONNECT W5AU K7XYZ`, `post 1`, `POSTX` and `GET` at the end of a line all pass. A KISS frame
(`0xC0`) or an AGWPE header (`0x00`) passes at its first byte. A refused connection gets no
reply. The VARA command port has already sent its `VERSION` greeting by then, because it sends
it on connect.

coppad logs one line for each refused connection. The line never holds the request's bytes:

```text
WARN coppa_host::web_guard: Refused a web request; closing the connection port="VARA command" kind="HTTP" peer=127.0.0.1:39540
```

- `port` is `VARA command`, `VARA data`, `ARDOP command`, `ARDOP data`, `KISS` or `AGWPE`. The
  OFDM datagram port and the AFSK TNC port both log `KISS`.
- `kind` is `HTTP` or `TLS`.
- `peer` is the client's address, or `unknown` when the socket cannot report it.

What the check does not cover:

- The VARA data port is a raw byte stream. A host whose first bytes on a new data connection
  are `GET`, `HEAD`, `POST` or `OPTIONS` followed by a space, or `0x16 0x03`, is refused. Send
  something else first. Later bytes are never checked.
- The ARDOP data port reads a 2-byte length first. A first frame of exactly 5,635 bytes (length
  `0x1603`) is refused. So is a first frame of 18,245, 18,501, 20,304 or 20,559 bytes whose
  payload begins `"T "`, `"AD "`, `"TIONS "` or `"ST "`.
- Until the first bytes rule a connection in or out, coppad holds up to 7 of them. A data-port
  host whose first write is exactly `P`, `GE`, `OPTION` or `0x16` has those bytes forwarded
  when its next byte arrives. No command port is affected, because a command runs only after
  its line ends.
- Any program on this machine can still connect and send commands. The ports still have no
  password.

No real browser was run against these ports. The tests send requests shaped like a browser's.

## How this was verified

At commit `b9fdb8d` (coppad 0.3.0), on Linux, with no radio, no sound card and no RF:

- The `nc` walkthrough ran with OpenBSD netcat 1.226 against a debug coppad; its output above
  is verbatim. The same bytes, sent from Python sockets to a featureless debug coppad started
  with only the two-line config above, gave the same output. Writing `hello` to the data port
  with no session logged the drop.
- COP-229 (main `d2bcc0a`, coppad 0.18.0 debug build, no audio): the walkthrough's dial, sent
  from a Python socket client, keyed requests at 0.8, 35.8, 70.4 and 90.9 s after `CONNECT` and
  got `DISCONNECTED` at 125.9 s. `N0CALL` dialling `N1CALL` keyed at 0.8, 9.3, 17.4 and 37.9 s
  and got `DISCONNECTED` at 70.9 s.
- COP-235 (main `9498632`, coppad 0.18.0 debug build, no audio): the walkthrough's dial again,
  sent from a Python socket client to four daemons at once. `N1CALL` dialling `N0CALL` keyed at
  2.0, 37.4, 72.0 and 92.5 s after `CONNECT` and got `DISCONNECTED` at 125.0 s, the same with
  `LISTEN OFF` as with `LISTEN ON`. `N0CALL` dialling `N1CALL` keyed at 2.2, 11.0, 19.2 and
  40.0 s and got `DISCONNECTED` at 74.9 s. Across this run, the other runs at `9498632` and
  the COP-229 run, the staggered dial ended 120.6-125.1 s after its first request and the
  unstaggered one 68.1-72.7 s. The end moves by up to 5 s between runs because coppad checks
  for timed-out sessions every 5 s.
- Every command-table row was sent over a raw socket and its reply recorded, including the
  16-client limit and the 4096-byte line limit. The `CQFRAME`, `COMPRESSION FILES`, two-callsign
  `MYCALL` and `BW500`/`BW2750` rows were re-checked against a debug coppad during COP-76.
- The two-station transcript and the WebSocket session came from two release coppads on the
  repo's userspace audio loop (`tools/pat-loop`), driven by raw-socket and WebSocket clients.
- Every handshake row came from a hand-written WebSocket client.
- COP-138 adds `kiss_datagram.rs` for byte-exact OFDM datagrams, split TCP writes, no local
  echo and VARA isolation. `split_tcp_write_reaches_tx_whole` guards the shared server fix.
  See [RETICULUM.md](RETICULUM.md) for the real RNS audio-loop run.
- Real Pat v1.0.0 completed Winlink sessions in both directions through the harness
  ([testing/pat-session.md](testing/pat-session.md#cop-76-run-record-2026-11-02)).

Not run: real VARA, ARDOP at this commit, the C FFI, real radios, a real browser.

### Session fade protection status

The WebSocket status reply's `link.fade_protection` is `"rs12-6"` when the
session negotiated erasure protection, and `"off"` otherwise. The field is
present whenever `link` is present. It reports the negotiated mode even if a
TX-duration guard sends an individual segment as a plain frame.
`link.fade_hold` separately reports the retransmission fallback state.
Configure the mode with `[session] fade_protection`; no host command changes it.

## AGWPE connectionless AFSK TNC

`coppa tnc --agw-port 8000` adds AGWPE to the TNC at `--baud 1200` (AFSK) or
`--baud 9600` (G3RUH), alongside KISS on 8001.
It is disabled by default. `--bind-address` selects both listeners' address,
defaulting to loopback. See [TNC setup and verification](TNC.md#optional-connectionless-agwpe).
There is no authentication. Reachable clients can key the transmitter.
A connection that starts like a web request is closed ([Security](#security)).

Packets have a 36-byte header followed by exactly DataLen body bytes. Offsets:
port at 0, ASCII command at 4, PID at 6, NUL-padded source callsign at 8..18,
destination at 18..28, little-endian u32 DataLen at 28..32. Remaining bytes
are reserved and replies set them to zero. Only wire port 0, shown as radio
port 1 in clients, is supported. Other ports are consumed without reply.

| Command | Behavior |
| --- | --- |
| `R` | Reply body little-endian u32 2005 followed by u32 127 |
| `G` | Reply `1;Port1 coppa AFSK 1200;` plus NUL at `--baud 1200`, or `1;Port1 coppa G3RUH 9600;` plus NUL at `--baud 9600` |
| `g` | Reply 12 bytes: on-air baud code (`00` at 1200, `03` at 9600), `FF`, then ten zeroes; unavailable traffic/timing statistics |
| `X` | Register source callsign; reply normalized source and one byte 01 on success, 00 on failure |
| `x` | Unregister source, no reply; idempotent |
| `k` | Toggle raw RX, initially off |
| `m` | Toggle UI monitoring, initially off |
| `M` | Build UI frame from source, destination, PID and body; no acknowledgement |
| `V` | As M, body starts with digipeater count then that many ten-byte callsigns |
| `K` | Raw TX, discard first body byte (the port prefix), transmit the remaining FCS-free AX.25 bytes unchanged: up to 1023 frame bytes, or 1007 information bytes in a two-address type-1 UI frame |
| `y` | Reply little-endian u32 pending-frame snapshot |

Callsigns are 1..6 ASCII alphanumerics with optional SSID 0..15, normalized to
uppercase. Sixteen distinct registrations are permitted per connection. Duplicates
succeed, including across clients. Registration is not required for TX or RX.
Commands `M` and `V` allow up to 256 information bytes, and paths of up to eight
digipeaters. Invalid transmit requests are consumed with a warning and never
transmitted. Empty raw payloads are invalid. AGWPE caps `DataLen` at 1024 bytes and
closes the connection if it is larger, before body allocation and without a reply or a
forwarded frame. Raw transmit command `K` uses one body byte for the port prefix,
leaving up to 1023 AX.25 frame bytes without FCS. A two-address type-1 UI frame can
therefore carry up to 1007 information bytes. For example, a port-0 `K` request whose
body is `00`, a 16-byte AX.25 UI header and 1007 information bytes has `DataLen = 1024`
and is forwarded as a 1023-byte frame with no acknowledgement. With 1008 information
bytes, `DataLen = 1025` closes the connection. KISS counts its 1024-byte limit on the
frame itself; see [KISS](#kiss-afsk-1200-tnc-mode).
Truncated EOF affects only that client. Unknown commands, including `P` and
connected-mode `C v c D d Y`, are consumed without reply.

Raw subscribers get `K` records with body zero plus the complete FCS-stripped
frame, including non-UI control types. UI subscribers get `U` records whose header
contains source, destination and PID. Their body is ASCII metadata followed by
binary information, CR and NUL, for example:
` 1:Fm N0CALL To APRS <UI pid=F0 Len=5 PF=0 >[12:34:56]` then CR, `hello`, CR, NUL.
Timestamps are UTC. Digipeater paths appear as ` Via A,B*`, with the last repeated
address marked. Command/response bits select P, F or PF. Malformed/non-UI frames
have no textual monitor record; raw subscribers still receive them. Toggles and
registrations reset on disconnect. Both subscriptions may be enabled together.

`y` counts the AGW TX channel plus all active/queued transmitter frames from either
host protocol, including the active PTT tail. It excludes KISS's own waiting
channel and partial/unaccepted AGW requests. Standalone adapters may supply their
own transmitter snapshot with `AgwServer::with_pending_frames`.

The server caps connections at 16, TX frames at 256, RX broadcast records at 64
and each client's outbound queue at 64. A full TX queue disconnects the offending
client. Replies and RX records wait up to five seconds for outbound space, so
pipelined requests and receive bursts reach a client that is reading. Writes time
out after five seconds; a client whose writes stay stalled is disconnected. Broadcast lag skips lost
records with a log; it never grows a queue. Partial requests survive interleaved RX.
Winlink Express packet and Outpost BBS connected sessions are unsupported. Real
UI-View interoperability and monitor formatting remain unverified with those clients.

HF_NARROW sessions require `[engine] profile = "HF_NARROW"` on both stations.
Host bandwidth commands are labels or no-ops and do not select the waveform.
The VARA-style `CONNECTED` line reports `450` for HF_NARROW.
