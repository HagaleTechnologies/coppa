# Operating Coppa

## What coppad reports at startup

`coppad`'s first log line names the build, and just before `Daemon ready` (or
`Daemon running degraded`) it states what startup actually did: the host
listeners, the audio devices it opened, and the PTT backend in control. A
build without `cpal-backend`, with the default config, logs:

```
INFO coppad: coppad - Coppa Daemon starting version="0.3.0" git_sha="f1dcac4a6ac6" features=none
INFO coppad: Daemon configuration loaded profile=HF_STANDARD preferred_hardware_rate=48000 ptt_method=none turnaround_ms=500
INFO coppad: Host listeners bind_address=127.0.0.1 vara_command=disabled vara_data=disabled ardop_command=not-built ardop_data=not-built websocket=not-built kiss=not-built
WARN coppad: Audio devices: none; this coppad was built without the cpal-backend feature, so it can neither receive nor transmit
INFO coppad: PTT method="none" active=none state="not controlled" guardian="not used"
INFO coppad: Daemon ready
```

A `cpal-backend,websocket` build with rigctld PTT and the VARA and WebSocket
servers on logs, before `Daemon ready`:

```
INFO coppad: Audio input started device="Default Audio Device (alsa:default)" hardware_rate=48000 engine_rate=48000
INFO coppad: Audio output started device="Default Audio Device (alsa:default)" hardware_rate=48000 engine_rate=48000
INFO coppad: Host listeners bind_address=127.0.0.1 vara_command=127.0.0.1:8300 vara_data=127.0.0.1:8301 ardop_command=disabled ardop_data=disabled websocket=127.0.0.1:8400 kiss=disabled
INFO coppad: Audio devices input="Default Audio Device (alsa:default)" output="Default Audio Device (alsa:default)" input_hardware_rate=48000 output_hardware_rate=48000 engine_rate=48000
INFO coppad: PTT method="rigctld 127.0.0.1:4532" active=rigctld state="released" guardian="running, pid 28849"
```

