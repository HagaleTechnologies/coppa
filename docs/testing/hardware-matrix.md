# Hardware-simulator matrix and radio tests (COP-136, H-107)

This is the run book for three tests that need hardware: the IONOS WGN, MPG
and MPP matrix through a hardware channel simulator, a VHF-FM test with two
rigs, and an HF NVIS test with a Winlink-style client. Tony decides whether to
buy or build the simulator and runs the tests (COP-136 External steps).

## 1. Status and origin

No stage has run yet.

The tests come from H-107 in COP-87's review
(`docs/reviews/2026-09-05-product-ux-market-review.md:247`): buy or build a
Teensy IONOS simulator under USD 200 and run the exact IONOS matrix, then the
on-air stages of dimension F. Each stage here maps to a stage of dim-F's
proposed on-air protocol (`docs/reviews/2026-09-05-dim-F-modem-fitness.md:185`):

| Stage here | Dim-F stage | Dim-F line |
|---|---|---|
| 1. IONOS matrix on the simulator | 2 | `:188` |
| 2. VHF-FM with two rigs | 3 | `:189` |
| 3. HF NVIS with a Winlink-style client | 4 | `:190` |

Dim-F stage 1 (the two-host cable loopback) is H-090 and COP-20
([cable-loop-turnaround.md](cable-loop-turnaround.md)). Dim-F stages 5 and 6
(KiwiSDR capture, DX campaign) are not part of this run book.

Each stage reports met or not met against its dim-F target. A stage that
misses its target is still published, the way the library rows publish MPP
cells with 0/8 completed.

## 2. What the simulator must do

Whatever is bought or built must do all of this:

- Two audio ports: port A in to port B out, and port B in to port A out, so
  each station hears the other through the channel.
- A WGN setting: white Gaussian noise, no fading.
- Two-path Watterson settings that match the grid's MPG (0.5 ms differential
  delay, 0.1 Hz Doppler spread) and MPP (2 ms, 1 Hz). Record which Doppler
  spread definition the simulator documents. `coppa-channel` uses the ITU-R
  F.1487 two-sigma width (`crates/coppa-channel/src/watterson.rs:45`).
- Noise in a 3 kHz bandwidth, with the SNR referenced to that bandwidth.
- An SNR setting for each grid point: 30, 25, 20, 15, 10, 5 and 0 dB.
- A documented nominal input level, so the TX level can be set against it.

