# Coppa PHY Benchmarks

This file is the current-state summary. The dated measurement logs that used
to make up this file are in [`docs/benchmarks/`](docs/benchmarks/), one file
per log, unchanged; the [log index](#log-index) below maps every old section
title to its file.

## Scope

Every number here is an in-process simulation: the `coppa-bench` harness
drives `CoppaTransceiver` (or the engine or daemon, where a log says so)
through the channel models in `coppa-channel`. There is no on-air or
two-radio data anywhere in this file or in `docs/benchmarks/`.

## Conventions

- **SNR** is referenced to a 3 kHz noise bandwidth against clean signal
  power (`coppa_channel::awgn_ref_seeded`). Logs dated before the 2026-07
  [conventions correction](docs/benchmarks/2026-07-measurement-conventions-rebaseline.md)
  use a full-band SNR that reads about 9 dB optimistic, and are not
  comparable with the numbers below.
- **FER claims** in logs since the conventions correction need the Wilson
  95% upper bound, not the point estimate, to clear the target. The CI guard
  tests below assert point estimates instead, because 20 trials cannot gate
  FER ≤ 10% on a Wilson bound.
- **Seed:** the harness default base seed is `0x00C0FFEE` (`12648430`);
  trial `n` uses `seed + n`.
- **Level numbers** follow the COP-24 renumbering (levels 1-9; HF engines
  carry 1-8). Logs written before 2026-10-23 use the old numbers;
  [ADR-009](docs/adr/009-cop24-speed-ladder-renumber.md) has the mapping.

## Per-level AWGN waterfall

The lowest SNR band where FER reaches 10% or less on AWGN, measured
2026-10-28 at `3cbfd1e` through `run_scenario`, 40 trials per point. Every
level is pinned to `hf_standard`, which is deliberately not the production
routing (`select_profile` sends level 5 and up to `vhf_wide`). Goodput is
the 20-trial baseline at the upper SNR of the level's CI bracket. The CI
floor is the minimum goodput the guard test asserts at that SNR. Source:
the doc comment and `bracket(...)` calls in
[`crates/coppa-bench/src/runner.rs`](crates/coppa-bench/src/runner.rs).

| Level | FER ≤ 10% at (dB) | Goodput at upper SNR (bps) | CI floor (bps) | Guarded by |
|-------|-------------------|----------------------------|----------------|------------|
| 1 | 4-6 | 328 at 8 dB | 290 | `waterfall_bracket_level_1` |
| 2 | ~4 | 651 at 8 dB | 580 | `waterfall_bracket_level_2` |
| 3 | ~4 | 1189 at 8 dB | 1050 | `waterfall_bracket_level_3` |
| 4 | 4-6 | 1808 at 8 dB | 1600 | `waterfall_bracket_level_4` |
| 5 | 8-10 | 2189 at 12 dB | 1950 | `waterfall_bracket_level_5` |
| 6 | ~8 | 1877 at 12 dB | 1650 | `waterfall_bracket_level_6` |
| 7 | 10-12 | 2855 at 14 dB | 2550 | `waterfall_bracket_level_7` |
| 8 | 14-16 | 3210 at 18 dB | 2850 | `waterfall_bracket_level_8` |
| 9 | 18-22 | 4023 at 24 dB | 3600 | `waterfall_bracket_level_9` |

Each guard test runs 20 trials at a below-waterfall SNR (must fail at least
15/20) and at the upper SNR (at most 1/20 errors). A failure on either side
means the waterfall moved and the anchors need re-measuring.

## Headline results

- **HF ceiling through the SSB filter (COP-24, 2026-10-23):** every HF level
  1-8 had 0/50 frame errors at every tested SNR from 18 to 60 dB through the
  300-2700 Hz SSB filter; level 9 never cleared 10% FER, which is why HF
  stops at level 8.
  [Log](docs/benchmarks/2026-10-23-cop-24-hf-ceiling-ssb.md).
- **LDPC decode CPU (COP-6, 2026-08-03):** the NR BG2 decoder meets the ≤3x
  CPU budget against the old codec at five of nine levels; four levels sit
  at 3.3-4.3x (old level numbers). These ratios were measured before COP-291
  restructured the decoder and are not re-measured.
  [Log](docs/benchmarks/2026-08-03-cop-6-ldpc-decode-cpu.md).
- **Connected-session throughput (COP-38, 2026-10-27):** stop-and-wait ARQ
  runs at 0.57-0.67x of the old fire-and-forget clean-link rate, simulated.
  [Log](docs/benchmarks/2026-10-27-cop-38-session-throughput.md).
- **`hf_narrow` level 1 below 0 dB (COP-67, 2026-10-28):** the weak-signal
  target failed. Every subzero point lost 200/200 frames, and +4 dB still
  has 16.5% FER. [Log](docs/benchmarks/2026-10-28-cop-67-hf-narrow-level-1.md).

- **COP-129, 2026-11-08:** Golden coverage grew from 20 to 42 vectors; the additive generator preserves existing entries. [Log](docs/benchmarks/2026-11-08-cop-129-golden-vector-coverage.md).
- **COP-131, 2026-11-04:** Engine benchmarks separate local CPU latency from ideal clean-frame goodput; default routing uses VHF for levels 5-9. [Log](docs/benchmarks/2026-11-04-cop-131-engine-throughput.md).
- **COP-126, 2026-11-04:** The decimated sync pre-filter moved the full-band AWGN 50% sync point from about 12.3 dB to about 2.3 dB on standard HF levels 1-2. [Log](docs/benchmarks/2026-11-03-cop-126-decimated-sync-prefilter.md).
- **COP-119, 2026-11-06:** RS(12,6) session fade protection was measured with window-one MAC/transport arms and independent per-packet channels, including ACK loss; no RF trial. [Log](docs/benchmarks/2026-11-06-cop-119-rs12-6-session-fade-protection.md).
- **COP-133, 2026-11-04:** The same-frame residual candidate was not adopted; the rate-loop bar remains unmet. [Log](docs/benchmarks/2026-11-04-cop-133-same-frame-residual.md).
- **COP-132, 2026-11-04:** Synthetic impulse, clipping, AGC and tilt presets use independent-frame decoding, including the control; they are distinct from the legacy transfer baseline. [Log](docs/benchmarks/2026-11-05-cop-132-synthetic-transfer-impairments.md).
- **COP-152, 2026-11-06 merge date:** Bounded-prefix residual screening improved held-out scores, but production adoption was withdrawn after full-loop failure. [Log](docs/benchmarks/2026-11-06-cop-152-bounded-prefix-residual.md).
- **COP-183, 2026-11-16:** The re-measure on main equals COP-152's baseline; raise dwell 1 was adopted after passing all four pre-registered gates on both profiles. The best-fixed half is met on standard (1.1055), and the oracle half (0.7630) and the robust historical comparison stay unmet. [Log](docs/benchmarks/2026-11-16-cop-183-rate-loop-dwell.md).
- **COP-284, 2026-12-23:** The 601-tap HF band-pass now runs FFT overlap-save on long blocks. A level-4 maximum-size frame encodes about 20x faster on x86-64, the band-pass falls from about 43% to about 1% of a clean decode, and every `waterfall_bracket` cell is unchanged. No Raspberry Pi was measured; Pi figures are projections. [Log](docs/benchmarks/2026-12-23-cop-284-hf-band-pass-cpu.md).
- **COP-294, 2026-12-24:** A long-lived VHF streaming receiver now returns every clean frame: 100 of 100 at VHF levels 5, 7, 8 and 9 (54, 49, 56 and 56 before), and at -80, +120 and -150 Hz offsets (0, 0 and 64 before). Sync confirmation takes the complex-correlation magnitude's CFO hypothesis when it disagrees with the real-part score. Two `VHF_FAST` daemons move 3000 bytes on OFDM in 11.2 s with no floor frame. HF is unchanged, and so is every `waterfall_bracket` cell. [Log](docs/benchmarks/2026-12-24-cop-294-vhf-cfo-alias.md).
- **COP-295, 2026-12-29:** A long-running HF receiver now confirms large carrier offsets as well as a fresh one. One streaming receiver fed 2^30 samples (6.2 h) of silence decodes 3 of 3 level-2 frames at +150, -150 and +30 Hz at 20 dB (1 of 3 before), and a detector started at 2^24 to 2^32 samples confirms the true offset in 65 of 65 cases (38 before). The confirm derotation's absolute phase origin is now reduced to one cycle in `f64`, so a long-uptime confirmation also runs at the near-start cost instead of falling back to per-sample `f32` `sin`/`cos`. Every COP-285 and COP-294 pin, `rx_golden` and every `waterfall_bracket` cell is unchanged. [Log](docs/benchmarks/2026-12-29-cop-295-long-uptime-confirm.md).
- **COP-274, 2026-12-24:** With compression on, a payload the envelope would not shrink now goes out raw. 16,384 random bytes take 170.6 s of data-frame airtime at level 2 instead of 302.1 s, 56.8 s at level 4 instead of 99.7 s, and 45.4 s at level 6 instead of 80.4 s, at coppad's default of up to 8 codewords per frame. ACK frames and turnaround are not counted. [Log](docs/benchmarks/2026-12-24-cop-274-raw-fallback-airtime.md).
- **COP-290, 2026-12-28:** A warm level 4 frame now makes 25 allocation events to encode (361 before) and 253 to decode (3,204 before) in the `cargo test` profile, and both resamplers make none in steady state (1,327 and 428 per 10 s before). `alloc_per_frame.rs` fails if a count reaches its budget. Decoded and transmitted output is bit-identical and every `waterfall_bracket` cell is unchanged. Counted on x86-64 only. [Log](docs/benchmarks/2026-12-28-cop-290-per-frame-allocations.md).
- **COP-348, 2027-01-01:** Receiving eight 100-byte FX.25 frames on a fresh AFSK demodulator now makes 507 allocation events instead of 84,189, and eight blocks needing 16 or 32 corrected symbols make 423 and 513 instead of 75,693 and 149,943. Reed-Solomon decode allocates nothing. The guard tests in `alloc_per_frame.rs` fail at 1,200 and the new `afsk-fx25-rx` efficiency row fails at 1,013; a golden digest and a property test pin every decode decision, and a differential corpus hashed identically before and after. Counted on x86-64 only. [Log](docs/benchmarks/2027-01-01-cop-348-fx25-receive-allocations.md).
- **COP-283, 2026-12-28:** `cargo run --release -p coppa-bench -- efficiency` prints CPU per second of audio, allocations and bytes per frame and peak transient heap for 38 in-process workloads, with the clock and load at both ends of each window. A clean level 4 decode costs 0.31% of one x86-64 core in real time and at most 197 allocation events in release. The idle floor receiver and busy detector allocate nothing. `efficiency_allocations_within_ceilings` fails at twice a recorded count and names the workload; `efficiency_cpu_within_ceilings` holds release CPU ratios on Linux x86-64. On Linux, `efficiency process` measures idle HF, a 3,000-byte HF transfer, and idle TNC over the ALSA cable. Pi figures at this tree are unmeasured. [Log](docs/benchmarks/2026-12-28-cop-283-efficiency.md).
- **COP-291, 2026-12-28:** A level 4 frame that fails LDPC decoding after all 30 iterations now decodes about 3.9x faster on x86-64 (1,058-1,128 µs against 4,105-4,218 µs for the pre-COP-291 decoder, timed interleaved in one process), with every posterior bit, iteration count and convergence flag unchanged. The level 6 Watterson decode row `hf-decode-l6-watterson` falls from a CPU ratio of 5.9955 to 3.4082 and its ceiling is re-recorded. Every `waterfall_bracket` cell is unchanged. No Raspberry Pi was measured. [Log](docs/benchmarks/2026-12-28-cop-291-ldpc-decoder-cpu.md).
- **COP-347, 2027-01-01:** An idle streaming receiver fed -26 dBFS noise now makes no heap allocation per pushed chunk (before: 6 per push on `hf_standard` and 3 on `vhf_wide`, 3,000 and 1,500 per 10 s at 960 samples). `alloc_per_frame.rs` fails if it allocates again, and the idle efficiency rows cap at zero. Streamed and batch decodes are bit-identical before and after. Counted on x86-64 only. [Log](docs/benchmarks/2027-01-01-cop-347-idle-stream-allocations.md).
- **COP-402, 2027-01-01:** The four older AFSK receive rows' CPU ceilings are re-recorded on COP-288's receiver: `afsk-rx-idle` 0.4872 (limit 0.9744), `afsk-rx-gaps` 0.4557 (0.9114), `afsk-rx-back-to-back` 0.4483 (0.8966) and `afsk-il2p-rx` 0.6138 (1.2276), each the median of three release runs at `5de39bb`. The old limits, recorded at `0329926` before COP-288, sat 12x to 15x above the current cost. An injected 3x receive cost now fails each row by name; under the old ceilings a 13x cost passed all four. The allocation columns keep their `0329926` recording. [Log](docs/benchmarks/2027-01-01-cop-402-afsk-cpu-ceilings.md).
- **COP-403, 2027-01-02:** Eight efficiency rows whose ceilings sat more than 1.5x above the current cost are re-recorded in every column at `d33ea9a`: `engine-construction` now records a CPU ratio of 0.1903 (limit 0.3806, was 5.8068) and 166 allocation events in every profile (was 802 and 690, from before COP-287), and seven decode rows (`hf-decode-l4`, `hf-decode-l8`, `vhf-decode-l5`, `vhf-decode-l9`, `hf-decode-l4-watterson`, `hf-decode-l4-awgn` and `hf-decode-l6-awgn`) record allocation counts that fell by up to 1.96x since `0329926`. A 3x construction cost now fails `efficiency_cpu_within_ceilings` by name; under the old ceiling, 30.5x above the current cost, the same 3x cost passed. `link-session-l4` already matched COP-347's recording and is unchanged. [Log](docs/benchmarks/2027-01-02-cop-403-efficiency-ceilings.md).

## Unmet bars

These are tracked in [`docs/LIMITATIONS.md`](docs/LIMITATIONS.md), which is
the authority; see these bullets there:

- "Phase 3's closed-loop rate adaptation (Task 4) does not meet its own
  acceptance bar." (`RateLoop`) Tracked as COP-183.
- "The Phase 3 benchmark program (Task 8: `milstd`, `session`) does not clear
  its own acceptance targets"
- "Decision 4's block-ACK cadence (Phase 3 Task 2) was never implemented."
- "Phase 2's cumulative full-ladder re-baseline (Task 8) does not cleanly
  clear the phase's own acceptance bar."

- "Multi-codeword frames (Phase 3 Task 5) do not extend ACK addressing, turbo re-estimation, or persistent IR-HARQ combining to the per-codeword level."
- "Phase 2 channel estimation (Task 1 delay-domain estimator + Task 7 Kalman tracker) — a real, unresolved regression, shipped anyway."
- "At level 3, an RV2 retransmission never rescues a failed RV0 frame (COP-129)."

## Reproduce

```sh
# Full FER/goodput sweep (CSV in results/, gitignored)
cargo run -p coppa-bench --release -- --trials 50
# A specific measurement program named in a log
cargo run -p coppa-bench --release --example <name>
# The per-level CI guard behind the table above
cargo test -p coppa-bench --lib waterfall_bracket
# The COP-170 same-simulator comparison page
cargo run -p coppa-bench --release -- compare
```

## COP-169: floor-mode measurement contract and the `ofdm:1` baseline

Measured 2026-11-11 on x86_64 Linux, release build, with the new
`floor_mode` diagnostic. The production floor waveform now exists (COP-190:
`coppa-codec::floor` and `coppa-protocol::modem::floor`, air-protocol
version 2); its development measurements are in the COP-190 section below.
These baseline rows remain the
`hf_narrow` level-1 frame (56-byte payload, 6.93 s airtime) that the floor
has to beat, measured the way the floor will be judged:

```
cargo run --release -p coppa-bench --example floor_mode -- sweep --channel awgn --trials 200 --out-dir results/cop-169/baseline-ofdm1-awgn
```

Each attempt runs the production batch receiver over a capture from the
persistent channel (`coppa_channel::persistent`): 0.35-0.40 s of noise, the
frame, 0.25 s of noise. Noise is set from the clean frame's power in 3 kHz.
Seeds are the development base `0x00C0FFEE + i`. `SyncFailed` is the
conservative count (no detection, mistiming or a failed header decode).
Raw rows and metadata: `results/cop-169/baseline-ofdm1-awgn/`.

AWGN, 200 attempts per point:

| SNR (dB) | Frame errors | `SyncFailed` | FER | 95% Wilson |
|---:|---:|---:|---:|---|
| −12 to 0 | 200 each | 200 each | 1.000 | 0.981-1.000 |
| +2 | 181 | 181 | 0.905 | 0.856-0.938 |
| +4 | 25 | 25 | 0.125 | 0.086-0.178 |

The 50% crossing is +3.04 dB against a −8 dB bar. Every failure is
`SyncFailed`, so the sync-share clause fails at +4 dB too. No wrong payload
was delivered. The verdict is FAIL, as expected for the baseline.

The matching Watterson Poor baseline (`--channel poor`) was started but not
run to completion in this session; it is the first measurement of the
follow-up, alongside the floor candidates.

## COP-169 experimental 16-FSK candidate

Measured 2026-11-11 with `floor_candidate`, release build, development seeds
`0x00C0FFEE`, ten attempts per point. These are prototype batch results,
not the 200-trial final sweeps or session acceptance evidence. Both channel
arms use the same full 40-byte random PDUs, active TX power and paired seeds.

```
cargo run --release -p coppa-bench --example floor_candidate -- --trials 10 --out-dir results/cop-169/dev-mfsk16-awgn
cargo run --release -p coppa-bench --example floor_candidate -- --channel poor --trials 10 --out-dir results/cop-169/dev-mfsk16-poor
```

The candidate uses 16 orthogonal tones from 600 to 1350 Hz at 50 baud,
a 16-symbol sync sequence, four repetitions of a CRC16-protected header,
and a fixed 40-byte PDU with CRC32, shortened NR BG2 coding and a time/bit
permutation. Airtime is exactly eight seconds, including acquisition and
header. All three current CONNECT PDU types fit the envelope in a clean
roundtrip test. The header's experimental value 2 does not allocate air
version 2 or change the production wire format. Metadata records the
constants and seed derivation.

| SNR (dB) | AWGN errors / 10 | Poor errors / 10 | Poor SyncFailed |
|---:|---:|---:|---:|
| -12 | 1 | 10 | 7 |
| -10 | 0 | 7 | 7 |
| -8 | 0 | 4 | 4 |
| -6 | 0 | 3 | 3 |
| -4 | 0 | 0 | 0 |
| -2 | 0 | 0 | 0 |
| 0 | 0 | 0 | 0 |
| 2 | 0 | 0 | 0 |
| 4 | 0 | 0 | 0 |

AWGN's crossing is at or below the grid's −12 dB lower edge. Poor's crossing
is −8.67 dB. Poor still FAILS the verdict because all failures at −8 and
−6 dB are header failures, conservatively counted as SyncFailed. No wrong
payloads were delivered. No waveform has been selected or frozen in an ADR.

Additional AWGN development sweeps used the same command with `--cfo 150`,
`--cfo -150`, and `--ssb`, writing respectively to
`results/cop-169/dev-mfsk16-cfo-plus150/`, `dev-mfsk16-cfo-minus150/` and
`dev-mfsk16-ssb/`. Both CFO arms lost all 90 frames with acquisition or header failure.
The receiver has no CFO search. The SSB-filtered arm lost 2/10 at −12 dB
and none at the other points; both losses were header failures, so its
conservative sync-share verdict also FAILS. These characterize limits;
they do not establish a radio operating envelope. All five sweeps saved
raw CSV and metadata. The white-noise rejection unit test covers one
8.02-second capture, not the planned 300-second multi-noise gate.

The batch receiver retains at most ten seconds of input and tries at most
16 separated acquisition candidates. `Capture` tests chunk partitioning
with bounded history, but decoding is explicitly requested after capture.
It is not a production streaming detector. Reported RX wall times cover
batch decode only. BPSK comparison, continuous streaming acquisition,
long noise-only runs, design selection, final seeds and production session
integration remain unbuilt. The ticket's three scenarios remain unmet.
This candidate was written using repository primitives and the ticket's
parameters. No external modem source was read or copied.

## COP-170 same-simulator comparison

COP-214 adds `compare channel-check`; its 48 kHz measurements of Good,
Moderate and Poor are in `results/compare/channel-check.csv` and the comparison
page. All three meet the documented tolerances.
`compare blackbox` runs two unmodified coppad processes through the same
channel model over a Linux ALSA FIFO cable. Its separate self-test rows in
`results/compare/blackbox-coppad.csv` use measured data-frame TX power and
record real-time wall time and cable tick counts.

[docs/benchmarks/comparison.md](docs/benchmarks/comparison.md) measures coppa
through the channel grid of the 2020 Winlink comparison: WGN, Watterson Good
(MPG) and Poor (MPP) at 30 to 0 dB SNR, for 2 KB and 16 KB transfers. Each cell
gives the mean net bytes/min over its trials, failures included, with a 95%
Student t interval, completed/n, and a link to the exact command and seed range
that produced it. The page follows this file's conventions: SNR in a 3 kHz
noise bandwidth against the clean mean power of the transmitted frame. One
command regenerates it: `cargo run -p coppa-bench --release -- compare`, and
`compare --check` tells whether it is stale. It publishes coppa rows only. All
42 cells are recorded, 8 trials each (COP-215). `compare blackbox` drives two
unmodified coppad processes through the same channel for a harness self-test,
and `compare channel-check` measures the Watterson presets (COP-214,
`docs/LIMITATIONS.md`).

COP-136 adds `compare hardware`. It drives two running coppad stations whose
audio goes through an external channel simulator, one grid cell per run, and
records those rows in `results/compare/hardware.csv` and their own
"Hardware simulator" region of the comparison page. They are never pooled
with the library or black-box rows. None are recorded yet; the run book is
`docs/testing/hardware-matrix.md`.

## Log index

Every section title of the pre-COP-146 file, in its original order. Grouped logs retain each section unchanged.

| Old section title | Date | File |
|---|---|---|
| COP-129: golden vectors for levels 3, 4, 7 and 9, multi-codeword frames and retransmission | 2026-11-08 | [log](docs/benchmarks/2026-11-08-cop-129-golden-vector-coverage.md) |
| Engine processing and ideal frame goodput (COP-131) | 2026-11-04 | [log](docs/benchmarks/2026-11-04-cop-131-engine-throughput.md) |
| COP-24: 64-QAM 5/6 dropped from HF; ladder renumbered 1-9 | 2026-10-23 | [log](docs/benchmarks/2026-10-23-cop-24-hf-ceiling-ssb.md) |
| 2026-07-28 — RateLoop capacity-metric same-frame accuracy: ground-truthed, root-caused as a fading-coherence ceiling (not a fixable estimator bug) | 2026-07-28 | [log](docs/benchmarks/2026-07-rateloop-capacity-metric.md) |
| 2026-07-26 — SPEED_LEVEL_MIN_CAPACITY recalibration from clean (post-HARQ-fix) data | 2026-07-26 | [log](docs/benchmarks/2026-07-rateloop-capacity-metric.md) |
| 2026-07 — RateLoop capacity-metric level-bias diagnosis | 2026-07 | [log](docs/benchmarks/2026-07-rateloop-capacity-metric.md) |
| 2026-07 — RateLoop capacity-metric level-bias: root cause isolated to per-level PAPR clip targets | 2026-07 | [log](docs/benchmarks/2026-07-rateloop-capacity-metric.md) |
| 2026-07 — RateLoop capacity/selectivity level-bias correction | 2026-07 | [log](docs/benchmarks/2026-07-rateloop-capacity-metric.md) |
| 2026-07 — Short-CP coherence-time lever: measured against real fading | 2026-07 | [log](docs/benchmarks/2026-07-short-cp-coherence-time.md) |
| 2026-07 — Fading root-cause investigation: the coarse-delay-reference theory falsified | 2026-07 | [log](docs/benchmarks/2026-07-fading-coarse-delay-falsified.md) |
| 2026-07 — Cascaded coarse-delay drift + AR(1) tap tracker (measured, gate NOT met, shipped disabled — third and final attempt in this line) | 2026-07 | [log](docs/benchmarks/2026-07-coarse-delay-drift-trackers.md) |
| 2026-07 — Coarse-delay drift Kalman tracker (Task 5: measured, gate NOT met, shipped disabled) | 2026-07 | [log](docs/benchmarks/2026-07-coarse-delay-drift-trackers.md) |
| 2026-07 — Phase 4 (field readiness): what changed vs. the 2026-07-03 world-class analysis | 2026-07 | [log](docs/benchmarks/2026-07-phase4-field-readiness.md) |
| 2026-07 — Phase 3 Task 8: MIL-STD ladder, session-robustness bench, golden vectors | 2026-07 | [log](docs/benchmarks/2026-07-phase3-milstd-session-golden.md) |
| 2026-07 — Phase 3 Task 4: closed-loop adaptive rate | 2026-07 | [log](docs/benchmarks/2026-07-phase3-closed-loop-rate.md) |
| 2026-07 — Phase 2 (parametric estimation + NR BG2): cumulative re-baseline | 2026-07 | [log](docs/benchmarks/2026-07-phase2-cumulative-rebaseline.md) |
| 2026-07 — Measurement conventions corrected (read before older sections) | 2026-07 | [log](docs/benchmarks/2026-07-measurement-conventions-rebaseline.md) |
| 2026-07 — Interleaver puncture + LDPC clamp hotfix | 2026-07 | [log](docs/benchmarks/2026-07-interleaver-puncture-hotfix.md) |
| 2026-07 — Radio-reality Phase 1: carrier offset + Newman preamble + TX conditioning | 2026-07 | [log](docs/benchmarks/2026-07-phase1-radio-reality.md) |
| 2026-07 — Phase 1 (radio reality): final acceptance sweep | 2026-07 | [log](docs/benchmarks/2026-07-phase1-radio-reality.md) |
| 2026-07 — Hotfix: sparse-pilot header Watterson-fading regression (ADR-004) | 2026-07 | [log](docs/benchmarks/2026-07-phase1-radio-reality.md) |
| Current performance (all fixes applied) | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| AWGN channel | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Thesis check: do the higher-order modes buy more goodput at high SNR? | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Watterson HF fading channels | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Transfer-level cross-frame interleaving: a falsified diversity hypothesis | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Root cause of the fading collapse: an LDPC decoder scale bug (fixed) | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Adaptive MCS (capacity selector) + the noise-estimate fix that unblocked it | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| The frame header was the dominant fading failure — now protected (Golay + CRC + 2D) | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| Limitations | undated (pre-Phase 1) | [log](docs/benchmarks/undated-pre-phase1-baseline-and-fading-fixes.md) |
| COP-6 LDPC decode CPU | 2026-08-03 | [log](docs/benchmarks/2026-08-03-cop-6-ldpc-decode-cpu.md) |
| Sample-clock offset over session-length transmissions (COP-3) | 2026-08-03 | [log](docs/benchmarks/2026-08-03-cop-3-sample-clock-offset.md) |
| Level 9 Watterson fading diagnosis (COP-4) | 2026-08-05 | [log](docs/benchmarks/2026-08-05-cop-4-level9-watterson-fading.md) |
| Short-CP under closed-loop rate adaptation (COP-2) | 2026-08-05 | [log](docs/benchmarks/2026-08-05-cop-2-short-cp-closed-loop.md) |
| COP-38: connected-session stop-and-wait throughput (simulated) | 2026-10-27 | [log](docs/benchmarks/2026-10-27-cop-38-session-throughput.md) |
| COP-67: `hf_narrow` level-1 AWGN feasibility | 2026-10-28 | [log](docs/benchmarks/2026-10-28-cop-67-hf-narrow-level-1.md) |
| COP-126: decimated sync pre-filter on the streaming receive path | 2026-11-04 | [log](docs/benchmarks/2026-11-03-cop-126-decimated-sync-prefilter.md) |
| COP-119: RS(12,6) session fade protection | 2026-11-06 | [log](docs/benchmarks/2026-11-06-cop-119-rs12-6-session-fade-protection.md) |
| COP-133: Same-frame residual experiment | 2026-11-04 | [log](docs/benchmarks/2026-11-04-cop-133-same-frame-residual.md) |
| Synthetic transfer impairments (COP-132) | 2026-11-04 | [log](docs/benchmarks/2026-11-05-cop-132-synthetic-transfer-impairments.md) |
| COP-152: Bounded-prefix payload residual | 2026-11-06 (merge date) | [log](docs/benchmarks/2026-11-06-cop-152-bounded-prefix-residual.md) |
| COP-183: rate-loop re-measure and raise-dwell candidate | 2026-11-16 | [log](docs/benchmarks/2026-11-16-cop-183-rate-loop-dwell.md) |

## COP-168 PHY HARQ schedule

This is a simulated PHY comparison, not an on-air throughput result. COP-184
keeps the COP-168 protocol and PHY work in this PR; daemon windowing and the
session throughput tables remain follow-ups. Existing coppad sessions still
send RV0 and do not use this schedule.

Built with `cargo build --release -p coppa-bench --example session_harq --offline`,
then run as `target/release/examples/session_harq`. These measurements use the
COP-168 working tree above base `1ac3273ed92f4ce36ce02e01102c0e1890cd9b4c`.
The diagnostic uses real HF transceivers, random session-framed payloads,
Watterson Moderate, fresh paired channel draws per physical attempt,
`awgn_ref_seeded` with a 3 kHz noise reference, and a 1200-sample receive tail.
The full output is retained in the COP-168 implementation artifact
`session-harq.txt`.

Calibration searches the 0.5 dB lattice from -10 to 50 dB with 400 independent
frames at each sampled point. Levels 1–3 reach the requested 25–35% first-frame
failure range. Levels 4–8 do not reach it in this search; their fading outage
floor stays above 35%. The table reports the closest measured point rather
than changing seeds or payloads to force the target.

For each level, the paired comparison stops at 400 failed RV0 frames or 2000
trials. Each failed frame is retried up to three times with Chase RV0 repeats
and all six permutations of RV1/RV2/RV3. Counts after attempts 2–4 are cumulative
rescues among failed initial frames. Intervals are 95% Wilson intervals.
Discordant pairs list schedule-only / Chase-only rescues. Selection maximizes
first-retry rescues, then within one frame of that maximum uses second-retry
rescues, then the smallest Kendall distance to 3GPP's RV2/RV3/RV1 order.
Level 9 copies level 8 because this run covers only HF levels 1–8. The
8-codeword level-4 diagnostic uses the single-codeword calibration SNR and
reports its own observed failure rate.

Release diagnostic wall time: 1344.912 s, or 22 min 24.9 s.

| Level | Codewords | SNR dB | Calibration RV0 failures / 400 | Main trials | Main RV0 failures | RV order after RV0 | First-retry margin vs Chase, pp |
|---|---|---|---|---|---|---|---|
| 1 | 1 | 6 | 119 | 1195 | 400 | 3 / 1 / 2 | -0.25 |
| 2 | 1 | 6 | 138 | 1118 | 400 | 3 / 1 / 2 | -6.75 |
| 3 | 1 | 16 | 102 | 1799 | 400 | 3 / 2 / 1 | +4.50 |
| 4 | 1 | 42.5 | 171 | 1025 | 400 | 3 / 2 / 1 | +13.25 |
| 4 | 8 | 42.5 | not separately calibrated | 402 | 400 | 3 / 2 / 1 | +3.00 |
| 5 | 1 | 46.5 | 275 | 635 | 400 | 3 / 2 / 1 | +18.25 |
| 6 | 1 | 42.5 | 220 | 694 | 400 | 1 / 2 / 3 | +29.50 |
| 7 | 1 | 35 | 307 | 491 | 400 | 3 / 2 / 1 | +28.25 |
| 8 | 1 | 35 | 369 | 425 | 400 | 3 / 2 / 1 | +24.75 |

Rescues below are cumulative counts among the 400 failed initial frames.
Bracketed intervals are percentages, not counts.

| Level | Codewords | Attempt | Chase rescues, Wilson 95% | Selected schedule rescues, Wilson 95% | Discordant schedule-only / Chase-only |
|---|---|---|---|---|---|
| 1 | 1 | 2 | 279 [65.08%, 74.05%] | 278 [64.82%, 73.81%] | 10 / 11 |
| 1 | 1 | 3 | 363 [87.51%, 93.21%] | 361 [86.95%, 92.79%] | 4 / 6 |
| 1 | 1 | 4 | 393 [96.43%, 99.15%] | 388 [94.83%, 98.28%] | 0 / 5 |
| 2 | 1 | 2 | 257 [59.44%, 68.79%] | 230 [52.61%, 62.25%] | 5 / 32 |
| 2 | 1 | 3 | 355 [85.28%, 91.49%] | 342 [81.71%, 88.61%] | 4 / 17 |
| 2 | 1 | 4 | 390 [95.46%, 98.64%] | 363 [87.51%, 93.21%] | 0 / 27 |
| 3 | 1 | 2 | 359 [86.39%, 92.35%] | 377 [91.52%, 96.14%] | 21 / 3 |
| 3 | 1 | 3 | 393 [96.43%, 99.15%] | 398 [98.20%, 99.86%] | 5 / 0 |
| 3 | 1 | 4 | 399 [98.60%, 99.96%] | 399 [98.60%, 99.96%] | 0 / 0 |
| 4 | 1 | 2 | 325 [77.13%, 84.77%] | 378 [91.81%, 96.34%] | 55 / 2 |
| 4 | 1 | 3 | 386 [94.21%, 97.90%] | 396 [97.46%, 99.61%] | 12 / 2 |
| 4 | 1 | 4 | 397 [97.82%, 99.74%] | 396 [97.46%, 99.61%] | 3 / 4 |
| 4 | 8 | 2 | 8 [1.02%, 3.90%] | 20 [3.26%, 7.60%] | 13 / 1 |
| 4 | 8 | 3 | 23 [3.86%, 8.48%] | 54 [10.50%, 17.20%] | 37 / 6 |
| 4 | 8 | 4 | 37 [6.79%, 12.49%] | 74 [15.00%, 22.60%] | 49 / 12 |
| 5 | 1 | 2 | 228 [52.10%, 61.76%] | 301 [70.79%, 79.23%] | 74 / 1 |
| 5 | 1 | 3 | 337 [80.36%, 87.49%] | 388 [94.83%, 98.28%] | 53 / 2 |
| 5 | 1 | 4 | 374 [90.65%, 95.53%] | 398 [98.20%, 99.86%] | 26 / 2 |
| 6 | 1 | 2 | 203 [45.87%, 55.62%] | 321 [76.07%, 83.86%] | 119 / 1 |
| 6 | 1 | 3 | 322 [76.33%, 84.08%] | 398 [98.20%, 99.86%] | 76 / 0 |
| 6 | 1 | 4 | 372 [90.07%, 95.11%] | 400 [99.05%, 100.00%] | 28 / 0 |
| 7 | 1 | 2 | 114 [24.30%, 33.11%] | 227 [51.85%, 61.52%] | 113 / 0 |
| 7 | 1 | 3 | 226 [51.60%, 61.27%] | 371 [89.78%, 94.90%] | 147 / 2 |
| 7 | 1 | 4 | 287 [67.15%, 75.94%] | 392 [96.10%, 98.98%] | 108 / 3 |
| 8 | 1 | 2 | 34 [6.15%, 11.64%] | 133 [28.81%, 38.01%] | 99 / 0 |
| 8 | 1 | 3 | 73 [14.77%, 22.33%] | 309 [72.89%, 81.09%] | 236 / 0 |
| 8 | 1 | 4 | 116 [24.77%, 33.63%] | 368 [88.92%, 94.28%] | 254 / 2 |

The selected IR schedules do not beat Chase on first-retry rescue at levels 1
and 2. Their margins are -0.25 and -6.75 percentage points. At level 4, the
single-codeword margin is +13.25 points, but the operating point is above the
requested calibration failure range. The eight-codeword frame fails on
400/402 initial transmissions at that same SNR. Combining rescues 20/400
on its first retry versus 8/400 for Chase, a +3.00-point margin, but that is
still only a 5% rescue rate. These results do not establish a session
throughput improvement or justify replacing Chase everywhere.

The plan-phase 120-trial probe, dated 2026-11-10 and recorded in the COP-168
plan, used different seeds and operating points. This larger paired diagnostic
replaces that probe for the shipped schedule. The level-3 AWGN 3 dB regression
guard uses 40 deterministic trials and passes in release mode with the shipped
RV3 first retry. It is release-only because the debug run exceeded 150 s.

## COP-187 experimental header repair

This is a development measurement of the COP-169 16-FSK candidate, not a
production floor or completion of COP-187. Modulation and duration remain 48 kHz,
50 baud, 16 tones from 600 to 1350 Hz, four header repetitions, 40 payload
bytes plus CRC32 under NR BG2, and exactly eight seconds of audio.

The old receiver hard-decided each header nibble before checking CRC16. The
repair combines normalized tone energies across repetitions and scores the 41
legal length/CRC combinations together. It requires independent version checks,
positive header evidence and a unique winner. Delivery still requires payload
FEC convergence, CRC32 over the unpadded application bytes and zero padding.
The CRC now binds the decoded length, so a header miscorrection cannot merely
append padding zeros. All sweep payloads use the full 40-byte capacity, where
this CRC coverage change leaves transmitted bytes identical. Failed header
acquisition remains in `sync_failed`; the measurement contract and channel mathematics are unchanged.

Paired Watterson Poor simulations use development seed base `0x00C0FFEE`, ten
trials at each of nine points from -12 to +4 dB. Payloads, channel draws and
unknown frame offsets are identical between receivers. Noise power references
clean active TX power in 3 kHz, not the faded output. The before receiver is
`019b161612b941a40412ce2164727b34d6915bd1`'s candidate, imported from this
repository. No external implementation was read or copied.

| SNR dB | Before frame errors | After frame errors | Before header failures | After header failures |
| --- | --- | --- | --- | --- |
| -12 | 10/10 | 10/10 | 5 | 4 |
| -10 | 7/10 | 6/10 | 7 | 6 |
| -8 | 4/10 | 3/10 | 4 | 3 |
| -6 | 3/10 | 1/10 | 3 | 1 |
| -4 through +4 | 0/50 | 0/50 | 0 | 0 |

Across 90 attempts, frame errors fall from 24 to 20. The highest interpolated
50% FER crossing moves from -8.67 to -9.33 dB. Both receivers still FAIL the
sync-share bar at -8 and -6 dB. Neither delivers a wrong payload. An AWGN
check of the repaired candidate has one payload failure at -12 dB in 90
attempts, giving a crossing upper bound of -12 dB on these development seeds only.

Raw counts, Wilson intervals, aggregate airtime, goodput and decoder metadata
are under [`results/cop-187/`](results/cop-187/). The audit in
`crates/coppa-bench/tests/floor_results.rs` recomputes the CSV fields and verdicts.
To reproduce the repaired Poor run:

```sh
cargo run --release -p coppa-bench --example floor_candidate -- --channel poor --trials 10 --seed 12648430 --out-dir results/cop-187/dev-header-poor
```

Use `--channel awgn` and `dev-header-awgn` for the AWGN development check.
The before CSV uses the same command on the imported COP-169 receiver.
These are batch simulations at zero CFO without SSB filtering. They do not
establish streaming acquisition, connect/ramp success, a production air version,
or the locked 200-trial final-seed acceptance bars.

The acceptance sweep interface itself now covers both production receive
paths: `floor_mode sweep --rx batch|streaming|both` sweeps the production
batch and `StreamingReceiver` paths over the same grid, seeds and channel
realizations, with one CSV row set and metadata verdict block per path. The
development CSVs above remain batch-only measurements of the experimental
candidate; no final-seed `--rx both` sweep has been recorded, and the
production floor waveform is now implemented as air-protocol version 2.
The `floor_mode` diagnostic still measures only the OFDM baseline.

## COP-189 continuous candidate acquisition slice

`floor_candidate --streaming` exercises continuous acquisition of the existing
experimental 16-FSK candidate. It ingests arbitrary chunks, decodes overlapping
windows on a one-second cadence, and keeps at most 480,000 audio samples. Each
window originally attempted at most 16 separated sync candidates at zero CFO.
The CFO search described below increases that bound. Decode work is independent
of caller chunk sizes and stream duration. Tone energies and candidate lists
remain bounded by the ten-second window; this implementation recomputes them
for each window rather than claiming an incremental matched-filter receiver.
Metadata records decode attempts and peak retained samples at chunk boundaries.
A missing streaming delivery counts conservatively as SyncFailed because this
adapter does not expose a validated failure-stage trace.

The release regression
`cargo test --release -p coppa-bench --lib continuous_acquisition_300_seconds_noise -- --ignored`
passed with zero deliveries for 300 seconds each of seeded white noise,
SSB-filtered one-second noise blocks and a 1 kHz tone plus noise. Each stream
attempted 293 decodes and retained at most 480,000 samples. This is synthetic
noise rejection evidence only. It does not select a production waveform or
resolve the floor FER, connection or fade-ramp acceptance requirements. No
final-seed production results are published for this slice.


### COP-189 CFO acquisition repair

The experimental batch and continuous receivers now share a matched-filter bank
covering 450..1500 Hz in 25 Hz steps. Thirteen views select the sixteen nominal
tones shifted by -150..+150 Hz. Each view may try sixteen separated candidates,
so a window attempts at most 208 candidate decodes. Only one sixteen-tone view
is allocated at a time. Audio retention and the one-second window cadence are
unchanged. Templates repeat after two symbols, including the half-bin offsets.
Transmit tones, framing, eight-second airtime and CRC checks are unchanged.

`cargo test --release -p coppa-bench --lib cfo_search_decodes_unknown_offset_in_batch_and_chunks`
requires exact payload delivery at -150, -75, +75 and +150 Hz, with an unknown
137-sample prefix, in batch and 317-sample chunks. It failed at -150 Hz before
the repair. This is a noiseless acquisition regression, not a fading FER curve.
Diagnostic metadata now records the grid and expanded work bound. Historical
COP-169 and COP-187 CSVs remain measurements of their original receivers.

The search holds CFO constant over the frame. It does not implement fading
tracking or prove reception between grid points. The BPSK comparison,
session integration and final sweep/connect/ramp evidence
remain unbuilt. COP-190 separately implements production v2 framing and
engine receive paths. No acceptance criterion is declared complete by this repair.

### COP-187 integer-tone CFO acquisition development check

This historical experimental batch 16-FSK receiver shared 22 matched-filter tones
across seven CFO hypotheses from -150 to +150 Hz in 50 Hz steps. It attempts
at most 16 timing/frequency candidates per capture. The transmitter is unchanged.
This is a development check, not production or final-seed acceptance.

These historical runs used revision `456661e`, before COP-189 expanded
the search grid. On that revision, reproduce each committed directory with
the following command, substituting `-150`, `0` and `150` and the
corresponding directory below:

```sh
cargo run --release -p coppa-bench --example floor_candidate -- --channel poor --trials 10 --seed 12648430 --cfo -150 --out-dir results/cop-187/dev-cfo-minus150-poor
```

All arms use development base `0x00C0FFEE`, the -12..+4 dB grid in 2 dB steps,
and ten attempts per point through the persistent seeded Poor channel. The
columns below aggregate 90 attempts. FER, Wilson intervals, crossings and
accounting are recomputed by `integer_tone_cfo_development_measurements_are_auditable`.

| CFO Hz | Directory under `results/cop-187/` | Frame errors | Sync failures | 50% crossing dB | Sync-share violations dB |
|---:|---|---:|---:|---:|---|
| -150 | `dev-cfo-minus150-poor` | 16 | 11 | -10.3333 | -10, -8 |
| 0 | `dev-cfo-zero-poor` | 20 | 16 | -9.3333 | -8, -6 |
| 150 | `dev-cfo-plus150-poor` | 16 | 10 | -10.0000 | -8 |

No arm delivered wrong payloads. All three commands exit 1 because acquisition
failures violate the unchanged sync-share bar above the crossing. Better
crossings do not select this candidate. The historical zero-CFO-only evidence
above remains intact. These measurements do not establish arbitrary fractional
CFO tolerance, continuous acquisition, production v2 framing or session recovery.
Unit tests separately cover clean SSB filtering with its FIR tail flushed and
one seeded -6 dB AWGN capture at 0 and +/-150 Hz. They do not establish a filtered
FER curve or a noisy SSB compatibility envelope.

## COP-189 continuous candidate acquisition slice

`floor_candidate --streaming` exercises continuous acquisition of the existing
experimental 16-FSK candidate. It ingests arbitrary chunks, decodes overlapping
windows on a one-second cadence, and keeps at most 480,000 audio samples. Each
window originally attempted at most 16 separated sync candidates at zero CFO.
The CFO search described below increases that bound. Decode work is independent
of caller chunk sizes and stream duration. Tone energies and candidate lists
remain bounded by the ten-second window; this implementation recomputes them
for each window rather than claiming an incremental matched-filter receiver.
Metadata records decode attempts and peak retained samples at chunk boundaries.
A missing streaming delivery counts conservatively as SyncFailed because this
adapter does not expose a validated failure-stage trace.

The release regression
`cargo test --release -p coppa-bench --lib continuous_acquisition_300_seconds_noise -- --ignored`
passed with zero deliveries for 300 seconds each of seeded white noise,
SSB-filtered one-second noise blocks and a 1 kHz tone plus noise. Each stream
attempted 293 decodes and retained at most 480,000 samples. This is synthetic
noise rejection evidence only. It does not select a production waveform or
resolve the floor FER, connection or fade-ramp acceptance requirements. No
final-seed production results are published for this slice.


### COP-189 CFO acquisition repair

The experimental batch and continuous receivers now share a matched-filter bank
covering 450..1500 Hz in 25 Hz steps. Thirteen views select the sixteen nominal
tones shifted by -150..+150 Hz. Each view may try sixteen separated candidates,
so a window attempts at most 208 candidate decodes. Only one sixteen-tone view
is allocated at a time. Audio retention and the one-second window cadence are
unchanged. Templates repeat after two symbols, including the half-bin offsets.
Transmit tones, framing, eight-second airtime and CRC checks are unchanged.

`cargo test --release -p coppa-bench --lib cfo_search_decodes_unknown_offset_in_batch_and_chunks`
requires exact payload delivery at -150, -75, +75 and +150 Hz, with an unknown
137-sample prefix, in batch and 317-sample chunks. It failed at -150 Hz before
the repair. This is a noiseless acquisition regression, not a fading FER curve.
Diagnostic metadata now records the grid and expanded work bound. Historical
COP-169 and COP-187 CSVs remain measurements of their original receivers.

The search holds CFO constant over the frame. It does not implement fading
tracking or prove reception between grid points. The BPSK comparison, production
selection and integration, session support and final sweep/connect/ramp evidence
remain unbuilt. No acceptance criterion is declared complete by this repair.

## COP-191 production floor sweeps

These simulated audio-channel measurements use the production air-v2
`FloorFrame` and continuous `FloorStream`, not the experimental bench codec.
Each channel has nine points from -12 to +4 dB in 2 dB steps and 200 trials
per point. The final base is `0x16900000`; each seed is
`base + point*200 + trial`. Both receivers consume the same captured audio
per attempt, with a randomized noise lead-in, an 8 s transmitted frame and
a 1.25 s noisy tail. Streaming chunks contain 4,800 samples.

| Channel | Receiver | Frame errors / trials | 50% FER crossing | Sync-share violations, dB | Passes |
| --- | --- | --- | --- | --- | --- |
| AWGN | batch | 22 / 1800 | at or below -12 dB | -12, -10 | false |
| AWGN | streaming | 22 / 1800 | at or below -12 dB | -12, -10 | false |
| Poor | batch | 329 / 1800 | -10.148936 dB | -10, -8, -6, -4, +2 | false |
| Poor | streaming | 329 / 1800 | -10.148936 dB | -10, -8, -6, -4, +2 | false |

All four receiver/channel combinations delivered zero wrong payloads.
Poor has one interpolated crossing and no recrossings. AWGN is below 50%
throughout the grid, so its crossing is a bound rather than an interpolation.
The crossings meet their respective -8 and -2 dB bars, but all four verdicts
fail the separate `2 * sync_failed < frame_errors` clause above the crossing.
Zero-failure points satisfy that clause.

Batch failures retain their observed stages. Streaming exposes no trusted-header
failure diagnostics, so every non-delivery is conservatively SyncFailed.
Its counters do not establish that all those failures occurred in acquisition.

The [AWGN CSV](results/cop-191/final-awgn/sweep.csv) and
[Poor CSV](results/cop-191/final-poor/sweep.csv) retain all attempts in the
unchanged sweep schema, including failed protected headers. Adjacent
`metadata.txt` files record the invocation, seed rule, power reference,
completion and independent verdicts. `cop191_final_sweeps_recompute` checks
both receiver grids, counts, Wilson 95% intervals, airtime, goodput,
crossings and metadata. Airtime excludes noise lead-in and tail; goodput is
correct payload bits divided by transmitted airtime.

Reproduce with:

```sh
cargo run --release -p coppa-bench --example floor_mode -- sweep --waveform floor --rx both --channel awgn --snr-min -12 --snr-max 4 --snr-step 2 --trials 200 --seed 378535936 --out-dir results/cop-191/final-awgn
cargo run --release -p coppa-bench --example floor_mode -- sweep --waveform floor --rx both --channel poor --snr-min -12 --snr-max 4 --snr-step 2 --trials 200 --seed 378535936 --out-dir results/cop-191/final-poor
```

Both commands exited 1 because the measured verdicts fail. `acceptance_run=true`
identifies the locked experiment configuration, not a passing result.
Omitting `--waveform` still selects the `ofdm:1` baseline. There is no overall
floor acceptance claim: `connect` and `ramp` remain unavailable until COP-190
provides the negotiated Link/daemon controller. No session trials, ACK traces
or OFDM recovery evidence are claimed here. These are simulated channel
measurements, not RF certification.


## COP-190 production floor development measurements

Measured 2026-11-12, x86_64 Linux, release build. These are production
`FloorFrame::receive` and `FloorStream::push` measurements of air version 2,
not the experimental candidate. Reproduce through the bench test harness:

```sh
cargo test --release -p coppa-bench --test floor_results record_production_floor_development_sweeps -- --ignored --nocapture
cargo test -p coppa-bench --test floor_results production_floor_development_measurements_are_auditable
```

The nine-point −12..+4 dB grid uses ten 40-byte payloads per point, development
base `0x00C0FFEE`, and `attempt_seed(base, point, 10, trial)`. Each attempt
uses one persistent channel, direction 0, with noise referenced to clean active
power in 3 kHz. Batch and streaming see the same capture. It has 16,800..19,199
lead-in noise samples and 48,000 trailing noise samples to cover channel delay
and the next streaming decode interval. Streaming chunks are 4,800 samples.
CFO is zero and SSB filtering is off. Waveform airtime is 8 s, excluding noise
padding. Goodput counts delivered payload bits per waveform airtime.

| Channel | RX | Errors / attempts | 50% crossing dB | Sync-share violations dB |
|---|---|---:|---:|---|
| AWGN | batch | 2 / 90 | ≤ −12 | −12 |
| AWGN | streaming | 2 / 90 | ≤ −12 | −12 |
| Poor | batch | 21 / 90 | −9 | −8, −6 |
| Poor | streaming | 21 / 90 | −9 | −8, −6 |

All four arms deliver zero wrong payloads. All fail the unchanged sync-share
clause despite crossing below its threshold. The AWGN crossing is a bound,
not an extrapolated crossing. Streaming exposes no trusted failure-stage trace;
every absent delivery is conservatively counted as SyncFailed/NoDetection.
Batch separates acquisition, header and payload failures without claiming
mistiming detection. The CSV audit recomputes counts, FER, Wilson 95% intervals,
airtime, goodput, crossings and verdicts, including failed trials.

Raw CSVs and metadata are in `results/cop-190/dev-awgn/` and
`results/cop-190/dev-poor/`. These ten-trial development runs do not establish
the 200-trial final-seed bar, negotiated sessions, connection success or fade
recovery. The floor-aware Link/daemon controller and connection trials are
still missing. COP-191 owns the final-seed sweeps, Poor ramp and diagnostic
drivers.

## COP-285 sync confirmation cost

Ticket: receivers should confirm a frame's timing and frequency without a
brute-force search costing a quarter of each decode. The change replaces
`SyncDetector::try_resolve_one`'s time-domain confirmation (nine CFO
hypotheses x 601 timing positions x a 2520-sample direct-sum correlation,
~27 million multiply-adds, recomputing the window energy at every position)
with an FFT cross-correlation (one complex correlation per hypothesis, whose
real part and magnitude give both COP-294 scores; prefix-sum window
energies; an energy floor over near-silence; a transform plan and reference
spectrum planned once per preamble and shared by every detector; a 5-smooth
correlation size; and a phasor-recurrence derotation near the start of a
stream), stops the batch
scan at the first confirmed candidate (`detect_first`), and lets the
streaming receiver decode a located frame from its own candidate
(`CoppaModem::demodulate_frame_with_sync`) instead of a second full search.
Behaviour is pinned by golden values, a debug dual-run comparator against
the retained reference implementation, and before/after streaming
decode-rate tests; the waterfall brackets are unchanged.

