---
id: adr-012-cfo-hypothesis-search
title: Why does sync confirmation pick the CFO hypothesis by correlation magnitude?
kind: decision-digest
status: current
maintainer: agent
sources:
  - docs/adr/012-cop128-cfo-hypothesis-search.md
  - crates/coppa-codec/src/ofdm/sync_detector.rs
  - docs/LIMITATIONS.md
verified:
  commit: dd6cc29
  date: 2026-12-29
links:
  - adr-004-strongest-path-timing
  - adr-011-decimated-sync-prefilter
---
`SyncDetector::try_resolve_one` confirms each coarse preamble peak by
trying nine carrier-offset hypotheses, `fine + j * delta` for `j` from -4 to
+4 (COP-128). Until COP-294 it kept the hypothesis with the highest
real-part correlation. That score depends on the window's absolute stream
position, so a long-lived VHF receiver confirmed about half of all clean
frames at a wrong offset and dropped them without a trace.

## Digest

- The preamble is a comb on even FFT bins, 100 Hz apart. On `vhf_wide` the
  hypothesis step is 47.06 Hz, so `j = +/-2` lands within 6 Hz of one comb
  period and correlates almost as well as the truth.
- The confirm derotation keeps an absolute phase origin. A small residual
  frequency leaves a phase that grows with stream position, and the
  real-part score falls with its cosine. Near position zero the truth wins;
  later an alias often does. Since COP-295 that origin is computed in
  `f64` (the window-start phase reduced to one cycle), so it is exact at
  any uptime.
- COP-294 computes a second score in the same loop: the magnitude of the
  complex correlation, which does not depend on that phase. When both
  scores pick the same `j`, the old real-part result is kept (bit for bit
  until COP-295's `f64` phase, within rounding since).
  When they disagree, the magnitude winner's score, timing and CFO are used.
- Timing after selection is unchanged: the threshold and the strongest-path
  rule of [[adr-004-strongest-path-timing]] run on the chosen score vector.
- The streaming receiver's pre-filter ([[adr-011-decimated-sync-prefilter]])
  only feeds the coarse stage. Confirmation runs at 48 kHz on raw samples
  for HF and VHF alike.
- The rejected alternatives (magnitude only, a window-local phase origin,
  magnitude choice with real-part timing) each failed a golden vector or an
  injected-offset case.

The real-part score still depends on the frame's carrier phase (0.787 to
0.991 across carrier phases for one +150 Hz frame); scores that remove it
fail golden vectors. See `docs/LIMITATIONS.md` (COP-295). Decision and
numbers: `docs/adr/012-cop128-cfo-hypothesis-search.md`, BENCHMARKS.md
"COP-294" and "COP-295".
