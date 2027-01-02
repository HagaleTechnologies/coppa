---
id: coppa-dsp
title: How does coppa-dsp work and what does it expose?
kind: subsystem
status: current
maintainer: agent
sources:
  - crates/coppa-dsp/**
verified:
  commit: 122ee29
  date: 2026-12-28
links:
  - overview
  - coppa-dsp-skimmer-interface
---
`coppa-dsp` is the pure-DSP foundation of the workspace — no audio I/O, no async,
no feature flags. It depends only on `rustfft` and `num-complex`,
making it the crate most likely to be consumed by external tools. The skimmer
repo consumes it directly for FFT and filtering (see [[coppa-dsp-skimmer-interface]]).

## How it works

The crate provides three public modules:
- `fft::FftProcessor` — FFT/IFFT via `rustfft`-backed helpers with plan caching
- `fir` — windowed-sinc FIR design (`design_bandpass`, `design_hilbert`) and
  filtering (`Fir`, `StreamingFir`, `DecimatingFir`)
- `agc::AdaptiveAgc` — block-adaptive, asymmetric attack/release. No modem
  stage uses it; `coppa-channel` applies it as a test impairment

COP-314 (crate version 0.23.0) deleted three legacy single-carrier modules
that no production path used; `CHANGELOG.md` names them.

The 601-tap bandpasses on the waveform's TX/RX paths and the test SSB filter
are built from `design_bandpass` inside `coppa-codec`, `coppa-protocol` and
`coppa-channel`. The crate has no resampler and no IIR filter.

`Fir::filter_block` has two paths (COP-284). A filter of 64 or more taps, given
a long block (at least 1,748 samples for 601 taps) of finite samples with a
peak in `[1e-25, 1e25]`, runs FFT overlap-save, two real blocks per complex
transform, provided the taps are finite and their absolute sum, and that sum
times the peak, also lie in `[1e-25, 1e25]` (so the FFT cannot overflow). Its
output is within `1e-5` of the input peak of the direct sum, not bit-identical
(measured at most about 2e-6). Every other block, including
any block holding a NaN or infinity, gets an exact register-tiled direct form,
bit for bit the old scalar loop. `StreamingFir` and `DecimatingFir` use the
same exact tiling and stay bit-identical, which the sync detector and the
locked COP-191 floor sweeps (through `VirtualCable`) rely on. The accuracy
contract is in the `filter_block` doc comment; the measurements are in
`docs/benchmarks/2026-12-23-cop-284-hf-band-pass-cpu.md`.

`FftProcessor::forward` and `inverse` allocate their output, and rustfft
allocates its scratch on every call. `forward_into` and `inverse_into`
(COP-290) write into a caller's output slice and use a caller's scratch of at
least `scratch_len()` elements, so a per-symbol loop allocates nothing. They
are bit-identical to `forward` and `inverse`. `scratch_len()` depends on the
CPU's FFT kernels and can be 0, so size scratch from it. `FftProcessor` holds
no scratch itself and stays `Send + Sync`. `coppa-codec`'s `CoppaModem` keeps
these buffers per modem; the counts are in
`docs/benchmarks/2026-12-28-cop-290-per-frame-allocations.md`.

`StreamingFir` and `DecimatingFir` keep the buffer that holds `history ++ x`
between calls, and `DecimatingFir` also keeps its polyphase copy (COP-347), so
a steady chunk size allocates nothing after the first call. Each buffer is
cleared before it is stored, so a clone or a `{:?}` print carries no samples,
and its capacity stays at the largest chunk seen. `coppa-codec`'s
`SyncDetector::push` keeps its three per-push buffers the same way, which makes
idle streaming receive allocation-free
(`docs/benchmarks/2027-01-01-cop-347-idle-stream-allocations.md`).

All operations are on `f32` or `Complex<f32>`. There is no internal state shared
across threads; callers own and pass their own state structs.

## Why it is shaped this way

Isolation from hardware and async runtimes was a deliberate decision (see
[[adr-001-workspace-layout]]). By keeping `coppa-dsp` dependency-free beyond
`rustfft`, it is a `std` crate (no `no_std` support) and can be vendored or
consumed as a pure library without pulling in CPAL, Tokio, or other heavy
dependencies.
