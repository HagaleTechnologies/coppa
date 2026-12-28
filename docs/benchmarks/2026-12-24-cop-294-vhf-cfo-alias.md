> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-294: VHF streaming loss at a CFO hypothesis alias

### Scope

`SyncDetector::try_resolve_one` (`crates/coppa-codec/src/ofdm/sync_detector.rs`)
confirms each coarse preamble peak against nine carrier-offset hypotheses. It
kept the one with the highest real-part correlation. That score depends on the
window's absolute stream position, and on `vhf_wide` the `j = ±2` hypotheses
(94.1 Hz away) sit within 6 Hz of one period of the even-bin preamble comb. A
long-lived VHF receiver therefore confirmed about half of all clean frames at
a ±94 Hz alias. The header peek then failed and the frame was dropped with no
`FailedFrame` record.

COP-294 adds the complex-correlation magnitude score in the same loop. When
the two scores pick the same hypothesis the real-part result is kept bit for
bit; otherwise the magnitude winner's score, timing and CFO are used. The rule
is recorded in [ADR-012 (COP-128)](../adr/012-cop128-cfo-hypothesis-search.md).

### Commands and environment

- Host: AMD Ryzen 9 5950X (x86-64), shared with other jobs. Load average
  about 25 during the runs, so read the `streaming_perf` times as about
  ±15 percent.
- Toolchain: rustc 1.98.0, release profile (fat LTO, one codegen unit).
- Before: `origin/main` at `d713756`, with the COP-294 tests and the new
  `stream_frame` example in the tree but the detector unchanged. After: the
  COP-294 branch. Both release builds used one target directory, one after
  the other, and each binary was copied aside before the next build.
- Stream driver: `cargo run --release -p coppa-engine --example stream_frame --
  <hf|vhf> <level> <snr_db> 100 <codewords> [lead_s=2] [trail_s=2] [chunk=960]
  [cfo_hz]`. It encodes one maximum-size frame, puts 2 s of Gaussian noise
  before and after it (level from `snr_db` against the frame RMS, full band),
  and pushes the buffer through one `CoppaCore::push_samples` receiver 100
  times in 960-sample chunks. "Frames" is the `ok=` count; every returned
  frame in every run below was byte-exact.
- Low SNR runs set `COPPA_STREAM_FRAME_FRESH_HARQ=1`, which turns off Chase
  combining across same-sequence attempts. The driver repeats one frame with
  one noise realization, so default combining would pile every failed
  same-sequence attempt into one HARQ buffer and measure that buffer instead
  of the detector.
- Daemon pair: `cargo test -p coppa-daemon --lib
  floor_connect::vhf_fast_pair -- --nocapture`.
- Detector cost: `cargo run --release -p coppa-protocol --example
  streaming_perf`, three runs of each binary, interleaved.

### Clean stream, 100 passes

| band | level | codewords | SNR (dB) | before | after |
| -- | -- | -- | -- | -- | -- |
| HF | 4 | 1 | 100 | 100 | 100 |
| HF | 8 | 1 | 100 | 100 | 100 |
| VHF | 5 | 1 | 100 | 54 | 100 |
| VHF | 7 | 1 | 100 | 49 | 100 |
| VHF | 8 | 1 | 100 | 56 | 100 |
| VHF | 8 | 8 | 100 | 52 | 100 |
| VHF | 9 | 1 | 100 | 56 | 100 |
| VHF | 9 | 8 | 100 | 52 | 100 |
| VHF | 9 | 1 | 40 | 67 | 100 |
| VHF | 8 | 1 | 30 | 48 | 100 |

Before, VHF level 9 at 100 dB decoded in the per-pass pattern
`.##..##.#######.#####.##..###.##..#...#...#.###.###.###.##.#####.#.#.#.#......###...#...#...#..###.#`
(`#` a frame, `.` none). The engine test
`vhf_stream_returns_every_clean_frame_across_100_passes` failed with the same
string (56 of 100) and passes after.

