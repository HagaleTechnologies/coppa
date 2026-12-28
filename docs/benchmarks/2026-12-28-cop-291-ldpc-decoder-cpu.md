> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-291: LDPC decoder CPU on frames that run many iterations

### Scope

The ticket's figures, measured by the ticket's author on a Raspberry Pi 4
with `perf` at `eb4f0ae`: `NrBg2Decoder::decode` was 1.2% of a clean
level 4 decode and 12.8% of one at a failing SNR, about 12 ms per failed
attempt out of a 98 ms decode, because the decoder runs to its 30-iteration
cap and the turbo retry runs it again. The ticket's bar is that the decoder
takes at most half that time on a level 4 frame 1 dB below its waterfall,
with every decoded block, convergence flag and iteration count unchanged.

The ticket's comment (Tony Hagale, 2026-12-23) adds fading-channel figures
and suggests level 6 at 10 dB on Watterson moderate as a point that does
not depend on sitting at a waterfall. Its table, quoted as the comment
gives it (Raspberry Pi 5, `perf record -F 999`, 32 Watterson seeds plus
AWGN in 3 kHz, "LDPC" is every sample in `fec/ldpc/decoder.rs`):

| level, SNR in 3 kHz | channel | frames decoded | time per frame | LDPC share | LDPC time per frame |
| -- | -- | -- | -- | -- | -- |
| 4, 15 dB | AWGN | 32/32 | 64.2 ms | under 0.8% | under 0.5 ms |
| 4, 15 dB | Watterson moderate | 20/32 | 69.8 ms | 9.6% | 6.7 ms |
| 4, 15 dB | Watterson poor | 15/32 | 72.0 ms | 11.4% | 8.2 ms |
| 4, 5 dB | Watterson moderate | 7/32 | 61.3 ms | 7.7% | 4.7 ms |
| 6, 10 dB | AWGN | 32/32 | 45.1 ms | 2.5% | 1.1 ms |
| 6, 10 dB | Watterson moderate | 8/32 | 55.6 ms | 18.5% | 10.3 ms |
| 6, 25 dB | Watterson poor | 17/32 | 56.0 ms | 14.0% | 7.8 ms |
| 2, 5 dB | Watterson poor | 12/32 | 98.4 ms | 3.1% | 3.0 ms |

The comment's level 6, 10 dB, Watterson moderate point is the existing
`hf-decode-l6-watterson` efficiency workload (one expected turbo retry);
its CPU ceiling is re-recorded below so the gain stays held. It is a
guard, not the bar.

COP-291 rewrote the inside of `decode` into lane-domain loops: gather each
edge's extrinsic once per row, track the two minima and the sign product
for 8 lanes at a time in local arrays, then write messages and posteriors
in constant-length loops. The arithmetic and its order are unchanged. The
contract is the block comment above the row loop in
`crates/coppa-protocol/src/fec/ldpc/decoder.rs`.

### Commands and environment

- Host: shared cloud Linux x86-64 container, AMD Ryzen 9 5950X, 32
  threads. Load average 39-52 during these runs, with several Cargo
  builds running beside them. Quote ratios, not absolute times.
- Tree: branch `COP-291` at `2a24419` (Phase 2) on top of `origin/main`
  `8ecd0f8`; "before" is the frozen copy of the pre-COP-291 decoder in the
  test module (`decode_pre_cop291`, verbatim from `64950ca`).
- Toolchain 1.98.0; release profile (fat LTO, one codegen unit) unless a
  command says otherwise.

### Decoder cost

`cargo test --release -p coppa-protocol --lib nr_bg2_failing_level4_decode_takes_at_most_half_the_pre_cop291_time -- --nocapture`
times both decoders interleaved, 7 rounds, on 16 level 4 maximum-payload
frames at 3.0 dB in `level_frame_full_llrs`'s convention (the level's
50%-convergence point there is 4.0 dB), and keeps each decoder's minimum
per-frame time. Every frame fails at exactly 30 iterations under both.

| tree | printed line |
|---|---|
| Phase 1 (`65e901d`, decoder unchanged; red) | `failing level 4 decode: new 4040.0 us, pre-COP-291 4308.5 us, ratio 0.938` |
| Phase 2 (`2a24419`), run 1 | `failing level 4 decode: new 1057.7 us, pre-COP-291 4171.3 us, ratio 0.254` |
| Phase 2, run 2 | `failing level 4 decode: new 1127.7 us, pre-COP-291 4218.3 us, ratio 0.267` |
| Phase 2, run 3 | `failing level 4 decode: new 1063.3 us, pre-COP-291 4104.8 us, ratio 0.259` |

The Phase 1 run is the red check: with the decoder unchanged, `decode` and
`decode_pre_cop291` are the same code, so the ratio sits near 1.0 and the
test fails.

