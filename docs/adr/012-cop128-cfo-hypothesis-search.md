# ADR-012: Fine-stage CFO hypothesis search

## Status

Accepted, COP-128, 2026-11-04.

## Context

H-101 from COP-87 identified the one-subcarrier acquisition limit. At 48 kHz
with a 960-point FFT the coarse Moose lag of 480 samples wraps beyond ±50 Hz.
Research found a hard decode envelope near ±48 Hz, even without noise.
At +150 Hz the two-stage estimate was about −40.5 Hz, wrong by five fine
ambiguity steps. Manually correcting offsets let the existing receiver
decode from −200 to +200 Hz at 12 dB. The missing capability was ambiguity
resolution in acquisition, rather than demodulation or FEC.

A wrong estimate can still confirm-correlate around 0.75 to 0.81, far above
the 0.25 acceptance threshold. Accepting the first hypothesis over threshold
would preserve the failure.

## Decision

Retain the fine lag-symbol_len Moose estimate from the plateau peak's
analytic ring window. Search `fine + j * Δ`, for `j` from −4 to +4 and
`Δ = sample_rate / symbol_len`. Choose the global maximum normalized confirm
cross-correlation, breaking ties within 1e-6 by smaller `|j|`. Apply the
existing confirmation threshold and strongest/first-path timing rule to
the winner. The candidate carries that winning frequency to whole-buffer
CFO removal in both batch and streaming receivers.

Compute the confirm window's analytic signal once. Each hypothesis needs
only rotation and correlation. Preserve the absolute sample phase origin.
Decimation divides both the symbol length and sample rate, so Δ is invariant.
The public two-stage utility remains available with its existing tests;
acquisition uses the shared crate-private fine estimator instead.

| Profile | Fine wrap (Hz) | Δ (Hz) | Search envelope (Hz) |
|---|---|---|---|
| standard / robust / narrow / wide | ±19.05 | 38.10 | ±171.4 |
| standard short-CP | ±21.74 | 43.48 | ±195.7 |
| VHF wide | ±23.53 | 47.06 | ±211.8 |

These are search bounds, not a guarantee under every channel impairment.
There is no TX, public API, or wire-format change. SPEC §3.1 is untouched.

**COP-294 update (2026-12-24):** "Choose the global maximum normalized
confirm cross-correlation" is amended. Each hypothesis now gets two scores
from one fused loop: the real-part score above, and the magnitude of the
complex correlation normalized by the window's `0.5 * |z|^2` energy. Each
score picks a winner with the same tie rule. When both winners have the same
`j`, the real-part winner is used unchanged, bit for bit. When they
disagree, the magnitude winner's score, timing and CFO are used. The
threshold and strongest/first-path timing then run on the chosen score
vector. The reason: the preamble is a comb on even FFT bins, 100 Hz apart,
and on VHF wide `j = ±2` (94.1 Hz) lands within 6 Hz of one comb period, so
an alias scores up to 0.95. The real-part score also falls with the cosine
of a residual phase that grows with absolute stream position, so on a
long-lived VHF receiver an alias won for about half of all clean frames.
"Preserve the absolute sample phase origin" is qualified: the origin is kept
so the real-part path stays bit-identical, and the magnitude selection does
not depend on it. Its `f32` precision over long uptimes was fixed by COP-295
(next paragraph). Measurements:
`docs/benchmarks/2026-12-24-cop-294-vhf-cfo-alias.md`.

**COP-295 update (2026-12-29):** "Preserve the absolute sample phase
origin" stands, and the origin is now computed exactly. Until COP-295 the
confirm derotation computed the absolute sample index and the phase in
`f32`. Past 2^24 samples (about 349 s) the index rounds, and the phase
argument loses precision as it grows: by 2^30 samples (6.2 h) a 150 Hz
hypothesis's phasor pointed the wrong way. `window_phase` in
`crates/coppa-codec/src/ofdm/sync_detector.rs` now reduces the phase at the
window start to one cycle in `f64`, and the FFT path's `f64` phasor
recurrence starts from it at every stream position, so the 1024 rad bound
and its fallback to per-sample `f32` `sin`/`cos` are gone. Both derotations
stay within 2.2e-7 per sample of the exact rotation up to 2^40 samples,
against 2.0 (the opposite direction) for 150 Hz at 2^30 before. On
`hf_standard` at 20 dB, a phase-matched confirm at 2^30 picked 35.72 Hz for
a +150 Hz frame and -35.68 Hz for a -150 Hz one; it now returns the
position-zero hypothesis, timing and score. One streaming receiver fed 2^30
samples of silence then decoded 1 of 3 frames at +150, -150 and +30 Hz; it
now decodes 3 of 3. A whole detector started at 2^24 to 2^32 failed 27 of
65 offset and position cases; it now passes all 65. The real-part score
still depends on the frame's carrier phase, as it always has: 16 carrier
phases of one +150 Hz frame at position zero score 0.787 to 0.991, with
frame starts moving up to 7 samples. A phase-aligned real-part score and a
magnitude-only score remove that dependence but fail 3 of 42 `rx_golden`
vectors (`L8_poor25`, `L7_poor25`, `L9_awgn12_rtx_rv0`), so neither ships;
the dependence is recorded in `docs/LIMITATIONS.md`. A window-local origin
was rejected again: it moves the position-zero +150 Hz confirm from (5310,
0.9914) to (5316, 0.8228). COP-294's bit-identity with the pre-COP-294
real-part search becomes agreement within `CONFIRM_SCORE_TOLERANCE`, and
every COP-285 and COP-294 pin, `rx_golden` and the waterfall brackets pass
unchanged. Measurements:
`docs/benchmarks/2026-12-29-cop-295-long-uptime-confirm.md`.