| Line | Field | Values |
|---|---|---|
| `Coppa Daemon starting` | `version` | The `coppad` version. |
| | `git_sha` | The commit HEAD pointed at when `coppad` was built (12 hex digits), or `unknown` for a build from a tree without `.git`. Packagers building from a tarball set `COPPA_GIT_SHA` (7-40 hex digits) at build time. It does not flag uncommitted changes. |
| | `features` | `coppa-daemon`'s cargo features in this build (`cpal-backend`, `gpio-ptt`, `kiss-tnc`, `mdns`, `serial-ptt`, `tci`, `websocket`), comma-separated, or `none`. |
| `Host listeners` | `bind_address` | `[host] bind_address`, the shared config value. The VARA-style, ARDOP and KISS ports always use it; WebSocket uses it unless `[host] websocket_bind_address` is set (COP-303). The per-listener fields below show the actual sockets. |
| | `vara_command`, `vara_data`, `ardop_command`, `ardop_data`, `websocket`, `kiss` | The bound `ip:port` (the real port when 0 is configured), `disabled`, or, `not-built` when the listener feature (`websocket`, `ardop` or `kiss-tnc`) is absent. The `websocket` port also serves the operator dashboard over plain HTTP at `GET /` (COP-79, COP-83; see [Operator dashboard](#operator-dashboard)) and answers `GET /health` (COP-140, see [Health check](#health-check)). |
| `Host listeners accept connections from other hosts; ...` (WARN) | `bind_address` | Logged once when any enabled listener is bound to a non-loopback address such as `0.0.0.0`, including a WebSocket listener on its own `websocket_bind_address`. Not logged when every enabled listener is on loopback. Exposed VARA-style, ARDOP and KISS ports have no authentication and let anyone who can reach them key the transmitter. WebSocket requires `websocket_token`; over `ws://` the token crosses the network in clear text. Use `bind_address = "127.0.0.1"` for local host programs. Expose WebSocket only on a trusted, firewalled network. |
| `mDNS advertisement` | `host`, `service`, `port`, `addresses` | Only with `[host] mdns_enabled = true` in an `mdns` build. The advertised host (`coppad.local.`), service instance (`coppad._coppa._tcp.local.`), bound WebSocket port, and `every non-loopback IPv4 address` (WebSocket bound to `"0.0.0.0"`), `every non-loopback address` (`"[::]"`) or the single bound address. See [Finding coppad on the network](#finding-coppad-on-the-network-mdns). |
| `mDNS name already in use on this network; ...` (WARN) | `original`, `new_name` | Another host answers for the name, so the responder renamed this daemon, for example to `coppad-2.local.`. Clients must use the new name. |
| `mDNS responder error` (WARN) | `error` | A socket or interface problem the responder hit after startup. |
| `Audio devices` | `input`, `output` | The device cpal opened, as its name and cpal id, for example `Default Audio Device (alsa:default)`. On ALSA, `default` is whatever PulseAudio, PipeWire or `.asoundrc` route it to; coppad cannot see further. A named device shows its own description and id. TCI audio shows `TCI <address>`. |
| `Audio input/output started` | `hardware_rate`, `engine_rate` | The opened stream rate and modem profile rate; they differ when Coppa resamples. |
| `Audio devices` | `input_hardware_rate`, `output_hardware_rate`, `engine_rate` | The effective input and output hardware rates and the modem profile rate. |
| `Audio devices: none; ...` (WARN) | | A build without `cpal-backend`: the daemon runs but moves no audio. |
| `PTT` | `method` | The configured method: `none`, `vox`, `rigctld <address>`, `serial <port> <dtr\|rts>`, `gpio <chip>:<line>`, `gpio <number> (sysfs)` for the deprecated sysfs form, `tci <address>`, or `cm108 <device> gpio <n>`. With `[radio] ptt_invert = true`, the gpio and cm108 forms end in ` inverted`, for example `gpio pinctrl-bcm2711:17 inverted`. |
| | `active` | The backend actually in control: `none`, `vox`, `rigctld`, `serial`, `gpio`, `cm108` or `tci`. An unreachable rigctld shows `active=none`. |
| | `state` | `released` (the startup release succeeded), `release failed: <error>`, or `not controlled` (none, VOX, or an unreachable rigctld, where coppad drives no PTT line). |
| | `guardian` | `running, pid <n>`, `failed to start: <error>`, `off ([radio] ptt_guardian = false)`, or `not used`. See [The PTT guardian](#the-ptt-guardian). |
| `PTT key-down failed. Frame dropped without playback` (ERROR) | `error` | The backend refused key-down after startup. The frame is not played, no `PTT ON` is sent, and coppad tries one immediate release. Three consecutive failures make `/health` report `fault: ptt`; see [Health check](#health-check). |
| `Recording received audio` | `directory`, `file`, `max_total_mb`, `max_file_minutes` | Only with `[recording] enabled = true`. The recording directory, the name of the first WAV file, and the two limits. Nothing is logged when recording is off. See [Recording received audio](#recording-received-audio). |

The `PTT` line is a WARN when PTT keeps the daemon from calling itself ready.
`--log-level warn` hides the INFO summary lines but not the WARN ones. Set
`NO_COLOR=1` when the log goes to a file or the journal, so each key stays next
to its `=`.

## Selecting a radio audio device

Run `coppa devices` with a `cpal-backend` build to see the host's audio device
names, IDs, and available input/output channel counts. Copy an ID into
`[audio] input_device_id` or `output_device_id` in `coppad.toml` for exact
selection. Leave the corresponding `input_device` or `output_device` name empty
when setting an ID. A name is a case-insensitive substring selector only when
it identifies one direction-capable device. If it matches several, startup
reports their IDs and fails; if an explicit ID is missing or has the wrong
direction, startup fails rather than using the default. IDs are host-specific
and can change when the audio host reconfigures devices.

`[audio] input_channel` and `output_channel` are zero-based and default to 0.
Set either to 1 to use the second lane of a stereo interface. Coppa keeps
modem audio mono: RX reads only the selected input lane; TX sends only to the
selected output lane and silences the others. An out-of-range channel or an
unsupported audio format is a startup error. `[audio] sample_rate` is the
preferred *hardware* rate, not the modem engine rate. If the selected device
cannot run that rate, Coppa chooses a supported `f32` rate nearest the engine
rate and converts the stream, reporting both effective hardware and engine
rates. The OFDM engine continues at its profile rate.

CLI `rx`/`listen` accept `--device-id` and `--input-channel`; `tx`/`tune`
accept `--device-id` and `--output-channel`; `tnc` accepts separate
`--input-device-id` and `--output-device-id` flags and both channel flags.
The legacy `--device` name option remains for a unique match. Warnings go to
stderr, including with `--quiet`, so decoded output on stdout stays clean.
The CLI reads a device *name* from `coppad.toml` (`[audio] input_device` and
`output_device`, see the CLI settings section of the getting-started guide),
but not the `_device_id` keys or the channel keys: pass `--device-id` and the
channel flag on the command line. A `--device-id` flag replaces any device
name from the file or `COPPA_DEVICE`.

## Connecting to an SDR over TCI

Build `coppad` with `--features tci`, then point it at the TCI server in
ExpertSDR3 or Thetis:

```toml
[audio]
backend = "tci"

[radio]
ptt_method = "tci"
tci_address = "127.0.0.1:40001"
```

One WebSocket carries RX audio, TX audio, PTT and frequency. coppad asks for
48000 Hz, `float32` mono and 50 ms TX buffering. It resamples when the server
confirms 8000, 12000 or 24000 Hz. It sends transmit audio only when the server
asks with `TX_CHRONO`; PTT lead, tail and `max_tx_duration_s` still apply.
`backend = "tci"` requires `ptt_method = "tci"`. With cpal audio and TCI PTT,
the radio uses its configured microphone input. The sound-card device selectors
are refused with TCI audio; `sample_rate` and channel selectors are ignored.
A host `FREQ` read asks the TCI server for a fresh VFO reading. Frequency sets
and `MODE` remain rigctld only. A read the server does not answer within 1 s
gives `WRONG`, and coppad sends `TRX:0,false;` if it may have keyed, then drops
and reconnects the connection, which fails a transmission in progress. TCI
replies carry no request ID, so a late answer could not be told from a fresh one.

Startup fails if the TCI server is unavailable or does not send `READY;`.
If a running connection drops, coppad logs `TCI connection lost; reconnecting`,
fails a transmission in progress and reconnects. coppad pings the server every
2 s; 8 s with nothing from it, not even a pong, also counts as a drop. When it might have keyed, it
sends `TRX:0,false;` first on the new connection. Until then, release is up to
the radio program. If coppad stops during the reconnect wait and the old
session might have keyed the radio, it makes one bounded connection attempt to
send `TRX:0,false;` before exiting. If the server is still unreachable or does
not act on the command, the radio can stay keyed. The PTT guardian does not
cover TCI, so configure the rig's TX time-out timer. A real ExpertSDR3 or Thetis station has not been tested;
the wire byte order is assumed little-endian.

## When the sound card disappears

If the audio input or output device is lost after `Daemon ready` (a USB card
unplugged, losing power or re-enumerating), coppad stops and exits with
status 1 (COP-304). It does not reopen the device in place: a re-enumerated
card can come back under a different id, and a restart finds it the same
way the first start did. The journal shows, for a lost input device:

```text
ERROR coppa_audio::cpal_backend: CPAL input error error=The requested audio device is not available. It may have been disconnected.
ERROR coppa_daemon::event_loop: Audio device lost; stopping coppad so its service manager can restart it direction=input error=input stream failed: The requested audio device is not available. It may have been disconnected.
 INFO coppa_daemon::event_loop: Releasing PTT before shutdown
ERROR coppad: audio input device lost: input stream failed: The requested audio device is not available. It may have been disconnected.
```

A lost output device logs `CPAL output error` and `Audio output failed; TX
output stopped`, then the same `Audio device lost; ...` line with
`direction=output` and `audio output device lost: output stream failed`.

- PTT is released first, as on SIGTERM: `Releasing PTT before shutdown`
  appears only when PTT was keyed, and VARA-style hosts then see `PTT OFF`.
- Every cpal stream error is fatal except an xrun (an underrun or overrun,
  which cpal recovers itself) and a refused real-time promotion (cpal: "Audio
  will still play"). An xrun logs a WARN and coppad keeps running:
  `CPAL output underrun (stream recovered)` or
  `CPAL input overrun (stream recovered)`. cpal's `DeviceChanged` (macOS and
  Windows: the default device changed and the stream was rerouted) is fatal
  too; the ALSA host the Linux units use never reports it.
- coppad exits within 10 s of the stream error. If its teardown hangs on the
  vanished device, it logs
  `coppad did not exit within 5 s of stopping on an error; exiting now` and
  exits with status 1 anyway.
- The packaged supervisors restart it: `contrib/coppad.service` and
  `contrib/coppad@.service` (`Restart=on-failure`, `RestartSec=10`,
  `StartLimitIntervalSec=0`) and the launchd plist (restart on a non-zero
  exit). While the card is still missing, each start fails with
  `failed to open ... input device ...` and systemd tries again every 10 s,
  so coppad comes back by itself once the card is plugged in. A coppad run by
  hand stays stopped.
- `/health` is not changed in place: the process is gone, so a probe fails
  to connect, which a monitor sees as unhealthy. See
  [Health check](#health-check).
- `coppa rx` and `coppa listen` on a live device now end with
  `Error: input stream failed: ...` and status 1 instead of reading silence.
- The KISS TNC (`coppad --tnc`, `coppa tnc`) exits the same way since COP-330. It logs `Audio device lost; stopping the TNC so its supervisor can restart it`, releases PTT if a frame is keyed or queued, and exits with status 1. No packaged unit runs the TNC; see [When the sound card disappears](TNC.md#when-the-sound-card-disappears) in the TNC guide.

## TX level calibration (TUNE)

Before transmitting real traffic, calibrate your radio's audio drive level so it
runs clean — this is standard SSB digital-mode practice (the same procedure
you'd use with any VARA-style TNC or FT8/PSK31 sound-card app), and matters
even more for an OFDM waveform, where over-drive intermodulation splatters
across all carriers at once and wrecks decode on every one of them.

1. Set your radio to **USB** (or **CW**, if your rig's CW audio input bypasses
   speech processing) — *not* a voice/compression mode, and disable any
   speech processor.
2. Set your radio's ALC display or meter where you can see it, and back your
   transmit audio (your sound card's output level in the OS mixer; Coppa
   itself has no TX gain setting) all the way down.
3. Key the calibration tone: `coppa tune` from the CLI (device and PTT settings
   come from the same `coppad.toml`; default 10 seconds,
   `--duration N` (`-d N`, more than 0 and at most 120) to change it; the old
   `--seconds N` still works for one release with a deprecation warning), or `TUNE` (or `TUNE <seconds>`) on the daemon's
   VARA command port. On `HF_NARROW` this transmits 450 + 700 Hz;
   other profiles use 700 + 1900 Hz. Both tones have equal amplitude.
   The daemon caps a TUNE at `[radio] max_tx_duration_s`
   (and never more than 120 s). `coppa tune` refuses a `--duration` whose
   PTT lead, tone and tail add up to more than `max_tx_duration_s`. From the
   dashboard or any WebSocket client,
   send `{"type":"tune"}` (optional `seconds`, `single_hz`); see
   [Operator dashboard](#operator-dashboard). On `HF_NARROW`, TUNE fades in
   and out over 5 ms per edge, up to half the burst at each end. The default
   450 + 700 Hz two-tone and the 575 Hz single tone keep at least 99% of their
   power inside the 325–825 Hz segment for bursts of 20 ms or more. Shorter
   bursts can spread more than 1% outside the segment. A 10 ms two-tone keeps
   about 98.4% inside.
4. Slowly advance your audio drive level until the ALC meter *just* begins to
   register (first needle movement / first LED).
5. Back off slightly from that point — a few dB is enough. ALC actively
   compensating (rather than merely twitching) means you're already
   over-driving and generating splatter.
6. For a wattmeter power reading instead of an ALC check, use
   `coppa tune --single 575` on `HF_NARROW`, or `--single 1500` on
   `HF_STANDARD` — a two-tone signal's fluctuating envelope makes
   a peak-power reading ambiguous, so use the single-tone variant for that.

Re-run this any time you change antennas, radios, or soundcard levels.

## Where to tune: bandwidth and IARU Region 1 placement

Dial frequency places coppa's carrier grid from 350 Hz above the dial edge.
Profile widths, in both conventions the docs quote (edge-to-edge carrier
span / the `occupied_bandwidth_hz` figure the daemon reports):
hf_standard-class 2350/2400 Hz, hf_narrow 450 Hz, hf_wide 2450/2500 Hz
(`crates/coppa-engine/src/engine.rs:188-212`). All HF profiles are under
47 CFR 97.307(f)(3)'s 2.8 kHz authorized bandwidth (the hard limit
`coppad`'s band gate enforces).

IARU Region 1 band plans are voluntary recommendations (national rules
bind; in the US that is the 2.8 kHz figure above). A 2.45 kHz-wide hf_wide
signal fits bandwidth-wise in the 2700 Hz "all modes – digimode" segments
(e.g. 80 m 3600–3620, 40 m 7050–7053, 20 m 14101–14112, 15 m 21110–21120,
10 m 28300–28320 and 29200–29300 kHz) and does not belong in 500 Hz
digimode segments (all of 30 m, 10140–10150 kHz; the PSK/FT8 neighborhoods
on 80/40/20/15/10 m, e.g. 20 m 14070–14099 kHz). 40 m is the tight fit:
7050–7053 leaves roughly 275 Hz of margin per side (7040–7047 is a 500 Hz
narrowband-digimode segment, not a wideband one). hf_wide occupies the
same segments as wide-class VARA signals, not the narrow-digimode
convention frequencies. Always check the current IARU R1 band plan for
segment edges before settling on a frequency.

### Narrow segments (HF_NARROW)

Set `[engine] profile = "HF_NARROW"` on both stations. The carriers sit at
350–800 Hz audio and the transmit filter keeps at least 99% of the power
inside 325–825 Hz. On USB, place dial + 325 Hz to dial + 825 Hz inside the
500 Hz segment (including 30 m's 10140–10150 kHz digital allocation).

HF_NARROW offers speed levels 1–4. It does not use the low-rate floor, short
cyclic prefix, or outer-code fade protection. It is intended for normal signal
levels. The batch AWGN waterfall is around +6 dB S/N in 3 kHz; on moving
Watterson Moderate paths, levels 3–4 lose many frames even at +15 dB
(see `BENCHMARKS.md`, "COP-279 HF_NARROW"). Host `BW500`, `BW2300`, and `BW2750` commands still answer `OK` without
changing the waveform. The VARA `CONNECTED` line reports `450`.

A frame always carries a full codeword, even when the payload is short. The
daemon caps narrow frames at the airtime of a level 1 frame:

| Level | One codeword | Two codewords | Maximum per frame | Default PTT key-up at maximum |
|---|---:|---:|---:|---:|
| 1 | 6.93 s | 13.31 s | 1 | 7.18 s |
| 2 | 6.93 s | 13.31 s | 1 | 7.18 s |
| 3 | 3.75 s | 6.93 s | 2 | 7.18 s |
| 4 | 3.75 s | 6.93 s | 2 | 7.18 s |

The key-up column includes the default 50 ms PTT pre-delay and 200 ms tail.
Startup refuses a profile if its level 1 station-ID frame plus these delays
would exceed `[radio] max_tx_duration_s`; set that limit to at least 8 seconds
on HF_NARROW with default delays. A due station ID is sent in its own key-up
when combining it with another narrow frame would exceed the limit.

A retransmission keeps its codeword count. If the speed level has dropped
since the first send, the retry goes out at the slowest offered level that
still fits the frame inside the level 1 frame airtime above. Retry, dial and
disconnect timers allow for the peer answering at level 1 and for its station
ID going out in a separate key-up.

The connect handshake waits on the same terms (COP-279, COP-359). A caller
waits for the answer after each `CONNECT_REQ` it keys. An answerer keeps a
pending call for the caller's confirmation after it keys its `CONNECT_ACK`.
Each waits for the longest level 1 reply with station IDs on both sides, plus
a turnaround and 1 s, and never less than 30 s. It counts its own PTT delays
for both stations, so a peer with longer delays can run past the wait.
With a 5 s `ptt_pre_delay_ms` on both, a successful handshake takes about 32 s
from `PENDING` to `CONNECTED`. If the confirmation never arrives, the host gets
`CANCELPENDING` about 40-45 s after `PENDING` at default delays, or about
50-55 s with a 5 s `ptt_pre_delay_ms`. Until then coppad answers no other
station's call.

## Active-low PTT lines (`ptt_invert`)

Some interfaces key the rig when the PTT line is low. Set this for them:

```toml
[radio]
ptt_invert = true
```

TX then drives the line low and RX drives it high. It defaults to `false`,
and it applies to gpio and cm108 PTT. With `none`, `vox` or `rigctld`,
coppad starts and logs one warning:

```
WARN coppa_daemon::event_loop: [radio] ptt_invert = true has no effect with ptt_method "rigctld"; it applies to gpio and cm108 PTT
```

With serial PTT, coppad refuses to start (COP-144). Inverted serial PTT
would hold DTR or RTS asserted for RX, and the operating system deasserts
both lines when the port closes, so an active-low rig would sit keyed after
coppad exits, by any path. The error names the method and that hazard. Use
gpio or cm108 PTT for an active-low line.

An inverted sysfs GPIO line is opened with `direction` set to `high`, its RX
level, so it does not key the rig while coppad starts. A non-inverted line is
still opened with `out`, which drives it low. When coppad lets go of an
inverted line, it leaves the pin exported and high instead of unexporting it,
because an unexported Raspberry Pi pin turns back into an input that its
default pull-down can hold low.

## PTT safety when coppad stops

coppad releases PTT when it stops, including in the middle of a
transmission. The table shows what releases PTT during operation, shutdown
and restart.

| Situation | What releases PTT |
|---|---|
| `systemctl stop`, SIGTERM or Ctrl-C (SIGINT) | coppad, before it exits. The log shows `Releasing PTT before shutdown`, and VARA hosts see `PTT OFF`. A frame waiting for a busy channel (`[station_id] busy_hold_ms`) is dropped: `Shutdown during the busy-channel wait: dropping the waiting frame`. |
| A second Ctrl-C, SIGINT or SIGTERM while stopping | coppad, at once: it logs `Received SIGINT again; forcing exit` and `Releasing PTT for a forced exit`, drives PTT to RX on its own backend, tells the guardian, and exits with status 130 (COP-85). It skips the mDNS goodbye, so peers drop `coppad.local` when its records expire. If this cannot finish within 2 s, coppad logs `Shutdown did not finish within 2 s of the second stop signal; exiting now` and exits 130 without it; the guardian then releases rigctld or GPIO PTT. |
| SIGHUP (`systemctl reload coppad`) | Not a stop. coppad re-reads its configuration and keeps running; see [Reloading the configuration](#reloading-the-configuration). |
| The audio input or output device is lost after `Daemon ready` (COP-304) | coppad, before it exits with status 1. The log shows `Audio device lost; stopping coppad so its service manager can restart it`, then `Releasing PTT before shutdown` if it was keyed. See [When the sound card disappears](#when-the-sound-card-disappears). |
| The TCI connection drops (COP-282) | coppad fails the transmission, logs `TCI connection lost; reconnecting`, and sends `TRX:0,false;` first on the new connection. Until it reconnects, release is up to the radio program. |
| SIGTERM, Ctrl-C or `systemctl stop` while the TCI connection is down (COP-395) | coppad, as best it can. If the lost session might have keyed the radio, it makes one bounded connection attempt that sends `TRX:0,false;` and closes, then exits; it waits at most 5 s for this. The log shows `TCI stopped while disconnected; sent transmit off on a final connection`, or `TCI stopped while disconnected and could not send transmit off; the radio may still be keyed`. If the server is still unreachable or does not act on the command, the radio can stay keyed; use the rig's TX time-out timer. |
| `kill -9`, an out-of-memory kill or a crash, with TCI PTT | Nothing in coppad. The PTT guardian does not cover TCI. What the radio program does when a keyed client disconnects is not stated in the TCI specification; use the rig's TX time-out timer. |
| An error or a panic | The PTT backend, as coppad unwinds. |
| coppad keeps running, but the task that ends a transmission has died | A check that runs every 500 ms. Once PTT has been keyed for `max_tx_duration_s` plus 2 s, it forces PTT off and logs `PTT backstop: keyed past max_tx_duration_s plus grace with no release; forcing PTT off`. |
| coppad keeps running after the PTT backend fails to release | coppad logs `PTT release failed. Transmitter may still be keyed` at ERROR and schedules another attempt after 500 ms. It keeps trying until the backend accepts a release. It then logs `PTT release succeeded` and reports the release to the guardian if enabled. Hosts see `PTT OFF` at the first attempt. |
| `kill -9`, an out-of-memory kill or a crash, with rigctld, GPIO or CM108 PTT | The PTT guardian (below). |
| The same, with serial PTT | The operating system, which drops DTR/RTS when it closes the port. While coppad runs, the line that is not the PTT line is held low from startup (COP-318), so an interface keyed by either line is not held in transmit. This has not been checked on real hardware. |
| Restart after any of the above | coppad releases PTT at startup (rigctld `T 0`, the serial/GPIO line set to its RX level, or the CM108 report written). If that fails, it logs `Could not release PTT at startup; ...`, keeps running, and logs `Daemon running degraded` with `PTT release at startup failed: ...` in place of `Daemon ready`. |

coppad refuses to start, and refuses a reload, if `[radio] max_tx_duration_s`
is outside 1-3600 or if `ptt_pre_delay_ms` plus `ptt_tail_delay_ms` is not
less than `max_tx_duration_s` x 1000 (COP-321). A frame that joins a keyed
transmission near its limit has its pre-delay cut at the limit: coppad logs
`PTT pre-delay exceeds what is left of max TX; capping it` and cancels the
frame there. `coppa tx` and `coppa tune` refuse a PTT lead or tail above
5000 ms, from a flag, a `COPPA_*` variable or this file, before they contact
rigctld or key (COP-334). They also apply this rule to the file's
`max_tx_duration_s` (default 30), which has no flag or variable, and refuse
a transmission whose lead, audio and tail add up to more than it. If playback
runs past the limit anyway, they release PTT there and exit with status 1
(COP-333).

The KISS TNC (`coppad --tnc`, `coppa tnc`) also releases PTT on SIGTERM,
Ctrl-C, and SIGHUP when a terminal closes or an SSH session drops, and when its sound card is lost (COP-330), before it exits with status 1.

### The PTT guardian

With `ptt_method = "rigctld"`, `"gpio:<chip>:<line>"` (or the deprecated
`"gpio:<number>"`) or `"cm108:<path>"`, coppad starts a helper process,
`coppad --ptt-guardian ...`, and logs:

```
INFO coppad: PTT guardian started pid=6441
```

coppad tells the guardian each time it keys and releases PTT. If coppad exits
while PTT is keyed, however it died, the guardian opens its own rigctld
connection, GPIO line or CM108 hidraw node, releases PTT and exits:

```
WARN coppad::ptt_guardian: coppad exited while PTT was keyed; releasing it ptt_method=rigctld
INFO coppad::ptt_guardian: PTT released
```

coppad also tells the guardian `[radio] ptt_invert`, through the hidden
`--guardian-ptt-invert` argument, so it releases an active-low line at the
right level. A CM108 holds its pin until something writes it again, so
closing the device never unkeys the rig; the guardian has to write the RX
report.

If every release attempt fails, it logs `Could not release PTT after coppad
exited; the transmitter may still be keyed` and exits with status 1. When
coppad exits with PTT released, the guardian exits without touching the rig.

The guardian runs in its own process group, so a SIGKILL sent to coppad's
process group does not reach it. It is not started for `none`, `vox` or
serial or TCI PTT, nor when rigctld was unreachable at startup. To turn it off:

```toml
[radio]
ptt_guardian = false
```

If the guardian cannot be started, coppad logs `Could not start the PTT
guardian; ...` and runs without it. If the guardian stops while coppad is
running, coppad logs `PTT guardian is no longer running; ...` once.

To run coppad as a systemd service without breaking the guardian, use the
shipped unit; see
[tutorials/raspberry-pi-install.md](tutorials/raspberry-pi-install.md).

### What is not covered

Nothing in coppad can release PTT in these cases:

- `kill -9`, an out-of-memory kill or a crash of coppad keyed over TCI
  (COP-282). The PTT guardian does not cover TCI. What the radio program does
  when a keyed client disconnects is not stated in the TCI specification; use
  the rig's TX time-out timer.
- A SIGKILL to every process in coppad's cgroup, which kills the guardian too.
  `pkill -9 coppad` does this, because the guardian is also named `coppad`. So
  does systemd when a stop takes longer than `TimeoutStopSec` under the default
  `KillMode=control-group`. The shipped `contrib/coppad.service` sets
  `KillMode=process`, so its timeout kills coppad alone and the guardian still
  releases PTT.
- Power loss.
- Serial PTT, where release depends on the operating system dropping the line
  when the port closes. This has not been checked on real hardware.
- `ptt_guardian = false`, after `kill -9`, an out-of-memory kill or a crash.
- A coppad that is still running but completely stuck (for example,
  deadlocked) while PTT is keyed. A second stop signal still ends the
  process after 2 s, but without its own release; the guardian, if
  running, then releases rigctld or GPIO PTT.
- A second Ctrl-C in `coppa tx` or `coppa tune`, which exits at once without
  cleanup. The first Ctrl-C, SIGTERM, or SIGHUP from a terminal hang-up
  releases PTT and stops the audio before exiting non-zero (COP-86). Errors
  and panics in them also
  release PTT.

Turn on your rig's TX time-out timer (TOT), set a little longer than
`max_tx_duration_s`. It is the only protection that works in every case
above.

### What Coppa sends

Coppa peak-normalizes metered transmissions to **-6.02 dBFS**. A floor
frame is an 8.0 s constant-envelope burst at about -9.0 dBFS RMS, the same
RMS as the single-tone tune signal. The two-tone tune signal is -12.0 dBFS
RMS. HF OFDM data runs about -16.6 to -21.1 dBFS RMS depending on speed
level, so average power on OFDM data is lower than on the two-tone tune
signal. Use the radio's ALC procedure above to set drive.

The daemon logs the real figures for every transmission:

```text
INFO coppa_daemon::event_loop: TX audio level peak_dbfs=-6.0 rms_dbfs=-9.0 duration_ms=8000
INFO coppa_daemon::event_loop: TX audio level peak_dbfs=-6.0 rms_dbfs=-16.8 duration_ms=1365
```

It cannot see your OS mixer or your radio's ALC, which is where over-drive
actually happens. Steps 1-6 above remain the only drive-level check. If the
daemon ever logs `TX audio is clipping before it leaves Coppa`, that is a Coppa
bug, not a level setting; please report it.

## Reloading the configuration

On Linux and macOS, SIGHUP makes coppad re-read the configuration file it
started from (COP-85). With the shipped systemd unit:

```bash
sudoedit /etc/coppa/coppad.toml
sudo -u coppa coppad --config /etc/coppa/coppad.toml --check
sudo systemctl reload coppad
journalctl -u coppad -n 5   # a restart_required= line means: sudo systemctl restart coppad
```

Under launchd, `launchctl kill SIGHUP gui/$(id -u)/io.github.hagaletechnologies.coppad`
sends the same signal (not tested here). Windows has no SIGHUP: restart
coppad to apply a change there.

A reload checks the file with the same checks as startup, plus the
`[radio] ptt_method` and frequency parses. It does not open hardware or bind
ports. It then applies these keys and keeps the running value of every other
key until a restart:

| Key | When it takes effect |
|---|---|
| `[radio] ptt_pre_delay_ms`, `ptt_tail_delay_ms` | the next transmission. A connected session keeps the ARQ timeout it computed from them when it started. Together they must be less than `max_tx_duration_s` x 1000; a reload that breaks this is refused. |
| `[radio] max_tx_duration_s` | the next transmission, and the 500 ms PTT backstop at once. Must be 1-3600; a reload outside that range is refused. |
| `[radio] turnaround_ms` | the next key-up. A connected session keeps the ARQ timeout it computed when it started. The startup warning about turnaround and tail delay is re-checked. |
| `[radio] host_rig_control` | the next `FREQ`/`MODE` set from a host |
| `[station_id] busy_hold_ms`, `id_interval_secs`, `beacon_interval_secs`, `cwid_wpm` | their next use |
| `[station_id] cwid` | at once. CW ID is reset to what startup would choose for the new policy. |
| `[engine] callsign` | at once, only when the file's value changed since the last load. It then replaces a callsign a host set with `MYCALL`. A connected session keeps the callsign it started with. |
| `[engine] grid` | the next ID or beacon frame |
| `[session] max_codewords_per_frame` | the next frame |
| `[host] sessionless_tx_enabled` | the next host send |

Restart-only: all of `[audio]`; all of `[recording]`; `[host]` ports, `bind_address`, `websocket_bind_address`, every
`*_enabled` switch, `websocket_token`, `websocket_allowed_origins`,
`websocket_allow_address_origin`, `mdns_enabled`, `listen_on_start`; `[radio] ptt_method`, `rigctld_address`, `ptt_guardian`,
`frequency_hz`, `band`; `[engine] profile`, `arq_enabled`,
`rate_loop_probe_interval`, `rate_loop_probe_offset`, `cp_gate_enabled`,
`cp_negotiation_enabled`; `[session] adaptive_speed_level`. A key added to the config later is restart-only
until it is added to the reload list (`RELOADABLE_KEYS` in
`crates/coppa-daemon/src/config.rs`).

What the log shows:

| Log line | Meaning |
|---|---|
| `Received SIGHUP, reloading configuration`, then `Using configuration file path=...` | A reload started and read this file. |
| `Configuration reloaded applied=[radio] ptt_tail_delay_ms, ...` | These keys changed and now apply. |
| `Configuration reload kept the running values of settings that change only on restart restart_required=[host] vara_command_port, ...` (WARN) | These keys changed but need a restart. The line names keys only, never values, so a changed `websocket_token` is never logged. |
| `Configuration reloaded; no settings changed` | The file matches the running settings. |
| `Configuration reloaded; nothing changed that applies before a restart` | Only restart-only keys changed (named in the WARN line before it). |
| `Configuration reload failed; coppad keeps running on its current settings error=...` (ERROR) | The file does not parse or fails a startup check, or (without `--config`) the search no longer finds a file. Nothing changed. |
| `Received SIGHUP during shutdown; not reloading` | A SIGHUP after a stop request is ignored. |

Closing the terminal that started a foreground coppad now sends it SIGHUP,
which reloads instead of killing it. Stop it with Ctrl-C, `kill` or
`systemctl stop`.

## Running more than one coppad

`coppad --instance NAME` (COP-85) names one daemon of several on a host:

- Without `--config`, it looks for `coppad-NAME.toml` in the places it would
  look for `coppad.toml` (`./`, the user config directory, `/etc/coppa/`; on
  Windows `%APPDATA%\coppa\`). With `--config PATH`, the path wins and the
  name only labels logs and mDNS.
- Every log line, its PTT guardian's included, starts with `[NAME] `.
- With `[host] mdns_enabled = true`, it advertises `coppad-NAME.local.` and
  the service `coppad-NAME._coppa._tcp.local.`.
- A name is 1 to 32 letters, digits and hyphens, not starting or ending with
  a hyphen. Anything else is a usage error (exit status 2).

Without `--instance`, file names, log lines and mDNS names are unchanged.

The template unit `contrib/coppad@.service` runs one instance per name:
`sudo systemctl enable --now coppad@vhf` starts `coppad --instance vhf --config
/etc/coppa/coppad-vhf.toml`. `contrib/README.md` has the install steps.

Plan the ports: every enabled listener (`vara_command_port`, `vara_data_port`,
`ardop_command_port`, `ardop_data_port`, `websocket_port`) needs its own port per instance,
for example 8300/8301 for one and 8310/8311 for the next. A serial port or a
GPIO line can be held by one instance only. Two instances on one audio device,
and two mDNS instances on one LAN, have not been tested.

## Running coppad on Windows

Build it with the release feature set:

```powershell
cargo build --release -p coppa-daemon --features cpal-backend,websocket,kiss-tnc,ardop,mdns,serial-ptt
```

- Stop it with Ctrl-C. A second Ctrl-C while it stops forces the exit after
  releasing PTT (status 130). Ctrl-Break stops it the same way
  (`Received Ctrl-Break, shutting down`).
- Closing the console window or shutting Windows down logs
  `Console window closing, shutting down` or
  `Windows is shutting down; shutting down` and starts the same stop, but
  Windows ends the process soon after, so the PTT release may not finish.
  The guardian shares the console and ends with it. Stop coppad with Ctrl-C
  before closing its window, and set the rig's TX time-out timer.
- There is no reload: restart coppad to apply a change.
- Serial PTT is written as `ptt_method = "serial:COM3:dtr"`.
- The PTT guardian runs in its own process group, so a console Ctrl-C to
  coppad does not reach it.

No real Windows radio setup (audio device, COM port, rig) has been tested. CI
builds the release binary and runs a headless smoke test of it
(`crates/coppa-daemon/tests/runtime_smoke.rs`) on `windows-latest` (COP-85).

## RX level

`coppad` meters its raw receive audio every 100 ms and logs a line only when
the level state changes. A healthy input that starts OK and stays OK prints
nothing.

| Log line | Meaning | What to do |
|---|---|---|
| `WARN ... RX audio input is clipping: turn down the radio's audio output or the sound card's input gain` | Samples are reaching full scale | Turn the radio's audio output or the sound card's input gain down |
| `WARN ... RX audio input level is too low: turn up the radio's audio output or the sound card's input gain` | The input is close to the sound card's noise floor | Turn the radio's audio output or the sound card's input gain up |
| `WARN ... RX audio input is silent: check that the sound card input is connected and not muted` | The input is digital silence | Check the cable, the input device and the OS mixer's mute |
| `INFO ... RX audio input level OK` | The input has recovered | Nothing |

The thresholds:

- **Clipping:** any sample at or above 0.99 of full scale (-0.09 dBFS) in two
  consecutive 100 ms windows. A single pop, such as a T/R relay, does not warn.
  The warning clears after 3 s of clean input.
- **Too low:** RMS below -60 dBFS for 5 s. It clears after 1 s at or above
  -57 dBFS.

Both thresholds are reasoned from simulation, not yet checked against real
radios.

To set the RX level: put the radio on a quiet band and set its audio output
and the sound card's input gain so that no warning appears. As a rough target,
idle band noise should sit well above -60 dBFS RMS, and strong signals should
not reach `clipping`. The decode SNR is not a level indicator: a badly clipped
input can still decode with a misleading SNR.

The meter is paused while Coppa is transmitting, because the input then carries
the radio's muted output or its own monitor, not the band.

## Watching levels live

On a daemon built with the `websocket` feature, set
`websocket_enabled = true` and `websocket_token` under `[host]` (see
[WebSocket access](#websocket-access)), connect any WebSocket client with the
token (for example
`websocat "ws://127.0.0.1:8400/?token=$COPPA_WS_TOKEN"`) and send:

```text
{"type":"audio_level","enabled":true}
```

There is no reply. The daemon then sends ten `rx` messages per second of
received audio (none while transmitting) and one `tx` message per
transmission:

```text
{"type":"audio_level","direction":"rx","peak_dbfs":-12.1,"rms_dbfs":-31.4,"clip_fraction":0.0,"state":"ok","duration_ms":100,"timestamp_ms":1761452411402}
{"type":"audio_level","direction":"tx","peak_dbfs":-6.0,"rms_dbfs":-16.8,"clip_fraction":0.0,"state":"ok","duration_ms":1365,"timestamp_ms":1761452712300}
```

Send `{"type":"audio_level","enabled":false}` to stop. This stream is
independent of the `spectrum` stream.

A browser can show the same RX reading without a separate client: the
operator dashboard at `GET /` on the WebSocket port draws it as a meter. See
[Operator dashboard](#operator-dashboard).

| Field | Meaning |
|---|---|
| `direction` | `rx`: one 100 ms window of received audio. `tx`: one whole transmission, including any prepended station-ID frame |
| `peak_dbfs` | Highest sample magnitude, dB relative to full scale (sample value 1.0), floored at -120, rounded to 0.1 dB |
| `rms_dbfs` | RMS level, same convention. A full-scale sine reads -3.0 |
| `clip_fraction` | Fraction (0.0-1.0) of samples at or above 0.99 of full scale |
| `state` | `ok`, `clipping` or `underdrive` (RX, after this window, using the thresholds above). TX is only ever `ok` or `clipping` |
| `duration_ms` | Audio span the reading covers |
| `timestamp_ms` | Wall-clock time the message was sent (Unix epoch, ms) |

## Recording received audio

coppad can record what its receiver hears, so a failed contact can be
replayed with `coppa rx` and attached to a field report (COP-278). Recording
is off by default and is not available in `coppad --tnc` mode. coppad never
uploads a recording.

### What is recorded

Each recording is a pair of files with the same name:

- A WAV file, 48 kHz, mono, 16-bit PCM. It holds exactly the samples the
  receiver is fed, in the order it gets them. That includes audio coppad held
  back while a slow decode ran.
- A JSON-lines decode log (`.jsonl`) that places every frame on the WAV's
  timeline.

The tap is the receiver's input, not the sound card, because a replay must
see what the receiver saw. When the input ring overflows, the lost samples
are missing from both the receiver and the WAV, and a `ring_overflow` line
marks the place. The 16-bit conversion is the one `coppa-audio` uses, and
`coppa rx` reads it back as the same frames.

This station's own transmit spans are marked, not muted. The WAV keeps the
audio received while keyed, and the log brackets each span with a `tx_on`
line and a `tx_off` line. The receiver keeps decoding while keyed, so a
muted WAV would no longer replay to the frames the log lists. The marks are
accurate to within one input ring drain (`[audio] buffer_size` samples).

### Settings

```toml
[recording]
enabled = true
directory = "/var/lib/coppa/recordings"
max_total_mb = 1000
max_file_minutes = 10
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Turns recording on. |
| `directory` | `""` | Absolute path, required when `enabled = true`. coppad creates it when it is missing (mode 700 on Unix) and leaves an existing directory's mode alone. |
| `max_total_mb` | `1000` | Upper bound on all recordings in `directory`, in decimal megabytes (1 MB = 1,000,000 bytes), counting both files of every pair. At least 1. One pair is at most half of this. |
| `max_file_minutes` | `10` | Start a new pair after this many minutes of audio, 1-60. Ten minutes of WAV is 57.6 MB. 3 keeps each WAV under GitHub's 25 MB attachment limit. |

All four keys are restart-only. Startup checks the ranges even when
recording is off, so an out-of-range value stops coppad either way.

### File names and when a new pair starts

```
$ sudo ls -l /var/lib/coppa/recordings
-rw------- 1 coppa coppa 57600044 Dec 22 17:25 coppa-rx-20261222T171500Z-000001.wav
-rw------- 1 coppa coppa    61417 Dec 22 17:25 coppa-rx-20261222T171500Z-000001.jsonl
-rw------- 1 coppa coppa 21504044 Dec 22 17:29 coppa-rx-20261222T172500Z-000002.wav
-rw------- 1 coppa coppa    18833 Dec 22 17:29 coppa-rx-20261222T172500Z-000002.jsonl
```

A name is `coppa-rx-<UTC start>-<sequence>.wav` or `.jsonl`. The UTC start
has the form `YYYYMMDDTHHMMSSZ`, and the sequence has 6 or more digits. The
sequence continues from the highest one already in the directory, so the
order survives a restart and a clock that was wrong until NTP set it. Sort by
sequence, not by time stamp.

A pair ends, and the next one starts, for one of these reasons. The log's
last line names it.

| `reason` | When |
|---|---|
| `session_end` | A connected session ended. |
| `max_minutes` | The pair holds `max_file_minutes` of audio. |
| `max_size` | The pair reached half of `max_total_mb`. |
| `shutdown` | coppad stopped. |

A session-end or minute roll waits until the receiver has decoded all the
audio before it, so a frame is logged in the file that holds it. A size roll
happens at once. The WAV header is rewritten every second of audio and the
log is flushed after every line, so a file cut short by a crash still opens
and holds all but about its last second. It has no `end` line.

### Disk budget

Before it opens a pair, coppad deletes the oldest closed pairs, lowest
sequence first, until the closed pairs plus one full pair fit in
`max_total_mb`. So the recordings in the directory never exceed
`max_total_mb`. Recordings left by an earlier run count, and are pruned at
startup.

coppad counts and deletes only regular files whose whole name matches the
pattern above. It never touches other files or symlinks, and they do not
count against the budget, so leave room for them on the disk.

### Permissions and privacy

Recordings can contain other stations' traffic. On Unix, coppad creates the
files with mode 600 (owner only) and a missing directory with mode 700. On
Windows the files take the directory's default ACL. The decode log carries
each payload's length and CRC-32, never the payload bytes, so a log pasted
into an issue does not expose message text. The WAV is the full record.

### Under the packaged systemd unit

`contrib/coppad.service` sets `ProtectSystem=strict`, so coppad cannot write
the recording directory until a drop-in allows it. Create the directory
first, because systemd refuses to start a unit whose `ReadWritePaths=`
target is missing:

```bash
sudo install -d -o coppa -g coppa -m 700 /var/lib/coppa/recordings
sudo systemctl edit coppad
```

In the editor, add:

```ini
[Service]
ReadWritePaths=/var/lib/coppa/recordings
```

Set `[recording]` in `/etc/coppa/coppad.toml`, then restart and check:

```bash
sudo systemctl restart coppad
journalctl -u coppad -n 20 | grep 'Recording received audio'
```

### What coppad logs

With `enabled = true`, startup logs one line:

```
INFO coppa_daemon::event_loop: Recording received audio directory="/var/lib/coppa/recordings" file="coppa-rx-20261222T171500Z-000001.wav" max_total_mb=1000 max_file_minutes=10
```

Startup refuses a bad `[recording]` section before it opens any hardware,
and refuses a directory it cannot create or write. coppad then exits 1 with
one of:

```
Error: [recording] enabled = true needs [recording] directory set to an absolute path
Error: [recording] max_total_mb = 0 is not supported; set at least 1
Error: [recording] max_file_minutes = 61 is outside 1-60
Error: [recording] directory "/var/lib/coppa/recordings": Read-only file system (os error 30)
```

Under the systemd unit, `Read-only file system` usually means the
`ReadWritePaths=` drop-in is missing.

A write that fails after startup, such as a full disk or a removed
directory, logs exactly one warning. coppad keeps receiving and
transmitting without recording, and does not retry:

```
WARN coppa_daemon::event_loop: Recording stopped; coppad keeps running without it. Restart coppad to record again path="/var/lib/coppa/recordings/coppa-rx-20261222T172500Z-000002.wav" error="No space left on device (os error 28)"
```

Fix the cause, then restart coppad to record again.

### The decode log

One JSON object per line. Every `sample` is an offset in samples into this
file's WAV; divide by 48,000 for seconds. The first line describes the
recording and the last line says why the file ended. An example, with
made-up values:

```json
{"event":"start","log_format":1,"coppad_version":"0.18.0","git_sha":"eb4f0aed5be6","profile":"HF_STANDARD","band":"hf","cp_mode":"long","sample_rate":48000,"channels":1,"bits_per_sample":16,"started_utc":"2026-12-22T17:15:00Z","wav":"coppa-rx-20261222T171500Z-000001.wav","seq":1,"tx_audio":"marked"}
{"event":"frame","sample":5070,"level":2,"snr_db":25.4,"cfo_hz":0.02,"payload_len":11,"payload_crc32":"0db35d7b"}
{"event":"tx_on","sample":60000}
{"event":"tx_off","sample":88000}
{"event":"frame","sample":91829,"level":4,"snr_db":27.1,"cfo_hz":0.04,"payload_len":150,"payload_crc32":"10709edd"}
{"event":"frame_failed","sample":120270,"level":1,"seq":0,"codewords":1,"payload_len":39,"kind":"ldpc_not_converged","snr_db":8.3,"cfo_hz":0.01}
{"event":"frame","sample":152102,"level":1,"snr_db":25.4,"cfo_hz":0.02,"payload_len":40,"payload_crc32":"a6b215fd"}
{"event":"ring_overflow","sample":200000,"dropped":3328}
{"event":"gap","sample":230000,"samples":96000,"reason":"queue_full"}
{"event":"frame","sample":241325,"level":3,"snr_db":27.8,"cfo_hz":0.05,"payload_len":100,"payload_crc32":"e5cbe543"}
{"event":"receiver","sample":250000,"band":"hf","cp_mode":"short"}
{"event":"floor_frame","sample_end":398400,"payload_len":21,"payload_crc32":"5b1f0c2a"}
{"event":"end","sample":4800000,"reason":"session_end"}
```

| `event` | Meaning |
|---|---|
| `start` | Always line 1: `coppad_version`, `git_sha`, `profile` (`[engine] profile`, the name `coppa rx --profile` takes), `band` (`hf`/`vhf`), `cp_mode` (`long`/`short`), `sample_rate`, `channels`, `bits_per_sample`, `started_utc`, the paired `wav` name, `seq`, and `tx_audio: "marked"`. |
| `frame` | An OFDM frame the daemon decoded: preamble-anchor offset, speed level, S/N and CFO as `coppa rx` reports them, payload length and CRC-32 (zlib/ISO-HDLC) of the payload bytes. Never the payload itself. A frame whose compressed payload failed to decompress has `"payload_len":0,"payload_crc32":null,"decompress_error":true`. |
| `frame_failed` | A frame whose protected header decoded but whose full decode failed: offset, the header's `level`, `seq`, `codewords` and `payload_len`, `kind` (`ldpc_not_converged`, `crc_mismatch`, `header_corrupt` or `sync_failed`), `snr_db` (the equalizer's estimate before FEC, `null` when the full-frame resync found nothing), `cfo_hz`. Candidates whose header never decoded are not logged. |
| `floor_frame` | A floor-waveform PDU (COP-190). Only `sample_end` (where decoding finished) is known; `coppa rx` does not decode floor frames. |
| `tx_on`, `tx_off` | This station keyed or unkeyed PTT. The audio in between is kept, not muted. Accurate to within one input-ring drain (`[audio] buffer_size` samples). |
| `ring_overflow` | The input ring dropped `dropped` samples before coppad read them. Neither the receiver nor the WAV has them; the WAV is joined at that point, exactly as the receiver saw it. |
| `gap` | The recorder's queue was full, so `samples` samples were dropped from the recording only. The receiver did see them; the WAV holds that many zero samples there, so later offsets stay right. |
| `receiver` | The receiver switched band or CP mode from this offset on. |
| `end` | Last line of a closed file: samples in the WAV and `reason` (`session_end`, `max_minutes`, `max_size`, `shutdown`). A file cut short by a crash has no `end` line. |

A negative `sample` means the frame began in the previous file (it
straddled a roll) and cannot be replayed from this file alone.

### Replaying a recording

Take the `profile` from the log's first line and pass it to `coppa rx`:

```
$ coppa rx --json --profile HF_STANDARD coppa-rx-20261222T171500Z-000001.wav
{"payload_text":"hello coppa","payload_hex":"68656c6c6f20636f707061","snr_db":25.356123,"cfo_hz":0.020992786,"frame_start":5070,"speed_level":2}
...
```

`coppa rx` prints one line per frame it decodes. `frame_start` equals the
log's `sample`, `speed_level` equals `level`, and the CRC-32 of the
`payload_hex` bytes equals `payload_crc32`:

```bash
python3 -c 'import zlib; print(format(zlib.crc32(bytes.fromhex("68656c6c6f20636f707061")), "08x"))'
# 0db35d7b
```

A recording with no decodable frame makes `coppa rx` exit 1 with
`no frames decoded from ...`. That is expected for a contact that failed
completely; the `frame_failed` lines still say what the receiver heard.
Some frames do not replay: spans received in short-CP mode, floor frames,
frames that straddle a roll, and frames that decoded only by combining with
a copy in an earlier file. `docs/LIMITATIONS.md`, "COP-278 received-audio
recording", lists them.

### Attaching a recording to a field report

The field-report issue form has an optional `Recording of the failure`
field. To fill it:

1. Find the pair whose time covers the failure. The UTC stamp in a name is
   when that pair started, and its `end` line's `sample` divided by 48,000
   is how many seconds it holds. `frame_failed` lines mark frames the
   receiver heard but could not decode:

   ```bash
   sudo ls -l /var/lib/coppa/recordings
   sudo grep -rl frame_failed /var/lib/coppa/recordings
   ```

2. Copy the pair out as root and take ownership of the copies. The files are
   mode 600 and owned by `coppa`, so your own user cannot read them in
   place:

   ```bash
   sudo cp /var/lib/coppa/recordings/coppa-rx-20261222T172500Z-000002.{wav,jsonl} ~/
   sudo chown "$USER": ~/coppa-rx-20261222T172500Z-000002.{wav,jsonl}
   ```

3. Zip the `.wav` and `.jsonl` together. GitHub does not accept a `.jsonl`
   attachment on its own, and the pair is only useful together:

   ```bash
   cd ~ && zip coppa-rx-20261222T172500Z-000002.zip coppa-rx-20261222T172500Z-000002.wav coppa-rx-20261222T172500Z-000002.jsonl
   ```

4. Drag the zip into the form's `Recording of the failure` field. If the
   field does not take it, attach it in a comment on the issue instead.

5. GitHub refuses an attachment over 25 MB. Upload a larger zip to a file
   host and paste the link. To keep future files attachable, set
   `max_file_minutes = 3`.

A recording can contain other stations' traffic. Attach only what you would
post publicly.

## Monitoring and discovery

### Health check

On a daemon with the WebSocket listener (built with `--features websocket`,
run with `[host] websocket_enabled = true`), the WebSocket port answers
`GET /health` and `HEAD /health` (COP-140). No token is needed. After
`Daemon ready`:

```console
$ curl -i http://127.0.0.1:8400/health
HTTP/1.1 200 OK
Content-Type: application/json
Content-Length: 16
Cache-Control: no-store
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
Content-Security-Policy: frame-ancestors 'none'
Connection: close

{"status":"ok"}
```

After `Daemon running degraded` (for example `[radio] ptt_method = "rigctld"`
with rigctld unreachable), the status line is the same and the body is:

```text
{"status":"degraded"}
```

- Both values return HTTP 200. A monitor that alerts on degradation matches
  the `status` field, not the status code. `degraded` means startup found the
  problems that the `Daemon running degraded problems=...` log line lists;
  the body never repeats them.
- After three consecutive failed PTT key-down attempts, the body becomes
  `{"status":"degraded","fault":"ptt"}` (with a trailing newline), still
  with HTTP 200. The first two failures leave the startup verdict in place.
  Release retries do not change the count; the next successful key-down clears
  the fault and restores the startup verdict, including startup `degraded`.
  There is no idle PTT polling. A failed key-down logs ERROR, attempts one
  immediate release, and drops the frame before audio playback or `PTT ON`.
  Session retries and timeouts remain in charge of delivery.
- A build without `cpal-backend` reports `ok` despite moving no audio.
  A lost audio device makes coppad exit, so the probe fails to connect.
  See [When the sound card disappears](#when-the-sound-card-disappears).
- The body carries only the status and, during a PTT fault, the fixed `ptt`
  token: no version, callsign, frequency, PTT state
  or session data. The query string is ignored, and the response has no
  `Access-Control-Allow-Origin` header, so a page on another site cannot read
  it.
- `HEAD` returns the `GET` head, `Content-Length` included, with no body. This
  holds for every path `GET` answers. Other methods get `405` with
  `Allow: GET, HEAD`.
- A connection must send its whole request head within 5 s, or the daemon
  closes it without a response.
- Without the WebSocket listener there is no port, so a probe gets "connection
  refused".

A probe in a systemd unit or a shell script:

```bash
curl -fsS http://127.0.0.1:8400/health | grep -q '"status":"ok"'
```

A Nagios or Icinga `check_http` probe that goes critical unless the daemon is
healthy (Uptime Kuma: an HTTP(s) - Keyword monitor with the keyword
`"status":"ok"`):

```bash
check_http -H 127.0.0.1 -p 8400 -u /health -s '"status":"ok"'
```

### Finding coppad on the network (mDNS)

A `coppad` built with the `mdns` feature can advertise itself on the local
network, so a phone, tablet or laptop opens it as `http://coppad.local:8400/`
without knowing its address. The feature turns on `websocket` too:

```bash
cargo build --release -p coppa-daemon --features cpal-backend,websocket,mdns
```

This is the complete `[host]` block for a station whose host program (Pat,
for example) runs on the same machine. Merge these keys into your existing
`[host]` table and replace the placeholder token with the output of
`openssl rand -hex 32`:

```toml
[host]
bind_address = "127.0.0.1"
vara_enabled = true
vara_command_port = 8300
vara_data_port = 8301
websocket_enabled = true
websocket_bind_address = "0.0.0.0"
websocket_port = 8400
websocket_token = "paste the output of openssl rand -hex 32 here"
websocket_allowed_origins = ["http://coppad.local:8400"]
mdns_enabled = true
```

`websocket_bind_address` (COP-303) puts only the WebSocket listener (the
operator page, `/ws` and `/health`) on the LAN. `bind_address` keeps the
VARA-style, ARDOP and KISS ports, which have no authentication, on loopback,
so Pat still uses `127.0.0.1:8300` and `127.0.0.1:8301`. Restart `coppad`
after editing either bind setting: both are restart-only. On a trusted,
firewalled LAN, allow TCP 8400 and multicast UDP 5353 as needed.

`websocket_bind_address` takes the same syntax as `bind_address`: `"0.0.0.0"`,
this host's own LAN IP, or a bracketed IPv6 address such as `"[::]"`. Leave
it unset and WebSocket uses `bind_address`, as before. An older config that
sets only `bind_address = "0.0.0.0"` still works, but it exposes every enabled
listener, and the startup WARN says so.

HTTP serves the page without a token. The page's `/ws` upgrade needs the token
and the exact allowlisted Origin. Over plain `ws://` the token crosses the LAN
in clear text, so anyone who can watch that traffic can reuse it; `coppad` has
no TLS. With this block, the startup summary reads (timestamps omitted):

```text
INFO coppad: Host listeners bind_address=127.0.0.1 vara_command=127.0.0.1:8300 vara_data=127.0.0.1:8301 ardop_command=disabled ardop_data=disabled websocket=0.0.0.0:8400 kiss=disabled
WARN coppad: Host listeners accept connections from other hosts; exposed VARA-style, ARDOP and KISS ports have no authentication and let anyone who can reach them key the transmitter. WebSocket requires websocket_token; over ws:// the token crosses the network in clear text. Use bind_address = "127.0.0.1" for local host programs. Expose WebSocket only on a trusted, firewalled network bind_address=127.0.0.1
INFO coppad: mDNS advertisement host=coppad.local. service=coppad._coppa._tcp.local. port=8400 addresses="every non-loopback IPv4 address"
INFO coppad: Daemon ready
```

`mdns_enabled = true` needs all three of:

- a `coppad` built with `--features mdns`;
- `websocket_enabled = true`, because the WebSocket port is the only one
  advertised;
- a WebSocket bind address other hosts can reach: `websocket_bind_address`
  when it is set, else `bind_address`. Use `"0.0.0.0"` or this host's LAN
  address, only on a trusted, firewalled network.

Otherwise `coppad` stops at startup, before it touches audio or PTT, with one
of:

```text
Error: [host] mdns_enabled = true is set, but this coppad was built without the mdns feature and advertises nothing; rebuild with --features mdns, or set mdns_enabled = false
Error: [host] mdns_enabled = true needs [host] websocket_enabled = true: coppad advertises its WebSocket port (the operator page and /health) and nothing else
Error: [host] mdns_enabled = true needs a WebSocket bind address other hosts can reach, but websocket_bind_address = "127.0.0.1" is loopback. Set websocket_bind_address = "0.0.0.0" or this host's LAN address on a trusted, firewalled network
```

When WebSocket inherits `bind_address`, the third message names
`bind_address` and gives the same remedy. A host name that resolves to
loopback, such as `localhost`, gets the third message after the listener
binds, naming the key it came from and the bound address.

mDNS uses multicast on UDP port 5353; allow it through the host firewall.
The responder runs inside `coppad` and needs no Avahi or Bonjour daemon. The
daemon advertises:

| Record | Value |
|---|---|
| Host name (A, and AAAA for `[::]`) | `coppad.local.` |
| Service instance | `coppad._coppa._tcp.local.` |
| SRV | `coppad.local.`, the bound WebSocket port (8400 by default) |
| TXT | `txtvers=1`, `path=/`, `health=/health` |

The VARA-style command and data ports, the ARDOP ports and KISS are not
advertised. On a clean shutdown the daemon withdraws the records.

Phones, tablets, macOS, Windows and browsers resolve `.local` names
themselves. A Linux client needs nss-mdns (Avahi's `libnss-mdns` package with
`mdns4_minimal` in `/etc/nsswitch.conf`); without it `getent hosts
coppad.local` and `curl http://coppad.local:8400/` fail. On such a host,
`avahi-browse -rt _coppa._tcp` lists the daemon; on macOS,
`dns-sd -B _coppa._tcp` does.

To open the operator page by its mDNS name, add that origin to
`websocket_allowed_origins`, or the page reports `Refused`:

```toml
websocket_allowed_origins = ["http://coppad.local:8400"]
```

The name is fixed at `coppad.local`. If another host on the LAN already
answers for it, the responder picks a new name (for example `coppad-2.local`)
and logs `mDNS name already in use on this network; advertising under the new
name` with `original` and `new_name`. Use the new name, and add its origin if
you open the page by it. Set `RUST_LOG=mdns_sd=debug` to see the responder's
own log.

To open the page by the host's address instead (for example
`http://192.168.1.40:8400/`, the address the phone's Wi-Fi gave this host,
which can change from one network to the next), set
`websocket_allow_address_origin = true` in `[host]` (COP-176). The page's
upgrade is then allowed when its origin is exactly `http://` plus the IP
address and port the connection reached, with the token. It is restart-only,
and the startup line reads `WebSocket server listening addr=0.0.0.0:8400
allowed_origins=1 allow_address_origin=true`. See "Allowing a browser page"
below for what the rule refuses.

## WebSocket access

The WebSocket port can key the transmitter, so `coppad` refuses a client
unless it presents a shared-secret token. This applies on every bind
address, loopback included: a web page open in your own browser can reach
`127.0.0.1` too. The WebSocket listener binds `[host] websocket_bind_address`
when it is set, else `bind_address` (COP-303).

For a host author's overview of every port, including the WebSocket
handshake outcomes and request table, see [HOST-API.md](HOST-API.md). This
section owns the token and Origin setup.

### Dashboard protocol v1

After authentication the first text frame is a versioned greeting:

```json
{"type":"hello","version":1,"server":"coppa 0.3.0"}
```

All application messages are JSON text frames. The [protocol schema](schema/websocket-protocol-v1.json)
defines requests and replies. Version 1 replaces the earlier unversioned API;
`session` replaces the old `connected` and `disconnected` message types.
Connecting subscribes the client to data and state events. Version 1 grows
only by adding optional fields and new message types; a client must ignore
fields and types it does not know.

Requests may include an unsigned integer `id`. Each request with an id gets
one reply with that id: `ack`, `status`, `chat_history` or `error`. An ack means accepted
for processing. It does not mean a connection or transmission completed.
Callsign validation happens in the daemon; an accepted but invalid `mycall`
can still be rejected there with a warning log.

```json
{"type":"mycall","callsign":"N0CALL","id":1}
{"type":"ack","id":1}
{"type":"status","id":2}
{"type":"status","id":2,"connected":false,"cp_desync_episodes":0}
{"type":"connect","source":"N0CALL","destination":"W1AW","id":3}
{"type":"ack","id":3}
{"type":"session","state":"connected","remote_call":"W1AW"}
{"type":"send","data":"hello dashboard","encoding":"utf8","id":4}
{"type":"ack","id":4}
{"type":"data","data":"hello dashboard","encoding":"utf8"}
{"type":"data","data":"AP8=","encoding":"base64"}
{"type":"ptt","state":true}
{"type":"busy","state":false}
{"type":"snr","db":14}
{"type":"level","level":2}
{"type":"heard","stations":[{"call":"W1AW","last_heard_ms":1761452712300,"snr_db":14,"level":2}]}
{"type":"buffer","bytes":15}
{"type":"buffer","bytes":0}
{"type":"disconnect","id":5}
{"type":"ack","id":5}
{"type":"session","state":"disconnected"}
{"type":"listen","enabled":true,"id":6}
{"type":"ack","id":6}
{"type":"listening","state":true}
{"type":"error","message":"Invalid message"}
```

For `send`, omitted `encoding` means `utf8`. Use `base64` for arbitrary bytes;
invalid base64 produces an error with the request id. Received `data` always
specifies its encoding and preserves every byte. Raw WebSocket binary frames
are not payload messages. `heard` is a full snapshot of up to 32 recent
stations -- session peers and stations whose station-ID beacons were received
-- including the last-heard timestamp and, for beacon entries, the grid the
beacon carried, rather than a list of all RF activity. The list of all
decoded coppa frames is the opt-in `monitor` stream (from 0.19.0, below).
`buffer` is sent when the count of host bytes not yet sent or acknowledged
changes, the same moment the VARA `BUFFER` line goes out.

Data, session, PTT, busy, SNR, level, heard, buffer, speed-level, `chat`,
`chat_receipt`, `listening` and file (`file_offer`, `file_state`, `file_progress`,
`file_complete`) events use a reliable queue for each client. A client either receives them in order or
its connection closes. If 256 pending messages fill that queue, the server
disconnects that client; it never silently skips a state or data event.
Replies go directly to the requesting socket. Reconnect and query `status`
after losing a connection.

#### What `status` reports

A daemon fills in more of the `status` reply than the minimal example above.
Each field appears only once the daemon has published it, so a server with no
daemon behind it still sends `{"type":"status","id":2,"connected":false,"cp_desync_episodes":0}`.
Idle, a reply looks like this:

```json
{"type":"status","id":1,"connected":false,"cp_desync_episodes":0,"ptt":false,"busy":false,"waiting_for_clear_channel":false,"buffer":0,"speed_level":2,"speed_level_mode":"auto","speed_levels":[1,2,3,4,5,6,7,8],"mycall":"N0CALL","max_tx_s":30,"max_tune_s":30,"loop_age_ms":212,"heard":[],"phy_mode":{"tx":null,"rx":null},"listening":false}
```

A client that joins 1.2 s into a transmission learns it at once:

```json
{"type":"status","id":1,"connected":false,"cp_desync_episodes":0,"ptt":true,"ptt_keyed_ms":1234,"busy":false,"waiting_for_clear_channel":false,"buffer":0,"speed_level":2,"speed_level_mode":"auto","speed_levels":[1,2,3,4,5,6,7,8],"mycall":"N0CALL","max_tx_s":30,"max_tune_s":30,"loop_age_ms":95,"heard":[]}
```

In a session, `remote_call`, `snr`, `level` and `cfo` appear as before, and
`link` is added while the session has an ARQ link:

```json
"link":{"in_flight":1,"retries":1,"max_retries":10,"rto_ms":5200,"fade_hold":false}
```

| Field | Meaning |
|---|---|
| `ptt` | PTT state the daemon last commanded |
| `ptt_keyed_ms` | Milliseconds PTT has been keyed, computed when the reply is built. Present only while `ptt` is true |
| `busy` | Last `busy` push value (RX-band occupancy) |
| `waiting_for_clear_channel` | True while a transmission is held by `[station_id] busy_hold_ms` for a clear channel |
| `buffer` | Host bytes not yet sent or acknowledged (the VARA `BUFFER` count) |
| `speed_level` | The engine's speed level, which our next new frame is encoded at. A retransmission can go out at another level (the low-rate floor, COP-68 fade hold, or an adaptive session's step-down retry); `phy_mode.tx` reports the level each frame was keyed at. With `[session] adaptive_speed_level = true` it moves during a session (see [Session speed level](#session-speed-level)) |
| `speed_level_mode` | `auto` (no manual speed-level pin) or `manual` (pinned by `set_speed_level`) |
| `speed_levels` | Levels `set_speed_level` accepts on this engine (HF 1-8, VHF 1-9) |
| `phy_mode` | `{"tx":..,"rx":..}`: the waveform of the last session frame keyed (`tx`) and of the last session frame a session handler accepted (`rx`), each `null`, `"floor"` or `"ofdm:<level>"`. Both are `null` before session activity and after the session ends. Frames for other stations, stale ACKs and replayed handshakes do not change `rx` (0.17.0) |
| `mycall` | Callsign in force; absent when none |
| `max_tx_s` | `[radio] max_tx_duration_s` |
| `max_tune_s` | Longest TUNE accepted: the smaller of `max_tx_s` and 120 |
| `tune_single_hz` | Optional dashboard single-tone default: 575 on `HF_NARROW`, 1500 on other profiles. A standalone server may omit it |
| `loop_age_ms` | Milliseconds since the daemon's event loop last completed its 500 ms housekeeping tick or a busy-channel wait step, computed when the reply is built |
| `heard` | The same snapshot the `heard` push carries |
| `link` | Session ARQ link: `in_flight`, `retries` (transmissions of the in-flight segment minus one), `max_retries`, `rto_ms`, `fade_hold`. Absent without a session link |
| `chat` | `true` while a session that negotiated chat is up, `false` while a session without it is up; absent with no session. See [Chat](#chat) |
| `files` | From 0.22.0, the live file transfers (at most one each way), each with its state and byte count; absent when there are none. See [Files](#files) |

Every reliable state push (`session`, `ptt`, `busy`, `snr`, `level`, `heard`,
`buffer`, `speed_level`, `phy_mode`) has a matching `status` field, and the daemon updates
the field before it pushes. A client that sends `status` after connecting
therefore never ends on an older value than the pushes it then receives.
`chat` and `chat_receipt` pushes match the `chat_history` reply instead: the
daemon updates the history before it pushes.
File pushes match `status.files` the same way: the daemon updates the list
before it pushes.

#### TUNE and speed level requests

`tune` keys the TX-level calibration tone, exactly like VARA `TUNE`.
`seconds` defaults to 10 and must be greater than 0 and at most `max_tune_s`.
Without `single_hz` the tone is 450 + 700 Hz on `HF_NARROW` or
700 + 1900 Hz on other profiles. With it, a single tone at that
frequency, between 300 and 3000 Hz (the CLI's `coppa tune --single`).
A daemon with no callsign in force refuses it:

```json
{"type":"tune","id":2}
{"type":"ack","id":2}
{"type":"ptt","state":true}
{"type":"ptt","state":false}
{"type":"tune","seconds":5,"single_hz":1500,"id":3}
{"type":"ack","id":3}
{"type":"tune","seconds":120,"id":4}
{"type":"error","message":"TUNE seconds must be greater than 0 and at most 30","id":4}
{"type":"tune","seconds":5,"single_hz":5000,"id":5}
{"type":"error","message":"TUNE single_hz must be between 300 and 3000 Hz","id":5}
{"type":"tune","id":6}
{"type":"error","message":"No callsign is set; set MYCALL before TUNE","id":6}
```

`set_speed_level` takes an integer level or the string `"auto"`. A request
without `level` is an error, so a typo cannot silently mean `auto`:

```json
{"type":"set_speed_level","level":3,"id":7}
{"type":"ack","id":7}
{"type":"speed_level","level":3,"mode":"manual"}
{"type":"set_speed_level","level":9,"id":8}
{"type":"error","message":"Speed level 9 is not available on this profile (levels 1-8)","id":8}
{"type":"set_speed_level","level":"auto","id":9}
{"type":"ack","id":9}
{"type":"speed_level","level":2,"mode":"auto"}
```

`set_speed_level` pins the level every new frame uses, sessionless or in a
session, until `{"level":"auto"}` or a restart. In a session a pin also
turns off the low-rate floor and the session speed-level controller. Setting
`level` to `auto` clears the pin and applies the session controller's level
when a session is up and its controller has engaged, otherwise the current
rate-loop level. Sessionless ARQ acknowledgments feed rate recommendations
to the rate loop. Connected-session acknowledgments feed the session
controller instead, and only with `[session] adaptive_speed_level = true`
(see [Session speed level](#session-speed-level)). While pinned, both keep
learning from acknowledgments, but the pin blocks their level changes and
the rate loop's probes. COP-68 fade-hold retransmissions still use the fade-hold level.
`level` (push and `status`) is the peer's level as decoded; `speed_level` is
ours. The `speed_level` push is sent whenever the level our next frame uses
or the mode changes, including the rate loop's and the session controller's
own changes, and when a session ends and the engine returns to the
sessionless level.

Spectrum, audio levels, logs and decode-failure aggregates are disposable
telemetry on a separate lossy channel. Lag can skip these messages without
affecting reliable events. Spectrum, audio levels, logs and the channel
monitor each require an independent opt-in:

```json
{"type":"spectrum","enabled":true}
{"type":"audio_level","enabled":true}
{"type":"log","enabled":true}
{"type":"monitor","enabled":true}
```

The `monitor` stream (from 0.19.0) carries one message for every coppa frame
this station decodes or keys, including frames between two other stations,
with the source and destination callsigns, the frame kind, the S/N and speed
level when they exist, and the payload size. Text payloads come as `text` and
other payloads as `base64`. The fields and examples are in
[HOST-API.md](HOST-API.md#channel-monitor).

Set `enabled` to false to stop a stream. Spectrum frames contain 128 dB bins,
`timestamp_ms`, `freq_low_hz` and `freq_high_hz`. The bins span the engine's
current `[freq_low_hz, freq_high_hz)` interval, queried on each update: 350 to
2750 Hz for HF standard, 350 to 5950 Hz for VHF wide. The wider band has
coarser bins, about 43.75 Hz each, sampled from an approximately 11.7 Hz FFT.

```json
{"type":"log","level":"info","message":"Frame decoded successfully","timestamp_ms":1761452712300}
{"type":"decode_fail","count":6,"timestamp_ms":1761452712300}
```

Logs carry INFO, WARN and ERROR events with the console line's `key=value`
fields appended to the message, so a refusal shows its reason:

```json
{"type":"log","level":"warn","message":"coppa_daemon::event_loop: MYCALL rejected callsign=!!bad!! error=Invalid callsign character: '!'","timestamp_ms":1793600129709}
```

Each message is truncated to 2 KiB, fields included.
`decode_fail` is unconditional and reports a cumulative failure count at most
once per 500 ms. Neither diagnostic stream is a delivery receipt.

#### Chat

COP-121 adds chat with the session peer, with a delivery receipt for each
message. Both stations must run coppad 0.11.0 or later, built with the
`websocket` feature and with `[host] websocket_enabled = true`: only then do
they agree on chat when the session connects (SPEC §23, ADR-013). `status`
says whether the current session has it.

Message ids are per station: A's `message_id` 7 and B's `message_id` 3 below
are the same message. A chat between VK3ABC (A) and W1AW (B), each with a
dashboard open:

```text
A -> {"type":"chat","text":"Good morning, 5/9 here","id":12}
A <- {"type":"ack","id":12}
A <- {"type":"chat","message_id":7,"direction":"out","text":"Good morning, 5/9 here","remote_call":"W1AW","timestamp_ms":1762600921000,"state":"sending"}
B <- {"type":"chat","message_id":3,"direction":"in","text":"Good morning, 5/9 here","remote_call":"VK3ABC","timestamp_ms":1762600923400,"state":"received"}
A <- {"type":"chat_receipt","message_id":7,"state":"delivered","timestamp_ms":1762600926700}
```

`delivered` means the other station's coppad acknowledged the last frame
carrying the message. It does not mean someone read it.

A message is 1 to 512 UTF-8 bytes with at least one non-space character.
Refusals the WebSocket task can see from its `status` snapshot get an
`error` with the request's `id`, and nothing is queued:

```text
A -> {"type":"chat","text":"   ","id":13}
A <- {"type":"error","message":"Message is empty","id":13}
A -> {"type":"chat","text":"<600 bytes of text>","id":14}
A <- {"type":"error","message":"Message is 600 bytes; the limit is 512","id":14}
A -> {"type":"chat","text":"hello","id":15}        (no session)
A <- {"type":"error","message":"No session: call a station first","id":15}
A -> {"type":"chat","text":"hello","id":16}        (peer runs coppad 0.10.0)
A <- {"type":"error","message":"The peer's coppad does not accept chat: it needs coppad 0.11.0 or later with its WebSocket API enabled","id":16}
```

The daemon checks every request again. A message it accepted but could not
deliver gets a `failed` receipt with a reason:

```text
A <- {"type":"chat_receipt","message_id":8,"state":"failed","reason":"The session ended before the peer acknowledged the message","timestamp_ms":1762601102000}
```

The reasons are, verbatim:

- `The session ended before the peer acknowledged the message`
- `No session: call a station first`
- `The session is closing` (a disconnect is draining the link)
- `The peer's coppad does not accept chat: it needs coppad 0.11.0 or later with its WebSocket API enabled`
- `Too many messages are waiting to be delivered (32)`
- `Message is empty`, and `Message is <n> bytes; the limit is 512`

`chat_history` returns the last 100 messages since coppad started, oldest
first, each with its current state. It is answered directly with the
request's `id`. The dashboard sends it after every `hello`, so a reload or
reconnect shows every receipt it missed:

```text
A -> {"type":"chat_history","id":17}
A <- {"type":"chat_history","id":17,"messages":[{"message_id":7,"direction":"out","text":"Good morning, 5/9 here","remote_call":"W1AW","timestamp_ms":1762600921000,"state":"delivered"},{"message_id":8,"direction":"out","text":"73","remote_call":"W1AW","timestamp_ms":1762601050000,"state":"failed","reason":"The session ended before the peer acknowledged the message"}]}
```

`status` gains one optional field, `chat`:

```text
{"type":"status","id":5,"connected":true,"remote_call":"W1AW", ... ,"chat":true}
```

Chat travels on its own stream inside the session, so the order between
`send` data and `chat` messages from the same operator is not kept. Only
WebSocket clients send and see chat; VARA data-port clients keep receiving
host bytes only. History is in memory and is lost when coppad restarts, and
ids start again at 1.

#### Files

COP-280 lets a station send one file of up to 65,536 bytes to its session
peer. Both stations must run coppad 0.22.0 or later, built with the
`websocket` feature and with `[host] websocket_enabled = true`, the same
condition as chat: `status.chat` is `true`. The wire rules are SPEC §23.9
and the choices ADR-016. [HOST-API.md](HOST-API.md#files) has a full
accepted transfer.

A client sends `file_offer` with a `name` and base64 `data`. coppad computes
the size and SHA-256 itself and sanitises the name. The peer's clients get a
`file_offer` push with `"direction":"in"` and answer with `file_accept` or
`file_decline`. Either side may send `file_cancel`. Transfer ids are per
station, like chat's `message_id`.

```text
A -> {"type":"file_offer","name":"report.txt","data":"NzMgZGUgVkszQUJDCg==","id":20}
A <- {"type":"ack","id":20}
B <- {"type":"file_offer","transfer_id":4,"direction":"in","name":"report.txt","size":13,"sha256":"09bf3a908a370958fb896f05b3232fd07ebed5d1ce695935989a6ee4056684c7","remote_call":"VK3ABC","timestamp_ms":1766455202400,"state":"offered"}
B -> {"type":"file_decline","transfer_id":4,"id":6}
B <- {"type":"ack","id":6}
B <- {"type":"file_state","transfer_id":4,"direction":"in","state":"declined","reason":"Declined on this station","timestamp_ms":1766455210000}
A <- {"type":"file_state","transfer_id":1,"direction":"out","state":"declined","reason":"The peer declined the file","timestamp_ms":1766455213100}
```

A transfer starts `offered` and becomes `accepted` when the receiver
accepts. It then ends in exactly one final state, pushed as `file_state`:

- `delivered` (sender): the peer's coppad acknowledged every byte. It does
  not wait for the receiver's SHA-256 check.
- `complete` (receiver): every byte arrived and the SHA-256 matches. The
  `file_complete` push just before it carries the whole file as base64.
- `declined`, `unanswered`, `cancelled` or `failed`, each with a `reason`.

`file_progress` reports the bytes so far: on the sender, bytes the peer
acknowledged; on the receiver, bytes received. There is at most one per
segment, and the sender's last one has `bytes` equal to `size`.

The final-state reasons are, verbatim:

| Station | State | `reason` |
|---|---|---|
| sender | `declined` | `The peer declined the file`, `The peer is already receiving a file`, or `The peer refused the offer: it is outside the peer's limits` |
| sender | `unanswered` | `The peer did not answer within 120 seconds; its coppad may not accept files` |
| sender | `cancelled` | `Cancelled on this station` or `The peer cancelled the transfer` |
| sender | `failed` | `The peer refused the file data`, `The peer's copy does not match the SHA-256`, or `The session ended before the transfer finished` |
| receiver | `declined` | `Declined on this station` |
| receiver | `unanswered` | `Nobody answered the offer within 120 seconds` |
| receiver | `cancelled` | `Cancelled on this station`, `The peer cancelled the transfer`, or `The peer withdrew the offer: no answer within 120 seconds` |
| receiver | `failed` | `The peer sent file data that was not accepted, out of order or beyond the offered size`, `The received file does not match its SHA-256`, or `The session ended before the transfer finished` |
| sender, refused request | `failed` (on the `file_offer` push) | any `file_offer` error below, or `The session is closing` |

Refusals the WebSocket task can see get an `error` with the request's `id`,
and nothing is queued:

| Request | `error.message` |
|---|---|
| `file_offer` with 65,537 bytes | `The file is 65537 bytes; the limit is 65536` |
| `file_offer` with more than 87,384 base64 characters | `The file is over the 65536-byte limit` |
| `file_offer` with empty `data` | `The file is empty` |
| `file_offer` with bad base64 | `Invalid base64: <decoder message>` |
| `file_offer` with no session | `No session: call a station first` |
| `file_offer` when `status.chat` is `false` | `The peer's coppad does not accept files: it needs coppad 0.22.0 or later with its WebSocket API enabled` |
| `file_offer` while an outgoing transfer is live | `A file transfer to the peer is already in progress` |
| `file_accept` or `file_decline` for an id that is not a waiting incoming offer | `No file offer with transfer_id 4 is waiting` |
| `file_cancel` for an id that is not live | `No file transfer with transfer_id 9 is in progress` |

The daemon checks every request again. A `file_offer` it refuses after the
`ack` comes back as a `file_offer` push with `"state":"failed"` and a
`reason`. When several clients answer the same offer, the first answer
coppad processes wins.

The 120 s rule: an offer nobody answers ends as `unanswered` on both
stations. The receiver's timer starts when the offer arrives and the
sender's when the peer's coppad acknowledges it, so the receiver's ends
first. The sender then withdraws the offer. A coppad from 0.11.0 to 0.21.0
negotiates chat but skips file records without telling anyone, so this
timeout is the only sign of such a peer. There is no timer once the data
flows: a session that ends mid-transfer fails it on both stations with
`The session ended before the transfer finished`.

`status` lists live transfers in `files`, so a client that connects after
an offer arrived can still answer it:

```text
{"type":"status","id":9,"connected":true,"remote_call":"VK3ABC", ... ,"chat":true,"files":[{"transfer_id":4,"direction":"in","name":"report.txt","size":3000,"sha256":"<64 hex digits>","remote_call":"VK3ABC","state":"offered","bytes":0}]}
```

The receiver shows the offered name after a fixed rule: the text after the
last `/` or `\`, no control or invisible format characters, no leading dots,
at most 64 bytes, and `file` if nothing is left. So `../../etc/passwd`
shows as `passwd`. coppad writes nothing to disk and keeps no copy of a
finished file: `file_complete` goes once, to the clients connected at that
moment. Chat still goes in the next segment during a transfer, and file data
takes turns with `send` data one segment at a time. File bytes are not
counted in `BUFFER` or `buffer`. The dashboard Files tab uses the same WebSocket API.

### Setting the token

`websocket_enabled = true` needs `websocket_token` under `[host]`, or `coppad`
exits at startup with an error naming the key. The token must be at least 16
characters from `A-Z a-z 0-9 - . _ ~`. Generate one with:

```text
openssl rand -hex 32
```

```toml
[host]
websocket_enabled = true
websocket_token = "paste the output of openssl rand -hex 32 here"
```

Replace the placeholder with your own value. coppad refuses to start with the
placeholder, and with the token an earlier version of this guide printed here.

Make the config file readable only by the account `coppad` runs as
(`chmod 600`). `coppad --check` does not check the token; starting the daemon
does.

### Presenting the token

A client presents the token in either of two ways:

- `Authorization: Bearer <token>` on the upgrade request. Use this from
  scripts and programs that can set headers.
- A `token` query parameter: `ws://127.0.0.1:8400/?token=<token>`. Browser
  JavaScript cannot set headers on `new WebSocket(...)`, so a browser page
  must use this form.

```text
websocat -H "Authorization: Bearer $COPPA_WS_TOKEN" ws://127.0.0.1:8400/
websocat "ws://127.0.0.1:8400/?token=$COPPA_WS_TOKEN"
```

### Allowing a browser page

Browsers send an `Origin` header with every WebSocket handshake, naming the
page that opened it. When a handshake carries an `Origin`, it must match an
entry in `websocket_allowed_origins` exactly, even if the page also has the
token. The default is empty, so no web page can connect until you list it.
Scripts and programs that send no `Origin` header need only the token.

```toml
[host]
websocket_allowed_origins = ["http://localhost:3000", "https://dash.example.org"]
```

Each entry is `scheme://host[:port]`, exactly as the browser's address bar
shows the page's origin:

- `http` or `https` only, with no path, query, fragment or user name
  (`"http://localhost:3000/"` is refused; write `"http://localhost:3000"`).
- No wildcards. List each origin; another web app on a different local port
  is exactly the untrusted page this check keeps out.
- No default port: write `"http://localhost"`, not `"http://localhost:80"`,
  because browsers omit it.
- `"null"` is never allowed. It is the origin of sandboxed frames and
  `file://` pages.

Case does not matter. `coppad` checks every entry at startup and exits with an
error naming the bad one.

`websocket_allow_address_origin = true` (COP-176, off by default,
restart-only) also allows a page whose origin is `http://` plus the IP address
and port the connection reached: `http://192.168.1.40:8400` for a connection
to `192.168.1.40:8400`, `http://[2001:db8::5]:8400` for an IPv6 one, and plain
IPv4 when a `[::]` listener accepts an IPv4 client (on port 80 the origin
has no port, as browsers write it). It is for a phone or
tablet that opens the dashboard by whatever address its Wi-Fi gave this host,
which no fixed list can name. The rule refuses:

- every host name, even one that resolves to this address, so a DNS-rebinding
  page cannot use it (`http://localhost:8400` is refused on a loopback
  connection unless it is listed);
- another port, another IP address, and `https` (coppad has no TLS);
- a connection whose local address the operating system did not report.

The token is still required: the rule only replaces the list lookup for that
one origin. Listed origins keep working alongside it.

From an allowed page:

```js
const ws = new WebSocket("ws://127.0.0.1:8400/?token=" + encodeURIComponent(token));
ws.onopen = () => ws.send(JSON.stringify({ type: "status" }));
```

### What a refused client sees

The daemon refuses at the HTTP upgrade, before the connection becomes a
WebSocket, so a refused client never sends a command or receives a broadcast:

- An `Origin` that is not allowed gets `HTTP/1.1 403 Forbidden`.
- A missing or wrong token gets `HTTP/1.1 401 Unauthorized` with
  `www-authenticate: Bearer`.

A browser page sees only a failed connection: an `error` event, then close
code 1006. The daemon prints one line per refusal on stderr, without the token
or the request URI:

```text
WebSocket handshake from 127.0.0.1:50358 rejected (403): origin "https://evil.example" is not allowed
WebSocket handshake from 127.0.0.1:50360 rejected (401): token missing or invalid
```

On a non-loopback WebSocket address (`websocket_bind_address`, or
`bind_address` when that is unset), the token crosses the network in clear
text over `ws://`. Anyone who can watch that traffic can reuse it.

### What this does not cover

The VARA-style command and data ports, the ARDOP ports, both KISS TCP ports
and the AGWPE port have no authentication, so that Pat and other host
programs keep working. Any program on this machine can still connect to them
and key the transmitter.

Since COP-269, each of these ports closes a connection whose first bytes are
an HTTP request line (`GET `, `HEAD `, `POST ` or `OPTIONS `) or a TLS
handshake. A web page in your browser therefore cannot use them. coppad
logs one line for each refused connection:

```text
WARN coppa_host::web_guard: Refused a web request; closing the connection port="VARA command" kind="HTTP" peer=127.0.0.1:39540
```

It means a page you had open, or another program, tried to reach the modem
through that port. coppad acted on none of its bytes, and nothing went to the
radio. The line names the port and the client's address. It never holds the
request's bytes.

A host whose first bytes on a data port start the same way is refused too.
[HOST-API.md](HOST-API.md#security) gives the exact rule and these cases.

## Operator dashboard

`coppad` serves an operator dashboard at `GET /` on the WebSocket port
(COP-79, COP-83): one static page that sets a speed level, shows S/N, keys
TUNE and tells transmitting from a hang without a terminal.

1. Build `coppad` with the `websocket` feature, and set `websocket_enabled =
   true` and `websocket_token` under `[host]` (see
   [Setting the token](#setting-the-token)).
2. Add the page's own origin, exactly as the browser's address bar shows it,
   to `websocket_allowed_origins`: for example `"http://127.0.0.1:8400"`, and
   also `"http://localhost:8400"` if you open it by that name. The page's
   refusal line names the exact string to add.
3. Open `http://127.0.0.1:8400/`, type the token and press Connect. Loading
   the page needs no token. The page keeps the token in memory only, so a
   reload asks for it again; an automatic reconnect reuses it.

**From a phone or tablet** (COP-122): set up mDNS as in
[Finding coppad on the network](#finding-coppad-on-the-network-mdns), with
`websocket_bind_address = "0.0.0.0"` and `bind_address` left on
`"127.0.0.1"`, open `http://coppad.local:8400/`, and add that exact origin,
`"http://coppad.local:8400"`, to `websocket_allowed_origins`. Enter the token
and press **Connect**. Over `ws://` the token crosses the LAN in clear text. Below 800 px
wide the page is one column, and every button and input is at least 44 px
in both directions. This is tested at 390 px in headless Chrome on the
Station tab (`crates/coppa-daemon/tests/dashboard_touch.rs`), not on the
Chat tab and not on a physical phone. The Monitor tab has no controls; its
rows are checked for no sideways scroll at 390 px in the same test file.

The page has three tabs under the header, `Station` (the default), `Chat`
and `Monitor`. The header stays visible on all three. The Station tab holds
every card below. The page makes no external requests. Each card:

- **Header**: `Connection:`, `Daemon:`, `MYCALL`, the PTT lamp and the
  Channel (BUSY) lamp. See the table below.
- **Waterfall**: one row per `spectrum` frame (4 per second, only while the
  daemon receives audio), with a spectrum line underneath, a red line where
  PTT went on and a grey line where it went off.
- **RX level**: the `audio_level` RX reading as a bar from -60 to 0 dBFS
  (see [RX level](#rx-level)), and the last transmission's TX level.
- **S/N**: the last decoded frame's S/N, how long ago it arrived, and a
  sparkline of the last 2 minutes. When the connection drops the age is
  dropped too; after a reconnect the page takes the S/N from `status`, which
  has no arrival time, so the age is missing until the next frame decodes.
  CFO is the last decoded frame's offset.
- **Speed level**: `TX <n> · auto` or `TX <n> · manual` (ours), `RX <n>` (the
  peer's last decoded frame), `Auto` plus one button per level the profile
  accepts, and the buffer count. While the session is on the low-rate floor
  (`status.phy_mode`), the lines read `TX floor · auto` and
  `RX floor (last decoded frame)`. After a numbered selection the TX line
  shows the pinned level, because the next frame goes on OFDM. After a
  socket loss the page shows the integer text until the next `status`.
- **TUNE**: `Seconds` (default 10, at most `max_tune_s`), `Two-tone` and
  `Single tone 575 Hz` on `HF_NARROW`, or `Single tone 1500 Hz` on other profiles.
  The single-tone button waits for a fresh status after connection or reconnect.
  Both buttons are disabled while PTT is keyed. A TUNE cannot be stopped
  early; it ends after its seconds.
- **Session**: the session state, the ARQ link (in flight, retries, RTO, fade
  hold) and the heard list of recent session peers. The `Listen` switch
  turns answering inbound calls on or off (COP-270). Pressed, the line beside
  it reads `Answering calls to <MYCALL>`, or
  `Listening, but no MYCALL is set: calls are not answered`; released, it
  reads `Not answering calls`. The switch follows the daemon, not the click:
  it changes when coppad reports the new state, so two dashboards always
  agree, and a change made by a VARA or ARDOP host shows too. It is disabled
  while the socket is closed or the daemon does not report `listening`
  (coppad older than 0.20.0). The result of a click shows under it as
  `Listen: accepted` or `Listen: refused: <reason>`.
- **Log**: INFO, WARN and ERROR lines with their `key=value` fields, and
  received data.
- **Command box**: `MYCALL` and `Set`, `Call station` with `Call` and
  `Disconnect`, and `Send` (enabled only while a session is connected).

A request's result shows as `<request>: accepted` or
`<request>: refused: <reason>`. Accepted means accepted for processing; a
refusal the daemon makes later (an invalid `MYCALL`, for example) shows as a
WARN line in the log pane.

### The Chat tab

The Chat tab sends text messages to the session peer and shows whether each
one arrived (COP-121). To chat:

1. Run coppad 0.11.0 or later on both stations, built with the `websocket`
   feature and with `[host] websocket_enabled = true`. A peer without that
   connects as usual, but the Chat tab says
   `W1AW's coppad does not accept chat: it needs coppad 0.11.0 or later with its WebSocket API enabled.`
2. Connect a session from the Station tab (`Call station`, then `Call`). The
   called station must be listening: its dashboard's `Listen` switch,
   `[host] listen_on_start = true`, or a host's `LISTEN ON`.
3. Open `Chat`. The status line reads `Chatting with W1AW`. Type in
   `Message` and press `Send`. The counter under the input shows the size,
   for example `14 of 512 bytes`, and `Send` is disabled past 512 bytes.

Each line shows the time, `To <call>` or `From <call>`, the text and, for
messages you sent, its state:

| State word | Meaning |
|---|---|
| `Sending…` | coppad queued the message and is waiting for the peer's acknowledgement |
| `Delivered` | the other station's coppad received the message. It does not mean someone read it |
| `Not delivered: <reason>` | the session ended first, or coppad refused it; the reason is one of those in [Chat](#chat) |

A refused request leaves the text in the input and shows `Not sent: <reason>`
under the counter. A message received while the Station tab is showing raises
the tab's count, `Chat (2)`, which clears when you open the Chat tab; it does
not add a Log line. The page keeps the list across a lost connection and,
after it reconnects or reloads, replaces it from coppad's history (the last
100 messages since coppad started), with every state it missed. A message
can stay `Sending…` while coppad holds a fading link (see below); it turns
`Not delivered` when that session ends.

### The Monitor tab

The Monitor tab lists every coppa frame this station decodes or sends
(COP-275), including frames sent between two other stations. Use it to
follow a net, to tell a busy frequency from a dead one, and as the first
check in a two-radio test. Watching sends nothing on the air.

The page asks coppad for the `monitor` stream on every connect, whichever
tab is open, so frames heard while you look at `Station` are already listed
when you open `Monitor`. Rows run oldest first, newest last, and the list
stays at the bottom unless you scroll up. Each row shows:

- the local time the frame was decoded or keyed, as `HH:MM:SS`;
- `RX` for a frame this station decoded, or `TX` for one it keyed, drawn in
  the accent colour;
- the stations, `VK3ABC → W1AW`, or `KD9XYZ → all` for a broadcast datagram.
  A beacon names its sender on both sides;
- the frame kind as coppa names it on the wire, for example `data`, `ack`,
  `connect_req` or `beacon`;
- `S/N 26 dB`, or `S/N —` for this station's own frames and for floor
  frames, which carry no S/N;
- `level 2`, or `floor` for a frame sent on the low-rate floor waveform;
- the payload size, `5 bytes`;
- for a `data` or `datagram` frame, the first 80 characters of its text, or
  `binary` when the payload is not UTF-8.

The page keeps the newest 200 rows while it is open, and the count line
says how many frames it has seen, for example
`Showing the newest 200 of 250 frames since this page opened.` A lost
connection keeps the rows. A reload starts empty, because coppad keeps no
monitor history. A fade-protected burst shows as 12 `outer_data` rows, one
per frame on the air, with the size only; coppad does not rebuild another
pair's block. Text off the air is shown as plain text: control and
direction-changing characters show as `�`.

The stream is lossy, like the waterfall: on a busy channel a slow page can
skip rows. Frames without a coppa MAC header (sessionless ARQ, TUNE and
CW-ID tones) and failed decodes are not listed. See
[HOST-API.md](HOST-API.md#channel-monitor) for the message fields and
[LIMITATIONS.md](LIMITATIONS.md) for the gaps.

### Reading the header: transmitting or hung?

| Header shows | What it means | What to check |
|---|---|---|
| `Connection: Not connected` | The page has not connected, or you closed it | Type the token and press Connect |
| `Connection: Connecting…` | The WebSocket handshake is in progress | Wait; it should finish within a second |
| `Connection: Connected` | The page speaks protocol version 1 with the daemon | Nothing |
| `Connection: Refused or unreachable: check the token, and that [host] websocket_allowed_origins lists "<origin>"` | The socket never opened: wrong token (401), origin not allowed (403) or daemon not reachable. The browser cannot tell which | The token, the quoted origin in `websocket_allowed_origins`, and that `coppad` is running. The page does not retry |
| `Connection: Connection lost; reconnecting in <n> s…` | The socket was open and closed | Whether `coppad` is still running. The page retries after 1, 2, 4, 8, then every 15 s |
| `Connection: Connected, but the daemon speaks protocol version <n>; this page expects protocol version 1` | The daemon and the page are from different releases | Use the page the daemon serves |
| `Daemon: —` | Not connected | The `Connection:` line |
| `Daemon: running` | A `status` reply arrived within 5 s and the event loop ticked within 3 s | Nothing |
| `Daemon: waiting for a clear channel to transmit` | A transmission is held by `[station_id] busy_hold_ms` until the channel clears | The Channel lamp; another station is on frequency |
| `Daemon: event loop stalled for <n> s` | The process answers, but its event loop has not ticked for 3 s or more | The daemon log; a stuck radio, audio or PTT call. Restart `coppad` if it does not recover |
| `Daemon: not answering for <n> s` | The socket is open but no `status` reply came for 5 s | Whether the `coppad` process is alive and not starved of CPU |
| `PTT: —` | PTT state unknown (not connected) | The `Connection:` line |
| `PTT: RX` | The transmitter is not keyed | Nothing |
| `PTT: TX <x.x> s of <max_tx_s> s` | The transmitter is keyed, for that long, against `[radio] max_tx_duration_s` | Nothing; a frame or TUNE ends on its own |
| `PTT: TX <n> s: past the <max_tx_s> s limit. Check the radio and the PTT line.` | PTT has been keyed more than 2 s past the limit, so the daemon's own backstop should already have released it | The radio, the PTT line and the daemon log; see [PTT safety](#ptt-safety-when-coppad-stops) |

## Connected sessions: delivery and BUFFER

Data a host writes during a connected session (`CONNECT` from a VARA-style
host such as Pat) is acknowledged and, if lost, sent again. The other
station's host gets every byte once, in order.

- `BUFFER` counts bytes the other station has not yet acknowledged. It falls
  when the other station's ACK arrives, not when PTT releases.
- The receiving station keys briefly after each data frame to send its ACK,
  so its host sees `PTT ON` / `PTT OFF` for every frame it receives.
- One frame is in flight at a time: the sender waits for the ACK before it
  sends the next frame. On a clean HF link this carries about 60% of what an
  unacknowledged stream did; on a link that loses frames it is the only mode
  that delivers the data intact.
- A frame that is still unacknowledged after 5 retransmissions stops using
  the normal budget but does not immediately end the session: coppad holds
  the link, retransmitting at the most robust speed level the frame still
  fits, for as long as the other station stays decodable (any decoded frame
  from it, or even a frame whose header decodes while its payload does not,
  counts as evidence and restarts the patience clock). Only after 180
  seconds with no evidence at all does the session end: coppad sends
  DISCONNECT to the other station, reports `BUFFER 0` and then
  `DISCONNECTED`. On a link that has gone completely silent this takes
  about 3 minutes for the budget plus up to 3 more for the hold; on a link
  that is only faded, the session survives the fade instead of dropping.
  A held session shows a `BUFFER` count that is not progressing, and a host
  `DISCONNECT` still ends it immediately.
- coppad holds one session at a time. While a session exists (connecting or
  connected), every other `CONNECT_REQ` gets no answer, so that station's
  connect attempt times out.
  The one exception is a repeat from a caller whose inbound attempt is still
  pending (it did not hear the first answer): coppad answers it again (see
  "Inbound connect attempts" below).
  A second exception is a crossed call (COP-210): while coppad is dialing a
  station and hears that station's `CONNECT_REQ` to it, the station whose
  callsign sorts higher drops its own dial and answers, even with
  `LISTEN OFF`. Its host sees no `PENDING`; it gets `CONNECTED` for its own
  `CONNECT`, or `DISCONNECTED` if that handshake fails. In Auto the higher
  caller waits longer between its OFDM repeats, so it hears the lower
  station's floor request.
  A third exception is the station already in the session restarting
  (COP-271): a `CONNECT_REQ` from it on the same SSID, 30 s or more after the
  session connected, ends the old session without a frame to the peer (the
  host gets `DISCONNECTED`) and is answered as a new attempt (`PENDING`, then
  `CONNECTED`). Inside those 30 s coppad treats it as a late copy of the
  request that opened the session and ignores it.
  A host `CONNECT` is answered `DISCONNECTED`, to the dialling host only. Send
  `DISCONNECT` to end the current session before dialling again. An idle
  connected session ends by itself once coppad has heard nothing from the
  other station for 180 s and no data from it for 375 s (it sends one
  `DISCONNECT`, and the host gets `DISCONNECTED`), so a listening station whose peer vanished takes callers
  again about 3 minutes later.
- `[engine] arq_enabled` does not affect connected sessions; it only enables
  ARQ for sessionless traffic (`[host] sessionless_tx_enabled`).
- Dashboard chat (COP-121, see [Chat](#chat)) rides the same session but is
  not host data: its bytes are never counted in `BUFFER` or the WebSocket
  `buffer` value, so Pat's wait for `BUFFER 0` is unchanged. Queued chat goes
  out ahead of queued host bytes, one frame at a time. A host `DISCONNECT`
  still waits until queued chat is acknowledged, so a `73` sent just before
  it is delivered or reported as not delivered, never dropped silently.
- Both stations must run coppad 0.3.0 or later. An older station cannot
  decode this session format: its host receives extra header bytes in the
  data, it never acknowledges, and the newer station disconnects after the
  retry budget. coppad logs `Session data frame is not a reliable transport
  PDU` when an older station sends to it.

## Half-duplex turnaround

A half-duplex rig cannot receive while it is keyed, and a station that has just
sent a frame stays keyed for a while after its last audio sample: its
`[radio] ptt_tail_delay_ms` (default 200 ms), or its rig's VOX hang time. A
reply keyed in that window goes out to a station that cannot hear it.

`coppad` therefore holds every key-up that follows a decoded frame until
`[radio] turnaround_ms` (default 500) has passed since that frame decoded. This
covers data ACKs, CONNECT_ACK/CFM, CP-negotiation replies, and anything else
the daemon transmits in that window. A transmission more than `turnaround_ms`
after the last decoded frame keys at once, and a transmission queued behind
one already on the air is not held, since PTT is already asserted. While it
holds, the daemon keeps reading its audio input, so no received audio is lost.

```toml
[radio]
turnaround_ms = 500
```

Set it above the **other** station's PTT tail plus its radio's TX→RX switching
time:

- With `ptt_method = "vox"` on the other station, its rig holds TX for its own
  VOX delay, often 0.3-1 s. That is the number to beat, not
  `ptt_tail_delay_ms`.
- The cost is up to `turnaround_ms` of extra latency per reply. A long value
  only costs throughput; a short one loses replies.
- At startup `coppad` warns when `turnaround_ms` does not exceed this station's
  own `ptt_tail_delay_ms`, since a peer configured the same way would still be
  keyed. It only warns: the peer's real tail cannot be known locally.
  `coppad --check` does not print this warning.
- `turnaround_ms = 0` disables the hold, and replies key at once.

The key lives in `[radio]`. A `turnaround_ms` under `[session]` (from older
example configs) has never been read.

Known gap: the hold is receive-side. Connected sessions avoid the collision
by running one frame at a time: the sender waits for the ACK before it keys
the next frame (COP-38). Sessionless ARQ (`arq_enabled`, window 8) still has
the gap: a station with several ARQ segments queued re-keys for the next one
the moment its own PTT releases, so the other station's ACK can still collide
with that next frame. Sender-side turn discipline is a separate follow-up. The hardware acceptance test for this
behaviour is `docs/testing/cable-loop-turnaround.md`.

## Ending a session (DISCONNECT)

A host `DISCONNECT` gets `OK` at once. coppad then sends the data the host
already queued for the session, one frame at a time, each ACKed by the peer
(COP-38), and only after the last ACK keys the DISCONNECT frame on its own.
The host sees `BUFFER` fall to `BUFFER 0`, then one `DISCONNECTED`. With
nothing queued or un-acked, `DISCONNECTED` follows at once, as before.

- A repeated `DISCONNECT` changes nothing: the host still gets one
  `DISCONNECTED`.
- While a frame waits for its ACK, COP-38's retry budget bounds the drain:
  a peer that never ACKs ends it after about 3 minutes. If nothing can key
  for 10 s, for example because the frequency gate holds wideband TX,
  coppad drops the rest sooner. Either way it
  drops what is left, tries to send the DISCONNECT frame and pushes
  `DISCONNECTED`. A block that held the data also refuses that frame, and
  the peer then ends the session on its own timeout. A long queue that keeps
  moving drains in full, so allow for its airtime: at levels 1-2 each frame
  is about 1.4 s on air, plus the peer's ACK.
- A `CONNECT` sent before `DISCONNECTED` arrives ends the drain at once: the
  rest is dropped and the DISCONNECT frame goes out before the new
  `CONNECT`.
- A CONNECT_REQ from another station, or from the draining peer itself,
  gets no answer while the drain runs (the draining session is still the
  one session coppad allows), so that caller's handshake times out and it
  must call again after `DISCONNECTED`.
- Host data written after `DISCONNECT` is not sent on that session.
- Data the peer sends while the drain runs is still ACKed and delivered to
  the host, so two stations that both sent `DISCONNECT` with data queued
  drain each other's queues instead of retrying until the budget runs out.
- `ABORT` during the drain ends it at once (COP-42): the rest is dropped,
  no DISCONNECT frame is sent, and the host gets one `DISCONNECTED`.
- A remote DISCONNECT or a session timeout still drops unsent data at once.

When CW ID is on, the DISCONNECT frame that ends a session is followed by
this station's callsign in Morse in the same transmission. See "Morse (CW)
ID at session end" below.

## Morse (CW) ID at session end

When CW ID is on, a station that ends a session keys its callsign in Morse
right after its DISCONNECT frame, in the same transmission. The ID is a
1000 Hz tone with 5 ms raised-cosine edges, at the same peak level as the
OFDM audio. It goes through the same transmit path as every frame, so the
callsign gate, the wideband gate, the busy-channel wait, turnaround and the
PTT rules all apply to it.

```toml
[station_id]
cwid = "host"
cwid_wpm = 20
```

`cwid` decides who turns it on and off:

| `cwid` | CW ID | Host `CWID ON` | Host `CWID OFF` |
|---|---|---|---|
| `"host"` (default) | off until a host sends `CWID ON` | `OK`, turns it on | `OK`, turns it off |
| `"always"` | on | `OK`, no change | `WRONG`, stays on |
| `"never"` | off | `WRONG`, stays off | `OK`, no change |

The state applies to the whole daemon. With several hosts connected, the
last one to send `CWID ON` or `CWID OFF` wins. `CWID` alone, or with any
other argument (`CWID TRUE`, `CWID MAYBE`), gets `WRONG` and changes
nothing. coppad logs each change at `INFO` (`CW ID turned on by VARA client
3`) and each refusal (`CWID OFF refused: [station_id] cwid = "always"`). At
startup it logs the current state, for example:

```text
INFO coppa_daemon::event_loop: CW ID after each session this station ends: off until a host sends CWID ON ([station_id] cwid = "host", 20 WPM)
```

Pat's VARA HF driver sends `CWID ON` every time it starts. Under the
default `cwid = "host"`, that turns the CW ID on for the daemon, and every
Pat session this station ends gains about 4.7 s of Morse for a 6-character
call at 20 WPM. Set `cwid = "never"` if you do not want it.

ARDOP hosts send `CWID TRUE` or `CWID FALSE` on the ARDOP command port.
coppad always echoes the line, because a `WRONG` there would break Winlink
Express init. Under `"host"` it applies the change. Under `"always"` or
`"never"` the state does not change, and coppad logs, for example,
`ARDOP CWID FALSE echoed but not applied: [station_id] cwid = "always"`.

The CW ID follows every DISCONNECT frame this station sends to end a
session:

- a host `DISCONNECT`, once the queued data has drained;
- a host `DISCONNECT` of a pending inbound attempt;
- a session that COP-38's retry budget ends as a link failure;
- a stalled drain that coppad ends;
- a `CONNECT` that ends a drain.

One transmission then carries the frame and the ID:

```text
PTT on | pre-delay | [station-ID frame, if due] | DISCONNECT frame | 7 units of silence | callsign in Morse | PTT tail | PTT off
```

There is no CW ID after `ABORT` (no frame is sent), after the other station
disconnects (this station sends nothing), after a session times out with no
drain, or after `TUNE`, a beacon or sessionless data. The OFDM station-ID
frame still covers the 10-minute rule as before.

coppad keys the callsign in force (`MYCALL`, or `[engine] callsign`) with
any `-SSID` dropped, because the SSID is a network address and not part of
the licensed call. `N1CALL-10` keys `N1CALL`. A `/` portable designator
stays, so `N1CALL/P` keys `N1CALL/P`.

`cwid_wpm` takes 10 to 20 (default 20). 47 CFR 97.119(b)(1) caps a CW ID
sent by an automatic device at 20 WPM. Any other value stops coppad at
startup:

```text
Error: [station_id] cwid_wpm = 25 is outside 10-20; 47 CFR 97.119(b)(1) caps an automatic CW ID at 20 WPM
```

`coppad --check` checks syntax and types only, so it does not report this.
A `cwid` value other than the three above fails both, naming the key.

Timing follows PARIS: one unit is 1.2 / WPM seconds. Airtime of the Morse
part, including its 7-unit lead-in:

| Callsign | Units | 20 WPM | 10 WPM |
|---|---|---|---|
| `N1CALL` | 78 | 4.68 s | 9.36 s |
| `VE3ABCD` | 80 | 4.80 s | 9.60 s |
| `N1CALL/P` | 108 | 6.48 s | 12.96 s |
| `00000000` (longest 8-character call) | 180 | 10.80 s | 21.60 s |

`[radio] max_tx_duration_s` (default 30, 1-3600) cuts any transmission that runs
longer. If the DISCONNECT frame plus the CW ID would not fit inside
`max_tx_duration_s` less a 2 s margin, coppad sends the frame alone and
logs a warning:

```text
WARN coppa_daemon::event_loop: CW ID skipped: the DISCONNECT frame (1.9 s) plus the CW ID (4.7 s) would exceed [radio] max_tx_duration_s = 3 less a 2 s margin
```

The margin leaves room for a prepended station-ID frame and the PTT
pre-delay. At the 30 s default, the longest call at 10 WPM still fits.

## Rig frequency and mode from a host (FREQ, MODE)

`FREQ` reads also work with `[radio] ptt_method = "tci"`. Sets and `MODE`
require rigctld.

With `[radio] ptt_method = "rigctld"`, a host on the VARA command port can
read the rig's frequency and mode. If the operator allows it, the host can
also set them. These commands are coppa extensions, like `TUNE`. VARA has no
such commands.

| Line | Reply | Effect |
|---|---|---|
| `FREQ` | `FREQ <hz>`, a fresh rigctld or TCI reading; `WRONG` with no rigctld or TCI backend or no clean answer | none |
| `FREQ <hz>` (decimal Hz, one argument) | `FREQ <hz>` as the rig reports it after the set; `WRONG` if refused or the rig did not accept it | sends `F <hz>`, then `f` |
| `MODE` | `MODE <token>`, the rig's own token (`USB`, `PKTLSB`, `CW`, `RTTY`, ...); `WRONG` as for `FREQ` | none |
| `MODE USB` / `LSB` / `PKTUSB` / `PKTLSB` (any case) | `MODE <token>` as the rig reports it after the set; `WRONG` if refused or rejected | sends `M <TOKEN> 0`, then `m` |
| `FREQ 7.074`, `FREQ -1`, `FREQ 1 2`, `MODE CW`, `MODE USB 2400`, `FREQUENCY` | `WRONG` | none |

The `0` in `M <TOKEN> 0` asks hamlib for the radio backend's default
passband. coppad never answers from a cached or default value: every reply
is a fresh reading from the rig.

Reads work whenever the PTT backend is rigctld or TCI. Sets require rigctld and also need:

```toml
[radio]
host_rig_control = true
```

`host_rig_control` is `false` by default. The command port has no
authentication, so any program on this machine can send it a line. Web pages
are refused (see [What this does not cover](#what-this-does-not-cover)). With
sets allowed, such a program could retune the rig.

coppad refuses a set with `WRONG` and logs one `INFO` line with the reason.
It checks in this order and reports the first reason that applies:

1. `[radio] host_rig_control` is `false`.
2. The PTT backend is not rigctld (including TCI). This includes a rigctld that was
   unreachable at startup, where coppad fell back to no PTT.
3. The frequency is 0 or above 30 GHz.
4. coppad is transmitting, or has sessionless data queued to send.
5. A session is live (connecting, connected or disconnecting).

With the default config, the log line reads:

```text
INFO coppa_daemon::event_loop: FREQ 7074000 refused: host rig control is off; set [radio] host_rig_control = true to allow it
```

The reply to a set is what the rig reports afterwards, not what the host
asked for. If the rig accepts `F 7074005` but reports 7074000, the host gets
`FREQ 7074000` and coppad logs a warning. A host should compare the reply
with its request.

```text
WARN coppa_daemon::event_loop: FREQ 7074005: rig reports 7074000 Hz after the set
```

A retune does not get around the frequency gate (COP-40). On a wideband
profile, coppad reads the rig's frequency before each transmission and
refuses it below 29.7 MHz. A host retune below 29.7 MHz on `VHF_FAST`
therefore gets a warning, and every later transmission is refused until the
rig is retuned:

```text
WARN coppa_daemon::event_loop: FREQ 14074000: the rig is now below 29.7 MHz; the VHF_FAST profile's wideband gate will refuse every transmission until it is retuned
```

coppad talks to rigctld on its main event loop, as it does for PTT. A
healthy rigctld answers in milliseconds. A dead one stalls the loop for up
to about 4 s per query and about 6 s per set (a 2 s reconnect and a 2 s
read for each step).

Only the VARA command port has these commands. The WebSocket API, the ARDOP
command port and the C FFI have no frequency or mode control.

## BUSY lines on the command port

coppad watches the 300-2800 Hz band of the received audio and sends `BUSY ON`
or `BUSY OFF` to every connected host when the channel's occupancy changes.
A new state is reported only after it has held for 250 ms of received audio,
so:

- two consecutive `BUSY` lines are at least 250 ms of audio apart;
- a station that keys up is reported about 250 ms later, and its end is
  reported about 250 ms after it stops (a long broadband signal can read
  clear earlier, see the known gap below). When coppad reads a long stretch of
  buffered audio at once (after a stall, or while it waits to transmit) and
  reports a change for it, the next change can be reported up to that
  stretch's length later: at most the length of coppad's input ring,
  `[audio] buffer_size` samples (about 170 ms at the default 8192 samples
  and 48 kHz; a larger `buffer_size` raises this bound in proportion);
- a burst shorter than 250 ms is never reported.

Detection always runs. `[station_id] busy_hold_ms` does not change it: that
key only enables coppad's own courtesy wait before it transmits.

Known gap: the noise floor is estimated across the whole audio spectrum, not
only the 300-2800 Hz band. A receiver whose audio is much quieter outside
that band, which is typical of an SSB rig, can read as one long `BUSY ON` on
a quiet band. The floor also adapts to a steady broadband signal, so a long
transmission can read as `BUSY ON` followed by `BUSY OFF` within half a second
while it is still on the air, and coppad's own courtesy wait then lets its
transmission out over it.

## Inbound connect attempts

MYCALL accepts one to five callsigns. The first identifies transmissions;
coppad answers a call to any listed callsign. LISTEN OFF immediately ends
a pending inbound attempt with CANCELPENDING and leaves established
sessions and outbound dials alone. ARDOP `LISTEN FALSE` does the same for
an ARDOP host: after its echo, the host gets `DISCONNECTED` and then
`NEWSTATE DISC ` (COP-247; see [ARDOP.md](ARDOP.md)). See
[BPQ.md](BPQ.md) for scanning gateways.

A WebSocket client turns listening on or off with
`{"type":"listen","enabled":true}` (COP-270); the dashboard's `Listen`
switch sends it. `false` ends a pending inbound attempt exactly as
`LISTEN OFF` does. Listening is one switch for the whole daemon: every
WebSocket client gets `{"type":"listening","state":..}` when any host
changes it. WebSocket clients see `listening` and `session`, but not
`PENDING` or `CANCELPENDING`. `[host] listen_on_start = true` starts coppad
listening, as if a host had sent `LISTEN ON`; it is restart-only, and a
value a host sets lasts until coppad restarts. Calls are answered only while
a callsign is set (`[engine] callsign` or a host's `MYCALL`).

A listening coppad (`LISTEN ON`) pushes `PENDING` to every host when it
answers another station's `CONNECT_REQ`. The attempt then ends in `CONNECTED`
when the caller confirms, or in `CANCELPENDING` when the handshake does not
complete: no confirmation within 30-35 s (longer on HF_NARROW, see
[Narrow segments](#narrow-segments-hf_narrow)), the caller sent `DISCONNECT`, or its
confirmation was rejected. `CANCELPENDING` is not followed by `DISCONNECTED`,
except when the host itself sends `DISCONNECT` during the attempt: it then
gets `CANCELPENDING` and then `DISCONNECTED`. A repeat `CONNECT_REQ` from the
same caller while its attempt is pending is answered again, without a second
`PENDING`. A `CONNECT_REQ` from the station already connected, 30 s or more
after the session connected, is a restart: the host gets `DISCONNECTED`, then
`PENDING`, then `CONNECTED` (see "Connected sessions" above). A `CONNECT_REQ`
coppad ignores (not listening and not a crossed call, addressed to another
callsign, or unreadable) produces no line.

## Host clients that stop reading

coppad queues every command-port line for each connected host. If a host
stops reading and its socket buffers fill, coppad drops `BUSY` and `SNR`
lines once 64 lines are waiting; the next change sends a fresh value. It
keeps every other line (`PTT`, `PENDING`, `CANCELPENDING`, `CONNECTED`,
`DISCONNECTED`, `BUFFER`, `IAMALIVE` and command replies). If 1024 lines are waiting, coppad writes
what is queued, closes the connection and logs `VARA command-port client is
not reading; disconnecting it`. A host never misses a state line while its
connection stays open. Find out why the host stopped reading, then reconnect
it.

The data port queues each received payload for each connected host. If a full port needs a
half-closed host's slot, coppad can close that connection with bytes still queued. A host
that reads again before 1024 payloads are waiting gets all of them, in order.
If 1024 payloads are waiting, coppad writes what is queued, closes the data
connection and logs `VARA data-port client is not reading; disconnecting it`.
The command port stays connected. A host never sees a gap in received data
while its data connection stays open.

For the OFDM KISS datagram port (8100), see [RETICULUM.md](RETICULUM.md).

## Session fade protection

Set `[session] fade_protection = "request"` to ask a 0.9.0 peer for RS(12,6)
erasure protection. The default `"accept"` uses it only when a peer asks.
`"off"` disables it even if a peer requests it. Two default stations keep the
existing session data path. Older peers cannot negotiate this mode.

Protection sends twelve packets in one keying and rebuilds a segment from any
six. At level 2 a burst takes about 16.4 seconds, before turnaround and ACKs.
This trades clean-channel throughput and latency for fade tolerance. When
`[radio] max_tx_duration_s` is too short for a burst with its safety margin,
the daemon sends the segment as a plain frame and warns once. This is a
session config setting; there is no VARA or ARDOP command to request it.
See SPEC §22 and ADR-012 for the protocol and BENCHMARKS for measurements.

## Session speed level

By default a connected session sends each segment at the engine's level when
the segment is cut: the configured level, a pinned level, or the sessionless
rate loop's level. It does not climb, and it steps down only through the
low-rate floor (after two unanswered windows) or COP-68 fade hold (after the
retry budget is spent).

With `[session] adaptive_speed_level = true` (default `false`,
restart-only), the session follows the other station's recommendation.
coppad 0.22.0 and later put the receiver's recommended level on every
session ACK that answers an OFDM frame (SPEC §18.3), whatever the
receiver's own setting. The sender's controller engages on the first ACK
that newly acknowledges its segment and carries a recommendation. It then
climbs one level per ACK that recommends more, drops at once to a lower
recommendation, and drops one level per unanswered window. The controller
changes the engine level between segments. A `set_speed_level` call (a pin,
or an unpin that hands control back to an engaged controller) can change it
while a segment is in flight. Before the retry budget is spent, a retransmission
goes at the most robust level from the controller's level up to, but not
including, the segment's first-send level whose budget still holds the
segment at the codeword count it was first sent with. When no such level
exists it repeats at its first-send level. A level whose budget is too small
is skipped, so one retry can move down more than one level. A peer that sends no
recommendation (the library `Link`, coppad before 0.22.0) never engages the
controller, so the session keeps its starting level.

A session frame's level comes from the first of these that applies:

1. A level pinned with `set_speed_level`. A pin also turns off the low-rate
   floor and the controller; fade-hold retransmissions still use the
   fade-hold level.
2. The low-rate floor, once it has taken over.
3. COP-68 fade hold, once a segment has spent its retry budget.
4. The session controller, with `adaptive_speed_level = true`, once engaged.
5. The engine level.

The controller is off on HF_NARROW and while the session uses RS(12,6) fade
protection ([Session fade protection](#session-fade-protection)); those
sessions keep a fixed level. While it is engaged, the retransmit timeout
allows for the other station's ACK at level 1, because that station picks
its own ACK level. Clearing a pin during a session hands control to the
controller if it has engaged. When the session ends, the engine returns to
the sessionless level and the `speed_level` push reports it if it changed.
`status.speed_level` and the `speed_level` push follow the controller;
`speed_level_mode` still reports only whether a level is pinned.

The switch ships off because the COP-368 bench run did not pass Decision D8:
on Watterson Moderate 24 dB, adaptive moved 0.3 B/s against fixed level 2's 0.5 B/s; on Watterson Poor 24 dB, adaptive moved 0.7 B/s against fixed level 2's 0.8 B/s
([BENCHMARKS.md](../BENCHMARKS.md#cop-305-connected-session-speed-level-adaptation),
[LIMITATIONS.md](LIMITATIONS.md#cop-305-connected-session-speed-level)).
