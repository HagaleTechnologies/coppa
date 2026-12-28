# coppa on a DigiPi

This page takes a [DigiPi](https://github.com/craigerl/digipi) from its stock
image to a Winlink peer-to-peer (P2P) session with [Pat](https://getpat.io)
over coppa. It is the only page a DigiPi user needs. The files it installs are
in [`contrib/digipi/`](../../contrib/digipi/README.md).

This guide was checked against the shipped files, the real `coppad --check`
and tests that run the launcher and installer, but it
**has not been run on a DigiPi** or over the air. Steps that depend on DigiPi's hardware or its own
scripts are reasoned from DigiPi's published files, not tested.

## Before you start

- **Both stations must run coppa.** coppa is not RF- or waveform-compatible
  with VARA. Only its TCP control interface is VARA-style, so a VARA station,
  or a Winlink RMS gateway running VARA, cannot hear a coppa station. Use coppa
  for P2P sessions with another coppa station.
- **Throughput is low.** The only Pat measurement (in
  [PAT.md](../PAT.md)) moved a 6000-byte message in 225 s, about 17 B/s, and
  predates later changes that make it slower on a clean link. It has not been
  measured again.
- **A Pi with ARMv7 or newer.** A Pi 2, 3, 4 or Zero 2 W. coppa has no build
  for the ARMv6 Pi Zero W or Pi 1; the installer refuses them. The Pi Zero 2 W
  is not measured.
- **DigiPi's rigctld must drive your radio.** coppa keys the radio through
  DigiPi's `rigctld.service` at `127.0.0.1:4532`, the same rig Pat uses.
- **A USB sound card to the radio.** The launcher uses the first USB sound card
  it finds, else card 0.

## 1. Install

Today's DigiPi image is 32-bit Raspberry Pi OS (`armhf`), so it takes the
`armv7-unknown-linux-gnueabihf` archive. On the DigiPi, over SSH as `pi`:

```sh
v=0.13.0; t=armv7-unknown-linux-gnueabihf
curl -fLO https://github.com/HagaleTechnologies/coppa/releases/download/v$v/coppa-$v-$t.tar.gz
curl -fLO https://github.com/HagaleTechnologies/coppa/releases/download/v$v/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf coppa-$v-$t.tar.gz
sudo coppa-$v-$t/contrib/digipi/install.sh
```

The `sha256sum` line and `contrib/digipi/install.sh` print:

```text
coppa-0.13.0-armv7-unknown-linux-gnueabihf.tar.gz: OK
Installed /usr/local/bin/coppad and /usr/local/bin/coppa (coppa 0.13.0, armv7-unknown-linux-gnueabihf)
Installed /home/pi/coppa.sh and /home/pi/.config/coppa/coppad.toml.template
Installed /etc/systemd/system/coppa.service. It is not enabled: start coppa from the DigiPi menu, or run: sudo systemctl start coppa
```

The installer refuses, exits 1 and installs nothing on an ARMv6 board, when the
archive does not match the system (it names the archive to download), and when
run without `sudo`:

```text
install.sh: coppa has no build for ARMv6 (uname -m prints armv6l). A Pi Zero W or Pi 1 cannot run it.
install.sh: this archive is for armhf, but this system is arm64. Download coppa-0.13.0-aarch64-unknown-linux-gnu.tar.gz instead.
install.sh: run this with sudo; it writes /usr/local/bin, /home/pi and /etc/systemd/system.
```

Running the installer again for a new release keeps your dashboard token and
config. If you edited `~/.config/coppa/coppad.toml.template`, it keeps that too
and writes the new release's template as `coppad.toml.template.new` next to
it; compare the two and carry over any new lines. The unit is not enabled at boot: DigiPi runs one sound-card program at
a time, and you choose which from its menu.

## 2. Start and stop coppa

Until DigiPi's own menu has a COPPA row (see
[upstream-packages.md](upstream-packages.md)), start and stop coppa with
`systemctl`:

```sh
sudo systemctl start coppa
sudo systemctl stop coppa
systemctl is-active coppa
journalctl -u coppa -n 50
```

Starting coppa stops DigiPi's other sound-card services first (fldigi, sstv,
wsjtx, mercury, tnc300b, digipeater, ardop, tnc, node, js8call, winlinkrms,
tracker, webchat). When the DigiPi has a display, it shows `COPPA` and
`//digipi:8300`.