**COP-301 update (2026-12-31):** "Compute the confirm window's analytic
signal once. Each hypothesis needs only rotation and correlation" still
holds; how the rotation is computed changed. The FFT confirmation now
derotates the window once, by the fine CFO estimate, and transforms it once
in four overlapping partitions. Each hypothesis's offset from the estimate
rotates the reference instead (the modulation property of correlation), and
a per-position phasor restores the absolute phase origin. The hypothesis set
(`CFO_HYPOTHESIS_STEPS = 4`, the `f32` hypotheses `fine + j*delta`), both
COP-294 scores, the agreement rule, the threshold and the timing rule are
unchanged, and no decision changed: the debug comparator, every pin,
`rx_golden` and the waterfall brackets pass unchanged. The analytic signal
stays at the exact window length, because a 5-smooth size moved two pinned
VHF scores by 3.5e-4. For an even window the fast path computes it from two
half-length transforms (real-FFT packing): the real part is the input
exactly and the imaginary part matches the oracle's to `f32` rounding. The
oracle keeps its full-length transform. Measurements: BENCHMARKS.md,
"COP-301 sync confirmation cost on current main".

## Rejected alternative

A shorter coarse lag such as N/6 would need a different preamble comb
congruence class. It breaks the existing N/2 periodicity assumption and
requires a wire-format change with an interop cliff. Searching around the
old two-stage estimate is also unsuitable: its five-step error at +150 Hz
would escape a four-step search. Centering on the wrapped fine estimate
provides the coverage bound above.

## Measurements and verification

Before the change, `loopback_decodes_distant_cfo_offsets` failed at −150 Hz
with `SyncFailed`, `streaming_decodes_distant_cfo_offsets` returned zero
frames, and `waterfall_cfo150_level_2` lost 20/20 frames with sync failures.
Both detector regressions returned about +40.5 Hz for true −150 Hz, scoring
0.809 unfiltered and 0.810 prefiltered. All existing CFO-filtered tests passed.
These are the recorded Red results on the unchanged receiver.

After the change, batch loopback decodes −150/−100/−60/+60/+100/+150 Hz,
both clean and with seeded 12 dB AWGN, with matching payload. Streaming
decodes both ±150 Hz seeded-AWGN frames. The shipped bench guard passes.
BENCHMARKS.md's COP-128 table records the CLI sweep: both signs lose 0/20
frames at 12 dB, with 685.71 bps goodput.

The committed detector tests print negative-side observations at 20 dB:

| CFO (Hz) | Identity estimate / confirm | Prefiltered estimate / confirm |
|---|---|---|
| −150 | −149.990 / 0.99102 | −149.967 / 0.99060 |
| −100 | −99.985 / 0.99066 | −99.997 / 0.99077 |
| −60 | −59.974 / 0.99092 | −59.979 / 0.99101 |

Negative offsets produce candidates on both paths. The earlier research's
zero-candidate inference is not universal: the leading-silence regression
fixture emitted a wrong-frequency candidate before the fix. The search
repairs ambiguity selection in either case.

The non-gating `hf_narrow` probe at −150 Hz, 20 dB, seed `0xBEEF`, resolves
−150.053 Hz with confirm 0.99156 despite some carriers crossing the streaming
prefilter's 250 Hz low edge. This measures detection only, not narrow-profile
payload performance across the whole envelope.

`cargo run --release -p coppa-protocol --example streaming_perf` measured
[1] noise search at 65.902 ms per 10 seconds, or 0.006590× realtime, below
the COP-128 budget of 0.011×. It measured full-frame decode at 122.342 ms;
the example's older 5 ms target is not met. The nine-correlation search
adds candidate-time work; this run does not claim a frame-latency improvement.
No early-exit fallback was needed for the noise-search budget.
