> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-290: per-frame allocations

### Scope

Decoding one level 4 frame made 3,138 heap allocations on aarch64 and encoding
it made 367. Almost none of those buffers outlived the call. The exception was
the frame's per-symbol carrier and pilot vectors and its data-carrier map,
which the modem keeps for a turbo retry until the next frame body replaces
them and then frees. COP-290 makes the per-frame transmit and receive paths
reuse scratch storage:

- `FftProcessor::forward_into` and `inverse_into` (`coppa-dsp`) transform into
  a caller's buffer with a caller's rustfft scratch (`scratch_len()`).
- `ConstellationMapper::demap_soft_into` (`coppa-codec`) appends a symbol's
  LLRs to a caller's vector; the transceiver's three demap loops use it.
- `CoppaPilotPattern` precomputes its data-carrier tables, and its
  insert and extract methods gain `_into` forms.
- The Kalman tracker keeps its small matrices in fixed-size arrays (at most
  8 taps) instead of a `Vec` per matrix.
- `CoppaModem` holds one transmit and one receive scratch, a cached preamble
  (`shared_preamble`, shared process-wide) and its constant probe symbol. The
  frame body no longer copies the input when there is no CFO to remove, and
  the header pass reuses the frame's probe calibration instead of computing it
  again.
- `timing_offset_samples` reads sorted pilots in place and counts gaps without
  a `BTreeMap`; the sync detector estimates fine CFO from its ring in place.
- `ResamplingSource` and `ResamplingSink` (`coppa-audio`) keep their per-read
  buffers and call rubato's `process_into_buffer`.

Every new public item is additive. No wire format, C ABI or
`waterfall_bracket` anchor changed.

### Counting rule and environment

- An allocation event is one call to `alloc`, `alloc_zeroed` or `realloc` on
  the calling thread, counted by a global allocator in
  `crates/coppa-bench/tests/alloc_per_frame.rs`. That rule reproduces the
  ticket's figures.
- Each frame is measured on the second call of a fresh `CoppaTransceiver`
  (`hf_standard`, largest payload for the level, seed 99 AWGN). The first call
  sizes the held scratch. The decode input is the exact transmitted length and
  decodes on the first LDPC pass.
- Host: AMD Ryzen 9 5950X (x86-64, AVX2 and FMA), rustc 1.98.0, shared with
  other jobs. Allocation counts do not depend on load.
- Profile: the `cargo test` profile, which keeps debug assertions on, unless a
  row says otherwise. The debug-only reference comparator in `SyncDetector`
  adds 56 events to a decode with assertions on.
- Before: `origin/main` at `122ee29`. After: the COP-290 branch.
- Commands: `cargo test -p coppa-bench --test alloc_per_frame -- --nocapture --include-ignored`
  (the ignored `report_other_frames` prints the level 1, level 6 and VHF rows),
  and the same with `CARGO_PROFILE_TEST_DEBUG_ASSERTIONS=false
  CARGO_PROFILE_TEST_OVERFLOW_CHECKS=false` for the row without assertions.

### Results

| Path, warm call | Before | After |
| -- | --: | --: |
| Level 4 encode | 361 | 25 |
| Level 4 decode | 3,204 | 253 |
| Level 4 decode, debug assertions off | 3,148 | 197 |
| Level 1 encode / decode (8 dB) | 604 / 5,889 | 25 / 301 |
| Level 6, 8 codewords, encode / decode (20 dB) | 1,185 / 11,365 | 121 / 489 |
| VHF level 9 encode / decode (`vhf_wide`, 30 dB) | 133 / 989 | 22 / 204 |
| `ResamplingSource` 44.1 to 48 kHz, 10 s after 1 s warm-up | 1,327 | 0 |
| `ResamplingSink` 48 to 44.1 kHz, 10 s after 1 s warm-up | 428 | 0 |

The resampler rows are at 480-sample chunks; at 960 and 4,096 samples the
after count is also 0 in both directions. The sink is measured with playback
progress polled after each write, as the cpal backend does; that poll drains
the conversion ledger.

The guard fails when the level 4 decode reaches 300 events, the encode 40, or
either resampler allocates at all in steady state.

### What still allocates

- Per decode: `SyncDetector` construction (Hilbert design, `StreamingFir`,
  ring and history buffers), `DelayDomainEstimator` internals, the LDPC
  decoder's buffers, the RX band-pass output and the returned payload,
  symbol and noise vectors.
- Per encode: the encoder above the modem in `coppa-protocol`, header FEC and
  the TX conditioning chain (`rc_overlap`, `papr_clip`, `filter_block`).
- The turbo-retry path, which runs only after a failed first LDPC pass.
- A frame's per-symbol carrier and pilot vectors stay with the modem for a
  turbo retry until the next frame body replaces them, and only then go back
  to the receive pools. The pools are empty during the first two decodes
  after a modem is built, so per-symbol vectors are reused from the third
  decode on. The measured decode is the second, so its count includes
  allocating them: the same level 4 decode makes 253 events on the second
  call and 193 from the third on.

### Decoded output is unchanged

`crates/coppa-bench/tests/payload_oracle.rs` prints FNV-1a digests of the
transmitted audio for levels 1 to 9 and level 6 with 8 codewords, of
`demodulate_frame` output on AWGN, Watterson Moderate and 20 Hz CFO channels,
every `receive` outcome, the resamplers' output at three chunk sizes, and the
exact frame errors, failure counts and goodput of all 18 `waterfall_bracket`
cells. Its 31 lines are identical at `122ee29` and on the branch on this host,
and equal the baseline in the COP-290 plan. `cargo test -p coppa-bench --lib
waterfall_bracket` passes all 9 tests with `runner.rs` unchanged.

No Raspberry Pi or other aarch64 host was measured, and no CPU time was
measured. The ticket expects the CPU effect to be small until COP-284 and
COP-285's other savings land.
