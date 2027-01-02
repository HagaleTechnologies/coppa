# coppa-bench

Measurement harness, not a product crate: BER/FER/goodput-vs-SNR scenarios, benchmark examples, and the lib tests that guard each speed level's AWGN waterfall on every push.

Part of [coppa](https://github.com/HagaleTechnologies/coppa), an OFDM HF modem
reference implementation. Depends on coppa-channel, coppa-codec, coppa-engine, coppa-ml and coppa-protocol; coppa-protocol and the root
`coppa` crate use it only as a dev-dependency, for tests.

## Run

Not on crates.io and not a product crate. From a clone of the repository:

- `cargo run -p coppa-bench --release -- --trials 50` sweeps every speed level over AWGN.
- `cargo run -p coppa-bench --release --example <name>` runs one scenario from
  `crates/coppa-bench/diagnostics/`.
- `cargo test -p coppa-bench --lib waterfall_bracket` runs the per-level FER guards.
- `cargo run -p coppa-bench --release -- compare` (COP-170) runs two library
  `Link`s through the WGN, MPG and MPP channels at the 2020 Winlink
  comparison's SNR grid (30 to 0 dB) for 2 KB and 16 KB transfers, 8 trials
  per cell, and renders [docs/benchmarks/comparison.md](../../docs/benchmarks/comparison.md):
  one Markdown table per channel and size with mean net bytes/min, its 95%
  Student t interval and completed/n, each cell linked to a replay row with
  its seed range and command. `compare --check` exits 1 when the page is
  stale. Every trial is a row
  in `results/compare/<row>.csv`; its seed is
  `0x17000000 + cell * 0x10000 + trial`, so a re-run reproduces it and an
  interrupted run resumes with only the missing trials. `--channel`, `--snr`,
  `--size`, `--trials`, `--rows` (`link-l2`, `link-l4`, `link-default`),
  `--jobs` and `--out-dir` narrow or move the run (an `--out-dir` also moves
  the page there, so a replay never overwrites the published one); `--page`
  names another page; `--no-render` measures only. The flat flags above do not
  mix with `compare`.
- `cargo run --release -p coppa-bench -- compare channel-check` measures the
  Watterson presets through the 48 kHz audio channel and writes
  `results/compare/channel-check.csv`. Run bare `compare` to render the page
  from that CSV, then `compare --check` to verify it.
- `cargo run --release -p coppa-bench --features cpal-backend -- compare blackbox --modem tools/compare/coppad.toml`
  runs the Linux ALSA cable experiment. Build a release `coppad` with
  `--features cpal-backend,ardop,kiss-tnc` first. The cable carries the
  mono format the profile's `[audio]` table declares (`f32le` or `s16le`, at
  8000 to 48000 Hz; coppad's profiles declare f32le at 48000 Hz). Live tests also need that release binary. The
  integrity probe must pass before a trial is recorded, and it runs at unity
  gain: its level check still measures the cable itself. Each row records the
  CRC-32 of the generated trial payload as `payload_crc32`, even if dialing
  fails before sending, and the trial's capture gain as a final
  `capture_gain_db` column (COP-256): for s16le the harness derives one
  fixed whole-dB attenuation from the calibrated TX power, the cell's
  channel and SNR and the native rate, and scales both captures by it
  before quantization, so the SNR is unchanged and low-SNR cells can be
  recorded; f32le rows record `0` and never pass a gain stage. A block that
  would still clip is refused exactly as before: the trial is not recorded
  and the run exits 1. Use a fresh `--out-dir` if the CSV lacks the
  `payload_crc32` or `capture_gain_db` column, a row's checksum differs
  from the expected value for its seed and size, or the requested cell's
  rows carry another capture gain (recalibration can cross a whole-dB
  boundary; pin the powers with `--ref-power A,B` to resume instead).
- `cargo run --release -p coppa-bench -- compare hardware --setup <file> --station-a HOST:PORT --station-b HOST:PORT --channel <c> --snr <dB> --size <bytes>`
  (COP-136) records one grid cell through an external channel simulator. It
  attaches to two coppad stations that are already running, with their audio
  wired through the simulator, and talks only to their VARA-style ports. It
  launches nothing and needs no feature flag. `--channel` and `--snr` say what
  the simulator is set to now, so they have no default. Each trial sends the
  same seeded payload as the library and black-box trials of that cell and is
  appended to `results/compare/hardware.csv`; recorded trials are skipped.
  `--setup` names a file like `tools/compare/hardware-setup.example.toml`. The
  run book is [docs/testing/hardware-matrix.md](../../docs/testing/hardware-matrix.md).

## Efficiency (COP-283)

`cargo run --release -p coppa-bench -- efficiency` measures CPU and heap for
every always-on and per-frame path in process: HF encode and clean decode at
levels 1, 4 and 8, level 6 with eight codewords, VHF levels 5 and 9, short-CP
level 4, the streaming receiver idle and with one frame, the floor receiver
idle, the busy detector idle, AFSK 1200 receive (idle, eight frames with
200 ms gaps, eight back to back, the same eight as FX.25 back to back) and
transmit, and `CoppaCore::new()`. The
matrix also covers L4/L6 moderate fading and matched AWGN, paired AFSK and
IL2P receive, both 44.1/48 kHz resampler directions, the level meter and
WebSocket spectrum, library Link idle with the floor on and off, and a
2,000-byte library Link session.
`--workload <id>` measures one row; `--reps <n>` sets the measured
repetitions of a per-frame row (default 15). Build in release: the `cargo
test` profile runs the sync detector's debug-only reference comparator and
costs about 15x more CPU per decode.

The first line names the build profile, architecture, clock and the CPU time
of a fixed calibration loop. Each row then gives:

- `audio_s`, `cpu_ms`, `cpu_ms_per_audio_s`, `wall_ms`: audio processed or
  produced per window, Linux thread CPU time and CPU per second of audio
  (10 ms per audio second is 1% of one core in real time);
- `decoded=got/expected` for a receiver, `frames` per window;
- `allocs`, `bytes` and their per-frame and per-audio-second rates: successful
  `alloc`, `alloc_zeroed` and `realloc` calls and the bytes they requested;
- `peak_bytes`: highest live heap above the window's start (peak transient),
  and `live_delta_bytes`: what the window left allocated;
- `alloc_limit`, `cpu_ratio`, `cpu_ratio_limit`: the recorded ceilings and
  this run's CPU ratio (CPU per audio second over the calibration time);
- `cpu_start`, `cpu_end`, `freq_*_khz`, `governor`, `load1_*`,
  `cgroup_throttled_delta`: the measuring CPU, its `scaling_cur_freq` and
  governor, the load average and new cgroup throttles at both ends.

A field that cannot be read is `na`, never 0. Per-frame rows run one warm
call and report the fastest of the measured repetitions; idle and streaming
rows push 960-sample blocks of seeded -26 dBFS noise for a 10 s warm-up, then
measure 10 s. Every receive row checks its count and payload and exits 1
with, for example, `efficiency: afsk-rx-gaps decoded 0/8 frames`.

Two lib tests hold the recorded figures in
[`efficiency-ceilings.toml`](efficiency-ceilings.toml):

- `cargo test -p coppa-bench --lib efficiency_allocations_within_ceilings`
  (every profile and platform, part of the ordinary lib suite) fails when a
  workload's allocation events exceed `2 x baseline - 1` and names it, for
  example `hf-decode-l4: allocation events 350 exceed limit 349 (debug, linux x86_64)`.
  A workload over its limit is measured once more before the test fails,
  because a process-wide codec cache shared with other test threads can make
  one run rebuild a plan; a real regression repeats. The baselines were
  recorded on Linux x86-64; other platforms run the same limits.
- `cargo test --release -p coppa-bench --lib efficiency_cpu_within_ceilings`
  (Linux x86-64, release only; ignored with debug assertions) fails when a
  CPU ratio exceeds twice the recorded median.

To re-record after an intended change, run
`cargo test -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture`
under the default profile, `--profile ci` and `--release` (three release
runs; record the median ratio), update every column of the changed rows, and
add the new figures to the benchmark log.

For line-level attribution (the fading decode), build with symbols and
profile one row:
`CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --release -p coppa-bench`,
then `perf record -g -- target/release/coppa-bench efficiency --workload hf-decode-l6-watterson`
and `perf report --sort srcline`. Keep baselines on the standard release
profile. The figures and their provenance are in
[docs/benchmarks/2026-12-28-cop-283-efficiency.md](../../docs/benchmarks/2026-12-28-cop-283-efficiency.md).

On Linux, build both release children to measure whole processes over a
private ALSA file-PCM cable.

```sh
cargo build --release -p coppa-daemon -p coppa-cli --features cpal-backend,kiss-tnc
cargo run --release -p coppa-bench --features cpal-backend -- efficiency process \
  --coppad target/release/coppad --coppa target/release/coppa
```

All three cases run by default. Use `--workload coppad-idle`,
`--workload coppad-session`, or `--workload tnc-idle` to select one case.
The mode reports each station's process CPU and kernel time, voluntary
context switches, sampled clock range, and per-thread deltas. The idle
cases measure 20 seconds after a 5-second warm-up. The HF session verifies
exact delivery of 3,000 bytes. Each station's rates use its own window,
which encloses its counter snapshots. A case fails if the cable dropped a
block from a station's capture, or delivered less than 90% of the window's
wall time as audio. The heap
fields are `na` for child processes. Thread coverage counts reflect the tasks
observed at the window endpoints and the one-second samples.

Results are logged in [BENCHMARKS.md](https://github.com/HagaleTechnologies/coppa/blob/main/BENCHMARKS.md).
Read its [Conventions](../../BENCHMARKS.md) section and the
[conventions-correction log](../../docs/benchmarks/2026-07-measurement-conventions-rebaseline.md) first: entries older than that section
use an SNR convention that reads about 9 dB optimistic.

## Limits

Known gaps are listed in
[docs/LIMITATIONS.md](https://github.com/HagaleTechnologies/coppa/blob/main/docs/LIMITATIONS.md).

## License

MIT OR Apache-2.0.
