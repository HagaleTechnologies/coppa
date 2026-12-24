# coppa wiki index

- [Coppa — what is this and where do things live?](pages/overview.md) — Coppa is an open-source OFDM digital modem for amateur radio written in Rust,
- [How does coppa-dsp work and what does it expose?](pages/coppa-dsp.md) — `coppa-dsp` is the pure-DSP foundation of the workspace — no audio I/O, no async,
- [How does coppa-engine orchestrate the modem pipeline?](pages/coppa-engine.md) — `coppa-engine` is a thin ~210-line wrapper (`CoppaCore`) around `CoppaTransceiver`,
- [How does coppa-protocol handle framing, FEC, and ARQ?](pages/coppa-protocol.md) — `coppa-protocol` contains the full protocol stack above the physical layer:
- [Why is coppa a 12-crate Cargo workspace?](pages/adr-001-workspace-layout.md) — The codebase was restructured from a single crate into 12 crates under `crates/`
- [Why does coppa use both convolutional and LDPC codes?](pages/adr-002-fec-strategy.md) — Two FEC families cover the range of channel conditions: rate-1/2 K=7
- [Why does Phase 1 break the waveform and what changed?](pages/adr-003-waveform-break.md) — Phase 1 ("radio reality") moved the waveform from a full-Nyquist band (starting
- [Why does SyncDetector prefer the strongest multipath tap, not the first?](pages/adr-004-strongest-path-timing.md) — Phase 1's `SyncDetector` originally anchored sync timing on the first-arriving
- [Why did the LDPC layer move to a single NR BG2 mother code?](pages/adr-005-nr-bg2-ldpc.md) — Phase 2 replaced nine separate per-rate 802.11 QC-LDPC codes with one
- [What did Phase 2's channel-estimation work fix, break, and leave open?](pages/adr-006-phase2-estimation.md) — Phase 2 replaced the linear-interpolation channel estimator with a delay-domain
- [Why do multi-codeword frames retransmit whole, not per codeword?](pages/adr-007-multi-codeword-frames.md) — Phase 3 added multi-codeword frames (up to `MAX_CODEWORDS=8` per frame, with
- [What did Phase 3's system layer ship, and which targets did it miss?](pages/adr-008-phase3-system-layer.md) — Phase 3 shipped the system layer: payload CRC-32, half-duplex ARQ discipline
- [Why does the streaming receiver's SyncDetector band-pass and decimate its input?](pages/adr-011-decimated-sync-prefilter.md) — Streaming sync searches a 250-2850 Hz copy decimated by 4; timing stays at 48 kHz.
<<<<<<< HEAD
- [What will bite you changing SyncDetector's confirmation or streaming candidate reuse?](pages/sync-confirmation-fft-and-reuse.md) — FFT-vs-direct tolerance, the energy floor, the 90-vs-120 VHF anchor trap, and the narrow re-confirm.
=======
- [Why does sync confirmation pick the CFO hypothesis by correlation magnitude?](pages/adr-012-cfo-hypothesis-search.md) — Confirmation keeps the real-part result when its CFO choice agrees with the complex-correlation magnitude's, and takes the magnitude winner otherwise.
>>>>>>> 6c317cbf7eabe60f5583a6a1b91e7a0dfbed2917
- [Which flags actually turn CP-switch negotiation on, and what does short CP buy?](pages/cp-negotiation-flags.md) — Two traps live one level up from the handshake itself — in the config flags that
- [What will bite you about the CP-switch negotiation handshake?](pages/cp-negotiation-gotchas.md) — Four things about `coppa_protocol::cp_negotiator` have each already cost real
- [What will bite you about the cpal-backend feature flag?](pages/cpal-feature-gate.md) — The daemon (`coppad`) compiles and runs without the `cpal-backend` feature flag,
- [What will bite you about LDPC at speed levels 9 and 10?](pages/ldpc-non-convergence.md) — The original gotcha this page described — levels 9/10 (64-QAM) failing to
- [What will bite you in the daemon's real-radio TX/RX path?](pages/phase4-field-readiness.md) — Phase 4 made the daemon field-ready: real serial (DTR/RTS) and Linux GPIO PTT,
- [What will bite you about Watterson fading at speed level 4?](pages/watterson-level-4-gap.md) — Speed level 4 (QPSK 3/4 with sparse-pilot `hf_standard`/`hf_wide`/`hf_narrow`
- [What will bite you about waveform compatibility with pre-Phase-1 code?](pages/waveform-wire-break.md) — The Phase 1 waveform is a hard wire-format break from all earlier coppa revisions.
- [What band and sample-rate conventions does coppa use?](pages/band-conventions.md) — Coppa operates at a fixed 48 kHz sample rate across all profiles and speed
- [What contract does coppa-dsp expose to skimmer?](pages/coppa-dsp-skimmer-interface.md) — `coppa-dsp` is consumed by the skimmer repo as a pure-DSP library — it provides
- [What will bite you about this repo's agent tooling (Serena and humanlayer thoughts)?](pages/agent-tooling.md) — COP-11 filed two unrelated developer-tooling defects together: catalyst-dev's
- [What will bite you when persisting coppa CLI settings?](pages/cli-settings.md) — Profile, band and TNC gotchas.
- [Which stream and exit code does coppa use?](pages/cli-output.md) — stdout is data only; broken pipe, Ctrl-C and 130 rules.
- [What will bite you when testing coppad's mDNS discovery?](pages/mdns-discovery.md) — Loopback answers and glibc's missing .local lookup fool same-host tests.
- [What will bite you when a test hands coppad a port?](pages/daemon-test-ports.md) — A picked-then-released port can be taken; bind port 0 and read the log.
- [What will bite you when a daemon test waits on a quiet window?](pages/daemon-test-quiet-windows.md) — Positive waits should collect the signal itself; runner stalls can close a quiet window early.
- [What will bite you when calling coppa from C or Python?](pages/c-ffi-and-python-link.md) — SONAME, struct_size, stale header, debug speed, profile and C++ traps.
- [What will bite you when a paused-clock test drives the daemon's timers?](pages/paused-clock-timers.md) — Under start_paused only tokio's clock is virtual; daemon timers must use clock_now().
- [What will bite you when measuring coppa's TNC against Direwolf?](pages/tnc-direwolf-benchmark.md) — Misnamed track, two Direwolf defaults, 48 kHz input.
- [What will bite you about the 9600 baud G3RUH TNC?](pages/tnc-g3ruh-9600.md) — Discriminator wiring, duplicate window and fixed phases.
- [What will bite you about session fade protection?](pages/session-fade-protection.md) — HARQ keys, delayed ACKs and the burst-duration guard.
- [What will bite you about session chat streams?](pages/session-chat-streams.md) — Stream nibble needs app_messages; chat bytes stay out of BUFFER.
- [What will bite you when building or installing coppa release binaries?](pages/release-binaries.md) — glibc 2.39 trap, no libudev, binstall needs @version.
- [What will bite you when LinBPQ drives coppa as a VARA-style TNC?](pages/linbpq-gateway.md) — Callsign lists, retries, scanner holds and the i386 runtime.
- [What has the low-rate floor experiment measured?](pages/low-rate-floor.md) — Production floor sweeps, negotiated floor sessions in Link and coppad, and the host `phy_mode` report.
- [What keeps full CI coverage intact when splitting optimized tests?](pages/full-ci-tests.md) — Profile checks, no-audio coverage and virtual-time measurement traps.