Reproduce with `cargo run --release -p coppa-protocol --example
confirm_perf --features perf-instrument` (medians over 30 frames), on the
branch merged with main (COP-284's overlap-save band-pass and COP-294's
dual-score confirmation both in):

```
HF  level 8 : decode   3.10 ms/frame, confirmation 0.356 ms = 11.5% (target < 5%)
HF  level 4 : decode   3.55 ms/frame, confirmation 0.458 ms = 12.9%
VHF level 9 : decode   2.99 ms/frame, confirmation 0.215 ms =  7.2%
streamed  HF level 4 :   9.05 ms/frame, second preamble searches per frame: 0 (expected 0), streaming confirmations: 2
idle streaming, 10 s of noise (VHF level 9): 0.00159x realtime
```

Host: a remediation container, x86-64, 2026-12-24, shared and loaded, so
read the ratios, not the milliseconds; a second run read 0.363 ms for level
8. The confirmation column times the whole confirmation: the window copy,
the analytic-signal pass, the hypothesis search and candidate selection.

**The 5% bar is measured against the decode the ticket measured, before
COP-284** (owner decision on COP-296, option B). On this container class
that decode took about 10.8 ms for a clean HF level 8 frame, so the 0.36 ms
confirmation is about 3.3% of it: under the bar. The printed share is
against current main's decode, which COP-284 made about 3.5x faster; there
the confirmation is 11.5%. COP-301 owns that share; see "COP-301 sync
confirmation cost on current main" below.

