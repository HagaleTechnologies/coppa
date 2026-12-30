# Coppa

Coppa is an open-source OFDM modem and Rust library for amateur radio on HF and VHF,
licensed MIT OR Apache-2.0. Its waveform, FEC and protocol are published as a normative,
versioned specification ([docs/SPEC.md](docs/SPEC.md)), detailed enough to build an
interoperable implementation without reading the Rust source. Host programs such as Pat
drive it over the de-facto TCP TNC command sets they already speak: VARA-style, ARDOP,
AGWPE and KISS ([docs/HOST-API.md](docs/HOST-API.md)). The OFDM modem is not RF-compatible
with VARA or any other proprietary modem, and by policy it never will be. Every contribution
follows the
[clean-room and licensing policy](docs/DECISIONS/2026-11-09-clean-room-and-licensing-policy.md).

[![CI](https://github.com/HagaleTechnologies/coppa/actions/workflows/ci.yml/badge.svg)](https://github.com/HagaleTechnologies/coppa/actions)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](#license)

## Status

| Component | Status | Notes |
|-----------|--------|-------|
| OFDM modem | Implemented | Engine encode/decode and streaming receive use the OFDM transceiver. See [receiver limits](docs/LIMITATIONS.md) for profile-specific carrier-offset search ranges and [ADR-012](docs/adr/012-cop128-cfo-hypothesis-search.md#measurements-and-verification) for measured decoding results. |
| Modulation and speed levels | Implemented | Nine levels, 1–9, using BPSK, QPSK, 8PSK, 16-QAM and 64-QAM on OFDM carriers; HF supports 1–8, and level 9 is VHF-only |
| Payload FEC | Implemented | One NR BG2 LDPC mother code with per-level shortening and rate matching |
| Frame protection | Implemented | Golay-protected header with CRC-16; CRC-32 for each payload codeword |
| ARQ and protocol stack | Implemented | Selective-repeat ARQ, session management and optional Huffman + LZ4 compression; connected-session data is always acknowledged and retransmitted (stop-and-wait); sessionless ARQ (`arq_enabled`) defaults off |
| CLI | Implemented | Loopback and WAV transmit/receive; live audio requires `cpal-backend` |
| Daemon event loop | Implemented | Processes audio and host events; live audio requires `cpal-backend` |
| ARDOP TNC host interface | Implemented, opt-in | Command/data ports default to 8515/8516; `ardop` feature, disabled by default; host-protocol interface only — both ends of a session run coppa — see [docs/ARDOP.md](docs/ARDOP.md) |
| VARA-style TCP interface | Implemented, opt-in | Control/data ports default to 8300/8301; server disabled by default; not RF-compatible with VARA; verified with Pat (Winlink) — see [docs/PAT.md](docs/PAT.md); protocol guide in [docs/HOST-API.md](docs/HOST-API.md) |
| C FFI | Implemented | Shared/static library with one-shot encode/decode, streaming decode, connected links (`coppa_link_*`), readable errors and an ABI version |
| Python binding | Implemented, not published | `bindings/python`: a stdlib-only `ctypes` binding that drives a connected link; Linux-tested; see [bindings/python/README.md](bindings/python/README.md) |
| iOS and Android libraries | Provided, not device-tested | Each release carries `coppa-ffi-<version>-ios.xcframework.zip` (arm64 device and simulator, iOS 15+) and `coppa-ffi-<version>-android.aar` (arm64-v8a and x86_64, API 24+); a Kotlin sample for the desktop JVM in [bindings/kotlin-sample](bindings/kotlin-sample/README.md); no phone measurement yet (COP-340); see [docs/tutorials/embedding.md](docs/tutorials/embedding.md#use-the-library-on-ios-and-android) |
| Operating profiles | Implemented | 48 kHz OFDM profiles with runtime speed-level selection within the configured band |
| Link adaptation | Implemented, limited calibration | Measurement-driven speed selection and ACK-driven RateLoop with ARQ enabled; no model inference; performance targets remain unmet, see [BENCHMARKS.md](BENCHMARKS.md) |
| Serial/GPIO PTT | Implemented, feature-gated | Daemon serial DTR/RTS uses `serial-ptt`; Linux GPIO (character device, `gpio:<chip>:<line>`; deprecated sysfs `gpio:<number>`) uses `gpio-ptt` |
| CM108 PTT | Implemented, no feature flag | Daemon CM108/CM119 HID GPIO PTT (AIOC, Digirig Lite, DRA) through a Linux `/dev/hidraw` node (`ptt_method = "cm108:<hidraw-path>[:<gpio>]"`); tested only against a regular-file stand-in |
| TCI radio link | Implemented, feature-gated (`tci`) | `coppad` receives and transmits audio, controls PTT, and reads frequency over one WebSocket; not yet tested with a real ExpertSDR3 or Thetis station; see [docs/OPERATING.md](docs/OPERATING.md#connecting-to-an-sdr-over-tci) |
| Release binaries | Provided, not hardware-verified | Linux x86-64/aarch64/armv7 (glibc 2.31+), Windows x86-64, macOS 11+ universal; see [Install](#install) |
| Service files | Provided, not hardware-verified | systemd unit and macOS launchd agent in `contrib/`; Raspberry Pi 4 install guide in [docs/tutorials/raspberry-pi-install.md](docs/tutorials/raspberry-pi-install.md) |
| Image packages | Provided, not hardware-verified, not yet upstream | DigiPi package in [`contrib/digipi/`](contrib/digipi/README.md) with [docs/tutorials/digipi.md](docs/tutorials/digipi.md); X6100 Buildroot package in [`contrib/buildroot/`](contrib/buildroot/README.md) with [docs/tutorials/x6100.md](docs/tutorials/x6100.md), receive only; upstream status in [docs/tutorials/upstream-packages.md](docs/tutorials/upstream-packages.md) |
| KISS datagrams (HF OFDM) | Implemented | Reticulum TCP KISS on port 8100; see [docs/RETICULUM.md](docs/RETICULUM.md) |
| KISS TNC (AFSK 1200) | Implemented, bring-up and testing only | Needs the kiss-tnc and cpal-backend features; not a Direwolf replacement; see [docs/TNC.md](docs/TNC.md) |
| IR-HARQ | Unwired codec primitive | Redundancy-version and combining support exists in the codec; engine/daemon retransmissions do not wire it into an operational IR-HARQ feature |
| VARA RF/waveform compatibility | Not supported | The TCP control interface is VARA-style; Coppa does not interoperate with VARA over RF |

## Features

- OFDM encode/decode with pilot-based channel estimation, channel equalization and streaming receive.
- Nine speed levels using OFDM carrier constellations from BPSK through 64-QAM; levels 1–8 on HF and 1–9 on VHF.
- NR BG2 LDPC payload coding with shortening, rate matching and interleaving; Golay and CRC-16 header protection, plus per-codeword CRC-32 payload checks.
- Selective-repeat ARQ and session management, with optional Huffman + LZ4 compression. Connected-session data is always acknowledged and retransmitted; sessionless ARQ is disabled by default.
- WAV file I/O and live CPAL audio with `cpal-backend`, including exact device IDs, selectable input/output channels, and hardware sample-rate conversion; daemon serial and Linux GPIO PTT with their respective feature flags, and Linux CM108 HID PTT with no feature flag.
- VARA-style TCP command/data interface for host applications, disabled by default and not RF-compatible with VARA.
- C FFI shared/static library with one-shot encode/decode, streaming decode, connected links (`coppa_link_*`), readable errors and an ABI version.
- Python binding (`bindings/python`, not published) that drives a connected link over audio samples.
- The same C library for phone apps in every release: an iOS XCFramework (arm64 device and simulator) and an Android AAR (arm64-v8a and x86_64), built in CI from the tag.
- Deterministic link adaptation and spectrum sensing. Short-CP recommendation and negotiation are opt-in; IR-HARQ remains an unwired codec primitive.

## Install

Prebuilt `coppa` (the CLI) and `coppad` (the daemon) binaries are on the
[Releases page](https://github.com/HagaleTechnologies/coppa/releases). coppa
is pre-1.0 and simulation-validated only: there has been no over-the-air
validation yet (COP-20). Each archive holds both binaries, the licences,
`coppad.toml.example` and the service files from `contrib/`.

| Platform | File |
|---|---|
| Linux x86-64, glibc 2.31 or later | `coppa-0.13.0-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64, e.g. Raspberry Pi 3/4/5 on a 64-bit OS | `coppa-0.13.0-aarch64-unknown-linux-gnu.tar.gz` |
| Linux armv7, e.g. Raspberry Pi 2/3/4 on a 32-bit OS | `coppa-0.13.0-armv7-unknown-linux-gnueabihf.tar.gz` |
| Windows 10 or later, x86-64 | `coppa-0.13.0-x86_64-pc-windows-msvc.zip` |
| macOS 11 or later, Apple silicon and Intel | `coppa-0.13.0-universal-apple-darwin.tar.gz` |

`coppad` is built with `cpal-backend`, `websocket`, `serial-ptt`, `gpio-ptt`,
`kiss-tnc`, `ardop`, `mdns` and `tci`; `coppa` with `cpal-backend` and `kiss-tnc`.
GPIO PTT works on Linux only. The Linux binaries need `libasound.so.2`
(package `libasound2`, or `libasound2t64` on newer distributions) and do not
run on ARMv6 boards (Raspberry Pi 1, Zero, Zero W).

Linux (pick `t` for your machine; on a Raspberry Pi, see the
[Pi guide](docs/tutorials/raspberry-pi-install.md)):

```bash
v=0.13.0; t=x86_64-unknown-linux-gnu
curl -fLO https://github.com/HagaleTechnologies/coppa/releases/download/v$v/coppa-$v-$t.tar.gz
curl -fLO https://github.com/HagaleTechnologies/coppa/releases/download/v$v/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf coppa-$v-$t.tar.gz
sudo install -m 0755 coppa-$v-$t/coppa coppa-$v-$t/coppad /usr/local/bin/
coppa --version
```

macOS: the same steps with `t=universal-apple-darwin` (use `shasum -a 256 -c
SHA256SUMS --ignore-missing` to check the download). The binaries are not
signed; if macOS refuses to open one you downloaded with a browser, run
`xattr -d com.apple.quarantine coppa coppad`.

Windows: download the `.zip`, extract it, and run `coppa.exe --version` from
PowerShell. The binaries are not signed, so Windows may show a SmartScreen
warning.

With [cargo-binstall](https://github.com/cargo-bins/cargo-binstall). The
crates are not on crates.io, so name the version, one crate per command:

```bash
cargo binstall --git https://github.com/HagaleTechnologies/coppa coppa-cli@0.13.0
cargo binstall --git https://github.com/HagaleTechnologies/coppa coppa-daemon@0.13.0
```

Each release's assets can be checked with `gh attestation verify <file> --repo
HagaleTechnologies/coppa`. Maintainers cut releases with
[docs/RELEASING.md](docs/RELEASING.md).

## Build from source

```bash
cargo build --workspace
cargo test --workspace
```

## CLI Examples

```bash
# Loopback test (encode then decode in memory)
coppa loopback "Hello from Coppa"

# Encode a message to a WAV file
coppa tx "CQ CQ CQ DE VK2ABC K" -o cq.wav

# Encode at a chosen speed level (HF carries 1-8; see coppa profiles)
coppa tx "CQ CQ CQ DE VK2ABC K" --level 4 -o cq.wav

# Decode a WAV file (prints the message text)
coppa rx cq.wav

# Stream one JSON object per decoded frame (pipe into a JSON-lines consumer)
coppa rx cq.wav --json | jq -c .

# Show the decoded payload as hex bytes instead (--raw: hex only, for scripts)
coppa rx cq.wav --hex

# Receive live from the default input device for 60 seconds (requires cpal-backend)
coppa rx --duration 60

# List audio devices and copy an exact ID (requires cpal-backend feature)
coppa devices
coppa devices --json

# Check audio devices and rigctld without transmitting (pass/fail table)
coppa doctor

# Capture the right lane of a stereo input device
coppa rx --device-id "<id-from-devices>" --input-channel 1 --duration 60

# Show the speed levels and named profiles (add --json for machine-readable output)
coppa profiles
coppa profiles --level 4
coppa profiles --json
coppa profiles -p HF_STANDARD --json

# Suppress status output, or repeat -v for frame metrics on stderr
coppa -q rx cq.wav
coppa -vv rx cq.wav

# Pipe raw audio (s16le, mono, 48 kHz, no header) to a sound card or into rx
coppa tx "CQ CQ CQ DE VK2ABC K" -o - | aplay -q -f S16_LE -r 48000 -c 1
arecord -q -f S16_LE -r 48000 -c 1 -t raw | coppa rx -

# Shell completions and the man page
coppa completions bash > ~/.local/share/bash-completion/completions/coppa
coppa man > coppa.1
```

`coppa` can keep callsign, profile, audio device and rig settings in the same `coppad.toml` as the daemon, with `COPPA_*` environment and flag overrides; see [CLI settings](docs/tutorials/getting-started.md#persisting-your-cli-settings).

`rx --json` writes newline-delimited objects with `payload_text` and exact
`payload_hex` bytes. `payload_text` is `null` for binary payloads. Diagnostics
go to stderr. `--json` conflicts with `--raw` and `--hex`; `-q`/`--quiet`
conflicts with `-v`/`--verbose`. `devices --json` and `profiles --json` write
arrays; `profiles -p NAME --json` and `profiles --level N --json` write one
object. `config` is a deprecated alias for `profiles` and accepts the same
flags; `listen` is a deprecated alias for `rx` and accepts the same flags.

## KISS datagrams on HF OFDM

`coppad` offers broadcast KISS datagrams over the OFDM modem on port 8100.
Build with `kiss-tnc`, enable `[host] kiss_enabled = true`, and follow
[docs/RETICULUM.md](docs/RETICULUM.md) for Reticulum setup and packet limits.

## KISS TNC (AFSK 1200)

`coppa tnc` runs a 1200-baud AFSK (Bell 202) AX.25 TNC behind a KISS TCP port. Use it for
KISS bring-up and testing: checking that a KISS client, your audio routing and your PTT reach
coppa. It is not a Direwolf replacement. Digipeating is opt-in with
`--digipeat CALL[-SSID]`; a busy check (carrier detect and spectral detector) gates automatic repeats. KISS and AGWPE
transmissions wait for a clear channel and follow the KISS TXDELAY, persistence, slot time and
full-duplex commands; see [Channel access](docs/TNC.md#channel-access).
AGWPE is connectionless only. It has no beaconing. It runs at 1200 baud (AFSK) or 9600 baud (G3RUH). Remaining parity work
is planned as H-122 in the
[2026-09-05 product review](docs/reviews/2026-09-05-product-ux-market-review.md).

Optional connectionless AGWPE is enabled with `--agw-port 8000`. Connected Winlink
Express packet and Outpost BBS sessions are unsupported; UI-View is unverified.
[docs/TNC.md](docs/TNC.md) covers building it and a demo that runs two TNCs on one Linux machine.

## Workspace Crates

Each crate has a README in `crates/<name>/`; to call the modem from your own Rust program, see [docs/tutorials/embedding.md](docs/tutorials/embedding.md).

| Crate | Description |
|-------|-------------|
| `coppa-dsp` | Pure DSP primitives: FFT/IFFT, FIR design and filtering (windowed-sinc bandpass, Hilbert, root-raised-cosine), AGC, Costas carrier recovery, Gardner timing recovery |
| `coppa-codec` | Modulation/demodulation: BPSK, QPSK, 8PSK, QAM, OFDM, AFSK 1200 |
| `coppa-protocol` | OFDM transceiver, NR BG2 LDPC payload coding, framing, ARQ, compression and session management |
| `coppa-channel` | Channel models for testing: AWGN, Watterson HF fading, SSB passband filter, frequency, timing and sample-clock offsets, sinusoidal fading |
| `coppa-audio` | Audio backends: CPAL real-time I/O, WAV file read/write |
| `coppa-radio` | Radio control: rigctld CAT, serial PTT (DTR/RTS, `serial-ptt` feature), GPIO PTT (Linux GPIO character device, plus deprecated sysfs, `gpio-ptt` feature), CM108 PTT (Linux hidraw, no feature), TCI WebSocket audio/PTT/frequency (`tci` feature) |
| `coppa-ml` | Measurement-driven speed selection, RateLoop, CpGate, BusyGate and spectrum sensing |
| `coppa-engine` | CoppaTransceiver wrapper with compression, squelch and streaming receive |
| `coppa-host` | Host interfaces: VARA-style TCP control server, WebSocket JSON API, KISS datagram and AFSK TNC TCP servers (`kiss-tnc` feature) |
| `coppa-ffi` | C FFI bindings (cdylib + staticlib) with streaming decode, connected links (`coppa_link_*`), readable errors and an ABI version; the Python binding (`bindings/python`, not published) wraps it |
| `coppa-cli` | CLI binary (`coppa`): `tx`, `rx`, `loopback`, `tune`, `devices`, `profiles`, `config`, and `tnc` (`kiss-tnc` feature) |
| `coppa-daemon` | Long-running daemon (`coppad`) with event loop, audio, and host integration |
| `coppa-bench` | Measurement harness, not a product crate: BER/FER/goodput-vs-SNR scenarios, benchmark examples, and the lib tests that guard each speed level's AWGN waterfall on every push |

## Architecture

See [docs/README.md](docs/README.md) for an index of every document in `docs/`.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the full system design, TX/RX pipeline details, and layer responsibilities.

See [docs/LIMITATIONS.md](docs/LIMITATIONS.md) for known limitations: measured gaps, open bugs and targets the code does not yet meet.

See [wiki/INDEX.md](wiki/INDEX.md) for short, question-titled pages on gotchas and the reasons behind design decisions. The wiki points at `docs/` and the code, which win any conflict.

See [docs/SPEC.md](docs/SPEC.md) for the normative waveform/FEC/protocol conformance specification — the reference for building an independent, interoperable implementation.

See [docs/HOST-API.md](docs/HOST-API.md) to connect a host application (Pat, a dashboard or your own program) to coppad: the VARA-style command and data ports, the WebSocket API and KISS, with an `nc` walkthrough. For Reticulum over OFDM, see [docs/RETICULUM.md](docs/RETICULUM.md). For Pat and Winlink specifically, see [docs/PAT.md](docs/PAT.md).

See [docs/OPERATING.md](docs/OPERATING.md) for field-operation guidance, including TX level calibration (`coppa tune`). To run coppad as a service (systemd or launchd), see [contrib/README.md](contrib/README.md); for a full Raspberry Pi 4 install, see [docs/tutorials/raspberry-pi-install.md](docs/tutorials/raspberry-pi-install.md).

## Community

- Questions and ideas: [GitHub Discussions](https://github.com/HagaleTechnologies/coppa/discussions).
- Bugs, feature requests and field reports from real radios: [open an issue](https://github.com/HagaleTechnologies/coppa/issues/new/choose).
- Security problems: report them privately, as [SECURITY.md](SECURITY.md) describes. Do not open a public issue.
- Changes in each release: [CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.

**MSRV**: 1.85.0

Send a small file to multiple OFDM stations with the
[broadcast file commands](docs/BROADCAST.md), using a configured KISS service.

[LinBPQ/BPQ32 gateway setup](docs/BPQ.md) uses the VARA-style TCP ports.
