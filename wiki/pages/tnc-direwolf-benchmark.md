---
id: tnc-direwolf-benchmark
title: What will bite you when measuring coppa's TNC against Direwolf?
kind: gotcha
status: current
maintainer: agent
sources:
  - tools/tnc-bench/run.sh
  - crates/coppa-bench/src/afsk_direwolf.rs
  - crates/coppa-codec/src/afsk.rs
  - crates/coppa-codec/src/fx25.rs
  - crates/coppa-bench/tests/alloc_per_frame.rs
  - docs/testing/tnc-direwolf-wa8lmf.md
  - docs/testing/tnc-fx25-direwolf.md
  - tools/fx25-interop/run.sh
verified:
  commit: 05fda01
  date: 2027-01-01
links:
  - overview
---
The method and the latest counts are in
[tnc-direwolf-wa8lmf.md](../../docs/testing/tnc-direwolf-wa8lmf.md); how to run it is in
[tools/tnc-bench/README.md](../../tools/tnc-bench/README.md).

- The ISO's `02_100-Mic-E-Bursts-DE-emphasized.flac` is CD track 2, the traffic recording, not
  the bursts. `run.sh` pins it by SHA-256.
- `direwolf` and `atest` choose different default profiles on this file (`A+` and `A`) and
  count differently (1000 and 982). The record uses `direwolf`.
- coppa's demodulator is fixed at 48 kHz. A 44.1 kHz file fed in directly decodes nothing.
- `atest` colours its output even into a pipe, and both programs print payload bytes that are
  not UTF-8. Strip escapes, decode lossily, and count `[0] ` or `[0.N] ` lines only.
- Since COP-113, coppa's count moves by at most 2 packets with the start offset (1000 to 1002
  since COP-288's 12 kHz receiver, 998 to 1000 before it; it moved by 28 before the receiver
  recovered a symbol clock). Compare changes against the spread the report prints.
- Since COP-288 the slicers run at 12 kHz and the 25-tap matched filter is a narrow optimum:
  re-run `tools/tnc-bench/run.sh` before touching the receiver's constants (the sensitivity is
  next to `RRC_TAPS` in `crates/coppa-codec/src/afsk.rs`).
- coppa's receiver runs six slicers, each with its own HDLC and FX.25 receiver. An FX.25 slicer
  reports its corrected frame up to 1.7 s after a plain slicer reports the same inner frame, so
  duplicates are merged by where the frame ended in the input, not by when it was reported.
- **FX.25 receive must not allocate per bit (COP-348).** `BitReceiver::receive_bit` runs for
  every decided bit in all six lanes. Rebuilding `fx` or `pending_plain` from an empty `Vec`
  there cost about 10 000 allocation events per FX.25 frame. The receiver walks them in place
  with `Vec::remove`, which keeps start order. No test pins that order (a `swap_remove` passed
  every test), so keep it by construction. `alloc_per_frame.rs`'s FX.25 tests and the
  `afsk-fx25-rx` efficiency row fail when the count grows. See the COP-348 bullet in
  [LIMITATIONS.md](../../docs/LIMITATIONS.md).
- **FX.25 vectors and audio have separate proofs (COP-114).** See
  [the FX.25 record](../../docs/testing/tnc-fx25-direwolf.md) and
  [regeneration instructions](../../tools/fx25-interop/README.md). Controlled
  damaged-symbol correction and Direwolf's zero-error decode of coppa audio
  prove wire compatibility. They do not measure acquisition on noisy audio.
  Since COP-113 the untouched Direwolf WAV decodes from input sample 0.

COP-115 adds automatic IL2P receive and opt-in `coppa tnc --il2p` transmit.
See [the IL2P interoperability record](../../docs/testing/tnc-direwolf-il2p.md).
Compare KISS bytes for identity: Direwolf monitor output truncates long frames,
and its 1.7 FEC status labels IL2P as FX.25. Decode counts alone prove neither
frame identity nor zero corrections.

Staggered receive windows alone do not cover sample-clock drift over long IL2P
packets. The codec regression `maximum_packet_tracks_sample_clock_drift` exercises
a maximum-length packet at both +75 and -75 ppm using linear resampling. This
is clean-audio coverage, not a noisy-channel or live RF result.