What moved the confirmation from the 0.57 ms this section previously
recorded (5.1%), measured separately in release on this host:

- Merging COP-294 doubled the correlation work: its magnitude score needs
  each hypothesis's complex correlation, so the two-hypotheses-per-transform
  packing no longer applies (nine transform pairs instead of five). Before
  the steps below, the merged confirmation read 0.70 ms.
- The transform plan and reference spectrum are now planned once per
  preamble and shared (planning the 3120-point transform alone costs about
  0.10 ms, previously paid on every batch decode).
- The correlation runs at 3200 points instead of `hf_standard`'s exact
  3120 (a factor of 13): about 5 us per transform instead of 12 us. Correlating
  at a larger size only adds zero padding.
- Derotation was the largest remaining cost: per-sample `sin`/`cos` took
  about 39 us per hypothesis. While every phase in the window stays below
  1024 rad (`FAST_DEROTATE_MAX_PHASE`, about half a second into a stream at
  the widest hypotheses), the fast path advances an `f64` phasor instead;
  beyond that it uses the reference's own `derotate_window`. The debug
  comparator checks every confirmation against the reference either way.
  COP-295 removed the 1024 rad bound: the recurrence now starts from an
  exact `f64` phase at every stream position, so the per-sample `sin`/`cos`
  fallback is gone. COP-301 then replaced the per-hypothesis phasor
  recurrence with precomputed rotation tables (next section).