### Injected carrier offset, VHF level 8, 40 dB, 100 passes

| offset (Hz) | before | after |
| -- | -- | -- |
| -80 | 0 | 100 |
| +120 | 0 | 100 |
| -150 | 64 | 100 |

### Low SNR, VHF level 9, fresh HARQ buffers, 100 passes

| SNR (dB) | before | after |
| -- | -- | -- |
| 13 | 51 | 100 |
| 12 | 17 | 17 |

At 12 dB both binaries lose the same frames, so the loss there is the
payload decoder's, not the detector's.

### Detector tests

On one long-lived `SyncDetector::new(vhf_wide, 1)` with 24 copies of the
detector test frame 0.37 s apart at 40 dB
(`vhf_detector_picks_the_true_cfo_hypothesis_at_every_stream_position` and
`vhf_detector_resolves_injected_cfo_at_every_stream_position`):

| injected offset (Hz) | frames wrong before | after |
| -- | -- | -- |
| 0 | 14 of 24 (confirmed at about ±94 Hz) | 0 |
| -150 | 10 of 24 | 0 |
| -80 | 12 of 24 | 0 |
| +30 | 14 of 24 | 0 |
| +120 | 8 of 24 | 0 |

`confirm_matches_pre_cop294_pins_when_choices_agree` covers 20 fixtures near
stream position zero (`hf_standard` and `vhf_wide`; clean, two-tap and
±60/±100/±150 Hz; raw and prefiltered). On each it compares `frame_start`,
`cfo_hz` and `confirm_xcorr` bit for bit against a test-only copy of the
pre-COP-294 selection, run on the same platform. It also compares them with
the values recorded on `d713756`: `frame_start` exactly, `cfo_hz` within
1e-3 Hz and `confirm_xcorr` within 1e-4. The recorded bits are not portable:
on PR #345's CI, macOS differed from them by up to 47 ULP (8.8e-8 Hz) in
`cfo_hz` and 9 ULP (5.4e-7) in `confirm_xcorr`, and a Linux runner by 3 ULP
in `cfo_hz`. In the x86_64 Linux container that ran the remediation, the copy
reproduced all 20 recorded values exactly.

### Two VHF_FAST daemons

Two production `EventLoop`s on `VHF_FAST`, each receive cable adding Gaussian
noise of RMS 0.003 (-50.5 dBFS), A writing 3000 incompressible bytes once both
ends confirm, 60 s horizon after the dial:

| case | before | after |
| -- | -- | -- |
| 5 s idle lead-in | 712 of 3000; floor key-ups A 3, B 2 | 3000 at 11.2 s; no floor key-up |
| no lead-in | B never confirms; 0 bytes | 3000 at 11.2 s; no floor key-up |

Each case takes under 1 s of wall time in the test profile.

### Cost

`streaming_perf`, three runs each, minimum and range:

| line | before | after |
| -- | -- | -- |
| [1] idle HF noise search, 10 s | 9.53 ms (9.53-12.38) | 9.49 ms (9.49-11.86) |
| [1b] idle VHF noise search, 10 s | 14.51 ms (14.51-17.19) | 14.60 ms (14.60-16.97) |
| [2] one full HF frame decode | 29.27 ms (29.27-32.66) | 29.31 ms (29.31-32.22) |
| [2c] `demodulate_frame` (sync and OFDM demod) | 14.83 ms (14.83-15.06) | 13.71 ms (13.71-15.11) |

The idle search does not run the confirm step, so it cannot change. On this
host the fused loop's cost on `[2c]` is inside run-to-run noise; the plan's
quieter measurement put it at about +1 ms.

### Not measured

- Two real `coppad` processes over `tools/pat-loop`: the container has no
  audio device. The in-process daemon pair above runs the production event
  loop and receive path instead.
- Raspberry Pi timing.
