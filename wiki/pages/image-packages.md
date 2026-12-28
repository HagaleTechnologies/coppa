---
id: image-packages
title: What will bite you about the DigiPi and X6100 image packages?
kind: gotcha
status: current
maintainer: agent
sources:
  - contrib/digipi/coppa.sh
  - contrib/digipi/coppa.service
  - contrib/buildroot/package/coppa/coppa.mk
  - contrib/buildroot/package/coppa/S97coppad
  - crates/coppa-host/src/websocket.rs
verified:
  commit: b87bce5f726f6bfba5af7c822ecf0264e5fc7811
  date: 2026-12-27
links:
  - release-binaries
  - mdns-discovery
---
COP-176 packaged coppa for DigiPi and the OpenX6100 Buildroot image. The
guides are [digipi.md](../../docs/tutorials/digipi.md) and
[x6100.md](../../docs/tutorials/x6100.md); the upstream pull requests and
their gates are in
[upstream-packages.md](../../docs/tutorials/upstream-packages.md); the gaps
are in [LIMITATIONS](../../docs/LIMITATIONS.md). These are the traps.

## The X6100 GUI owns PTT

The X6100 GUI keys the transmitter itself and documents no PTT interface for
other programs, and its rule is that nothing transmits on its own. The
package therefore ships receive only (`ptt_method = "none"`, VARA off, empty
callsign). Do not go looking for an undocumented interface in the GUI or
X6100Control source: both are copyleft radio-protocol code, which the
clean-room policy forbids reading.

## The X6100 image is glibc, whatever a package comment says

The image's OpenVoiceCommand package says in its `.mk` that the C library is
not glibc. The published image (v1.3.0) has `/lib/ld-linux-armhf.so.3` and a
`libc.so.6` up to `GLIBC_2.36`, above the release's 2.31 floor, so the
prebuilt armv7 binary runs. The pinned Buildroot (2023.02.11) carries Rust
1.67.1, below the MSRV, which is why the package installs the release binary
and does not build from source.

## DigiPi runs one sound-card program at a time

Every DigiPi modem unit stops the others in `ExecStartPre`, and `pat.sh`
starts the AX.25 node unless a known modem is active. `coppa.service` stops
the others, but the others only stop coppa once DigiPi's own units list it,
and `pat.sh` only skips the node once it checks `coppa`. Those are DigiPi
files: the upstream pull request changes them, this repository does not copy
them.

## cpal ALSA ids use card names, not numbers

cpal resolves an exact `alsa:` device id only among the devices it
enumerates, and enumerated ids name the card (`plughw:CARD=Device,DEV=0`).
`plughw:1,0` does not match. The DigiPi launcher reads the card's id from
`/proc/asound/cards` for this reason.

## A phone opens the dashboard by IP only with the address-origin rule

WebSocket origins are exact. A phone that opens `http://<radio IP>:8400/`
loads the page, then its `/ws` upgrade is refused with `403` unless
`[host] websocket_allow_address_origin = true`. The rule admits only an
`http` origin whose host is an IP literal equal to the address and port the
connection reached (an IPv4-mapped listener address matches the plain IPv4
origin). Host names never match, so DNS rebinding cannot use it, and the
token is still required. Both packaged configs turn it on; it is off by
default everywhere else.
