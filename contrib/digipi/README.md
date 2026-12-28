# coppa for DigiPi

These files run `coppad`, the Coppa OFDM HF modem daemon, on a
[DigiPi](https://github.com/craigerl/digipi) the way DigiPi runs its other
modems: a systemd unit that the DigiPi menu starts and stops, which runs a
`/home/pi/<name>.sh` launcher as user `pi`. The user guide is
[docs/tutorials/digipi.md](../../docs/tutorials/digipi.md).

They ship inside the three Linux release archives
(`coppa-<version>-<target>/contrib/digipi/`). DigiPi is 32-bit Raspberry Pi
OS (`armhf`), so a DigiPi takes the `armv7-unknown-linux-gnueabihf` archive.

| File | Installed on a DigiPi at | Place in DigiPi's repository | What it does |
|------|--------------------------|------------------------------|--------------|
| `install.sh` | not installed; run from the extracted archive | not copied | Installs the files below and the two binaries, keeps an existing token and config, and does not enable the unit. Refuses ARMv6 (Pi Zero W, Pi 1) and an archive for another architecture. |
| `coppa.sh` | `/home/pi/coppa.sh` | `home/pi/coppa.sh` | The launcher. Writes `~/.config/coppa/coppad.toml` from the template, DigiPi's `localize.env` and the first USB sound card, waits up to 15 s for rigctld, shows the display banner, then `exec`s coppad. |
| `coppad.toml.template` | `/home/pi/.config/coppa/coppad.toml.template` | `home/pi/config/coppa/coppad.toml.template` | The config the launcher fills in: VARA-style ports on `127.0.0.1:8300` and `8301` for Pat, rigctld PTT at `127.0.0.1:4532`, and the dashboard on port 8400. |
| `coppa.service` | `/etc/systemd/system/coppa.service` | `etc/systemd/coppa.service` | The unit the DigiPi menu toggles. Stops DigiPi's other sound-card services first and keeps `KillMode=process` so coppad releases PTT on stop. |
| (archive) `coppad`, `coppa` | `/usr/local/bin/` | `local/bin/` | The daemon and the CLI from the release archive. |

`coppa.sh` and `install.sh` document their environment overrides in their
header comments; `crates/coppa-daemon/tests/image_packages.rs` runs both with
those overrides.

The DigiPi changes that live in DigiPi's own files (the menu row in
`var/www/html/index.php`, `coppa` in the other units' stop lists and in
`home/pi/pat.sh`'s modem check) are not in this repository. They are listed in
[docs/tutorials/upstream-packages.md](../../docs/tutorials/upstream-packages.md),
for the pull request to DigiPi.
