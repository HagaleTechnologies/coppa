> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-347: idle streaming receive allocations

### Scope

`StreamingReceiver::push_samples` allocated six heap buffers per pushed audio
chunk while idle. Three call sites owned them: `StreamingFir::process` (the
`history ++ x` buffer), `DecimatingFir::process` (its `history ++ x` buffer,
the caller's `out` reserve and the polyphase copy; HF only, through the sync
pre-filter), and `SyncDetector::push` (`delayed` and `quadrature`). COP-347
keeps each buffer on the struct that owns the filter state: `StreamingFir`
gains `scratch`, `DecimatingFir` gains `scratch` and `poly_scratch`, and
`SyncDetector` gains `push_decimated`, `push_delayed` and `push_quadrature`.
Each call moves its buffers out with `std::mem::take`, clears them, refills
them with the same values in the same order, and stores them back empty, so
only storage changes, never arithmetic. No public Rust item, wire format,
C ABI or golden anchor changed.

### Counting rule and environment

The counting rule is `coppa-bench/tests/alloc_per_frame.rs`'s: a global
allocator counts `alloc`, `alloc_zeroed` and `realloc` events on the calling
thread. Noise is `coppa_bench::efficiency::workloads::idle_noise` at -26 dBFS
RMS with seed `0x0C0F_F347`, 10 s warm-up then 10 s measured, a fresh receiver
per chunk size. Before is `ea5c0ba`; after is the COP-347 branch. Host: shared
cloud Linux x86-64 container (AMD Ryzen 9 5950X, 32 threads), rustc 1.98.0,
the `cargo test` profile unless a row says otherwise. Commands:

```sh
cargo test -p coppa-bench --test alloc_per_frame -- --nocapture
cargo test -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
cargo test --profile ci -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
cargo test --release -p coppa-bench --lib efficiency_record_baselines -- --ignored --nocapture
cargo test -p coppa-bench --test payload_oracle -- --ignored --nocapture --test-threads=1
```

### Results

`StreamingReceiver` allocation events per 10 s, before and after:

| Profile / chunk | 100 | 960 | 4,096 |
| -- | --: | --: | --: |
| `hf_standard` before | 28,800 | 3,000 | 708 |
| `hf_standard` after | 0 | 0 | 0 |
| `vhf_wide` before | 14,400 | 1,500 | 354 |
| `vhf_wide` after | 0 | 0 | 0 |

`CoppaCore::push_samples` (the call `coppa_engine_feed_samples` makes) at 960
samples: 3,000 (HF) and 1,500 (VHF) before, 0 and 0 after. No frame decoded in
any window.

The seven `coppa-bench efficiency` rows this change moves, re-recorded on
2027-01-01. Allocation counts are `max_allocs` from the recorder; CPU ratio is
the median of three release runs.

| Row | test / ci / release allocs | 0329926 recording | CPU median (release) | CPU before |
| -- | -- | -- | --: | --: |
| `hf-stream-idle` | 0 / 0 / 0 | 3,000 / 3,000 / 3,000 | 0.2969 | 0.293 |
| `vhf-stream-idle` | 0 / 0 / 0 | 1,500 / 1,500 / 1,500 | 0.4966 | 0.495 |
| `hf-stream-l4` | 195 / 195 / 138 | 2,086 / 2,086 / 1,919 | 0.6234 | 0.8731 |
| `vhf-stream-l9` | 159 / 159 / 108 | 1,209 / 1,209 / 1,060 | 0.8399 | 1.1722 |
| `link-idle-floor-on` | 0 / 0 / 0 | 3,000 / 3,000 / 3,000 | 1.0373 | 1.1186 |
| `link-idle-floor-off` | 0 / 0 / 0 | 3,000 / 3,000 / 3,000 | 0.4569 | 0.4478 |
| `link-session-l4` | 14,002 / 14,002 / 12,406 | 50,701 / 50,701 / 45,282 | 2.2947 | 4.7847 |

The three release CPU ratios per idle row were 0.2969/0.2936/0.2997
(HF stream), 0.5041/0.4939/0.4966 (VHF stream), 1.0373/0.9513/1.1115 (floor
on) and 0.4569/0.4446/0.4795 (floor off). Single runs on a shared host are
within noise of the recorded values; no CPU change is claimed.

The kept buffers total about 13.0 KB (HF) and 12.0 KB (VHF) per receiver at
960-sample chunks, computed from the buffer sizes (`DecimatingFir`'s
`history ++ x` and polyphase copy, `SyncDetector`'s three per-push vectors and
the Hilbert `StreamingFir`'s `history ++ x`), and about 0.58 MB after a single
48,000-sample push.

### Decoded output is unchanged

- `cargo test -p coppa-bench --test payload_oracle -- --ignored --nocapture
  --test-threads=1` printed 31 batch-oracle lines and 30 `stream ...` lines at
  the base and with the change; an exact `diff` of the two outputs was empty
  (both oracles, captured on one machine before and after the source change).
- `cargo test -p coppa-protocol --lib streaming`: 23 passed, 1 ignored, both
  before and after. Includes the streaming FER tests
  `streaming_decodes_levels_1_and_2_in_full_band_awgn_at_6_db`,
  `streaming_decodes_level_4_in_full_band_awgn_at_6_db`,
  `streamed_candidate_reuse_matches_full_search` and
  `streamed_clean_frames_decode_identically_with_reuse`.
- `cargo test -p coppa-cli --test rx_golden`: 2 passed, both before and after.
- New bit-level tests: `streaming_fir_reusing_its_scratch_is_bit_identical_to_the_old_kernel`
  and `decimating_fir_reusing_its_scratch_is_bit_identical_to_the_old_kernel`
  (`coppa-dsp`, against the frozen pre-COP-284 kernels, chunks that shrink and
  grow), and `detector_reusing_its_buffers_matches_a_single_push`
  (`coppa-codec`, `frame_start`, `cfo_hz` bits and `confirm_xcorr` bits
  against one whole-buffer push, for `new` and `new_prefiltered`). Each also
  asserts the reused buffers are empty between calls.
- Existing bit-identity tests pass unchanged:
  `streaming_fir_is_bit_identical_to_the_old_kernel`,
  `decimating_fir_is_bit_identical_to_the_old_kernel`,
  `decimating_fir_output_does_not_depend_on_chunk_boundaries`,
  `streaming_fir_matches_single_shot_across_chunk_boundaries`,
  `prefiltered_detector_output_does_not_depend_on_chunk_size`,
  `golden_prefiltered_timing_and_cfo`.

### What still allocates

Input that opens a sync plateau (a frame, or a preamble-like signal such as a
strong tone on VHF) still allocates while the plateau is confirmed and the
frame decoded. The batch path builds a fresh `SyncDetector` per decode
(`detect_first`), which re-creates its buffers each time; the per-frame decode
budgets in `alloc_per_frame.rs` still hold. `hf_narrow`'s sample ring keeps
doubling until about 51.6 s of audio, so a 10 s warm-up does not reach its
steady state and it is not guarded. No aarch64 host, Raspberry Pi or phone was
measured, and no CPU change is claimed.
