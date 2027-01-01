> Dated benchmark log. Current numbers and conventions: [BENCHMARKS.md](../../BENCHMARKS.md).

## COP-348: FX.25 receive allocations

### Scope

Receiving eight 100-byte FX.25 frames through `coppa_codec::afsk::Demodulator`
made 84,189 allocation events on a fresh demodulator, against 297 for the same
frames as plain AX.25. The ticket's 113,053 came from an unavailable local
harness (`optprof`); the mechanism, not the exact figure, is what reproduced.
98.7% of the events came from two `std::mem::take` sites in
`BitReceiver::receive_bit`, which rebuilt the `fx` candidate list and the
`pending_plain` list from an empty `Vec` on every decided bit while an FX.25
block was pending, in each of the six slicer lanes. The Reed-Solomon decoder
added up to 1,066 events per decode when a block needed many corrections.
COP-348 reuses the receive scratch:

- `BitReceiver::receive_bit` walks `fx` and `pending_plain` in place with
  `Vec::remove`, keeping start order, instead of taking and re-pushing them.
- The block's bits are packed into a stack `[u8; 255]` instead of two `Vec`s.
- `fx25::decode_into` holds the Reed-Solomon syndrome, locator, positions and
  elimination matrix in stack arrays sized by `MAX_PARITY = 64`; a `const`
  block asserts every profile fits.
- The throwaway HDLC/FCS check parser borrows a `parse_bits` buffer the
  receiver keeps between blocks, so its `bit_buffer` no longer grows from
  empty on every decode.

No public Rust item is added, removed or changed. No wire format, C ABI,
CLI output or decoded frame changed.

### Counting rule and environment

- An allocation event is one call to `alloc`, `alloc_zeroed` or `realloc` on
  the calling thread, counted by a global allocator in
  `crates/coppa-bench/tests/alloc_per_frame.rs`, the same rule as COP-290's.
- Every count is a fresh `Demodulator` fed 960-sample blocks, built outside
  the counted window, so first-use buffer growth is included. The warm counts
  are lower (272 for the 8 frames); the fresh one is the stricter gate.
- Host: AMD Ryzen 9 5950X 16-Core Processor (x86-64), rustc 1.98.0, shared
  with other jobs. Allocation counts do not depend on load.
- Profiles: `cargo test` (debug assertions on), `--profile ci` and
  `--release` all print the same counts for this path.
- Before: `origin/main` at `05fda01` (the codec checked out from the base
  over the branch's harness). After: the COP-348 branch.
- Commands: `cargo test -p coppa-bench --test alloc_per_frame fx25 -- --nocapture`
  for the receive counts, and
  `cargo run --release -p coppa-bench -- efficiency --workload afsk-fx25-rx`
  for the efficiency row.

### Results

| Receive, fresh demodulator | Before | After |
| -- | --: | --: |
| 8 FX.25 frames back to back (128+32) | 84,189 | 507 |
| Same 8 frames as plain AX.25 (reference) | 297 | 297 |
| 8 `tag06.bin` blocks, 16 damaged symbols | 75,693 | 423 |
| 8 `tag09.bin` blocks, 32 damaged symbols | 149,943 | 513 |

What remains is bounded per block, not per bit: each of the six lanes decodes
every block, and each successful decode allocates the delivered frame's bytes
plus two small pushes in the check parser. After the first FX.25 block each
lane keeps at most 1,912 bytes of `parse_bits` scratch.

The `afsk-fx25-rx` efficiency row (the AC1 stream, fresh demodulator per
window, `decoded=8/8`):

| `afsk-fx25-rx`, release | Before | After |
| -- | --: | --: |
| Allocation events | 84,189 | 507 |
| Requested bytes | 11,976,676 | 475,444 |
| `cpu_ratio`, median of 3 release runs | 0.564 | 0.5225 |

The row's ceiling is 1,013 events (2 x 507 - 1) in
`crates/coppa-bench/efficiency-ceilings.toml`; the guard tests in
`alloc_per_frame.rs` fail at 1,200. The CPU difference is within this host's
run-to-run noise (release runs ranged 0.544 to 0.568 before and 0.5184 to
0.5265 after, 1.3 to 1.4 ms of CPU per audio second).

Decoded output is unchanged: the four `fx25::tests` (including a golden
digest of 4,400 seeded Reed-Solomon decisions, `0x12defc321525d1a0`) pass at
the base and on the branch, all 7 `fx25_vectors` tests, 285 `coppa-codec` lib
tests and the daemon's 4 FX.25 TNC tests pass, and a scratch differential
corpus (4,400 seeded Reed-Solomon decodes plus 240 noisy multi-block
demodulator streams at 9 to 40 dB SNR, 17- and 960-sample chunks) hashed
identically at the base and on the branch:
`RS digest bf8f26c7aa61b1d8 some 2150 none 2250` and
`DEMOD digest cec870ac6a2a4b0f frames 756`.

### Not measured

- aarch64 or any Raspberry Pi: no such host ran the receiver.
- CPU time on a small device: the motivation names small heaps, but only the
  x86-64 glibc host above was measured.
- FX.25 transmit allocations (`fx25::encode`, `modulate_fx25`), plain AX.25
  and idle streaming (COP-347), and `Merge::offer`'s per-reception copy.