On each start, `/home/pi/coppa.sh` writes `~/.config/coppa/coppad.toml` from
`~/.config/coppa/coppad.toml.template`, your callsign and grid
(`NEWCALL` and `NEWGRID` in `/home/pi/localize.env`, set by DigiPi's setup
page), and the first USB sound card in `/proc/asound/cards`. To change a
setting, edit the template, not `coppad.toml`, then stop and start coppa. Every
key is documented in `coppad.toml.example` in the archive.

The launcher refuses a value it cannot put in the config safely, writes
nothing and exits 1; `journalctl -u coppa` shows why, for example:

```text
coppa.sh: NEWCALL "KX6"X" in /home/pi/localize.env is not a callsign coppa can use (letters, digits, / and - only)
coppa.sh: no sound card in /proc/asound/cards
```

## 3. Point Pat at coppa

Nothing to change. DigiPi's Pat config already has
`"varahf": {"addr": "localhost:8300", "bandwidth": 2300}`, and coppad listens
on `localhost:8300` (commands) and `8301` (data) while coppa runs. Stop Pat's
AX.25 or ARDOP use first: only one program can hold the sound card.

## 4. A P2P test session

Both stations run coppa (this page, or any coppa install with Pat). On the
other station, start Pat listening (`pat --listen varahf http` or its web
page). On this DigiPi, compose a P2P-only message and dial the other station,
from a shell or from DigiPi's Pat web page:

```sh
echo "Hello from my DigiPi" | pat compose --p2p-only -s "coppa test" N0CALL
pat connect varahf:///N0CALL
```

Replace `N0CALL` with the other station's callsign. `--p2p-only` keeps the
message off the Winlink CMS network. A session moves at about the rate under
"Before you start"; a short message takes minutes.

## 5. The dashboard from a phone

coppad serves its operator dashboard on port 8400. Its access token is in
`/home/pi/.config/coppa/websocket-token`:

```sh
cat /home/pi/.config/coppa/websocket-token
```

On a phone on the DigiPi's Wi-Fi, open `http://digipi.local:8400/` (or
`http://<DigiPi's address>:8400/` on a phone that does not resolve `.local`),
paste the token and press Connect. The packaged config allows both: the
`.local` name through `websocket_allowed_origins`, and the address the phone
reached through `websocket_allow_address_origin = true`. The token is still
required either way.

## 6. Save a session log

To keep a log of a session, for a bug report or for the upstream DigiPi pull
request:

```sh
journalctl -u coppa --since "10 minutes ago" > coppa-session.log
```

Pat's own log is under `~/.local/state/pat/` (or `~/.config/pat/` on older
Pat versions).

## 7. Troubleshooting

- **coppa shows failed in `systemctl is-active coppa`.** Read
  `journalctl -u coppa -n 50`. A `coppa.sh:` line names the bad value.
- **`coppa.sh: rigctld is not answering on 127.0.0.1:4532; coppad starts
  without PTT control.`** coppad runs but never keys the radio (it logs
  `PTT ... active=none state="not controlled"`). Fix rigctld
  (`systemctl status rigctld`), then stop and start coppa.
- **No audio.** Check `cat /proc/asound/cards`: the launcher picks the first
  line that says `USB-Audio`, else card 0. `journalctl -u coppa` shows which
  device coppad opened.
- **Pat cannot connect to `localhost:8300`.** Check that coppa is active and
  that no other modem (Mercury, ARDOP) is running.
- **The dashboard says "Refused or unreachable".** Check the token in
  `/home/pi/.config/coppa/websocket-token`, and open the page by
  `digipi.local` or by the address, not another name.