`ldpc_decode_timing` Part A (forced non-converging input, minimum µs per
call; `cargo build --release -p coppa-bench --example ldpc_decode_timing`)
read 1,534.79 µs at cap 30 after the change, one run at load 47, with a fit
of 50.32 µs per iteration plus 27.75 µs per call. The plan's same-day runs
of the unchanged decoder on this host read 6,990, 7,341 and 6,736 µs (228-246
µs per iteration). Those runs were not interleaved with this one, so read
Part A as context; the AC1 test above is the interleaved comparison.

### Whole-frame cost

Rows from `efficiency_record_baselines` (`crates/coppa-bench`), release,
three runs. `cpu_ratio` is thread CPU per audio second divided by the CPU
time of the fixed calibration loop, so it is comparable across loaded
runs. "Before" is the COP-283 recording at `0329926` in
`crates/coppa-bench/efficiency-ceilings.toml` (median of three), the same
decoder as `64950ca`. A failing frame's decode includes the turbo retry's
second decode.

| workload | before cpu_ratio | after cpu_ratio (3 runs) | after median | allocs (release) before / after |
|---|---:|---|---:|---|
| `hf-decode-l4` (clean) | 1.2378 | 1.3950, 1.2484, 1.1924 | 1.2484 | 197 / 197 |
| `hf-decode-l4-watterson` | 1.3068 | 1.2667, 1.3678, 1.2286 | 1.2667 | 199 / 199 |
| `hf-decode-l6-watterson` | 5.9955 | 3.5769, 3.4082, 3.0786 | 3.4082 | 412 / 412 |
| `hf-decode-l6-awgn` | 1.7077 | 1.6643, 1.5858, 1.5810 | 1.5858 | 181 / 181 |
| `vhf-decode-l9-8cw` | 1.8142 | 1.6542, 1.8429, 1.6411 | 1.6542 | 324 / 324 |

The default test profile's counts are unchanged too: 253, 255, 468, 237
and 374 events for the same five rows. The after runs sat at load 46-52,
the COP-283 recording ran on a quieter host, and the calibration loop only
partly cancels that, so a clean row moving by 0.1 either way is noise.

The plan's same-day measurement on this host, before and after a
prototype of this change, read `hf-decode-l6-watterson` 11.343 and
11.096 ms of CPU against 4.897 and 4.842 ms, and a clean `hf-decode-l4`
2.621 and 2.667 ms against 2.567 and 2.582 ms: a clean frame spends
little time in the decoder, so it barely moves.

`[workload.hf-decode-l6-watterson]` in `efficiency-ceilings.toml` is
re-recorded with the after median (limit 6.8164, twice the median); every
other row keeps its `0329926` recording. The allocation counts for that row
are unchanged under all three profiles: 468 (default test profile), 468
(`--profile ci`) and 412 (release).

The ceiling tests:

- `cargo test -p coppa-bench --lib -- efficiency_ceilings_cover_registry efficiency_allocations_within_ceilings`:
  2 passed.
- `cargo test --release -p coppa-bench --lib efficiency_cpu_within_ceilings`:
  the first run, at load 43-57 with four Cargo builds beside it, failed on
  `floor-idle` (ratio 1.239 against its 1.102 limit), an idle-receiver row
  that runs no LDPC decode and that this change does not touch. The next two
  runs, at load 42-60, passed.

### Bit-exactness

- `nr_bg2_realistic_frames_match_reference` decodes 54 frames, each of
  levels 1-9 with its own constellation mapper at six SNRs around its
  waterfall, and compares `decode` with both `decode_reference` and
  `decode_pre_cop291`: posterior bits, iteration count and converged flag.
  It asserts its own coverage: at least 15 frames fail, and the converged
  frames cover at least 8 distinct counts in 4..=29, one of them 20 or
  more. It passes before and after the change. Its per-frame results
  (`cargo test -p coppa-protocol --lib nr_bg2_realistic_frames_match_reference -- --nocapture`),
  27 frames not converged and 13 distinct converged counts:

  | level | SNR (dB):result per offset (F = not converged, number = converged iteration) |
  |---|---|
  | 1 | -7.5:F -7:F -6.5:F -6:F -5.5:10 -4.5:10 |
  | 2 | -2.5:F -2:23 -1.5:10 -1:9 -0.5:5 0.5:4 |
  | 3 | 0:F 0.5:F 1:12 1.5:9 2:6 3:4 |
  | 4 | 2.25:F 2.75:F 3.25:F 3.75:F 4.25:24 5.25:4 |
  | 5 | 5.5:F 6:F 6.5:9 7:7 7.5:6 8.5:4 |
  | 6 | 6.25:F 6.75:F 7.25:F 7.75:11 8.25:13 9.25:4 |
  | 7 | 9.25:F 9.75:F 10.25:F 10.75:16 11.25:6 12.25:9 |
  | 8 | 12.25:F 12.75:F 13.25:F 13.75:F 14.25:9 15.25:4 |
  | 9 | 15.25:F 15.75:F 16.25:F 16.75:F 17.25:28 18.25:5 |

