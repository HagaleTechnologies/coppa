---
id: sync-confirmation-fft-and-reuse
title: What will bite you changing SyncDetector's confirmation or streaming candidate reuse?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-codec/src/ofdm/sync_detector.rs
  - crates/coppa-protocol/src/modem/streaming.rs
  - BENCHMARKS.md
verified:
  commit: c82428a4afc5b23273df3f3171770af74f5f8d76
  date: 2026-12-31
links:
  - adr-004-strongest-path-timing
  - adr-011-decimated-sync-prefilter
---
COP-285 replaced the brute-force preamble confirmation with an FFT
cross-correlation and stopped the streaming receiver from searching a frame
twice. Five traps from that work will bite the next change in this area.

## Digest

- The confirmation's arithmetic noise floor is ~3e-6, not zero: the
  direct-sum reference accumulates 2520 f32 products per position, so any
  tolerance comparing a new confirmation against it must sit ABOVE
  `sqrt(2520) * f32::EPS` (the debug dual-run comparator uses 1e-5;
  COP-285's plan said 2.5e-6 and one noisy seed measured 3.0e-6 with no
  decision difference). Compare accept/reject and CFO exactly, and
  scores loosely. Frame starts match exactly unless both paths score two
  adjacent positions within the tolerance. Gaps down to 3.9e-7 are
  rounding ties, not fast-path errors (COP-375).
- FFT rounding noise divided by a near-zero window energy produces false
  candidates in near-silent tails (one measured at 0.66 where the direct
  sum reads 0.0686). The energy floor (`CONFIRM_ENERGY_FLOOR`, 1e-9 of the
  hypothesis's largest window energy) is load-bearing, and
  `confirm_rejects_frame_followed_by_exact_zeros` /
  `confirm_rejects_near_silent_tail` pin it.
- The streaming receiver's trusted VHF anchor is `SYNC_LEAD_MARGIN` (120),
  NOT `HEADER_PEEK_ANCHOR_MARGIN` (90). The slice starts at the candidate's
  `frame_start`, which the detector placed `TIMING_BACKOFF` (30) before the
  preamble peak; the pad re-adds exactly that, so a second search on the
  padded slice returns 120 (measured directly). 90 is the header-peek
  constant: it anchors a whole `TIMING_BACKOFF` early, which plain-BPSK
  headers absorb and high-order QAM payloads do not — fixed-anchor payload
  reuse at 90 broke `L9_awgn12_rtx_rv0` at 12 dB.
- A fixed anchor still loses the search's 1-2 sample noise jitter, which
  flips marginal 64-QAM decodes (that golden vector again). The shipped
  path re-confirms narrowly (`SyncDetector::refine_anchor`): the search's
  own confirm step over a ±cp window at the candidate's hypothesis and its
  two neighbours — a few hundred thousand multiply-adds, no plateau scan,
  no second search.
- rustfft's `Arc<dyn Fft<f32>>` plans are neither `UnwindSafe` nor
  `RefUnwindSafe`, so storing an `FftProcessor` bare in the public
  `SyncDetector` drops both traits. cargo-semver-checks reports that as a
  major break and turns the required CI check red. The confirmation
  scratch wraps it in `AssertUnwindSafe`, and
  `sync_detector_keeps_its_auto_traits` pins the traits.

- COP-301 rotates the reference, not the window: the window is derotated
  once by the fine estimate and transformed once, and each hypothesis
  correlates against rotated-reference partition spectra held in the shared
  plan. The stored spectrum is `conj(FFT(conj(r * T_j)))`. Using
  `r * conj(T_j)` picks the mirror hypothesis, and the comparator reports
  it as "FFT confirmation CFO 154.77 != reference -149.99".
- The hypotheses stay `f32` (`fine + j as f32 * delta`), but the rotation
  tables use `f64(j as f32 * delta)` and the per-confirmation origin phasor
  uses `f64(h_j) - f64(fine)`. The two differ by up to about 1.5e-5 Hz,
  about 6e-6 rad over a window: inside the comparator's tolerance, so do not
  "fix" either side to match the other.
- Running the analytic signal at a 5-smooth size instead of the exact
  window length moves two pinned VHF scores by 3.5e-4 (`confirm_matches_pre_cop294_pins_when_choices_agree`).
  That is a re-record, so the 3120-point pass stays. The fast path computes
  that same exact-length signal from two 1560-point transforms (real-FFT
  packing, COP-301 Phase 5). Its real part is the input exactly, but its
  imaginary part matches `analytic_signal` only to `f32` rounding (up to
  9.5e-7 at unit-RMS peaks on x86-64), so a bit-equality test against the
  oracle's analytic window fails by design.
- The paired energy pass forms `z T_j` and `z conj(T_j)` from four shared
  products and is bit-identical to the per-hypothesis kernel
  (`paired_energies_match_unpaired`). That holds only because IEEE negation
  is exact and Rust never fuses a multiply-add. Reordering either product
  breaks the bit equality.
- `Complex32::norm()` is `hypot`, several times slower than
  `norm_sqr().sqrt()`; the fast path's magnitude score uses the latter.
- Batch decode builds a fresh `SyncDetector` per decode, so anything a
  detector allocates is a per-decode cost. The confirmation's working
  buffers come from a one-slot per-thread pool; the pooled type must not
  implement `Drop` itself, or returning it to a full slot recurses.

## When this bites

- Exact frame-start equality between two f32 paths fails about once per
  10^4 confirmations (1 in 24,000 at 30 dB here, 2 in 36,000 in the
  research). Reseeding a test only hides the tie.

- Retuning `CONFIRM_SCORE_TOLERANCE` below the f32 noise floor makes the
  debug comparator panic on legitimately identical decisions.
- Replacing the energy floor with "clamp the denominator" reintroduces the
  false-candidate-in-silence hazard; the floor must key on the window
  energy relative to the hypothesis's own maximum.
- Copying `header_peek`'s anchor constants into any payload decode path
  repeats the 90-vs-120 mistake: header anchors tolerate `TIMING_BACKOFF`
  of error, payload anchors do not.
- A process-global detect-call counter is useless as a test instrument
  under the Rust test harness (tests run concurrently on separate threads
  and each other's searches land in it); `sync_detector::debug` is
  thread-local for exactly that reason.
- Adding another field that holds an FFT plan (or any `dyn` trait object)
  to `SyncDetector` breaks semver again unless it is wrapped the same way
  and the wrapper's comment says why no half-written state survives a
  panic.

Sources: the comparator and floor constants in
`crates/coppa-codec/src/ofdm/sync_detector.rs`; the reuse guards and
anchor in `crates/coppa-protocol/src/modem/streaming.rs`; the timing table
and the golden-vector incident in BENCHMARKS.md, "COP-285 sync
confirmation cost".
