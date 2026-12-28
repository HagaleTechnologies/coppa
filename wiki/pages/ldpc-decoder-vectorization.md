---
id: ldpc-decoder-vectorization
title: What will bite you changing the LDPC decoder's inner loops?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-protocol/src/fec/ldpc/decoder.rs
  - docs/benchmarks/2026-12-28-cop-291-ldpc-decoder-cpu.md
verified:
  commit: 2a24419
  date: 2026-12-28
links:
  - adr-005-nr-bg2-ldpc
  - coppa-protocol
---
COP-291 restructured `NrBg2Decoder::decode`'s row update so the compiler
vectorises it, with every output bit unchanged. Five traps from that work
will bite the next change to these loops. The contract itself is the block
comment above the row loop in `decoder.rs`; this page points at it.

## Digest

- A select stored back to memory scalarises. `m2[i] = if c { x } else {
  m2[i] }` over an array compiles to per-lane extract-and-branch (`umov` +
  `tbnz` on aarch64) because NEON and SSE2 have no masked store; that form
  measured only 1.26-1.65x. Keep the two minima and the sign product in
  local `[f32; NR_LANES]` arrays and store them once per block.
- `--emit asm` under the release profile's fat LTO shows no NEON at all,
  because the code generation moves to link time. Set
  `CARGO_PROFILE_RELEASE_LTO=false` before counting instructions; the
  command is in the COP-291 benchmark log's "aarch64 code generation"
  section.
- `.abs()` and a sign-select (`if e >= 0.0 { e } else { -e }`) differ on
  `-0.0`. `nr_bg2_bitexact_matches_reference_fast`'s all `-0.0` vector
  catches the swap.
- Step 3 reuses the extrinsics step 1 gathered. That is exact only because
  a base row never repeats a base column (the assert in
  `NrBg2Decoder::with_params` and `nr_bg2_rows_have_no_repeated_base_col`).
  A base graph that repeats a column needs the extrinsic recomputed.
- Strict `<` versus `<=` in the minimum tracker is now an equivalent
  mutant: on a tie both minima take the tied value. Do not list it as a
  mutation a test must catch.

## When this bites

- A "branch-free" rewrite that still writes the minima back to a
  176-lane array every edge looks vectorised in the source and is not in
  the binary. Count vector compares, `umov` and `tbz`/`tbnz` in the
  aarch64 assembly.
- `f32::min`/`f32::max`, `mul_add` or reordering `t + (new - old)` change
  bits on NaN, rounding or ties. `nr_bg2_realistic_frames_match_reference`
  and `nr_bg2_non_finite_inputs_match_pre_cop291` compare against both the
  scalar reference and a frozen copy of the pre-COP-291 decoder.

Sources: the decoder and its tests in
`crates/coppa-protocol/src/fec/ldpc/decoder.rs`; the timings, the aarch64
counts and the mutation table in
`docs/benchmarks/2026-12-28-cop-291-ldpc-decoder-cpu.md`.