- `nr_bg2_non_finite_inputs_match_pre_cop291` injects NaN, both
  infinities, `±f32::MAX`, `±` subnormal and `±0.0` into 12 level 4 frames;
  all three decoders agree on all 12.
- `nr_bg2_bitexact_matches_reference_fast` (8 vectors) and the release-only
  `nr_bg2_decode_is_bit_identical_to_reference_exhaustive` (512 vectors)
  pass with their vectors and assertions unchanged:
  `cargo test -p coppa-protocol --release --lib -- --ignored nr_bg2_decode_is_bit_identical_to_reference_exhaustive`
  passed in 5.69 s.
- `cargo test -p coppa-bench --lib waterfall_bracket`: 9 passed (levels 1-9) in 3.98 s.
  `crates/coppa-bench/src/runner.rs` is unmodified, so no anchor, cell or
  goodput floor was re-recorded.

Mutations of the new `decode`, each run once with
`cargo test -p coppa-protocol --lib nr_bg2` and then reverted:

| mutant | result | tests that fail |
|---|---|---|
| `.abs()` to `if e >= 0.0 { e } else { -e }` in step 2 | caught | fast |
| drop the scatter clamp (`(*t + d).clamp(..)` to `*t + d`) | caught | fast, realistic, non-finite |
| drop the `new_msg` clamp | caught | fast, non-finite |
| scale times 1.0625 | caught | fast, realistic, non-finite |
| `e.abs() == min2[i]` in place of `== min1[i]` in step 3 | caught | fast, realistic, non-finite |
| strict `<` to `<=` in step 2's minimum tracker | survives (equivalent) | none |

"fast" is `nr_bg2_bitexact_matches_reference_fast`, "realistic" is
`nr_bg2_realistic_frames_match_reference` and "non-finite" is
`nr_bg2_non_finite_inputs_match_pre_cop291`. The file was restored with
`git checkout` after each mutant.

Strict `<` to `<=` in the minimum tracker is an equivalent mutant: on a
tie both minima take the tied value, so `min_other` is the same either
way. The exhaustive test's doc comment says so.

### aarch64 code generation

Release, LTO off (fat LTO moves code generation to link time, so
`--emit asm` shows no NEON), counted over `NrBg2Decoder::decode` only:

```bash
export RUSTUP_HOME=$(mktemp -d)
rustup toolchain install 1.98.0 --profile minimal --target aarch64-unknown-linux-gnu
T=$(mktemp -d)
CARGO_TARGET_DIR=$T CARGO_PROFILE_RELEASE_LTO=false \
  cargo +1.98.0 rustc -p coppa-protocol --release --lib --target aarch64-unknown-linux-gnu -- --emit asm
S=$(ls $T/aarch64-unknown-linux-gnu/release/deps/coppa_protocol-*.s)
awk '/NrBg2Decoder6decode:$/{on=1;next} on&&/\.cfi_endproc/{on=0} on' $S | grep -P '^\t[a-z]' > /tmp/decode.s
echo "vec_fcmp_4s=$(grep -cP '^\tfcm(gt|ge|eq)\tv\d+\.4s' /tmp/decode.s) scalar_fcmp=$(grep -cP '^\tfcmp\ts\d' /tmp/decode.s) scalar_fcsel=$(grep -cP '^\tfcsel\ts\d' /tmp/decode.s) umov=$(grep -cP '^\tumov\t' /tmp/decode.s) tbz_tbnz=$(grep -cP '^\ttbn?z\t' /tmp/decode.s)"
```

| tree | instructions | vector `fcm*` `.4s` | scalar `fcmp` | scalar `fcsel` | `umov` | `tbz`/`tbnz` |
|---|---:|---:|---:|---:|---:|---:|
| before (`64950ca` decoder) | 1162 | 10 | 18 | 12 | 0 | 0 |
| after (`2a24419`) | 994 | 30 | 7 | 0 | 0 | 0 |

The after code has no scalar selects and no per-lane extract-and-branch.
This is a compile, not a run: no aarch64 hardware executed it.

### Raspberry Pi

Not measured. No Pi is reachable from the container. On a Pi 4 and a Pi 5:

- `cargo test --release -p coppa-protocol --lib nr_bg2_failing_level4_decode_takes_at_most_half_the_pre_cop291_time -- --nocapture`
  checks Scenario 1 on the Pi's own NEON code.
- `cargo test --release -p coppa-protocol --lib nr_bg2 -- --include-ignored`
  checks bit-exactness under NEON, including the 512-vector tier.

### Not done

- Reused message storage. COP-291's research measured the lane-domain
  decoder with a reused, re-zeroed 135 KiB message array at -1.4% on a
  failing frame and +0.5% on a clean one on x86-64, which is no effect.
  It would also need a new public API or interior mutability in
  `NrBg2Decoder`, and `RefCell` would drop `Sync`. Untried on a Pi.
- Fixed-point messages. They change the numerics, which the ticket rules
  out.
