# coppa in DigiPi and the X6100 image: upstream pull requests

This page records the pull requests that offer coppa's packages to two Linux
images that radio amateurs run Winlink on: DigiPi and the OpenX6100 Buildroot
image. The package files live in this repository (`contrib/digipi/` and
`contrib/buildroot/package/coppa/`); the pull requests copy them into each
image's own repository. Nothing here reaches a DigiPi or X6100 user until one
of those pull requests merges.

Neither pull request has been opened. Each one waits for the gates listed in
its section. The packages have not run on a DigiPi, an X6100 or over the air;
see "COP-176 image packages" in [docs/LIMITATIONS.md](../LIMITATIONS.md).

## DigiPi

- Repository: <https://github.com/craigerl/digipi>
- Status: **Not opened**
- Guide: [digipi.md](digipi.md)
- Package files: [`contrib/digipi/`](../../contrib/digipi/README.md)

### What holds it

1. **The first public release.** The pull request installs the published
   `coppa-<version>-armv7-unknown-linux-gnueabihf.tar.gz` asset; no release
   exists yet ([docs/RELEASING.md](../RELEASING.md)).
2. **Session throughput.** Connected sessions are stop-and-wait with window 1
   today, and the only Pat measurement is the dated 17 B/s in
   [docs/PAT.md](../PAT.md). Shipping into the image before transfers are
   competitive would spend the one first impression (COP-184 tracks the
   windowed ARQ work).
3. **A Winlink session over a DigiPi's radio**, run by following only
   [digipi.md](digipi.md), with its coppad and Pat logs attached below.

### Changes the pull request makes in DigiPi's repository

- Add `local/bin/coppad` and `local/bin/coppa` from the armv7 release archive.
- Add `home/pi/coppa.sh`, `home/pi/config/coppa/coppad.toml.template` and
  `etc/systemd/coppa.service` from `contrib/digipi/` at the release tag.
- In `var/www/html/index.php`: add a `coppa` start and stop handler
  (`sudo systemctl start coppa`, `sudo systemctl stop coppa`), add `coppa` to
  the `is-active` and `reset-failed` lists, and add a "COPPA HF Modem" row
  after the MERCURY row (grey stopped, green running, red failed).
- Add `coppa` to the `ExecStartPre` stop list of `ardop`, `digipeater`,
  `fldigi`, `js8call`, `mercury`, `node`, `sstv`, `tnc`, `tnc300b`,
  `winlinkrms` and `wsjtx`, so starting any of them stops coppa first.
- Add `systemctl is-active coppa --quiet` to `home/pi/pat.sh`'s modem check,
  so Pat does not start the AX.25 node while coppa holds the sound card.
- Pat's config needs no change: DigiPi already points `varahf` at
  `localhost:8300`.

## X6100 (OpenX6100 Buildroot)

- Repository: <https://github.com/OpenX6100/AetherX6100Buildroot>
- Status: **Not opened**
- Guide: [x6100.md](x6100.md)
- Package files: [`contrib/buildroot/`](../../contrib/buildroot/README.md)

### What holds it

1. **The first public release.** `coppa.mk` downloads the published armv7
   archive, and `coppa.hash` can only be generated from it.
2. **Session throughput**, as for DigiPi.
3. **A PTT interface in the X6100 GUI.** The GUI is the only program that
   keys the radio and documents no PTT interface for other programs, so the
   package ships receive only (`ptt_method = "none"`). Until OpenX6100 offers
   a local PTT interface (a rigctld-protocol listener on `127.0.0.1:4532`
   would need no coppad change), the package can monitor but not carry a
   session.
4. **A boot log from a flashed radio** showing `Starting coppad: OK`, the
   internal audio opening, and the dashboard reached from a phone on the
   radio's Wi-Fi.

### Changes the pull request makes in the Buildroot tree

- Copy `contrib/buildroot/package/coppa/` to `br2_external/package/coppa/`.
- Add a `source` line for `package/coppa/Config.in` to
  `br2_external/Config.in`, written the same way as the package lines already
  there.
- Generate `br2_external/package/coppa/coppa.hash` from the published archive
  with `python3 tools/release/release.py buildroot-hash --archive
  coppa-<version>-armv7-unknown-linux-gnueabihf.tar.gz`.
- Leave enabling `BR2_PACKAGE_COPPA=y` in `X6100_defconfig` to the image's
  maintainers.

## The three links every pull request carries

1. **The release asset**:
   `https://github.com/HagaleTechnologies/coppa/releases/download/v<version>/coppa-<version>-armv7-unknown-linux-gnueabihf.tar.gz`
   and its `SHA256SUMS`.
2. **The install guide at the release tag**:
   `https://github.com/HagaleTechnologies/coppa/blob/v<version>/docs/tutorials/digipi.md`
   or `.../docs/tutorials/x6100.md`.
3. **The session log**: the coppad and Pat logs of the Winlink session (DigiPi)
   or the boot and dashboard log (X6100), committed under `docs/tutorials/`
   and linked from the outcome table below.

## Outcome

Fill in one row per pull request when it is opened, and update it when it
closes.

| Image | Upstream PR | Opened | Outcome | coppa release | Image version | Hardware | Session log |
|---|---|---|---|---|---|---|---|
| DigiPi | Not opened | | | | | | |
| X6100 | Not opened | | | | | | |
