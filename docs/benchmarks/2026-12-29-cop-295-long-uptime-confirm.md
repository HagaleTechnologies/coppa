> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-295: long-uptime sync confirmation at large carrier offsets

### Scope

`SyncDetector`'s confirm step (`crates/coppa-codec/src/ofdm/sync_detector.rs`)
derotates the analytic window by each CFO hypothesis, with the absolute
stream sample index as the phase origin. Before COP-295 `derotate_window`
computed that index and the phase in `f32`, and `derotate_window_fast` fell
back to it beyond 1024 rad or 2^24 samples. Past 2^24 samples (about 349 s)
the index rounds, and the phase argument loses precision as it grows. A
streaming receiver is rebuilt only on `reconfigure`, so on an HF daemon the
counter runs for hours or days, and frames with tens to 150 Hz of offset
were confirmed at the wrong hypothesis or not at all.

COP-295 keeps the absolute origin (ADR-012) and computes it exactly:
`window_phase` reduces the phase at the window start to one cycle in `f64`,
`derotate_window` evaluates each sample's phase and `sin`/`cos` in `f64`,
and `derotate_window_fast` runs its `f64` phasor recurrence from the same
origin at every stream position. The rule is recorded in the COP-295 update
of [ADR-012 (COP-128)](../adr/012-cop128-cfo-hypothesis-search.md).

### Commands and environment

- Host: AMD Ryzen 9 5950X (x86-64, 32 threads), shared with other jobs.
  Load average about 26 during the runs, so read the times as about ±15
  percent.
- Toolchain: rustc 1.98.0. Tests ran in the workspace `test` profile
  (opt-level 2 for the DSP crates, debug assertions on, so the COP-285
  comparator re-checks every streaming confirmation against the reference
  path).
- Before: `origin/main` at `dd6cc29` with the COP-295 tests in the tree but
  the derotation unchanged. After: the COP-295 branch.
- Large stream positions are reached three ways: a confirm window placed at
  `lo + n0` (AC1), the test-only `SyncDetector::starting_at` hook, which
  numbers a fresh detector's samples from `n0` without pushing them (AC2),
  and real pushes through `StreamingReceiver` (AC4).

| check | command |
| -- | -- |
| AC1, phase-matched confirm at 2^24 to 2^32 | `cargo test -p coppa-codec --lib long_uptime_confirm_matches_position_zero` |
| AC2, whole detector started at 2^24 to 2^32 | `cargo test -p coppa-codec --lib long_uptime_detector_confirms_the_true_offset` |
| AC3, derotation against the exact rotation | `cargo test -p coppa-codec --lib derotation_is_exact_at_every_stream_position` |
| AC4, one receiver after 2^30 samples | `cargo test -p coppa-protocol --lib long_running_receiver -- --ignored` |

### AC1: confirm step at a long-uptime position, phase-matched

`hf_standard`, 20 dB, seed `0xBEEF`. The position-zero window is the
confirmed frame's ±cp window. At position `n0` it is rotated by
`2*pi*frac(cfo_hz*n0/48000)` for the confirmed hypothesis, so the frame
carries the same carrier phase against the receiver's absolute reference.
Position zero picks j = 0 and peak index 300 at every offset (frame start
5310; scores 0.99136 at +150 Hz, 0.99060 at -150 Hz, 0.99046 at +30 Hz).

Before (FFT path; the rows match the failing test's output and the planning
probe, and the reference path matched the FFT path to within 1e-6):

| offset | position | j | peak index | CFO (Hz) | score |
| -- | -- | -- | -- | -- | -- |
| +150 Hz | 2^28 | 0 | 303 | 150.01 | 0.9229 |
| +150 Hz | 2^30 | -3 | 325 | 35.72 | 0.6622 |
| +150 Hz | 2^32 | 1 | 326 | 188.11 | 0.5386 |
| -150 Hz | 2^28 | 0 | 298 | -149.97 | 0.9488 |
| -150 Hz | 2^30 | 3 | 274 | -35.68 | 0.6555 |
| -150 Hz | 2^32 | -1 | 278 | -188.06 | 0.5651 |
| +30 Hz | 2^28 | 0 | 301 | 30.02 | 0.9822 |
| +30 Hz | 2^31 | 0 | 303 | 30.02 | 0.7773 |
| +30 Hz | 2^32 | 3 | 303 | 144.31 | 0.5098 |

After: every offset and position on both paths returns the position-zero
j, peak index and `cfo_hz` bits, `frame_start` equal to the position-zero
value plus `n0`, and a score within 0.01 of position zero (the test
passes). The planning probe measured the largest score difference at
5.96e-8.

### AC2: whole detector with its counter started at 2^24 to 2^32