The Teensy IONOS HF simulator's manual, rev 2.03
([IONOS manual](https://winlink.org/sites/default/files/downloads/ionos_sim_manual.pdf),
the source the comparison page cites), documents each of these settings.
The pages COP-170's research read did not say what signal level the S:N
setting is referenced to, so record the input level and how it was set in the
setup file.

A PC running `coppa-channel` as a relay between two sound cards is a
rehearsal, never a stage 1 result. It measures coppa against its own channel
model, which the library rows on the comparison page already do.

## 3. Stage 1: the IONOS matrix on the simulator

### Wiring

- Station A's sound-card output to simulator port A in.
- Simulator port B out to station B's sound-card input.
- Station B's sound-card output to simulator port B in.
- Simulator port A out to station A's sound-card input.

No radio is connected. Nothing leaves the bench.

### coppad configuration

One `coppad.toml` per station. On one host with two sound cards, use
8300/8301 for A and 8310/8311 for B:

```toml
[audio]
sample_rate = 48000
input_device_id = ""      # from `coppa devices`: this station's sound card
output_device_id = ""

[radio]
ptt_method = "none"

[host]
bind_address = "127.0.0.1"
vara_enabled = true
vara_command_port = 8300  # B: 8310
vara_data_port = 8301     # B: 8311

[engine]
profile = "HF_STANDARD"
callsign = "N0AAA"        # B: "N0BBB"; the same as call_a / call_b in the setup file

[recording]
enabled = true
directory = "/absolute/path/to/recordings-a"  # B: its own directory
```

With two hosts, run the harness on one of them and reach the other through
an SSH tunnel, for example
`ssh -N -L 8310:127.0.0.1:8300 -L 8311:127.0.0.1:8301 host-b`, so both
`bind_address` values stay on loopback. The VARA-style ports have no
authentication (`coppad.toml.example`, `[host]`).

### Builds

```bash
cargo build --release -p coppa-daemon --bin coppad --features cpal-backend
cargo build --release -p coppa-bench
```

### Level setting

With the simulator on WGN at 30 dB, open each station's command port with
`nc 127.0.0.1 8300 | tr '\r' '\n'` (B: 8310) and type `TUNE 20`. coppad sends
a two-tone for 20 s (`docs/HOST-API.md`). Set the sound card's output so the
simulator input sits at its documented nominal level. The 2020 study set the
modem output "for around 450mV". Write what you did in the setup file's
`level_calibration` value.

### The setup file

Copy `tools/compare/hardware-setup.example.toml`, fill in every value and
give the bench a name. The harness copies the file to
`results/compare/hardware-setup-<name>.toml` on the first run. A later run
with a changed file under the same name is refused, so a changed bench (new
firmware, new sound card, new level) needs a new name. No value may contain
a comma, CR or LF.

### The per-cell loop

`coppa-bench compare hardware` records one cell per run. The operator sets
the simulator by hand, so `--channel` and `--snr` have no default: they say
what the simulator is set to now. For each cell:

```text
# 1. restart both coppads (fresh state for each cell)
# 2. set the simulator to the cell's channel and SNR
# 3. record the cell
$ target/release/coppa-bench compare hardware --setup bench/ionos-1.toml \
    --station-a 127.0.0.1:8300 --station-b 127.0.0.1:8310 \
    --channel wgn --snr 30 --size 2048
```

Run the cells in grid order:

- Channels: WGN, then MPG (0.5 ms, 0.1 Hz), then MPP (2 ms, 1 Hz).
- SNR: 30, 25, 20, 15, 10, 5 and 0 dB, from high to low.
- Size: 2048 bytes, then 16384 bytes, at each SNR.

That is 42 cells. Each run makes 3 trials by default (`--trials`). A trial
dials from A to B, sends the seeded payload and stops at the cap: 600 s for
2048 bytes and 1800 s for 16384 bytes. A dial gives up after 120 s and
records `no_connect`. After every trial the harness sends `ABORT` to both
stations and waits `--settle-s` (10 s by default) before the next one.

Trial t of a cell sends the same bytes as library and black-box trial t of
that cell, so `payload_crc32` matches across all three. Recorded trials are
skipped, so a re-run of a cell with a higher `--trials` runs only the
missing ones. The harness refuses two stations that answer different
`VERSION` replies, and a cell already recorded with another version.

### Time budget

If trials last as long as the recorded library trials (174.2 s mean for
2048 bytes, 645.1 s for 16384 bytes), 3 trials of all 42 cells take about
14.3 hours, plus the settle time and restarts. If every trial ran to its cap
after a 120 s dial, they would take 46.2 hours. Recorded trials are skipped,
so the matrix can span several sessions.

### Publishing

After the last cell:

```bash
target/release/coppa-bench compare
target/release/coppa-bench compare --check
```

Then commit, in one PR:

- `results/compare/hardware.csv`
- `results/compare/hardware-setup-<name>.toml`
- a "COP-136 hardware" section in `results/compare/metadata.md`: the date,
  the operator, both hosts, the coppad `VERSION` reply, the simulator model
  and firmware, and the commands run
- the re-rendered `docs/benchmarks/comparison.md`

### Target

From dim-F stage 2: 0 drops at every SNR where a CONNECT succeeds on WGN and
MPG. MPP is published as measured. The metadata section says met or not met.

## 4. Stage 2: VHF-FM with two rigs

### Setup

- Two FM rigs on 2 m simplex at 1 to 5 W, in the same room or across town.
- A licensed control operator at each station.
- coppad on each station with `profile = "VHF_FAST"` under `[engine]` and
  `band = "2m"` under `[radio]` (or `frequency_hz`). `VHF_FAST` is a wideband
  profile, and coppad refuses it at startup without a frequency source above
  29.7 MHz (`coppad.toml.example`, COP-40).
- A real PTT backend: `cm108`, `serial` or `rigctld` (`[radio] ptt_method`).
- `[engine] callsign` set, and the `[station_id]` defaults
  (`id_interval_secs = 540`).
- `[recording] enabled = true` with a `directory` on each station.
- Pat on each station, configured as in [docs/PAT.md](../PAT.md).

### Traffic

Pat P2P sessions as [docs/PAT.md](../PAT.md) shows: `pat compose --p2p-only`
on one station, `pat connect varahf:///<CALL>` to the other, which listens
with `--listen=varahf`. Send messages in both directions until the connected
time adds up to at least 30 minutes.

### Drive sweep

Repeat a session at -20, -10, 0 and +6 dB drive relative to ALC onset.

### Busy check

During a session, have a third station key up on the frequency. The busy gate
is off unless `[station_id] busy_hold_ms` is above 0, so set it (for example
500) on both stations for this check.

### Target

From dim-F stage 3: a 30-minute session with 0 drops, an ID heard at least
every 9 minutes, and no splatter on an adjacent-channel receiver at rated
drive.

## 5. Stage 3: HF NVIS with a Winlink-style client

### Setup

- 40 m or 80 m, daytime, two stations 50 to 300 km apart.
- coppad with `profile = "HF_STANDARD"`, a real PTT backend, a callsign and
  `[recording] enabled = true`.
- Pat P2P over coppad, as in [docs/PAT.md](../PAT.md). No Winlink gateway
  runs coppa, and the 2020 study's sessions were P2P too.

### The message

A 10,240-byte base64 body built from a fixed seed:

```bash
python3 -c "import base64,random; r=random.Random(136); print(base64.b64encode(bytes(r.getrandbits(8) for _ in range(7680))).decode())" \
  | pat --config a.json compose --p2p-only -s "COP-136 NVIS A to B" <CALL-B>
pat --config a.json connect varahf:///<CALL-B>
```

Then do the same from B to A. B2F compresses the body, so record both sizes
on Pat's `FD` line (the body size and the compressed size), and the SNR lines
(`SNR <n>`) each coppad sends after each decoded frame (`docs/HOST-API.md`).

### Target

From dim-F stage 4: the message completes in both directions with 0 drops.
Report goodput against the SNR the stations report, next to the MPG library
row on the comparison page.

## 6. The manifest each radio stage leaves

Stages 2 and 3 each commit
`results/ota/<YYYY-MM-DD>-<vhf-fm|hf-nvis>/manifest.md`. It holds:

- The date and the UTC start and end times.
- Per station: call, grid, rig, antenna, power, sound card, host, the coppad
  `VERSION` reply, the coppad config file (committed beside the manifest)
  and the Pat version.
- The frequency and the distance between the stations.
- One line per exchange: direction, body bytes, Pat's compressed bytes,
  start, end and outcome.
- Drops, ID observations and the drive sweep.
- Each WAV recording's file name, sha256 and where it is stored. WAVs are not
  committed: one station records 5.76 MB per minute (48 kHz, 16-bit, mono).
- Met or not met for each target.

## 7. When a result lands

- Update the COP-136 bullet in `docs/LIMITATIONS.md` with what ran.
- With the first stage 2 or stage 3 record, update the "no over-the-air
  validation yet (COP-20)" line in `tools/release/notes.md`, `README.md` and
  `docs/RELEASING.md` in the same PR.
