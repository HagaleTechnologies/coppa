---
id: low-rate-floor
title: What has the low-rate floor experiment measured?
kind: gotcha
status: current
maintainer: agent
sources:
  - BENCHMARKS.md
  - docs/LIMITATIONS.md
  - docs/OPERATING.md
  - results/cop-190/connect/metadata.md
  - crates/coppa-bench/src/floor_candidate.rs
  - crates/coppa-bench/src/floor_sweep.rs
  - crates/coppa-protocol/src/modem/floor.rs
  - crates/coppa-codec/src/floor.rs
  - docs/adr/014-cop190-low-rate-floor.md
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-daemon/src/session_fragments.rs
  - crates/coppa-protocol/src/floor_controller.rs
  - crates/coppa-host/src/websocket.rs
  - crates/coppa-daemon/src/web/index.html
verified:
  commit: b69d40a3f71226b7f0eec0eb4e4515f9188dd7cc
  date: 2026-11-29
links:
  - coppa-protocol
  - band-conventions
---
# What has the low-rate floor experiment measured?

For the transmitted floor frame level, see [What Coppa sends](../../docs/OPERATING.md#what-coppa-sends).

COP-187's batch header repair reduces experimental candidate errors on paired
development seeds. COP-190 then moved the measured 16-FSK design into the
production crates as air-protocol version 2. The library Link now uses it
for negotiated sessions, and coppad uses it for floor handshakes and floor
session data through the same shared `FloorController` (COP-202); both meet
the -6 dB connect bar in the recorded direction. coppad reports the active
waveform to WebSocket hosts and the dashboard as `phy_mode` (COP-210). The
remaining Poor failures on the frozen bench copy still violate the separate
acquisition bar, despite a favorable FER crossing. See
[measurements](../../BENCHMARKS.md#cop-187-experimental-header-repair)
and [open requirements](../../docs/LIMITATIONS.md#cop-169-robust-low-rate-floor).

Joint length/CRC decoding uses redundancy that independent hard nibble decisions
discard. A legal header hypothesis alone cannot justify delivery. Preserve the
version check, evidence threshold, payload CRC and padding checks, and continue
to count failed headers in SyncFailed.

The Capture adapter bounds history but requires an explicit batch decode.
COP-189's separate `CandidateStream` decodes overlapping windows once per second
and suppresses delivery of the same frame from successive windows. The
`floor_candidate --streaming` diagnostic uses it. A caller must supply trailing
audio through the next one-second decode interval. Work and retention bounds,
and the remaining production gap, are in
[LIMITATIONS](../../docs/LIMITATIONS.md#cop-169-robust-low-rate-floor).
COP-190 allocates the header's version value 2 as production air-protocol
version 2 (SPEC §0.3.3, ADR-014); the frozen v1 bytes, host fields and C ABI
are unchanged.

Run the long noise regression explicitly with
`cargo test --release -p coppa-bench --lib continuous_acquisition_300_seconds_noise -- --ignored`.
It covers seeded white noise, independently SSB-filtered one-second noise blocks
and a 1 kHz tone plus noise. It does not establish RF false-alarm probability
or a fading FER crossing.

`floor_mode sweep --rx batch|streaming|both` measures the production batch and
streaming receive paths. COP-191 adds `--waveform floor` using the production
`FloorFrame` and `FloorStream`, with one impaired capture per seed fed to both.
The noisy tail must cover the continuous receiver's next scheduled decode.
See [production sweep results](../../BENCHMARKS.md#cop-191-production-floor-sweeps)
for measured verdicts. Both receivers fail the sync-share bar on both channels,
with zero wrong payloads. The `connect` and `ramp` sweep drivers remain
unimplemented. Link and coppad each connected in 10 of 10 trials at -6 dB
AWGN with VK3ABC calling W1AW, meeting the connect bar; see the
[paired connection trials](../../results/cop-190/connect/metadata.md) for the
counts and trial setup. Watterson Poor ramp acceptance remains open. A codec
receive test does not prove session establishment, floor ACKs or OFDM
recovery.

CFO search in the experimental batch and continuous receiver uses thirteen
hypotheses from -150 to +150 Hz in 25 Hz steps. The experimental receiver's
matched-filter recurrence must use separate incoming and outgoing phases:
half-bin templates repeat every two symbols (1,920 samples). Reusing the old
one-symbol recurrence breaks the +/-75 Hz cases. Since COP-286 the production
bank (`coppa-codec::floor`) has no recurrence: each 120-sample block is
correlated once at its window-relative phase modulo 1,920, and a row sums
eight block results. `FloorStream` caches blocks and rows across calls and
drops whole seconds (25 template periods) on a drain, which is what keeps the
cached phases valid; see ADR-014's COP-286 amendment.
The bound is now sixteen sync candidates per hypothesis, or 208 per window.
See [the regression and remaining work](../../BENCHMARKS.md#cop-189-cfo-acquisition-repair).
COP-190 carries this search into the production floor receiver
(`coppa-protocol::modem::floor`); session negotiation shipped in the library
Link (COP-195) and coppad (COP-202), and fading tracking is still open.

Clean SSB tests must flush the FIR tail. Truncating at the original frame
length drops delayed payload samples and measures truncation as well as filtering.


COP-190 production development sweeps now exercise both floor receive paths
on identical persistent-channel captures. Favorable crossings still fail the
sync-share clause. See [the production measurements](../../BENCHMARKS.md#cop-190-production-floor-development-measurements)
for seeds, accounting and remaining acceptance work. A sweep's decoded floor
frame does not prove a connection.

The library floor controller reserves streaming delivery time in addition to
airtime. Keying interrupts capture, so Link breaks both OFDM and floor
acquisition history at each transmission boundary. Keeping OFDM history across
these gaps caused repeated losses in the level-8, 680-byte binary transfer
regression in `crates/coppa-engine/src/link/tests.rs`. Otherwise retained samples from before and
after transmission can be mistaken for contiguous audio. Probe recovery also
needs room before idle keepalives. See the
[session policy](../../docs/SPEC.md#negotiated-low-rate-floor-session-policy)
and `crates/coppa-engine/tests/floor_session.rs` for deterministic regressions.

Floor-enabled caller retry delays use the complete callsign ordering that also
chooses the answerer during simultaneous calls. A three-bucket delay based on
the last callsign byte left N0AAA and N0AAD synchronized until retries ran out.
The lexical answerer now waits through two OFDM windows and a floor response
window before retrying OFDM. Floor retries keep their normal response window. The paired-audio regression
covers these formerly equal delays; it does not establish the numerical
connection bar.

Discovery staggering can exceed the shared 30-second handshake expiry. For
N0AAD calling N0AAA, a six-second RTO and 500 ms turnaround delay the first
retry until 31 seconds. Link extends its local Calling timeout beyond that
retry and turnaround; retry exhaustion still ends silent calls. Keep these
bounds together when changing discovery timing. See `Link::run_timers` in
[link.rs](../../crates/coppa-engine/src/link.rs) and the boundary and exhaustion
tests in [link/tests.rs](../../crates/coppa-engine/src/link/tests.rs).

coppad keeps two RX waveform values. `phy_rx` is set when a frame is
dispatched, before any handler validates it, because the floor controller
reads it to pick the reply waveform. Hosts must never see it: a frame for
another station or a replayed handshake would move it. The host value
(`status.phy_mode.rx`, `EventLoop::phy_mode()`) comes from `rx_reported`, which
only an accepting session handler sets, as `Link::phy_mode()` does. Both
clear in `notify_session` once no session is live (COP-210).

coppad shares Link's simultaneous-call rules through
`floor_controller::answers_simultaneous_call` and `calling_retry_stagger`
(COP-210). The answering daemon replaces its own Connecting session with an
inbound one and records it in `crossed_dial`. That session is `Accepting`
like any inbound handshake, so every CANCELPENDING decision goes through
`host_pending()`, which excludes it: its host saw `CONNECTING`, never
`PENDING`. A crossed call bypasses `LISTEN OFF`. See
[LIMITATIONS](../../docs/LIMITATIONS.md#cop-169-robust-low-rate-floor)
for the stagger's cost.

COP-222: coppad recovers an oversized in-flight slot with floor fragments
(`crates/coppa-daemon/src/session_fragments.rs`); only the ordinary session ACK
retires it. Wire rules: [SPEC floor policy](../../docs/SPEC.md#negotiated-low-rate-floor-session-policy).