13 offset cases at 5 positions, no phase matching: `hf_standard`
`new_prefiltered` at -150, -100, -30, 0.1, 30, 100 and 150 Hz, `hf_standard`
`new` at -150 and 150 Hz, and `vhf_wide` `new` at -150, -80, 30 and 120 Hz,
all at 20 dB, seed `0xBEEF`. A case passes with exactly one candidate,
`|cfo_hz - offset| <= 2 Hz`, timing within 16 samples of position zero and
`confirm_xcorr >= 0.70`.

Before: 27 of 65 cases failed. Examples printed by the test: `hf_standard`
prefiltered +150 Hz at 2^30 confirmed at -40.47 Hz, 43 samples late;
-100 Hz at 2^31 at 14.29 Hz; +30 Hz at 2^32 at 144.31 Hz; `vhf_wide` -150,
-80 and +120 Hz were wrong at 2^30 and later. After: 65 of 65 pass.

### AC3: derotation error against the exact rotation

Window of 3120 unit phasors, hypotheses 190, -190, 150, -152.4, 38.1, 30 and
0.1 Hz, starts 0, 2 000, 10 000, 2^24, 2^28, 2^30, 2^32 and 2^40. Each
derotation is compared with the start-0 derotation times
`exp(-j*2*pi*frac(cfo_hz*abs_start/48000))`, and the fast path with the
reference, with a bound of 1e-6 per sample.

Before, the test failed from 2^24 on at the large hypotheses; the planning
probe measured the largest error for 150 Hz at 0.062 at 2^24, 0.92 at 2^28
and 2.0 (the opposite direction) at 2^30. After, every case is within 1e-6
(the planning probe measured at most 2.15e-7 up to 2^40).

### AC4: one streaming receiver after 2^30 samples

One `StreamingReceiver` on `hf_standard`, fed 2^30 zeros in 48 000-sample
blocks (no frame returned), then three level-2 frames with 100-byte payloads
`0xA0`, `0xA1` and `0xA2` at +150, -150 and +30 Hz, 20 dB, seed `0xBEEF`, 4
symbols of silence around each, pushed in 4800-sample chunks.

| | +150 Hz | -150 Hz | +30 Hz | test time |
| -- | -- | -- | -- | -- |
| before | 0 | 0 | 1 | 35.0 s |
| after | 1 | 1 | 1 | 34.3 s |

Before, the test printed `decodes per offset after 2^30 samples (want 1
each): [(150.0, 0), (-150.0, 0), (30.0, 1)]; 1 frames decoded`.

### Cost of one confirmation

`confirm_hypotheses_fft` on the +150 Hz `hf_standard` window, 300
repetitions after one warm-up, two runs per position, from a temporary probe
test in the `test` profile (not committed).

| position | before (µs) | after (µs) |
| -- | -- | -- |
| 5040 | 487-502 | 483-536 |
| 2^30 | 625-640 | 446-504 |

Before COP-295, a confirmation more than about half a second into a stream
fell back to per-sample `f32` `sin`/`cos`, so it cost about 30 percent more
than one near the start. After, both positions run the `f64` recurrence and
cost the same within the host's noise. The planning phase measured the same
shape in release: 252-308 µs near the start and 488-563 µs at 2^30 before,
299-305 µs and 300-304 µs after.

### Rejected: a phase-invariant confirm score

The real-part score falls with the cosine of the residual carrier phase. At
stream position zero, 16 carrier phases of one +150 Hz frame scored 0.7875
to 0.9914, with frame starts from 5304 to 5317. The planning phase measured
a phase-aligned real-part score (each hypothesis rotated by minus the phase
of its correlation peak). It held the score at 0.9906-0.9915 at every
carrier phase and position, but failed 3 of 42 `rx_golden` vectors
(`L8_poor25`, `L7_poor25`, `L9_awgn12_rtx_rv0`), the same 3 that COP-294
measured failing for a magnitude-only score. Neither ships; the dependence
is recorded in `docs/LIMITATIONS.md`. A window-local origin moved the
position-zero +150 Hz confirm from (5310, 0.9914) to (5316, 0.8228), which
breaks the COP-285 and COP-294 pins.

### Gates on the COP-295 branch

- `cargo test -p coppa-codec --lib`: 264 passed, 5 ignored, with every
  COP-285 and COP-294 pin and `CONFIRM_SCORE_TOLERANCE` unchanged.
- `cargo test -p coppa-cli --test rx_golden`: 2 passed.
- `cargo test -p coppa-bench --lib waterfall_bracket`: 9 passed, with
  `crates/coppa-bench/src/runner.rs` unchanged.
- `cargo test -p coppa-bench --lib waterfall_cfo150_level_2`: passed.