VHF level 9 sits at 7.2%: that profile has no RX band-pass filter and a
shorter frame (smaller decode denominator), so its share stays higher; the
ticket's bar is the HF engine's level 8. The streamed row's "streaming confirmations:
2" is the pre-existing shape (the streaming detector confirms one spurious
candidate per frame that the header peek discards), not a second search:
`SyncDetector::detect_all`/`detect_first` calls per streamed frame are 0.
The streamed payload decode does run one narrow re-confirmation
(`SyncDetector::refine_anchor`: the search's own confirm step over a ±cp
window at the candidate's hypothesis and its two neighbours) instead of
trusting the anchor verbatim — the pre-agreed fallback, shipped on the
evidence of the `L9_awgn12_rtx_rv0` golden vector, which a fixed anchor
lost to the search's 1-2 sample noise jitter.

Prior evidence (the research phase's scratch prototype, same tree): the
confirmation fell from about 10 ms to 0.54-0.74 ms on that host, matching
the original on 1447 of 1447 real confirmations across the codec, protocol
and bench suites; the one hazard it found (FFT rounding noise divided by a
near-zero window energy producing a false candidate in a near-silent tail)
is what the energy floor fixes, with regression tests
`confirm_rejects_frame_followed_by_exact_zeros` and
`confirm_rejects_near_silent_tail`.

Residual: the Pi 4 number itself was not measured here (CI cannot prove an
aarch64 timing). The owner runs the same command on a Pi 4; the ratio
argument is that the ticket's Pi 4 confirmation cost is about 2.5x this
host's, so a 3.3% share here corresponds to a share in the same band there.
The 601-tap RX band-pass's share of the shortened decode (56-63% on the
research host) is COP-284's, not this change's.

## COP-301 sync confirmation cost on current main

Ticket: on current main (COP-284's overlap-save band-pass and COP-294's
dual-score confirmation both in), timing and frequency confirmation should
take under 5% of a clean HF level 8 decode. Before this change it took
11.5% to 13.3% on the host below.

The change keeps every decision and pin and rebuilds only how the FFT
confirmation computes them. The window is derotated once, by the fine CFO
estimate, and transformed once, in four overlapping partitions of 1280
points on `hf_standard`. Each hypothesis's frequency offset now rotates the
reference instead of the window (the modulation property of correlation),
so each hypothesis costs one 1280-point inverse transform against
precomputed rotated-reference partition spectra, instead of a 3200-point
forward and inverse pair. One output phasor per position restores the
absolute phase origin. The rotation tables and spectra live in the shared
plan, and the working buffers come from a one-slot per-thread pool. Each
confirmation still allocates one real and one magnitude score buffer,
because the winning hypothesis keeps the buffer it was scored into. The time-domain oracle, the debug
comparator, `CONFIRM_SCORE_TOLERANCE`, the energy floor, the threshold, the
COP-294 pins, `rx_golden` and every `waterfall_bracket` anchor are
unchanged; nothing was re-recorded.

Reproduce with `cargo run --release -p coppa-protocol --example
confirm_perf --features perf-instrument`. `FRAMES` went from 30 to 101 in
this change to steady each row's median on a shared host.

Host: AMD Ryzen 9 5950X (32 threads), shared container, 2026-12-31,
release profile. Load moved during the session, so compare ratios inside one
run. Before (pristine main `c82428a`, the plan phase's runs at load 20-22):
level 8 at 13.3%, 12.5%, 11.5% and 11.8%.

After, three consecutive runs (`/proc/loadavg` before each: 12.97, 12.73,
12.73):

```
HF  level 8 : decode   2.06 ms/frame, confirmation 0.109 ms =  5.3% (target < 5%)
HF  level 4 : decode   2.31 ms/frame, confirmation 0.113 ms =  4.9%
VHF level 9 : decode   1.96 ms/frame, confirmation 0.052 ms =  2.6%
streamed  HF level 4 :   4.71 ms/frame, second preamble searches per frame: 0 (expected 0), streaming confirmations: 1

HF  level 8 : decode   2.10 ms/frame, confirmation 0.113 ms =  5.4% (target < 5%)
HF  level 4 : decode   2.30 ms/frame, confirmation 0.111 ms =  4.8%
VHF level 9 : decode   1.96 ms/frame, confirmation 0.051 ms =  2.6%
streamed  HF level 4 :   4.65 ms/frame, second preamble searches per frame: 0 (expected 0), streaming confirmations: 1

HF  level 8 : decode   2.31 ms/frame, confirmation 0.150 ms =  6.5% (target < 5%)
HF  level 4 : decode   2.74 ms/frame, confirmation 0.172 ms =  6.3%
VHF level 9 : decode   2.07 ms/frame, confirmation 0.058 ms =  2.8%
streamed  HF level 4 :   4.98 ms/frame, second preamble searches per frame: 0 (expected 0), streaming confirmations: 1
```

**The bar is not met.** The median HF level 8 share is 5.4%, down from about
12%: the confirmation fell from about 0.29 ms to 0.11 ms. Earlier runs of the
same change under heavier load (load 13-30) read 5.3% to 7.8%.

Stage split, warm cache, release, one `hf_standard` window at +37 Hz and
30 dB, 3000 repetitions (a temporary `#[ignore]` test, deleted), before the
last two loop changes: analytic-signal pass 21.9 us; base derotation plus
four 1280-point forwards 9.8 us; nine hypotheses' spectral products, inverse
transforms and real-part energies 65.8 us; the shared half-energy pass,
scoring and winner tracking about 35 us. The remaining levers are the
exact-length 3120-point analytic pass (a factor of 13 makes it about twice
as slow as 3200 points, and a 5-smooth size moves two pinned VHF scores),
and the per-hypothesis real-part energies. The unmet bar is recorded in
`docs/LIMITATIONS.md`.

### Phase 5: real-input analytic pass and paired energies

The plan's Phase 5 then ran, because the median above was 4.5% or more.
Two changes, both inside the FFT fast path:

- The analytic-signal pass of an even window (every shipped profile) uses
  two 1560-point complex transforms instead of two 3120-point ones
  (textbook real-FFT packing). The real part is the input exactly. The
  imaginary part matches the oracle's `analytic_signal` to `f32` rounding,
  not bit for bit (`real_input_analytic_matches_analytic_signal` bounds it
  at 4e-6 on unit-RMS windows; the largest difference measured on x86-64
  was 9.5e-7). The analytic window keeps its exact
  length, so the oracle and every pin are unchanged.
- The real-part energies of `j` and `-j` come from one pass that shares the
  four products of `base * T_j` and `base * conj(T_j)`. They equal the
  per-hypothesis kernel's bit for bit (`paired_energies_match_unpaired`).

The debug comparator, every pin, `rx_golden` and the waterfall brackets
pass unchanged. Measured on the same host on 2026-12-31 (11:42-11:44Z),
three consecutive runs at load 46.4:

```
HF  level 8 : decode   2.70 ms/frame, confirmation 0.201 ms =  7.5% (target < 5%)
HF  level 8 : decode   2.77 ms/frame, confirmation 0.240 ms =  8.7% (target < 5%)
HF  level 8 : decode   2.63 ms/frame, confirmation 0.198 ms =  7.5% (target < 5%)
streamed  HF level 4 :   6.05 ms/frame, second preamble searches per frame: 0 (expected 0), streaming confirmations: 1
```

The share moves with host load, so the Phase 5 binary and a binary built
from the pre-Phase-5 head (`78e611c`, separate target directory) then ran
interleaved, nine passes each at load 27-29:

| HF level 8 | Shares | Median share | Median confirmation |
| -- | -- | -- | -- |
| Pre-Phase-5 (`78e611c`) | 7.3, 7.6, 6.9, 6.3, 5.8, 6.2, 6.7, 6.1, 5.9% | 6.3% | 0.145 ms |
| Phase 5 | 5.5, 6.4, 6.9, 5.5, 5.9, 5.1, 5.2, 5.9, 5.9% | 5.9% | 0.135 ms |

**The bar is still not met** on this host: Phase 5 saves about 10 us (7%)
of the confirmation at this load. The best Phase 5 run read 5.1%. What
remains is the per-hypothesis correlation and scoring work, and the plan
forbids the two levers left (fewer hypotheses, D5; a 5-smooth analytic
size, which re-records two VHF pins, D4).

## COP-287 engine construction and level change cost

Ticket: adaptive sessions should change speed level without rebuilding the
whole modem, so that a rate change costs no CPU or memory spike. Before this
change `CoppaCore::set_speed_level` rebuilt both transceivers on every call.
With both engine halves resident, a level change that keeps the OFDM
profile records the level and returns. This covers changes on a pinned
`OfdmBand::Hf` or `OfdmBand::Vhf` engine and level-derived changes on one
side of level 5. The NR LDPC code, the floor tone table and the bulk-bias
calibration are each built once per process and shared, so every remaining
rebuild and every construction after the first is cheaper.

Reproduce with `cargo run --release -p coppa-bench --example
engine_build_cost`. This run used a shared 32-core x86_64 container and the
release profile with fat LTO and one codegen unit. Each alternating setter
row measures five transitions in each direction after the warm-up.

```text
COP-287 engine construction and setter cost (mean of 10 calls after one warm-up)
cold first with_config HF 4                      5.769 ms     441 events     4334 KiB  (median of 5 processes: 6.42, 5.77, 6.32, 5.62, 5.18)
warm with_config HF 4                            0.754 ms     166 events     1030 KiB
warm with_config VHF 9                           0.094 ms     111 events      491 KiB
set_speed_level 4 and 5, HF band                  0.000 ms       0 events        0 KiB
set_speed_level(current), HF band                0.000 ms       0 events        0 KiB
set_speed_level 4 and 5, level-derived           0.441 ms     132 events      636 KiB
set_cp_profile long and short                    0.755 ms     159 events      900 KiB
set_ofdm_band HF and VHF                         0.453 ms     132 events      636 KiB
```

Earlier runs on a host with a load average of 27-34 gave cold medians of
6.138 ms (5.90-7.01), 5.21 ms (4.64-5.36) and 5.95 ms (4.61-6.16). Warm HF
construction took 0.711 ms, 0.794 ms and 0.544 ms in those runs.

Baseline at `d8ffa1d` on the same host class, release, mean over 10 calls
after one warm-up (from the COP-287 plan's probe):

| Call | ms | events | KiB |
| -- | -- | -- | -- |
| cold first `with_config(Hf, 4)` | 9.5-10.4 (6 processes, median 9.7) | 761 | 7516 |
| warm `with_config(Hf, 4)` | 7.9-11.5 | 690 | 7265 |
| warm `with_config(Vhf, 9)` | 8.1 | 635 | 5111 |
| `set_speed_level` 4 and 5, Hf band | 8.3-10.1 | 690 | 7265 |
| `set_speed_level(current)`, Hf band | 9.9 | 690 | 7265 |
| `set_cp_profile` long and short | 8.3 | 696 | 6892 |
| `set_speed_level` 4 and 5, level-derived | 7.8 | 659 | 6178 |

In the `cargo test` profile, `tests/reconfigure_cost.rs` guards the same
numbers by allocation count, which does not depend on the host: 101 in-band
level changes make 0 events with a median of about 80 ns, and warm HF
construction makes 166 events (1029 KiB) against 802 events (8207 KiB) at
`d8ffa1d`.

**Raspberry Pi 4 estimate, not a measurement.** No Pi was available to this
change. The ticket's numbers give the factor: `eb4f0ae` took 121 ms on a
Pi 4 and 46.6 ms on the research host, and the research host took 11.3 ms
against this host's 8.3 ms for the same warm rebuild at `d8ffa1d`, so a Pi 4
is about 3.5x this host overall. The LDPC inversion scales worse: the
ticket's Pi 5 profile puts it at 32% of a 74-83 ms rebuild, about 6.2 ms per
build on a Pi 5 and about 9.6 ms on a Pi 4 (the 121/78 Pi 4/Pi 5 ratio),
against 1.0 ms here. On that basis `d8ffa1d`'s cold construction is roughly
35-58 ms on a Pi 4, at or over the ticket's 40 ms bar. The new cold
construction (about 5-6 ms here) projects to 23.6-27.1 ms on a Pi 4 using
`9.6 + (x86_ms - 1.0) * 3.5`, with one LDPC build at the Pi 4 rate and
the rest at 3.5x. The in-band level change measured about 80 ns on the
x86_64 runner. Both Pi 4 timing targets still need hardware measurements.

## COP-279 HF_NARROW: 500 Hz session baseline

The named `HF_NARROW` engine uses the frozen version 1 `hf_narrow` waveform,
with 350–800 Hz carriers and a 601-tap 300–850 Hz transmit filter. Its offered
levels are 1–4. The two-station VARA integration test sends 1,024 bytes at
+15 dB AWGN and checks that clean key-ups put at least 99% of their power in
325–825 Hz. Run `cargo test -p coppa-daemon --test narrow_vara_session` and
`cargo run --release -p coppa-bench --example narrow_segment` to repeat those checks.
The power fraction is taken over every sample of the frame, tail included
(one zero-padded FFT). The diagnostic reported 325–825 Hz power fractions
0.993634, 0.994304, 0.993833 and 0.993893 at levels 1–4, respectively, with a
32-byte payload on each level.

### Post-filter +15 dB frame errors

The following runs used the new 300–850 Hz transmit filter and the default
`--seed` value (`0xC0FFEE`). Each cell is frame errors per 1,000 trials and
its Wilson 95% FER interval. Reproduce a cell with
`cargo run --release -p coppa-bench -- --profile narrow --channel <awgn|good|moderate|poor> --level <1-4> --snr-min 15 --snr-max 15 --trials 1000`.

| Channel | Level 1 | Level 2 | Level 3 | Level 4 |
|---|---:|---:|---:|---:|
| AWGN | 0 (0.0–0.4%) | 0 (0.0–0.4%) | 0 (0.0–0.4%) | 0 (0.0–0.4%) |
| Watterson Good | 38 (2.8–5.2%) | 40 (3.0–5.4%) | 48 (3.6–6.3%) | 68 (5.4–8.5%) |
| Watterson Moderate | 45 (3.4–6.0%) | 69 (5.5–8.6%) | 167 (14.5–19.1%) | 535 (50.4–56.6%) |
| Watterson Poor | 166 (14.4–19.0%) | 381 (35.1–41.1%) | 531 (50.0–56.2%) | 706 (67.7–73.3%) |

AWGN levels 1–4 pass the 10% FER offer rule. Watterson Moderate levels 3–4
and Watterson Poor levels 1–4 miss 10%. Good is below 10% at all offered
levels in this batch measurement.

### Post-filter AWGN waterfall

`cargo run --release -p coppa-bench -- --profile narrow --channel awgn --level <1-4> --snr-min 0 --snr-max 30 --snr-step 3 --trials 200`
with the default seed. Each cell is frame errors per 200 trials.

| S/N in 3 kHz (dB) | Level 1 | Level 2 | Level 3 | Level 4 |
|---:|---:|---:|---:|---:|
| 0 | 200/200 | 200/200 | 200/200 | 200/200 |
| 3 | 121/200 | 121/200 | 116/200 | 115/200 |
| 6 | 4/200 | 4/200 | 2/200 | 2/200 |
| 9 | 7/200 | 7/200 | 12/200 | 12/200 |
| 12 | 0/200 | 0/200 | 0/200 | 0/200 |
| 15 | 0/200 | 0/200 | 0/200 | 0/200 |
| 18 | 0/200 | 0/200 | 0/200 | 0/200 |
| 21 | 0/200 | 0/200 | 0/200 | 0/200 |
| 24 | 0/200 | 0/200 | 0/200 | 0/200 |
| 27 | 0/200 | 0/200 | 0/200 | 0/200 |
| 30 | 0/200 | 0/200 | 0/200 | 0/200 |

The following **pre-filter baseline** was measured at commit `0667b61`, with
the earlier 250–2850 Hz HF transmit filter, using
`cargo run --release -p coppa-bench -- --profile narrow --channel <channel> --level <level> --snr-min 15 --snr-max 15 --trials 1000`.
Each cell is frame errors per 1,000 trials and its Wilson 95% FER interval.
These figures describe the old filter, so they are not a post-change fading
qualification.

| Channel, +15 dB in 3 kHz | Level 1 | Level 2 | Level 3 | Level 4 |
|---|---:|---:|---:|---:|
| AWGN | 0 (0–0.4%) | 0 (0–0.4%) | 1 (0–0.6%) | 3 (0.1–0.9%) |
| Watterson Good | 32 (2.3–4.5%) | 39 (2.9–5.3%) | 50 (3.8–6.5%) | 67 (5.3–8.4%) |
| Watterson Moderate | 46 (3.5–6.1%) | 91 (7.5–11.0%) | 207 (18.3–23.3%) | 599 (56.8–62.9%) |
| Watterson Poor | 187 (16.4–21.2%) | 401 (37.1–43.2%) | 551 (52.0–58.2%) | 709 (68.0–73.6%) |

On that baseline, Moderate levels 3–4 and all Poor levels miss 10% FER.
Levels 5–8 are withheld because the earlier Good and Moderate measurements
show substantial fading loss despite passing +15 dB AWGN. Streaming-receiver
losses on the new filter are below.

The pre-filter streaming-receiver probe at `0667b61` used 100 frames with
1-second gaps at +15 dB in 3 kHz. Losses were AWGN 0/0/0/0%, Watterson Good
6/5/9/15% and Watterson Moderate 16/15/24/70% at levels 1–4, respectively.
The repeat with the narrow transmit filter follows.

### Post-filter streaming-receiver loss

`cargo run --release -p coppa-bench --example narrow_segment` sends 100
frames of 32 random bytes per level through one continuous channel at +15 dB
in 3 kHz, with 1-second gaps, so fading carries across frames. Frames go
through the 300–850 Hz transmit filter, and a fresh `StreamingReceiver` takes
the capture in 100 ms chunks. Seeds are 279 plus the level. Each cell is
frames not delivered out of 100.

| Channel, +15 dB in 3 kHz | Level 1 | Level 2 | Level 3 | Level 4 |
|---|---:|---:|---:|---:|
| AWGN | 0 | 0 | 0 | 0 |
| Watterson Good | 5 | 5 | 3 | 5 |
| Watterson Moderate | 3 | 6 | 11 | 22 |

Moderate levels 3 and 4 lose more than 10% of frames on the streaming path,
as on the batch path. One 100-frame run per cell gives a wide interval, so
treat these as a spot check, not a qualification.

## COP-305: connected-session speed-level adaptation

COP-368 measured the session controller on the bench (below). Decision D8 failed, so `[session] adaptive_speed_level` ships `false`.

Paired daemons, AWGN only. Two `EventLoop`s run on the virtual clock through
the `floor_connect` harness (`PersistentChannel`, SNR relative to the clean
floor waveform's power, seed `0x3050_1000`). A writes 20,000 incompressible
bytes after both ends confirm. Elapsed time runs from confirmation to B's
host holding the last byte.

```text
cargo test -p coppa-daemon --lib cop305_session_climbs_on_a_clean_channel -- --nocapture
COP-305 AC1: 20000 B at 30 dB; adaptive 88.16 s (16 key-ups, levels [Some(2), Some(3), Some(4), Some(5), Some(6), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7), Some(7)]); fixed level 2 258.48 s (22 key-ups); connected at 7.86 s / 7.86 s
```

| Arm, 30 dB AWGN | Data key-ups | Elapsed | Goodput |
|---|---:|---:|---:|
| Adaptive from level 2 | 16 | 88.16 s | 227 B/s |
| Fixed level 2 (today's default) | 22 | 258.48 s | 77 B/s |

Re-run on COP-368's base commit `2ca31c3`. The 88.18 s recorded here before
(and quoted in the COP-368 ticket) came from an earlier state of the COP-305
branch.

One seed on a constant channel, so this shows the controller climbs as
designed (one level per ACK, settling at 7 where the receiver's
recommendation settles). The bench arm below measures fading channels.

### Bench session arm (COP-368)

`crates/coppa-bench/src/session_rate.rs` simulates one stop-and-wait
connected session on a simulated clock: a real `ArqTx` at station A and
`ArqRx` at station B, coppad's session timers (segment floor, five-try retry
budget, COP-68 fade hold with its 180 s no-evidence bound and re-grant, B's
30 s keepalives) and, for the adaptive arm, the shared
`coppa_ml::SessionRateControl`. Every frame is encoded by a real `CoppaCore`
(HF_STANDARD), passed through a `PersistentChannel` for its direction on
absolute session time (0.35 s lead-in, 0.25 s tail) and decoded by one
persistent `CoppaCore` per station, so every arm of a (channel, seed) pair
meets the same fading and noise at the same session time. B keys its ACKs and
keepalives at level 2, its engine level; "fixed level L" is A pinned at L
talking to a default B. SNR refers to the clean floor waveform's power, as in
the paired daemon test above.

Fidelity: on a fake link where every frame decodes and the receiver
recommends 8 for levels 1 to 4 and 7 above, the simulator gives fixed level 2
259.09 s (22 key-ups) and adaptive 88.48 s (16 key-ups, levels 2, 3, 4, 5, 6,
then 7), against the paired daemons' 258.48 s and 88.16 s (+0.24 % and
+0.36 %; `cop305_sim_matches_the_paired_daemon_on_a_clean_channel`).

```text
COPPA_CL_SESSION=1 cargo run -p coppa-bench --release --example closed_loop_arq
```

- Seeds: `0x3050_0000` to `0x3050_0009`, run once on the COP-368 tree.
- Channels: AWGN 30, 20 and 15 dB; AWGN 30 dB stepping to 15 dB at session
  time 60 s; Watterson Good, Moderate and Poor at 24 dB.
- Arms: adaptive from level 2, and fixed levels 1 to 8.
- Transfer: 20,000 incompressible bytes; cap 1,800 s of session time.
- Run: wall time 1629.7 s on 6 threads (the container's `available_parallelism`; the host reports 32
  CPUs).

Definitions:

- **Transfer.** Station A sends 20,000 incompressible bytes to station B in
  one stop-and-wait session on HF_STANDARD, data A to B and ACKs B to A,
  through a real `ArqTx` with coppad's session timers. A run ends when B holds
  the last byte, when COP-68 fade hold fails the link, or at 1,800 s of
  session time.
- **Elapsed.** Session seconds from A's first data key-up to the end of that
  run.
- **Pooled goodput (B/s).** Sum of bytes B received over the ten seeds,
  divided by the sum of their elapsed seconds.
- **Completed.** Runs, of ten, in which B held all 20,000 bytes.
- **Fade-hold entries.** Times a segment spent its five-retransmission
  budget, summed over the ten seeds.
- **Best fixed.** The fixed level with the highest pooled goodput on that
  channel, chosen with hindsight. "Adaptive / best" and "Adaptive / L2"
  divide pooled goodputs.
- **Decision D8 (pre-registered in the COP-305 plan).** PASS when pooled
  adaptive goodput is at least pooled fixed-level-2 goodput on each of
  Watterson Good, Moderate and Poor, and adaptive completes at least as many
  transfers as fixed level 2 on every one of the seven channels. Best fixed is
  recorded but does not gate. A Watterson channel where adaptive and fixed
  level 2 both deliver 0 bytes passes the goodput clause and is printed as
  `vacuous`.

Pooled goodput (B/s):

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 | Best fixed | Adaptive / best | Adaptive / L2 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| AWGN 30 dB | 226.0 | 35.9 | 77.2 | 127.0 | 192.2 | 216.2 | 187.1 | 282.2 | 296.1 | L8 | 0.764 | 2.928 |
| AWGN 20 dB | 174.6 | 35.9 | 77.2 | 127.0 | 192.2 | 216.2 | 187.1 | 3.9 | 3.5 | L5 | 0.808 | 2.262 |
| AWGN 15 dB | 25.1 | 35.9 | 77.2 | 127.0 | 192.2 | 4.4 | 2.5 | 3.9 | 3.5 | L4 | 0.131 | 0.326 |
| AWGN 30 to 15 dB at 60 s | 43.3 | 35.9 | 77.2 | 127.0 | 189.0 | 14.0 | 8.6 | 20.0 | 20.3 | L4 | 0.229 | 0.561 |
| Watterson Good 24 dB | 6.6 | 8.1 | 6.4 | 10.4 | 4.3 | 5.5 | 8.6 | 3.3 | 2.3 | L3 | 0.633 | 1.033 |
| Watterson Moderate 24 dB | 0.3 | 0.8 | 0.5 | 0.3 | 0.0 | 0.1 | 0.3 | 0.0 | 0.0 | L1 | 0.402 | 0.667 |
| Watterson Poor 24 dB | 0.7 | 0.8 | 0.8 | 0.3 | 0.0 | 0.0 | 0.4 | 0.0 | 0.0 | L2 | 0.812 | 0.812 |

Completed transfers:

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| AWGN 30 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 |
| AWGN 20 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0/10 | 0/10 |
| AWGN 15 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0/10 | 0/10 | 0/10 | 0/10 |
| AWGN 30 to 15 dB at 60 s | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 9/10 | 0/10 | 10/10 | 10/10 |
| Watterson Good 24 dB | 0/10 | 0/10 | 0/10 | 5/10 | 0/10 | 0/10 | 3/10 | 0/10 | 0/10 |
| Watterson Moderate 24 dB | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 |
| Watterson Poor 24 dB | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 |

Fade-hold entries:

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| AWGN 30 dB | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| AWGN 20 dB | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 50 | 50 |
| AWGN 15 dB | 0 | 0 | 0 | 0 | 0 | 45 | 50 | 50 | 50 |
| AWGN 30 to 15 dB at 60 s | 0 | 0 | 0 | 0 | 0 | 38 | 50 | 30 | 30 |
| Watterson Good 24 dB | 24 | 8 | 22 | 20 | 26 | 29 | 13 | 29 | 37 |
| Watterson Moderate 24 dB | 13 | 21 | 14 | 14 | 10 | 10 | 13 | 10 | 10 |
| Watterson Poor 24 dB | 14 | 21 | 15 | 12 | 10 | 10 | 15 | 10 | 10 |

D8 goodput  Watterson Good 24 dB: adaptive 6.6 B/s, fixed L2 6.4 B/s -> ok
D8 goodput  Watterson Moderate 24 dB: adaptive 0.3 B/s, fixed L2 0.5 B/s -> FAIL
D8 goodput  Watterson Poor 24 dB: adaptive 0.7 B/s, fixed L2 0.8 B/s -> FAIL
D8 complete AWGN 30 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 20 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 15 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 30 to 15 dB at 60 s: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete Watterson Good 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 complete Watterson Moderate 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 complete Watterson Poor 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 verdict: FAIL -> [session] adaptive_speed_level default false

Full output:

```text
COP-368 connected-session arm (closed_loop_arq, COPPA_CL_SESSION=1)
command: COPPA_CL_SESSION=1 cargo run -p coppa-bench --release --example closed_loop_arq
seeds: 0x30500000, 0x30500001, 0x30500002, 0x30500003, 0x30500004, 0x30500005, 0x30500006, 0x30500007, 0x30500008, 0x30500009
channels: AWGN 30 dB; AWGN 20 dB; AWGN 15 dB; AWGN 30 to 15 dB at 60 s; Watterson Good 24 dB; Watterson Moderate 24 dB; Watterson Poor 24 dB
arms: Adaptive, L1, L2, L3, L4, L5, L6, L7, L8
transfer: 20000 bytes, HF_STANDARD, stop-and-wait; cap 1800 s; switch gap 0.55 s; threads 6
decisional: ten acceptance seeds at 20,000 bytes

== AWGN 30 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive     200000     884.77     226.0     10/10      0     0     160       0      0      0     0
L1           200000    5576.19      35.9     10/10      0     0     470       0      0      0     0
L2           200000    2590.88      77.2     10/10      0     0     220       0      0      0     0
L3           200000    1574.48     127.0     10/10      0     0     220       0      0      0     0
L4           200000    1040.72     192.2     10/10      0     0     150       0      0      0     0
L5           200000     925.17     216.2     10/10      0     0     170       0      0      0     0
L6           200000    1069.16     187.1     10/10      0     0     220       0      0      0     0
L7           200000     708.66     282.2     10/10      0     0     150       0      0      0     0
L8           200000     675.54     296.1     10/10      0     0     170       0      0      0     0

== AWGN 20 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive     200000    1145.15     174.6     10/10      0     0     210       0      0      0     0
L1           200000    5576.19      35.9     10/10      0     0     470       0      0      0     0
L2           200000    2590.88      77.2     10/10      0     0     220       0      0      0     0
L3           200000    1574.48     127.0     10/10      0     0     220       0      0      0     0
L4           200000    1040.72     192.2     10/10      0     0     150       0      0      0     0
L5           200000     925.17     216.2     10/10      0     0     170       0      0      0     0
L6           200000    1069.16     187.1     10/10      0     0     220       0      0      0     0
L7            70150   18000.00       3.9      0/10      0    50     370     310    530      0     0
L8            62150   18000.00       3.5      0/10      0    50     380     320    540      0     0

== AWGN 15 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive     200000    7953.72      25.1     10/10      0     0     294     124    112      0     0
L1           200000    5576.19      35.9     10/10      0     0     470       0      0      0     0
L2           200000    2590.88      77.2     10/10      0     0     220       0      0      0     0
L3           200000    1574.48     127.0     10/10      0     0     220       0      0      0     0
L4           200000    1040.72     192.2     10/10      0     0     150       0      0      0     0
L5            78309   18000.00       4.4      0/10      0    45     384     311    524      0     0
L6            45750   18000.00       2.5      0/10      0    50     370     310    530      0     0
L7            70150   18000.00       3.9      0/10      0    50     370     310    530      0     0
L8            62150   18000.00       3.5      0/10      0    50     380     320    540      0     0

== AWGN 30 to 15 dB at 60 s ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive     200000    4621.91      43.3     10/10      0     0     230      70     79      0     0
L1           200000    5576.19      35.9     10/10      0     0     470       0      0      0     0
L2           200000    2590.88      77.2     10/10      0     0     220       0      0      0     0
L3           200000    1574.48     127.0     10/10      0     0     220       0      0      0     0
L4           200000    1058.00     189.0     10/10      0     0     152       2      0      0     0
L5           199888   14322.73      14.0      9/10      0    38     420     250    393      0     0
L6           155550   18000.00       8.6      0/10      0    50     480     300    510      0     0
L7           200000   10009.42      20.0     10/10      0    30     330     180    280      0     0
L8           200000    9852.88      20.3     10/10      0    30     350     180    280      0     0

== Watterson Good 24 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive     118119   18000.00       6.6      0/10      0    24     435     300    462      3     0
L1           146034   18000.00       8.1      0/10      0     8     677     327    333     16     0
L2           114375   18000.00       6.4      0/10      0    22     431     298    461      2     0
L3           171370   16534.56      10.4      5/10      0    20     518     325    397      9     0
L4            77165   18000.00       4.3      0/10      0    26     379     314    519      2     0
L5            99440   18000.00       5.5      0/10      0    29     418     329    516      2     0
L6           146010   16937.18       8.6      3/10      0    13     508     342    441      6     0
L7            58926   18000.00       3.3      0/10      0    29     377     325    542      0     0
L8            42262   18000.00       2.3      0/10      0    37     364     320    549      0     0

== Watterson Moderate 24 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive       5490   18000.00       0.3      0/10      0    13     324     310    554      2     0
L1            13664   18000.00       0.8      0/10      0    21     345     305    527      7     0
L2             8235   18000.00       0.5      0/10      0    14     326     309    551      2     0
L3             5490   18000.00       0.3      0/10      0    14     331     316    557      1     0
L4                0   18000.00       0.0      0/10      0    10     330     320    570      0     0
L5             2486   18000.00       0.1      0/10      0    10     332     320    560      0     0
L6             4575   18000.00       0.3      0/10      0    13     334     320    558      1     0
L7                0   18000.00       0.0      0/10      0    10     330     320    570      0     0
L8                0   18000.00       0.0      0/10      0    10     330     320    560      0     0

== Watterson Poor 24 dB ==
arm           bytes  elapsed_s       B/s completed failed  fade  keyups    retx kalive acklost  late
Adaptive      11895   18000.00       0.7      0/10      0    14     329     309    548      4     0
L1            14091   18000.00       0.8      0/10      0    21     345     306    529     10     0
L2            14640   18000.00       0.8      0/10      0    15     332     309    546      4     0
L3             5490   18000.00       0.3      0/10      0    12     330     318    555      4     0
L4                0   18000.00       0.0      0/10      0    10     330     320    570      0     0
L5                0   18000.00       0.0      0/10      0    10     330     320    560      0     0
L6             6405   18000.00       0.4      0/10      0    15     336     320    557      2     0
L7                0   18000.00       0.0      0/10      0    10     330     320    570      0     0
L8                0   18000.00       0.0      0/10      0    10     330     320    560      0     0

Pooled goodput (B/s):

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 | Best fixed | Adaptive / best | Adaptive / L2 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| AWGN 30 dB | 226.0 | 35.9 | 77.2 | 127.0 | 192.2 | 216.2 | 187.1 | 282.2 | 296.1 | L8 | 0.764 | 2.928 |
| AWGN 20 dB | 174.6 | 35.9 | 77.2 | 127.0 | 192.2 | 216.2 | 187.1 | 3.9 | 3.5 | L5 | 0.808 | 2.262 |
| AWGN 15 dB | 25.1 | 35.9 | 77.2 | 127.0 | 192.2 | 4.4 | 2.5 | 3.9 | 3.5 | L4 | 0.131 | 0.326 |
| AWGN 30 to 15 dB at 60 s | 43.3 | 35.9 | 77.2 | 127.0 | 189.0 | 14.0 | 8.6 | 20.0 | 20.3 | L4 | 0.229 | 0.561 |
| Watterson Good 24 dB | 6.6 | 8.1 | 6.4 | 10.4 | 4.3 | 5.5 | 8.6 | 3.3 | 2.3 | L3 | 0.633 | 1.033 |
| Watterson Moderate 24 dB | 0.3 | 0.8 | 0.5 | 0.3 | 0.0 | 0.1 | 0.3 | 0.0 | 0.0 | L1 | 0.402 | 0.667 |
| Watterson Poor 24 dB | 0.7 | 0.8 | 0.8 | 0.3 | 0.0 | 0.0 | 0.4 | 0.0 | 0.0 | L2 | 0.812 | 0.812 |

Completed transfers:

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| AWGN 30 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 |
| AWGN 20 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0/10 | 0/10 |
| AWGN 15 dB | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0/10 | 0/10 | 0/10 | 0/10 |
| AWGN 30 to 15 dB at 60 s | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 9/10 | 0/10 | 10/10 | 10/10 |
| Watterson Good 24 dB | 0/10 | 0/10 | 0/10 | 5/10 | 0/10 | 0/10 | 3/10 | 0/10 | 0/10 |
| Watterson Moderate 24 dB | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 |
| Watterson Poor 24 dB | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 | 0/10 |

Fade-hold entries:

| Channel | Adaptive | L1 | L2 | L3 | L4 | L5 | L6 | L7 | L8 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| AWGN 30 dB | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| AWGN 20 dB | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 50 | 50 |
| AWGN 15 dB | 0 | 0 | 0 | 0 | 0 | 45 | 50 | 50 | 50 |
| AWGN 30 to 15 dB at 60 s | 0 | 0 | 0 | 0 | 0 | 38 | 50 | 30 | 30 |
| Watterson Good 24 dB | 24 | 8 | 22 | 20 | 26 | 29 | 13 | 29 | 37 |
| Watterson Moderate 24 dB | 13 | 21 | 14 | 14 | 10 | 10 | 13 | 10 | 10 |
| Watterson Poor 24 dB | 14 | 21 | 15 | 12 | 10 | 10 | 15 | 10 | 10 |

D8 goodput  Watterson Good 24 dB: adaptive 6.6 B/s, fixed L2 6.4 B/s -> ok
D8 goodput  Watterson Moderate 24 dB: adaptive 0.3 B/s, fixed L2 0.5 B/s -> FAIL
D8 goodput  Watterson Poor 24 dB: adaptive 0.7 B/s, fixed L2 0.8 B/s -> FAIL
D8 complete AWGN 30 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 20 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 15 dB: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete AWGN 30 to 15 dB at 60 s: adaptive 10/10, fixed L2 10/10 -> ok
D8 complete Watterson Good 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 complete Watterson Moderate 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 complete Watterson Poor 24 dB: adaptive 0/10, fixed L2 0/10 -> ok
D8 verdict: FAIL -> [session] adaptive_speed_level default false
wall time 1629.7 s on 6 threads
```

### Decision D8

FAIL: on Watterson Moderate 24 dB, adaptive moved 0.3 B/s against fixed level 2's 0.5 B/s; on Watterson Poor 24 dB, adaptive moved 0.7 B/s against fixed level 2's 0.8 B/s. `[session] adaptive_speed_level` therefore stays `false`.

Adaptive against the best fixed level, per channel:

- AWGN 30 dB: adaptive 226.0 B/s, best fixed L8 296.1 B/s (adaptive / best 0.764), fixed L2 77.2 B/s.
- AWGN 20 dB: adaptive 174.6 B/s, best fixed L5 216.2 B/s (adaptive / best 0.808), fixed L2 77.2 B/s.
- AWGN 15 dB: adaptive 25.1 B/s, best fixed L4 192.2 B/s (adaptive / best 0.131), fixed L2 77.2 B/s.
- AWGN 30 to 15 dB at 60 s: adaptive 43.3 B/s, best fixed L4 189.0 B/s (adaptive / best 0.229), fixed L2 77.2 B/s.
- Watterson Good 24 dB: adaptive 6.6 B/s, best fixed L3 10.4 B/s (adaptive / best 0.633), fixed L2 6.4 B/s.
- Watterson Moderate 24 dB: adaptive 0.3 B/s, best fixed L1 0.8 B/s (adaptive / best 0.402), fixed L2 0.5 B/s.
- Watterson Poor 24 dB: adaptive 0.7 B/s, best fixed L2 0.8 B/s (adaptive / best 0.812), fixed L2 0.8 B/s.

The bench's modelling limits are in `docs/LIMITATIONS.md`, "COP-305
connected-session speed level".

