> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-284: HF band-pass CPU cost

### Scope

`Fir::filter_block` (`crates/coppa-dsp/src/fir.rs`) ran the 601-tap HF
band-pass as a branchy scalar dot product. On a Raspberry Pi 4 the ticket
measured it at 92.6 percent of an HF encode and 59 percent of a clean HF
decode. COP-284 replaces its inside with two paths behind the same signature:

- **FFT overlap-save** (textbook block convolution with the DFT, two real
  blocks per complex transform) for a filter of 64 or more taps given a block
  of at least `(nfft - taps + 1) / 2` samples (1,748 for 601 taps, `nfft` =
  4,096), all finite, with a peak in `[1e-25, 1e25]`. The taps must be finite
  too, with their absolute sum, and that sum times the peak, in the same range
  (added after the PR #343 review, so the FFT cannot overflow on huge taps).
- **An exact register-tiled direct form** (32 outputs per tile, taps in
  ascending order) for every other block. It is bit-identical to the old loop.

`StreamingFir::process` and `DecimatingFir::process` get the same exact tiling
(16 outputs per tile; `DecimatingFir` over a polyphase copy of its buffer) and
stay bit-identical, because the sync detector and the locked COP-191 floor
sweeps (through `VirtualCable`) run on them.

No Raspberry Pi was reachable. Every Pi figure below is either the ticket's or
a projection, and is labeled so.

### Commands and environment

- Host: AMD Ryzen 9 5950X (x86-64), shared with other jobs. Load average 19-25
  during these runs, so read absolute times as about +/-15 percent and trust
  the ratios.
- Toolchain: rustc 1.98.0. Release profile (fat LTO, one codegen unit) for the
  gate test, `streaming_perf` and criterion; the test profile for the
  waterfall cells.
- Before: `origin/main` at `ed44fd6` with only the new test file and bench
  cases copied in. After: the COP-284 branch. Both trees built in their own
  target directory and were measured one after the other.
- Commands:
  - `cargo test --release -p coppa-engine --test hf_frame_cpu -- --nocapture --test-threads=1`
  - `cargo run --release -p coppa-protocol --example streaming_perf`
  - `cargo test -p coppa-bench --lib waterfall_bracket -- --nocapture`, with a
    temporary `eprintln!` of each cell in `bracket` (not committed;
    `crates/coppa-bench/src/runner.rs` is unchanged on the branch)
  - `cargo bench --bench throughput -- 'engine_(encode|decode)/[1-4]$|fir_|streaming_fir|decimating_fir'`
  - `cargo test -p coppa-dsp --lib fir::tests -- --nocapture` (the accuracy
    ratio)

### Gate test (`hf_frame_cpu`)

One level-4 maximum-size single-codeword frame: 178 bytes, first byte `0x19`,
37,800 samples (0.7875 s). Each time is the minimum of 25 calls after 3
warm-ups. The band-pass share is the band-pass time divided by the
`decode_bytes` time.

| | encode | decode | band-pass alone | band-pass share |
|---|---|---|---|---|
| before | 17.040 ms | 35.731 ms | 16.602 ms | 46.46% |
| after | 0.862 ms | 13.167 ms | 0.126 ms | 0.96% |
| x86-64 bar | 2.100 ms | | | 4.5% |

Before fails both bars; after passes both. A second after-run, on the branch
checkout, printed 0.842 ms encode and a 0.93 percent share.

### Criterion medians

| case | before | after | ratio |
|---|---|---|---|
| `engine_encode/1` | 29.391 ms | 1.311 ms | 22.4x |
| `engine_encode/2` | 27.825 ms | 0.906 ms | 30.7x |
| `engine_encode/3` | 16.274 ms | 0.619 ms | 26.3x |
| `engine_encode/4` | 16.345 ms | 0.612 ms | 26.7x |
| `engine_decode/1` | 52.364 ms | 13.442 ms | 3.9x |
| `engine_decode/2` | 51.462 ms | 13.431 ms | 3.8x |
| `engine_decode/3` | 35.387 ms | 13.539 ms | 2.6x |
| `engine_decode/4` | 36.529 ms | 13.184 ms | 2.8x |
| `fir_bandpass_601_37800` | 16.568 ms | 0.134 ms | 124x |
| `streaming_fir_hilbert129_37800` | 5.363 ms | 0.405 ms | 13.3x |
| `decimating_fir_121x4_37800` | 2.943 ms | 0.260 ms | 11.3x |

Decode gains more than the band-pass alone explains, because batch
`demodulate_frame` runs `SyncDetector`, which runs the Hilbert `StreamingFir`
and the decimating pre-filter. VHF levels 5-9 never build a band-pass
(`CoppaModem` builds it for HF only) and were not re-measured; their engine
benches showed 13-33 percent run-to-run noise on this shared host in the
research phase.

### `streaming_perf`

| line | before | after |
|---|---|---|
| `[1]` 10 s HF noise, 512-sample chunks | 60.474 ms, 0.006047x real time | 9.483 ms, 0.000948x real time |
| `[1b]` 10 s VHF noise | 84.081 ms, 0.008408x | 14.130 ms, 0.001413x |
| `[2]` one streamed frame decode | 81.177 ms | 26.417 ms |
| `[2e]` RX band-pass alone over one frame | 29.091 ms | 0.215 ms |

`[1]` now sits under the phase-1 0.005x sync CPU target
(`docs/benchmarks/2026-07-phase1-radio-reality.md`), which COP-126's
pre-filtered detector measured at 0.00557x. This is an x86-64 figure only.

### Waterfall cells (`waterfall_bracket`)

Frame errors out of 20 at each level's below and above SNR, and goodput at the
above point. Before and after are identical in every cell, and no anchor was
re-recorded.

| level | below (before / after) | above (before / after) | goodput bps (before / after) |
|---|---|---|---|
| 1 | 20 / 20 | 0 / 0 | 328.2 / 328.2 |
| 2 | 20 / 20 | 1 / 1 | 651.4 / 651.4 |
| 3 | 20 / 20 | 0 / 0 | 1188.6 / 1188.6 |
| 4 | 20 / 20 | 0 / 0 | 1808.3 / 1808.3 |
| 5 | 20 / 20 | 0 / 0 | 2188.7 / 2188.7 |
| 6 | 20 / 20 | 0 / 0 | 1876.7 / 1876.7 |
| 7 | 20 / 20 | 0 / 0 | 2855.1 / 2855.1 |
| 8 | 20 / 20 | 0 / 0 | 3210.2 / 3210.2 |
| 9 | 20 / 20 | 0 / 0 | 4022.9 / 4022.9 |

The waterfall tests took 11.9 s before and 8.6 s after (wall clock, including
the incremental build).

### Accuracy

`filter_block_stays_within_1e5_of_the_old_kernel` compares the new
`filter_block` with a frozen copy of the old kernel over the AC3 corpus (white
noise, in-band and out-of-band tones, DC, Nyquist, an impulse, 1e-20 and 1e20
scales, a burst then silence, noise blocks of 1 to 65,520 samples, NaN and
infinity blocks, 1e30 and 1e-30 peaks, all-zero and empty blocks, a 63-tap
filter and a filter with no taps). Worst difference: 1.788e-6 of the input
peak and 2.091e-6 of the old output's peak, against the 1e-5 contract.

`Fir::filter_block` is therefore not bit-identical for long finite blocks.
Short blocks (under 1,748 samples for 601 taps), filters under 64 taps, and
blocks holding a NaN, an infinity or a peak outside `[1e-25, 1e25]` are
bit-identical (`filter_block_exact_path_is_bit_identical_to_the_old_kernel`),
and so are filters with non-finite taps or a tap absolute sum (alone or times
the peak) outside that range
(`filter_block_with_out_of_range_taps_takes_the_exact_path`).
`StreamingFir` and `DecimatingFir` are bit-identical over the 129-tap Hilbert,
the 121-tap and the 601-tap band-pass, decimation factors 1, 2, 3, 4 and 7,
and chunkings of 1 to 960 samples and the whole signal
(`streaming_fir_is_bit_identical_to_the_old_kernel`,
`decimating_fir_is_bit_identical_to_the_old_kernel`).

### Translating the bars to x86-64

The ticket's bars are for a Raspberry Pi 4. The gate test asserts them as
written on aarch64, and these translated bars on x86-64. The ratios come from
the planning phase (`ed44fd6`, the same host class) and are re-checked here.

- **Encode, 2.1 ms.** After the change an encode is mostly non-filter work
  (LDPC, mapping, IFFT). The ticket's Pi 4 non-filter encode is 61.5 - 57.5 =
  4.0 ms. Planning measured 0.59-0.69 ms of non-filter encode on this host
  class (5.8-6.8x); this run measured 0.862 - 0.126 = 0.74 ms (5.4x). The
  comment's VHF level-5 encode, which has no filter, is 2.0 ms on a Pi 4
  against 0.35-0.37 ms here (5.4-5.7x). The bar rounds the largest ratio up to
  7.0x: 15 ms / 7.0 = 2.1 ms.
- **Share, 4.5 percent.** With the old kernel, the filter-to-rest odds were
  1.44 on the Pi 4 (59 percent) and 0.77 to 0.87 here (43.4 percent in
  planning, 46.5 percent in this run), so the Pi paid 1.7-1.9x more for the
  filter relative to the rest of decode. The bar allows the new kernel up to
  3.5x on that multiplier, since an FFT's cost may scale differently on the
  Pi. 15 percent is odds of 0.176, so the x86-64 odds that keep the Pi under
  15 percent are 0.176 / 3.5 = 0.050, which is 4.8 percent. The bar is set at
  4.5 percent.

### Pi 4 projections (not measurements)

- Encode: 0.862 ms x 5.4-7.0 = 4.7-6.0 ms per level-4 frame, against the
  ticket's 15 ms bar and 61.5 ms before.
- Band-pass share of decode: odds 0.0097 x 1.7-3.5 = 0.016-0.034, which is
  1.6-3.3 percent, against the ticket's 15 percent and 59 percent before.

### Clean room

Overlap-save block convolution and carrying two real signals in one complex
FFT are from public DSP texts (Oppenheim and Schafer's block convolution with
the DFT; Smith, "The Scientist and Engineer's Guide to Digital Signal
Processing", chapter 18). Register tiling of a direct-form FIR is loop
restructuring from first principles. No modem source was read or ported.
