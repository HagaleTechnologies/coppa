---
id: cli-settings
title: What will bite you when persisting coppa CLI settings?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-cli/src/settings.rs
  - crates/coppa-cli/src/main.rs
  - crates/coppa-daemon/src/config.rs
  - crates/coppa-radio/src/band.rs
  - docs/TNC.md
  - coppad.toml.example
  - docs/tutorials/getting-started.md
verified:
  commit: 4f7c1ed20894b8c8ca92f832c1922887277b33b6
  date: 2026-12-29
links:
---
The full setup and search order are in [Getting started](../../docs/tutorials/getting-started.md#persisting-your-cli-settings).

- Copying `coppad.toml.example` selects `HF_STANDARD`. The CLI's built-in no-file profile differs; both ends must use the same profile to decode each other.
- `band = ""` is an explicit, invalid band label. Remove the key if you want no band evidence.
- `coppa tx` and `coppa tune` refuse a PTT lead or tail above 5000 ms (`MAX_PTT_DELAY_MS`, COP-334), while coppad accepts longer delays under its `max_tx_duration_s` rule. A `coppad.toml` tuned for coppad can stop the CLI; `--ptt-lead-ms` or `--ptt-tail-ms` overrides it. `-o` ignores both.
- `coppa tnc` has a separate AFSK configuration path and does not read these settings. `devices` and `config` also ignore them.

- AFSK digipeating uses an opt-in command flag, not persisted settings. See [TNC digipeating](../../docs/TNC.md#digipeating) for alias rules, carrier sense and repeat expiry.
