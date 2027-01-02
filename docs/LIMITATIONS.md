# Known Limitations

Measured gaps, open bugs, unmet acceptance bars and deliberate scope cuts in coppa, each with
its evidence. This list moved here from `CLAUDE.md` in COP-77. Its bullets are unchanged except that
the one citation of the VHF timing-backoff report follows the report to `docs/analysis/`.
Citations of notes that were never committed are still here; COP-107 removes them.

Level numbers in text written before COP-24 (2026-10-23) use the old ladder: old 9 is now 8
and old 10 is now 9. `docs/adr/009-cop24-speed-ladder-renumber.md` has the full mapping.

Add new limitations at the end of this list, or as an update paragraph under the bullet they
amend.


- CFO (carrier frequency offset) acquisition searches nine fine-stage hypotheses, selected by confirm cross-correlation arg-max. The search covers ±171 Hz on `hf_standard` (±195 Hz short-CP, ±212 Hz VHF), with a 38.1 Hz ambiguity step on standard HF; sample-clock offset is still uncorrected. See ADR-012 for the measured ±150 Hz envelope.
  **COP-294 update (2026-12-24):** the arg-max is now taken by the magnitude of the complex confirm correlation, which does not depend on the window's stream position. When the real-part score and the magnitude score pick the same hypothesis, the real-part result is kept bit for bit. Before this, a long-lived VHF receiver confirmed about half of all clean frames at a ±94 Hz alias of the even-bin preamble comb and dropped them. See [ADR-012 (COP-128)](adr/012-cop128-cfo-hypothesis-search.md) and `docs/benchmarks/2026-12-24-cop-294-vhf-cfo-alias.md`.
- PAPR clipping uses per-speed-level targets (6.0 dB at BPSK up to 14.0 dB at 64QAM, tuned in `SPEED_LEVELS`); the old flat/too-aggressive clipping this line used to describe was fixed well before Phase 1. **The levels 9/10 (64-QAM) LDPC-non-convergence-at-high-SNR issue this bullet used to describe is FIXED** by Task 4's NR BG2 mother code + level 10's rate-7/8→5/6 change. For old level 9 (64-QAM 2/3, now level 8) the evidence is COP-24's SSB-filtered AWGN sweep (`BENCHMARKS.md`'s "COP-24" section: every shipped HF level 0/50 from 18 to 60 dB). Old level 10 (64-QAM 5/6, now level 9 and VHF-only) decodes on `hf_standard` without the SSB filter (0/100 at 24 dB in the COP-70 manual sweep) but never clears 10% FER through it, which COP-24 attributes to band-edge attenuation. `coppa-bench`'s `waterfall_bracket_level_*` tests guard each level's unfiltered AWGN waterfall on every push. This bullet used to cite a `test_snr_fer_monte_carlo` run showing zero frame errors at every level; that run could not fail (COP-70): it used a full-band noise convention ~9 dB optimistic against the 3 kHz one, swept only above every level's waterfall, asserted nothing, and never ran in CI. That test is now an `#[ignore]`d manual sweep through `run_scenario` that straddles each waterfall and asserts on Wilson bounds
- The Phase 2 Task 4 alpha-calibration process itself is a cautionary tale worth keeping in mind for future LDPC-parameter tuning: a normalized-min-sum scale picked from a sweep at **one** speed level (level 2) measurably improved that level's isolated FER but broke real convergence (100% frame loss, even on a clean channel) for level 10's very different operating point (highest rate, least redundancy, heaviest known-pad pinning at small payloads) — caught by `tests/phase_c_loopback.rs`'s existing tests, not by the new codec's own unit tests, which didn't happen to exercise that combination. Any future alpha/decoder-parameter change should be validated across the *whole* speed ladder (and payload-size extremes), not a single representative level, before being adopted as the shipped default
- Daemon hardware audio requires the `cpal-backend` feature; without it the daemon runs but moves no audio
- **PTT release on exit (COP-31) covers graceful exits, unwinds and restarts, plus an in-loop backstop (`max_tx_duration_s` + 2 s) and, for rigctld/GPIO/CM108 PTT, an out-of-process guardian (`[radio] ptt_guardian`) that releases PTT if `coppad` dies keyed.** Not covered: a cgroup-wide SIGKILL or `pkill -9 coppad` (both kill the guardian too), power loss, serial PTT (the unused line is driven low at open since COP-318; release still relies on the OS dropping DTR/RTS on close; not hardware-verified), TCI PTT (no guardian; a stop while the TCI link is down makes only one best-effort unkey connection, COP-395), a fully wedged event loop, and a second Ctrl-C in `coppa tx`/`coppa tune`, which exits without releasing PTT (the first one releases it, COP-86). A second stop signal to `coppad` releases PTT itself and exits 130 (COP-85); if that release cannot finish within 2 s (for example, a blocking rigctld call), `coppad` exits without it and only the guardian releases PTT. With COP-316, a rig can remain keyed until the backend accepts a release, and blocking PTT calls can delay the daemon's 500 ms retry timer. Failed key-downs also block this loop while the backend times out and while one immediate best-effort release runs; subsequent release retries remain scheduled on this loop. Each retry runs on the event loop, so against a rigctld that accepts connections but never answers, every attempt holds the loop for the 2 s read time-out and RX decode and host commands run only in the 500 ms gaps until a release is accepted. See `docs/OPERATING.md`'s "PTT safety when coppad stops". The process-level tests that prove these paths, `crates/coppa-daemon/tests/ptt_release.rs`, are compiled out under `cpal-backend`, so in CI only the `no-audio` group of `ci-full.yml`'s full-suite job runs them (`tools/ci/run-full-tests.sh`); `ci.yml` does not. Since COP-321, coppad refuses a `max_tx_duration_s` outside 1-3600 and PTT delays that fill it, and caps each pre-delay at the keyed interval's deadline; `coppa tx` and `coppa tune` still key for their whole lead and tail with no limit (follow-up COP-334, "coppa tx and coppa tune should refuse a PTT lead or tail that would key the rig for minutes, so that a typo cannot key a silent carrier from the CLI").
  **COP-334 update:** `coppa tx` and `coppa tune` now refuse a PTT lead or tail above 5000 ms, from a flag, a `COPPA_PTT_*` variable or `coppad.toml`, before they contact rigctld or key. A longer delay that coppad accepts under its own rule therefore stops the CLI unless a flag or variable in range overrides it. An accepted lead and tail still run in full, and `-o` rendering ignores both. The CLI still has no total key-down limit of its own: the longest keyed time is the audio plus at most 10 s, and `tune` audio is capped at 120 s.
  **COP-333 update:** `coppa tx` and `coppa tune` now read `[radio] max_tx_duration_s` from the file (default 30; no flag or variable). Before they contact rigctld or key, they refuse a value outside 1-3600, a lead and tail that fill it, and a transmission whose lead, audio and tail add up to more than it. While keyed, they cut the lead and tail at the limit and release PTT with an error if audio is still playing there. A `coppa tune --duration` above about 29.75 s therefore needs a larger `max_tx_duration_s`. The limit is checked inside the process, so a second Ctrl-C, a PTT call that blocks, or a killed process still leaves release to the rig, as above. Checked only against a fake rigctld and ALSA's null device, not a real rig or sound card.
- **The packet receivers have no frame length cap (COP-317, COP-331).** The AFSK and G3RUH HDLC receivers collect bits until the next flag, so a frame of any length heard on air is decoded and forwarded to KISS and AGWPE clients, and the receive buffer grows with it. Since COP-331 the digipeater does not repeat a frame longer than 1024 bytes without FCS: it logs one warning and does not key PTT. Before COP-331 such a repeat was keyed, and one longer than 30 s of airtime was cut mid-frame.
- **Multi-instance `coppad --instance NAME` (COP-85) is tested only as two daemons with separate ports on one host.** Two instances sharing one audio device, and two mDNS instances (`coppad.local`, `coppad-NAME.local`) on one LAN, are untested. `/health`, the WebSocket `hello` and the mDNS TXT record do not carry the instance name. There is no lock file: two instances given the same file or ports fail on the second bind, not earlier.
- **Windows `coppad` (COP-85) is covered by headless CI only.** `Platform Check (windows-latest)` builds the release binary with `serial-ptt`, runs `coppa-radio`'s serial PTT unit tests and `tests/runtime_smoke.rs` (VARA `VERSION`/`MYCALL`, guardian release after a kill, a missing COM port). No real audio device, COM port or rig has been tested; there is no SIGHUP reload and no Windows service integration. The guardian's own process group keeps a console Ctrl-C from reaching it, but that has not been tried in a real console. Closing the console window or a Windows shutdown starts the orderly stop, but Windows ends the process (and the guardian, which shares the console) shortly after, so PTT may not be released; no blocking console handler holds the process open.
- **Character-device GPIO PTT (`gpio:<chip>:<line>`, COP-85) has not been run on real hardware.** The tests cover parsing, chip selection by path, name or label, the line range, the sysfs-number mapping, and the missing-chip error, in a container with no `/dev/gpiochip*`; no Raspberry Pi 4 or Pi 5 has keyed a rig through it, and the line's level after a clean stop and after `kill -9` is unrecorded. Once coppad drops the line request, the level is up to the kernel's GPIO driver: coppad drives RX first, and after a crash while keyed the guardian requests the line at its RX level and then frees it again; nothing holds the line once both have let go. `ptt_invert` (COP-52) is passed to the character-device open, so an inverted line is requested high (its RX level); that too is untested on hardware. The old `gpio:<number>` form is deprecated: it still uses sysfs GPIO with a startup warning where the kernel has `/sys/class/gpio`, and is a startup error where it does not. A label that two chips share is refused rather than guessed.
- **SIGHUP reload (COP-85) applies only the keys in `RELOADABLE_KEYS` (PTT timing, `max_tx_duration_s`, `turnaround_ms`, `host_rig_control`, station-ID timers and CW ID, callsign, grid, `max_codewords_per_frame`, `sessionless_tx_enabled`).** Audio devices, the PTT backend, listeners, the engine profile, ARQ and CP negotiation need a restart; a reload names them in a `restart_required=` line. Its validation stops short of hardware: port binds, device opens, rigctld reachability and the wideband frequency gate are not re-checked. Windows has no SIGHUP, so there is no reload there. Not run under launchd or on a Pi with `systemctl reload`.
- **CLI raw audio and Ctrl-C limits (COP-86).** Raw PCM on stdin (`coppa rx -`) and stdout (`-o -`) is mono 48 kHz only, with no resampling, and a WAV file piped into stdin is refused rather than decoded (hound needs `Seek` to write a WAV, so WAV on stdout is not offered either). `coppa rx -` notices Ctrl-C at its next read, so a producer that stalls without closing the pipe needs a second Ctrl-C, which exits 130 without the summary. `devices --json` marks a default device only when it is in the enumerated list; ALSA's `alsa:default` usually is not, so the text output prints the defaults on their own lines. The `coppa tune` bounds (more than 0 s and at most 120 s; 300-3000 Hz) are CLI copies of the values COP-83 adds to `coppa-engine`.
  **COP-320 update:** `coppa rx -` also notices SIGHUP only at its next read; a stalled producer needs a second signal. Installing a SIGHUP handler replaces an inherited `nohup` ignore, so long-running terminal commands need `setsid`, `tmux`, `screen`, or a systemd unit. After a real terminal closes, stderr can return EIO and panic the exit path to status 101, after PTT has already been released.
- **COP-65 audio level metering thresholds are reasoned, not swept.** The RX clipping threshold (any sample ≥ 0.99 FS in 2 consecutive 100 ms windows) and underdrive threshold (RMS < −60 dBFS for 5 s, 3 dB hysteresis) are reasoned from a simulated −85 dBFS sound-card floor, not swept against real radios. The TX meter sees only Coppa's fixed −6.02 dBFS digital peak, never OS mixer gain or radio ALC, so `docs/OPERATING.md`'s ALC procedure is still required. KISS TNC mode is not metered.
- **WebSocket access needs a token and, from a browser, an allowlisted Origin (COP-53, 2026-10-28).** `coppad` refuses to start with `[host] websocket_enabled = true` and no valid `[host] websocket_token`. Every handshake must present the token (`Authorization: Bearer` or `?token=`), and any request carrying an `Origin` must match `[host] websocket_allowed_origins` (default empty), whatever `bind_address` is. Refusal happens at the HTTP upgrade (403/401), so a refused client never reaches a command or a broadcast. Residuals: the VARA-style command and data ports and the KISS TCP port stay unauthenticated by owner decision ("don't break Pat", 2026-10-14). Since COP-269 the VARA-style, ARDOP, KISS and AGWPE ports close any connection whose first bytes are `GET `, `HEAD `, `POST `, `OPTIONS ` or `0x16 0x03`. A web page therefore cannot reach a command or the transmitter through them. Local programs still can. A raw VARA data-port stream or a first ARDOP data frame that starts the same way is refused too (see `docs/HOST-API.md`, "Security"). Each refusal logs one `Refused a web request` line, with no rate limit. No real browser was run against these ports; the refusal is tested with requests shaped like a browser's. Over plain `ws://` on a non-loopback WebSocket address (`[host] websocket_bind_address`, or `bind_address` when that is unset; COP-303), the token crosses the network in clear text. A connection must send its whole request head within 5 s (COP-140); a client that keeps reopening idle connections can still fill the 16-connection pool. No real browser was run; the gate is tested with handshake requests shaped like a browser's. Since COP-79 the same port also serves an unauthenticated static operator page at `GET /` (and `GET /index.html`); the page embeds no token, and every WebSocket handshake, the page's own `/ws` upgrade included, still passes this gate unchanged.
- Channel adaptation is real and closed-loop, but not ML-based, and not fully calibrated. Phase 3 deleted the old EWMA channel-quality predictor and optional-model-file registry (`coppa-ml::channel_predictor`/`registry` — zero callers anywhere in the workspace, removed as dead code in Task 9) and replaced them with real, deterministic, measurement-driven controllers: `coppa_ml::RateLoop` (sender-side closed-loop speed-level control, fed a receiver-computed recommendation over the ACK), `coppa_ml::CpGate` (spread-gated short-CP recommendation), and `coppa_ml::BusyGate` (spectral-occupancy transition gate for daemon telemetry; since COP-33 it holds a new state for 250 ms of audio before reporting it, which stopped quiet-input flapping, but its noise floor is still estimated over the full 0-fs spectrum, so a quiet SSB receiver can latch one `BUSY ON` — open follow-up). None of these are ML/inference-based — all are deterministic functions of measurements the receiver already produces. `RateLoop`'s own acceptance bar is not yet met (see the next bullet), and `CpGate`/`BusyGate`'s threshold constants are synthetic-test-validated only, not swept against a real bench the way `SPEED_LEVEL_MIN_CAPACITY` was — both real, open items, not settled. `CpGate`'s recommendation is now wired into `coppa-daemon` for live per-frame measurement and WebSocket telemetry (`[engine] cp_gate_enabled`, off by default) — see `BENCHMARKS.md`'s short-CP coherence-time section — but this wiring is deliberately measurement/telemetry only: it does not switch the engine's CP profile automatically, since CP length (unlike speed level) isn't in-band peer-negotiable with the existing protocol. **UPDATE (2026-07-29): a peer-negotiation handshake is now shipped.** `coppa_protocol::cp_negotiator` implements a receiver-initiated propose/confirm handshake gated by `cp_negotiation_enabled` (off by default, matching `cp_gate_enabled`'s convention); no peer-capability negotiation (a real, deliberate scope cut); real daemon-to-daemon verification is via `crates/coppa-daemon/src/event_loop.rs`'s `cp_negotiation_full_handshake_converges_both_sides` test, not yet a live two-radio field test. Building this surfaced a real, serious protocol-correctness bug caught only by driving that test through the real end-to-end audio dispatch path (`decode_and_dispatch_audio`) instead of lower-level primitives: the confirming station was rebuilding its own transmitter *and* receiver onto the new CP profile before sending its bare ack, so the peer still waiting on that exact ack (its proof the Confirm was delivered, and the trigger for its own switch) was still listening on the old profile and could never decode it — a guaranteed handshake deadlock in real use, invisible to design review and to the original lower-level test. Fixed by reordering: send the ack first, while still decodable on the old profile, then switch (commit `e59bf56`). **A second, related protocol-correctness gap was found by the final whole-branch review, shipped un-fixed at the time, and is now FIXED by COP-1 (2026-08-01, PR #72).** The gap: that same final bare ack is fire-and-forget — never ARQ-tracked, never retried — and the station that sends it irrevocably commits its own transmitter *and* receiver to the new profile six lines later. If the ack was simply lost on a real, lossy HF channel (an ordinary failure mode, not a bug), the two stations were left permanently on mismatched, mutually-undecodable CP profiles with no timer, no retry, and no reachable recovery path — the whole link died in both directions, not just CP control. Worse, the existing retransmit machinery was **inert** against it rather than a partial mitigation: a retransmitted `Confirm` is swallowed by `ArqRx`'s dedupe (`arq.rs:630-634`) before it can reach the ack-sending code, so it can never re-elicit the lost ack. **Note that the paragraph this replaces had the roles inverted** — it said "the confirmer ends up on the new CP profile while the proposer is still on the old one," which is backwards. The code's own labels (`cp_negotiator.rs`'s module doc) define **B = proposer** (sends `Propose`) and **A = confirmer** (sends `Confirm`); the station that sends the bare ack and commits irrevocably is **B**, per its own tracing string `"CP profile switched (proposer role, own receiver)"`. The PR #67 body inverted them the same way. Plain English and the code genuinely collide here (the station performing the *act* of acknowledging is B, but A is the one that sends the payload literally named `Confirm`), which is why this slipped past twice; `cp_negotiator.rs`'s module doc now calls the collision out explicitly. The `ContentAction::ApplyAsConfirmer` variant keeps its misleading name deliberately — renaming it is zero-behavior churn across every call site and test — so trust the wire direction, not the word.

  **How COP-1 fixes it:** both remedies the previous paragraph named, together, because measurement of each in isolation showed neither converges alone. (1) A **third handshake leg** (`CpSwitched`, wire kind `0x03`, the deferred "Approach C"): the station that was waiting sends an explicit, ARQ-tracked proof-of-switch under the *new* profile the instant it switches, giving the other station a deterministic, immediate disarm signal instead of a traffic-dependent one. (2) A **bounded revert on both sides**: every wait state in the handshake gets a give-up trigger (G1-G4, tabulated in `cp_negotiator.rs`'s module doc) that restores the **pre-negotiation mode** — the last mode both stations are known to have agreed on, which for a session's first negotiation is the `CpMode::LongCp` both boot into — and releases the stuck ARQ segment via the new `ArqTx::abandon`. (3) A **re-ack for duplicate CP-control content**, which is what covers the handshake's *fifth* droppable frame; see the review-amendment paragraph below. The third leg alone does not converge when it is itself lost; the bounded revert alone converges but causes idle-link churn that silently abandons short-CP forever (with no third leg the only disarm signal is "some frame decoded after the switch," so a quiet link spuriously reverts, and `CpGate` only proposes on a *transition* whose recommendation is already `ShortCp`, so it never re-proposes). Together they converge in every single-leg loss case *and* keep the happy path stable on an idle link. `ArqTx::abandon` is deliberately not a pair rebuild: rebuilding would rewind `next_seq` to 0 on whichever station gave up first, and since G2 is ARQ-budget-driven while G3 is wall-clock-driven the two genuinely skew, so the peer's `ArqRx` would silently swallow the recycled seq as a duplicate — reintroducing a stuck handshake by a different route.

  Verified by end-to-end loss-injection tests in `crates/coppa-daemon/src/event_loop.rs` — one per droppable frame, in **both** negotiation directions (`lost_propose_*`, `lost_confirm_*`, `lost_bare_ack_*`, `lost_cp_switched_*`, `lost_confirm_in_the_short_to_long_direction_*`, `lost_bare_ack_in_the_short_to_long_direction_*`, `a_lost_ack_for_the_third_leg_is_recovered_by_retransmission`) — each driving two real `EventLoop`s through the real `decode_and_dispatch_audio` path with one frame's samples deliberately discarded, plus `after_a_failed_negotiation_a_later_negotiation_still_succeeds` — the most important one, since it is the only check that recovery leaves the link genuinely *usable* rather than merely *consistent*. A separate, adjacent gap was fixed in the same change: the `Reset` arm rebuilt `cp_negotiator` (whose fresh `current` is `LongCp`) but never called `engine.set_cp_profile`, so a `Reset` reaching an already-switched station left bookkeeping and engine disagreeing — the same class of desync, reached by a different route.

  **Amended by the branch's own final review, before merge — two more instances of the same desync class, both now FIXED, both invisible to every test that existed.** (a) **The convergence target was two different rules.** `CpNegotiator::abort()` (G2/G4) hardcoded `LongCp` while `tick()` (G3) restored the pre-switch mode. Those agree only when the stations were on `LongCp` before the negotiation — but `CpGate` reverts to `CpRecommendation::LongCp` on any single frame at or above threshold ("drop fast"), and the daemon turns that transition into a real `Propose(LongCp)`, so a `ShortCp` → `LongCp` negotiation is a first-class production path, and it is the one that runs exactly when the channel is degrading and legs get lost. In that direction three of the five droppable frames desynced the link permanently: with the `Confirm` lost, A had never switched at all yet `abort()` still dragged it to `LongCp` while B stayed on `ShortCp`; with the bare ack or `CpSwitched` lost, G3's revert-to-previous actively *broke* an agreement the two stations had already reached (both had already arrived at `LongCp`). Every one of the four original loss-injection tests drove only the `LongCp` → `ShortCp` direction, where the two rules are accidentally equivalent, which is precisely why this survived. Fixed by routing both give-up paths through one private `CpNegotiator::revert()` helper that restores the pre-negotiation mode, with `abort()` returning the mode it reverted to so the daemon passes *that* to `set_cp_profile` rather than a constant. (b) **The handshake has five droppable frames, not four.** Step 6 of the six-step diagram — B's bare ack for A's third leg — was un-retryable, and `on_peer_switched` disarms B's probation the instant that leg arrives, so losing step 6 left A's G4 to revert A while B, with no timer left at all, stayed on the new profile: verbatim the failure COP-1 exists to eliminate, reintroduced one step later. A's retransmitted third leg could not re-elicit the ack either — `ArqRx`'s dedupe swallowed it before the ack-sending code, the same trap that made step 3's ack un-retryable. Fixed by acking a CP-control content PDU that delivered nothing (a duplicate, or a gap-filler ahead of `recv_base`) without re-running its content action, which makes step 6 recoverable by ordinary retransmission and converges on the *new* mode rather than giving up. Giving B a second deadline instead was considered and rejected: nothing could clear it on an idle link, so it would reintroduce the very churn the third leg exists to avoid. A third, adjacent silent failure was fixed in the same pass: `send_cp_switched`'s window-full `Err` arm only logged, leaving A committed to the new profile with no tracked leg and therefore no G4 that could ever arm — the one path that escaped the give-up machinery entirely; it now walks the engine back. The three fixes were each verified load-bearing by re-running the new tests against the pre-fix behavior and confirming they fail.

  **Amended a second time by the branch's re-review — four more instances of the same class, all now FIXED, plus two the fix set deliberately does not close.** (a) **A second `Propose` orphaned the first.** The `CpGate`-transition block overwrote `cp_propose_seq` unconditionally, but G1 watches exactly one seq, `get_retransmits` stops *retrying* past the budget without ever *evicting*, and only `abandon` evicts — so the displaced seq parked at `send_base` forever, permanently consuming one of the CP-control pair's two slots, and a second failure wedged the pair completely. (b) **The "role-disjoint by construction" invariant was false.** `drive_cp_negotiation`'s doc claimed G3 and G4 could never both fire on one station because "only B arms probation and only A tracks a pending `Switched`" — but there is one `CpNegotiator` per daemon (one `probation`, one `pending_confirm`, one `pending_switched`), both stations run `CpGate` over the same channel, and an inbound `Propose` was accepted with no in-flight guard, so a station could hold both roles at once. (a) and (b) are fixed together by a real **re-entrancy guard** (`CpNegotiator::negotiation_in_flight` + the daemon's own `cp_propose_seq`): a `CpGate` transition does not propose while a negotiation is in flight, and an inbound `Propose` in that state is dropped **without a Confirm and without an ack** — deliberately, since acking would clear the peer's `cp_propose_seq` and leave it waiting on a Confirm forever with no trigger, whereas silence lets its G1 fire. Crossed `Propose`s therefore have both stations drop, both fire G1, and both stay on the mode they already agreed on. The invariant is now enforced rather than assumed; the doc claim is corrected in both places. (c) **G4's `abort()` dropped a co-pending Confirm before G2 could reclaim it.** `abort()` clears `pending_confirm`, so the separate G2 block that ran afterwards read `None` and never abandoned that segment — leaking the exact window slot G2 exists to reclaim. G2/G3/G4 are now resolved as **one** give-up: snapshot every tracked leg, decide, abandon them all, `abort()` once, `set_cp_profile` once. (d) **A persistently failing encode made every ARQ-budget trigger unreachable.** `is_failed` reads `transmit_count`, which only `mark_retransmitted` advances, and the CP retransmit loop called it solely on a *successful* `encode_bytes` — so a repeatedly-failing encode froze the budget and G1/G2/G4 could never fire, the one path that escaped the give-up machinery. `send_cp_switched`'s `Err`-arm comment asserted the opposite as its justification for not walking the engine back. The CP-control loop now counts the attempt either way (scoped to that pair deliberately; the ordinary data loop keeps encode-gated counting, where a frozen budget means retrying rather than wedging a two-slot control channel). Two smaller fixes rode along: the duplicate re-ack is now **restricted to `CpSwitched`** — re-acking a retransmitted `Propose` disarmed the peer's G1 that the convergence table's row 2 depends on, and re-acking a `Confirm` sent an ack under a profile the peer cannot decode while still costing it G2 — and a `CpSwitched` leg that `on_peer_switched` *rejects* (wrong mode, or no probation armed) is no longer acked, since acking resolved the sender's G4 while this station's own probation stayed armed to revert it seconds later. `CpNegotiator::tick` also now returns `None` rather than `RevertTo(current)` when there is no pre-negotiation mode left, so a no-op revert costs neither a transceiver rebuild nor a misleading "reverted" warning. Each fix was verified load-bearing by re-running its new test against the pre-fix behavior and confirming it fails. **Two findings were deliberately not fixed**, both documented instead: `ArqTx::abandon` frees window room only for a fully-resolved *prefix* (`in_flight` is `next_seq - send_base`), so abandoning a subset of outstanding segments frees nothing — tombstoning would change `in_flight`'s definition on the shared data path, and the daemon's give-up now abandons the whole set together, which is what actually makes the pair come back to `in_flight() == 0`; and `CoppaCore::set_speed_level(level >= 5)` permanently rewrites `cp_mode` to `LongCp` while the daemon's five `RateLoop`-driven call sites never touch `cp_negotiator`, so nothing in production compares `engine.cp_mode()` against `cp_negotiator.current()` — see the next paragraph.

  **What remains unproven, stated plainly rather than implied closed:** the `set_speed_level` interaction above was a live hazard for COP-2, not a theoretical one: a `RateLoop` climb into VHF territory silently un-did a negotiated `ShortCp` on one station only, and COP-1's whole invariant (engine and negotiator agree) had no code anywhere that checked it. **UPDATE (2026-08-05): CLOSED by COP-2.** Neither candidate this line used to pose (re-apply `cp_negotiator.current()` after every `set_speed_level`, or have `drive_cp_negotiation` assert/telemeter the mismatch each tick) was taken: the `cp_mode = LongCp` reset inside `CoppaCore::set_speed_level` was simply **deleted**, because it was redundant — `select_ofdm_profile` already ignores `cp_mode` entirely at `level >= 5`, so a retained `ShortCp` cannot select a nonexistent VHF short-CP profile. `cp_mode` is now the *negotiated HF CP mode*: in effect below level 5, retained-but-dormant above it, so a VHF excursion and back can no longer discard a mode the peer still believes is in force (a corollary worth knowing: `cp_mode()` now reports a dormant mode at VHF, correct for an invariant about negotiated bookkeeping but wrong for anyone reading it to infer the on-air profile — both accessor docs say so). A tracing canary at the top of `drive_cp_negotiation` tripwires any future writer that reintroduces a divergence; it deliberately does not self-heal (repairing there would mask the regression and, on a 500 ms poll, could rebuild the transceiver twice a second) and is deliberately not a `debug_assert!` (a desync is a recoverable link condition, not a reason to panic inside the daemon's poll loop). The invariant is asserted across a real `RateLoop` VHF excursion in **both** negotiation roles, and pre-fix the daemon pair reproduced the real consequence rather than just the field read (`"b must decode a's frame after a's VHF excursion: preamble synchronization failed"` — the link is dead). **The HF↔VHF *profile* desync is NOT closed by this and files as its own ticket:** at `level >= 5` the engine builds `vhf_wide` regardless of what the peer knows, so a `RateLoop` climb across the boundary desyncs the waveform whether or not short CP was ever negotiated. COP-2 converts the CP half from *permanent* death to a *transient* outage bounded by one `on_timeout`; an idle station that climbed to VHF and has no traffic generates no timeouts and can still sit deaf indefinitely. **UPDATE (COP-23): the configured-profile half of this is FIXED.** `EngineConfig` now carries `ofdm_band` (`OfdmBand::{LevelDerived, Hf, Vhf}`), every named `Profile` pins it via `EngineConfig::from_profile`, and `select_ofdm_profile` honors it on every rebuild — so an HF-configured engine (the daemon's default `HF_STANDARD`, and the FFI/CLI `EngineConfig::from_profile` + `with_config` path, which used to lose the band even at construction) stays on `hf_standard`/`hf_standard_short_cp` at levels 5-10, and a `VHF_FAST` engine stays on `vhf_wide` below level 5. The negotiated CP mode is therefore *in effect*, not dormant, above level 5 on an HF engine, and COP-2's desync canary now reads `CoppaCore::on_vhf_profile()` instead of `speed_level >= 5` so it does not false-fire on that healthy state. Residual, still open: `OfdmBand::LevelDerived` engines (`EngineConfig::default()`, including `EventLoop::new`'s fallback for an unrecognized `[engine] profile`, unreachable from coppad's run mode since COP-36) keep the old level-only rule and the old desync; level 10 is now *reachable* on `hf_standard` but does not clear FER≤10% through a real SSB filter (H-003, separate). **FIXED by COP-24**: that mode is now level 9 and VHF-only; and, until COP-40, nothing gated the band on the radio's actual RF frequency (H-027/H-150), so an operator who configured `VHF_FAST` while on HF was unprotected. **UPDATE (COP-40): the frequency source and the wideband gate now exist for the daemon and the CLI.** `coppa_radio::band::gate` refuses any emission wider than 2.8 kHz (in practice `vhf_wide`, 5600 Hz) without frequency evidence at or above 29.7 MHz (47 CFR 97.307(f)(3), US): a live rigctld `f` answer (the daemon and CLI now retain the `RigctldClient` as `PttBackend::Rigctld` instead of erasing it to `dyn PttControl`, and query it through the honest `RigctldClient::poll_frequency`), else `[radio] frequency_hz` / `--frequency-hz`, else `[radio] band` / `--band`. `coppad` refuses to *start* a wideband profile with no source or a source below 29.7 MHz, and refuses each wideband transmission at `transmit_samples` when a live retune or a dead rigctld removes the evidence; `coppa tx`/`coppa tune` refuse before opening audio or keying PTT. Narrowband (HF, 2400 Hz) operation needs no source and is unchanged. **UPDATE (COP-21):** `coppad` no longer lets a level-derived engine (its fallback for an unrecognized `[engine] profile`) reach `vhf_wide` without that evidence: when a speed level would select it and the evidence is below 29.7 MHz or absent, `EventLoop::apply_speed_level` rebinds the engine to `OfdmBand::Hf` for the rest of the session (levels 5-8 go on air as `hf_standard`, level 9 drops to 8), logging one warning; an engine already on `vhf_wide` when a retune removes the evidence is rebound before its next encode, though a frame already encoded is still refused. An explicitly configured `VHF_FAST` is still refused, never rebound; the binding is one-way; `EngineConfig::default()` engines in the FFI and library have no frequency source and keep the level-only rule (they can use `CoppaCore::set_ofdm_band`). Residuals: the KISS TNC path is ungated (AFSK 1200 is ≈1 kHz, so the predicate would be a no-op); the threshold is US-only; a refused transmission is only logged, with no host-visible VARA/WebSocket signal; offline WAV rendering (`--output`) is deliberately ungated; and the daemon's VARA `TUNE` is gated on the engine's bandwidth even though the tune tone itself is narrowband, because `transmit_samples` may prepend a station-ID OFDM frame to it (conservative, not illegal; `coppa tune`, which never prepends, is gated on the tone's own 1200 Hz span and so is never refused). The re-entrancy guard also has a residual it cannot see: the window between B's `Propose` being *acked* (which clears `cp_propose_seq`) and A's `Confirm` arriving is untracked, so a `Propose` inbound in exactly that window is still accepted and can put one station in both roles — every give-up trigger still converges there (the give-up abandons all legs and reverts once), so the cost is a wasted negotiation rather than a desync, but closing it properly means keying negotiator state by negotiation rather than by station. `cp_negotiation_enabled` still defaults to `false`, but as of COP-2 (2026-08-05) that is an **evaluated decision, not blocked future work**: enabling live negotiation is a conjunction of *three* flags (`arq_enabled` + `cp_gate_enabled` + `cp_negotiation_enabled`), and the flag alone can never put a `Propose` on the air — the only proposing code sits inside `if self.config.engine.cp_gate_enabled` (`event_loop.rs:1093`) — yet becomes a full **responder** the moment `arq_enabled` is on, since `handle_cp_control` gates on `cp_negotiation_enabled` alone (`:1903-1905`). So flipping it by itself changes nothing an operator could observe on a default daemon (which is why it was declined), while flipping the pair is a reason for *more* caution, not less: a peer could then talk this station onto short CP without it ever asking. Both halves are enforced rather than documented, by `cp_negotiation_enabled_alone_never_initiates_without_cp_gate` and `test_cp_negotiation_requires_two_more_flags_by_default`. No default changed, so none of this has run in any deployment. `SWITCH_PROBATION_SECS = 180` is **derived, not swept** — it comes from the CP-control pair's inherited ARQ worst case (≈135 s: 5 attempts, `DEFAULT_RTO_SECS = 5.0`, exponential backoff capped at 60 s) plus margin, and no bench measures it; erring long is the conservative direction since probation only costs anything when the link is already dead. Verification is daemon-to-daemon in-process, matching how PR #67 itself was verified — **there is still no live two-radio field test.** Give-up timing can skew seconds between the two stations (G2 is ARQ-budget-driven, G3 wall-clock-driven); harmless as specified, and only relevant if a *new* negotiation started inside the skew window, which requires a `CpGate` transition and is rare by construction. Multi-leg (as opposed to single-leg) loss is not tested — including the one residual the fifth frame's fix leaves: if step 6 *and* every retransmission of the third leg are lost, A's G4 reverts A while B stays on the new mode. And a bounded revert cannot distinguish "deaf because of CP mismatch" from "deaf because the band is dead" — deliberately, since both cases want `LongCp` and `CpGate` will re-propose when the channel is genuinely calm again.
- **Phase 3's closed-loop rate adaptation (Task 4) does not meet its own acceptance bar.** `RateLoop` applies a receiver-computed speed-level recommendation (`coppa_ml::recommend_speed_level`, from the frame's own per-carrier noise variances) with hybrid raise-slow/drop-fast hysteresis, but a dedicated closed-loop bench (`crates/coppa-bench/diagnostics/closed_loop_arq.rs`) measures adaptive/best-fixed goodput = 0.894 and adaptive/oracle = 0.751 against a required >1.0/≥0.8, confirmed via an 8-point `raise_dwell` sweep showing the shipped default is a genuine peak, not a tuning gap. Root-caused (via an ad-hoc, uncommitted diagnostic — a well-reasoned hypothesis, not yet independently verified by a committed script) to the shared `channel_capacity` metric this recommendation is built on not being invariant to which speed level a measured frame happened to use: existing calibration (`SPEED_LEVEL_MIN_CAPACITY`) was only ever swept at a fixed level-2 probe, so it never exposed a level-dependent bias that this design's own zero-extra-probe-overhead approach (recommend from whatever level the in-flight frame actually used) directly triggers — a self-reinforcing bias where climbing higher makes the next capacity reading read even higher. Not a `RateLoop` hysteresis bug; belongs to the channel-estimation/MCS-calibration layer, same accepted-shortfall pattern as Phase 2's Task 1/7 and Task 4. See `BENCHMARKS.md`'s "Phase 3 Task 4" section and `docs/adr/008-phase3-system-layer.md` (decision 5). **The level-dependence itself is now independently confirmed by a committed diagnostic** (`crates/coppa-bench/diagnostics/capacity_metric_level_bias.rs`, real run in `BENCHMARKS.md`'s "RateLoop capacity-metric level-bias diagnosis" section), but the likely mechanism is not what the paragraph above assumed: AWGN — which has no fading/coherence-time drift — is the *one* channel where the level1→level10 mean-capacity gap clears its own noise bound (+1.581 bits/s/Hz vs. a 0.121 bound), while Good/Moderate/Poor Watterson fading all read within noise. This points away from a fading-coherence-driven bias and toward something in the per-level measurement path itself (pilot extraction, equalization, or noise-variance estimation differing systematically by modulation order) — not yet root-caused further, and out of scope for the diagnostic that found it. **This has since been root-caused, via a second committed diagnostic** (`crates/coppa-bench/diagnostics/papr_clip_level_bias.rs`, real run in `BENCHMARKS.md`'s "RateLoop capacity-metric level-bias: root cause isolated to per-level PAPR clip targets" section): the mechanism is `SPEED_LEVELS`'s own deliberately level-dependent PAPR clip schedule (6.0 dB at BPSK up to 14.0 dB at 64-QAM, see the PAPR bullet above), which is applied to the whole frame's time-domain samples — including the pilot-bearing probe symbol and every payload OFDM symbol's pilots — before the noise-variance estimate `channel_capacity` reads is computed. Forcing every level through the same clip target (either the loosest, 14.0 dB, or the harshest, 6.0 dB) collapsed the level1→level10 AWGN capacity gap from +1.554 bits/s/Hz to −0.117/−0.061 (both within their own noise bounds), in both directions — strong, falsifiable, and confirmed evidence, not just a plausible-sounding story. **Not fixed**: the per-level clip schedule itself is an intentional, already-tuned TX tradeoff, not a bug: the actual open gap is that `coppa_ml::channel_capacity`/`recommend_speed_level` treat a measured capacity reading as level-independent "channel truth" when it in fact carries a known, deterministic, per-level self-noise floor the TX itself introduces — a future fix belongs in calibrating `SPEED_LEVEL_MIN_CAPACITY` (or the closed-loop recommender's cross-level comparison) to be clip-floor-aware, not in touching the PAPR table. Still open, and still out of `RateLoop`'s own scope to fix. **A correction was since built and
measured** (see `BENCHMARKS.md`'s "RateLoop capacity/selectivity level-bias correction" section):
`coppa_ml::recommend_speed_level` now corrects for the per-level PAPR-clip self-noise floor via a
measured `(level x SNR)` correction table, but re-measuring `closed_loop_arq` shows
adaptive/best-fixed = 0.801 and adaptive/oracle = 0.667 (previously 0.894/0.751) — *worse*, not
better, concentrated in the bench's Watterson-fading tail where the AWGN-derived correction is an
explicitly-flagged, unvalidated extrapolation. The bar remains unmet and the fix, while landed
(scoped correctly to the measurement layer, no Watterson FER regression on
`tests/phase_c_loopback.rs`), does not close this gap for this bench's schedule. **A
selectivity-gated version of this correction was designed, calibrated (200 trials/cell, AWGN +
Watterson Good/Moderate/Poor), and fully measured in a throwaway worktree — not shipped, nothing
landed on `main` from this attempt.** A weight sweep (0.0 through 1.0, bypassing the calibrated
curve) found the relationship is cleanly monotonic with no local optimum: *any* amount of the
correction hurts this bench (adaptive/best-fixed 0.886 at weight 0.0, degrading smoothly to 0.801 at
weight 1.0), so no gate curve built on top of it can beat simply not correcting — which even then
only gets close to, not confidently past, the historical 0.894/0.751 baseline. Investigating *why*
surfaced counter-evidence against this bullet's own "Not a `RateLoop` hysteresis bug" framing above:
a per-frame oracle probe shows the Watterson-fading tail's real channel realizations frequently
*do* support levels 5-10, interleaved almost frame-to-frame with only-L1/L2-survivable frames —
fast fluctuation, not a sustained bad channel — identically across every tested correction weight,
which is itself the tell that the correction table isn't the driver. `RateLoop::default_coppa()`'s
"raise slow" hysteresis (5 consecutive higher recommendations required to step up, already the
swept-optimum `raise_dwell`) very plausibly cannot accumulate 5 consecutive raises under that kind
of rapid alternation once it has dropped, staying pinned low long after the channel has partially
recovered. This does not refute that the PAPR-clip cross-level measurement bias above is real and
worth having fixed on its own terms — it's evidence that it is not the dominant cause of *this
bench's* specific fading-tail shortfall. The real next lever for this bench's acceptance bar is
therefore believed to be a hysteresis/control-policy fix for fast-fluctuating channels (e.g. faster
recovery after a spurious drop, or dwell logic sensitive to recent oscillation rate), not further
correction-table tuning. **A first such fix was designed, built, and measured (2026-07-24), and is
DISCONFIRMED — nothing shipped.** The candidate (bound the recommendation-driven drop to one step
per ack instead of jumping straight to the recommendation, matching the existing failure/timeout
drop granularity; decay the raise counter on a hold instead of hard-resetting it, so interleaved
low/high recommendations don't erase all accumulated progress) was built for real in a throwaway
worktree and re-measured against `closed_loop_arq`: 0.798/0.665 at the shipped `raise_dwell = 5`,
statistically indistinguishable from (very slightly worse than) current `main`'s 0.801/0.667. A
follow-up `raise_dwell` sweep (1 through 15) with the new logic found a monotonic relationship
favoring the most aggressive dwell tested (`dwell=1`: 0.833/0.695) rather than an interior peak —
the opposite shape from the original sweep that found 5 a genuine optimum — and even that best point
falls short of both the acceptance bar and the historical pre-PR#53 baseline (0.894/0.751). A
follow-up isolation test (reverting the drop-cliff to its original jump-straight-to-recommendation
behavior, keeping only the leaky-raise decay) produced nearly identical numbers across the same
dwell sweep, showing the bounded-drop change contributes almost nothing on its own and the
leaky-raise change alone is not an improvement at the shipped dwell value. A per-frame diagnostic
during the fading tail showed the hysteresis mechanism working exactly as designed (the loop does
reach L2 in patches it previously couldn't) but not moving the aggregate metric, because per-frame
recommendations during the tail are themselves frequently and genuinely low (not merely
under-credited by hysteresis loss), and real delivery failures recur often enough to fully reset the
raise counter via the untouched failure path regardless of the hold-decay behavior. This falsifies
the specific mechanism this fix targeted; the diagnostic evidence instead points at the raw
per-frame recommendation signal's own volatility/low readings during fast fading as the dominant
factor (plausibly connected to the still-open per-level channel-estimation/capacity-measurement
limitation elsewhere in this list, though not confirmed as the same root cause), not the shape of
`RateLoop`'s hysteresis. **The real next lever is therefore believed to be improving the underlying
per-frame recommendation
signal's quality/stability during fast fading, not further hysteresis-mechanism tuning.** **A
follow-up diagnostic (2026-07-24, same session, no code shipped) narrowed this down further, and
ruled out the most obvious first guess.** Two quick measurements (an ad-hoc, uncommitted diagnostic
example, not a permanent bench) were run over the same `closed_loop_arq` schedule's Watterson-fading
tail (frames 200-299): (1) frame-to-frame correlation of the *oracle's* true best-achievable level
between consecutive frames is only 0.144 — the channel really is close to decorrelated frame-to-frame
here, which rules out temporal smoothing/averaging of the recommendation across recent frames as a
fix (it would mostly average in stale, already-irrelevant readings); (2) same-frame correlation
between `recommend_speed_level`'s output and the oracle's true best level for that *same* frame, when
probed via a level-1 (BPSK) transmission, is only 0.241 — a real same-frame accuracy problem, not a
timing/lag problem. A follow-up sweep of the probing level (reusing `closed_loop_arq`'s own
fixed-level-run data, no new transmissions) found this same-frame correlation rises cleanly with
probe modulation order — L1 0.241, L3 0.364, L5 0.526, L6 0.639 (all well-sampled, 38-95/100 tail
frames) — confirming `channel_capacity`/`channel_selectivity`'s documented "mode-independent because
nv is pilot-derived" design assumption does not hold at the resolution this bench needs: a
low-order-modulation frame's pilots genuinely carry less information about whether a high-order mode
would decode. But this comes bundled with why `RateLoop` can't just exploit it passively: the sample
size collapses as probe level rises (L1 95/100 -> L6 38/100 -> L9 14/100) because higher-order frames
increasingly fail to decode at all — precisely when the channel is bad, which is exactly when
`RateLoop` is pinned low and would most need the better signal. Getting a more accurate reading this
way isn't free measurement-layer tuning; it looks like it requires *active* probing (periodically
transmitting above the current level, trading airtime/decode-failure risk for signal quality) — a
materially different, larger-scoped kind of change than every fix attempted on this bench so far
(all purely receiver-side/measurement-layer, explicitly zero-extra-airtime by design, per
`closed_loop_arq.rs`'s own module doc). Not yet designed; deliberately left for a fresh cycle given
the scope jump. **This active-probing design was built (2026-07-25), de-risked, refined, and
shipped** — `RateLoop` now has opt-in `with_probing`/`level_for_next_transmission`/`on_probe_result`
(a probe is an ordinary Data frame opportunistically encoded above the current level; a failed probe
is an ordinary ARQ-retransmitted loss, no wire-format change). An exhaustive sweep of
`(probe_interval, probe_offset)`, `raise_dwell`, a rejected slow-start growing-offset variant, and a
stall-gating refinement (skip a probe while the passive signal is already climbing on its own —
adopted, small consistent win) converged on `probe_interval=2, probe_offset=1` as a genuine interior
peak (`probe_interval=1`, probing every frame, collapses to 0.471/0.565 -- forfeiting guaranteed
current-level throughput on every gamble). Measured result at the unchanged `raise_dwell=5` (left
unchanged deliberately -- `coppa-daemon`'s real production traffic still calls only `on_ack`, which
reads `raise_dwell`, and doesn't yet call the new probing API, so changing the shared default would
have silently changed production behavior for a component not using this feature):
**adaptive/best-fixed = 0.931, adaptive/oracle = 0.775** -- clearly better than both this bench's
prior state (0.801/0.667) and the historical pre-level-bias-correction baseline (0.894/0.751), but
still short of the plan's `>1.0`/`>=0.8` bar. Multiple refinements all converged on the same
~0.78/~0.93 plateau, suggesting a real ceiling for this family of designs on this bench rather than a
remaining tuning gap. Shipped anyway per the same honest-partial-progress precedent as the
capacity/selectivity level-bias correction above: real, verified, substantial improvement, gap
documented rather than hidden. Real daemon wiring (applying a probe level to one live outgoing frame
and reverting afterward) remains explicitly deferred to a future cycle. See `crates/coppa-bench/diagnostics/closed_loop_arq.rs`'s module doc for a summary of the
probing sweep and its winning configuration. **`SPEED_LEVEL_MIN_CAPACITY` was since recalibrated from clean,
HARQ-fix-correct data (2026-07-26) and re-measured — a real, meaningful improvement on one metric,
but it does not close this bench's gap.** PR #61/#62 (see the level-9 AWGN-waterfall bullet below)
fixed a stale-IR-HARQ-accumulator bench-harness bug that had corrupted `mcs_calibration.rs`'s
per-level FER readings — the exact data `SPEED_LEVEL_MIN_CAPACITY`'s original thresholds were
calibrated from — so this table was recalibrated from a fresh, clean `mcs_calibration` run
(seed `0xCA11B`) using the same goodput-proxy argmax methodology as before. Every threshold in the
9-entry table dropped (most sharply at the top: L7 6.5→4.5, L9 7.2→6.4, L10 8.0→7.6; L4's anchor 2.6→1.8
was newly data-anchored directly at Good's lowest tested SNR, since Good
turned out to never favor anything except L4 anywhere in its tested 6-30 dB range) — full
derivation table in `BENCHMARKS.md`'s "SPEED_LEVEL_MIN_CAPACITY recalibration from clean
(post-HARQ-fix) data" section. Re-validated against the held-out seed (`mcs_compare`, `0x5A1AD`):
calibrated(C) 0.741→0.859, 2D(C,sel) 0.828→0.892 against the per-cell oracle — both improve
meaningfully, a real win on that metric. But re-measuring `closed_loop_arq` with the recalibrated
table (no other code change; `recommend_speed_level` reads the const directly) gives
**adaptive/best-fixed = 0.914, adaptive/oracle = 0.762** — both *slightly worse* than the prior
0.931/0.775, not better. The acceptance bar remains unmet, and this result is a useful negative: a
demonstrably more accurate static per-cell selector table does not transfer into a better aggregate
closed-loop result on this bench's non-stationary SNR trajectory, which is further evidence (on top
of the probe-accuracy and hysteresis-mechanism investigations above) that the remaining gap is not
in the calibration table's own accuracy. The real next lever remains believed to be the raw
per-frame recommendation signal's volatility/stability during fast fading, not further
table-calibration or hysteresis-mechanism tuning. **UPDATE (2026-07-28): the per-frame signal's
volatility was investigated via a direct ground-truth comparison. The correlations below do
not resolve whether a better recommendation measurement can meet the rate-loop bar.** Two diagnostics were built
(`crates/coppa-bench/diagnostics/capacity_snr_reference_diagnosis.rs` and
`capacity_ground_truth_diagnosis.rs`) to separate "is `channel_capacity`/`channel_selectivity` a
noisy-but-fixable ESTIMATOR, or is ~0.24 same-frame correlation close to the true information
ceiling a frame-averaged metric can carry?" First, a specific and previously-untested hypothesis —
that every Watterson bench's noise convention (`awgn_seeded(&faded, snr_db, seed)`, referencing
noise power to the FADED signal's own realized power rather than a fixed clean-signal reference,
contrary to `watterson.rs`'s own module-doc warning) tautologically hides a frame's overall fade
depth from the metric — was tested directly and **disconfirmed**: a clean-referenced control
(`awgn_ref_seeded`) showed no meaningfully different behavior (self-referenced vs. clean-referenced
`corr(fade_ratio, capacity)`: -0.052 vs -0.021 on Poor, -0.268 vs -0.206 on Moderate; `corr(capacity,
selectivity)`: 0.878 vs 0.893 on Poor, 0.734 vs 0.713 on Moderate — both conventions behave alike,
and the positive capacity/selectivity correlation itself contradicts the hypothesis's predicted sign).
Second: `channel_capacity`/`channel_selectivity` (level-1 probe, Watterson
Good/Moderate/Poor, `snr_db=24`, `TRIALS=300`, `profile=robust`) were compared directly against
GROUND TRUTH computed from the Watterson channel model's own per-tap fading gains (new
`coppa_channel::watterson::watterson_with_gains`, exposing each tap's raw complex gain array so
`H(f_k,t)` can be evaluated at the model level, calibrated against the real receiver's own
measured unit-gain noise floor, not a theoretical guess — full method in the new file's module doc)
— NOT against decode success, closing the one gap PR #57's diagnostic left open. The ground truth
signal's full-frame and second-half averages correlated at 0.812-1.000. Those windows overlap,
so this is a limited stability check rather than an independent-halves test. In that run,
`corr(measured capacity, ground-truth capacity)` was -0.019 (Poor) / 0.050 (Good) / -0.224
(Moderate), and `corr(measured selectivity, ground-truth selectivity)` was 0.036 / 0.131 / -0.144 —
weak or negative in those runs. These historical statistics zero-filled failed demodulations, used
all active carriers for model truth versus alternating data carriers for the measured noise,
and called the raw modem without the transceiver's RX bandpass. They cannot establish a
physical ceiling or rule out a measurement defect. COP-133 adds successful-observation-only
correlations and states these method limits in the diagnostic output. The historical raw numbers
above remain for comparison. COP-133's bounded residual experiment found no complete
observations in 1,593 CRC-successful probes out of 2,880 attempts, so every candidate fell
back to the pilot recommendation. A normal regression test reproduces the missing final
OFDM payload symbol after RX filtering on a frame-sized HF input. The candidate was not
adopted, and the rate-loop bar remains unmet. See BENCHMARKS.md's "COP-133: Same-frame
residual experiment" for commands, counts and limitations. COP-152's bounded-prefix candidate
has usable measurements and improves held-out selected goodput on robust and
standard profiles. Full frozen-candidate controls still fail both bars and regress
pooled standard Poor-segment goodput by 19.96%. Production adoption was rejected;
the pilot selector remains active. It omits one final symbol and conditions on CRC success; both can bias the
measurement. See BENCHMARKS.md's "COP-152: Bounded-prefix payload residual" for
coverage and the separate full-run acceptance evidence. No RateLoop or channel-estimation
code changed as a result of either diagnosis. **UPDATE (2026-08-05): the first of the previously proposed
two levers — short CP — has moved from *untried* to tried and measured (COP-2), and the primary
finding is that this bullet's own bar cannot express it.** `closed_loop_arq` was rebuilt around a CP
contrast and its metric airtime-normalized; every figure above this update counts delivered info bits
per frame **slot** and is therefore **non-comparable** to what follows, on two counts — the
convention, and the base profile (the CP arms run `hf_standard` ↔ `hf_standard_short_cp`, not the
`hf_robust` the 0.914/0.762 was measured on). Result, 5 seeds × 300 frames: short CP scales every
level's frame airtime by one exact constant (`1104/1260` = +14.130%, pinned by
`coppa_protocol::modem::airtime`'s `short_cp_scales_frame_airtime_by_one_constant_at_every_level`),
so it divides out of any ratio and **cannot move `adaptive/best-fixed` or `adaptive/oracle` by
arithmetic at all**. Against the pre-committed joint 18-cell comparator (level × CP mode) the
CP-adaptive arm reads **0.948 / 0.654** — the bar is still **NOT MET**, clearing `> 1.0` on 1 of 5
seeds — while the *same* arm scored against the long-CP-only 9-cell comparator, the one denied short
CP, reads **1.101 and clears on all five seeds** (1.066/1.060/1.047/1.131/1.203). The gaps to the bar
are +9.41% and +4.99% against a +14.130% uniform CP factor, roughly 1.5x and 2.8x the required move,
so that "pass" is pure denominator arithmetic and is recorded here as a reward-hack **observed live**
rather than hypothesized. The real, operator-visible win is in the denominator: best-fixed goodput
2179.1 → 2531.6 bps (+16.18%) and oracle 3066.6 → 3670.5 bps (+19.69%), both *above* the CP constant
because the joint comparator also re-picks the level; best-fixed(joint) selected a short-CP cell on
5/5 seeds; and the adaptive arm delivered more bits than the long-CP arm on all 5 seeds (+3.73% mean)
while using 20.44% less airtime, so the FER channel contributes and is sign-consistent. A synthetic
short-CP-twin control on `hf_robust` (zero base-profile confound, but a bench-local profile with an
unallocated `bandwidth_id`, so it measures the lever's magnitude and not a shippable feature)
reproduces the same shape: +16.52% / +19.23% denominator, 0.842 / 0.586 against the joint comparator.
A rebuild placebo arm was bit-identical to the long-CP arm (+0.00%) on all 5 seeds on both bases, so
the transceiver rebuild is empirically inert. **CP *adaptivity* itself added nothing**: against the
best fixed short-CP cell the adaptive arm is −5.21% (standard) / −15.76% (robust), winning on 1 of 5
and 0 of 5 seeds — and the schedule produced exactly **one** `CpGate` transition per run
(`LongCp → ShortCp` decided at frame 3, effective at frame 9, never dropping across the remaining
291), so ~94% of that arm's airtime was short CP and it is honestly *fixed short CP with a 9-frame
long-CP prologue*, not adaptive control. **Routed lever: short CP as a STATIC (negotiated)
configuration for HF levels 1-4** — not as an adaptive control, and not fade-diversity interleaving,
which stays available but is no longer the routed next step. **A separate, real finding worth its own
ticket:** `CpGate::default_coppa()`'s 2.5 ms threshold is mis-set against what `DelayDomainEstimator`
actually produces — Watterson-Poor yields only the 0.000 ms and **2.083 ms** grid buckets (the
histogram is exhaustive, `off_grid = 0` in all 20 rows, confirming the nc=48 / 8-tap 0.41667 ms grid)
and the gate requires *strictly below* 2.5 ms, so it reads the harshest preset in the schedule as
"calm" and can never drop on it. It also gates on measured **delay spread** while short CP's measured
gain mechanism is shorter frame duration under fast **Doppler**, which `BENCHMARKS.md`'s short-CP
section already flags as a different channel property that "need not correlate" — so this null
adaptivity result may mean *this gate's input is the wrong signal* rather than *short CP is not a
lever*. Caveats, stated not buried: simulated single-transceiver bench with no live two-radio
validation; CI never runs bench examples, so none of these figures carries regression protection; and
the levels ≥ 5 share of the CP saving (~47-60% of the adaptive arm's airtime) is an **upper-bound
overshoot production cannot collect**, because `select_ofdm_profile` routes every level ≥ 5 to
`vhf_wide` and ignores `cp_mode` there. A legacy bits-per-slot control reproduced the pre-COP-2
record to the bit under a controlled re-run (adaptive 326680 / best fixed L4 357424 / oracle 428936 /
0.762 / 0.914), so the metric swap is provably accounting-only. See `BENCHMARKS.md`'s "Short-CP under
closed-loop rate adaptation (COP-2)" section and `docs/adr/008-phase3-system-layer.md`'s COP-2
update. **UPDATE (2026-11-16, COP-183): re-measured on main; one controller candidate tried and adopted.** coppad still runs stop-and-wait with window 1 (COP-168's windowed primitives are not wired into it; COP-184), so this is not a windowed result. Main reproduces COP-152's baseline exactly: robust historical seed-0 slot counts 330144 / 358848 / 429256 (0.9200 / 0.7691), standard arm B x1 0.8911 / 0.6150. The one candidate was faster controller convergence: `RateLoop`'s raise dwell drops from 5 to 1 and nothing else changes. At dwell 1 the probe stall gate never fires, so with probing (2, 1) the bench controller probes on every second frame. It was screened on development seeds 5 to 9 and frozen there, then run once on the acceptance seeds 0 to 4. On the acceptance seeds, baseline then candidate: robust historical C1 0.9200 / 0.7691 then 0.8389 / 0.7013 (C1 counts bits per slot and cannot credit airtime); standard production C2 0.8911 / 0.6150 then 1.1055 / 0.7630; robust arm B x1 (descriptive) 0.7954 / 0.5529 then 1.0306 / 0.7163. All four pre-registered adoption gates held on both profiles: G1 arm B x1 rose in sum and on every seed, G2 pooled Watterson Good and Poor goodput rose (standard Poor 971.5 to 1261.7 bps), G3 arm A rose, and G4 coppad's default shape (long CP, probing off, replayed) rose from 7300.9 to 9709.8 bps summed on standard. Dwell 1 therefore ships in `RateLoop::default_coppa()` and coppad. The bar stays unmet: only the standard best-fixed predicate passes; the standard oracle half and both robust historical predicates fail. On development seeds no point in a 90-point controller grid reached adaptive/oracle 0.8 on the standard arm (maximum 0.7729), and the research's hindsight bound was 0.7568. That bound replaces both the AWGN ramps and the fading segments with hindsight best-fixed choices; the oracle stays out of reach because the fading segments draw an independent channel for every frame. See `docs/benchmarks/2026-11-16-cop-183-rate-loop-dwell.md`. The re-measure and redesign of this bar is tracked as COP-183, the successor to the retired COP-159.
  **COP-305 update (2026-12-29):** connected sessions now have an opt-in
  controller of their own, `coppa_ml::SessionRateControl` (`RateLoop` with
  raise dwell 1 and no probing), behind `[session] adaptive_speed_level`
  (default `false`, kept by COP-368). It acts on the same `recommend_speed_level` output, which
  the receiver now carries on each session ACK, so the recommendation limits
  above apply to it too. COP-368 measured it on the bench (BENCHMARKS.md, "COP-305: connected-session
  speed-level adaptation"): Decision D8 failed, so the key stays `false`. See
  "COP-305 connected-session speed level" below.
- **Connected-session data is ARQ-protected stop-and-wait from COP-38 (0.3.0).** Every session `Data` frame carries a `TransportPdu::Reliable` header, the receiver ACKs each one with a MAC `Ack` frame, and `check_session_retransmits` (on `run()`'s 500 ms tick, whatever `arq_enabled` says) retransmits a lost frame byte-identically; `BUFFER` falls on the ACK, not at PTT release. The single session link means one session at a time: while a session exists, a CONNECT_REQ goes unanswered and a host `CONNECT` is answered `DISCONNECTED` to the dialling client only, except that since COP-271 (ADR-015) the session's own peer is answered 30 s or more after establishment and an idle session ends after 180 s with no frame from the peer; a session frame must match the session's `src`, `dest` and SSID. Costs: clean-link throughput is about 0.57-0.67x of the old fire-and-forget stream (simulated and analytic, `BENCHMARKS.md`'s COP-38 section); a dead link with data in flight is disconnected after the 5-retransmission budget (~3 minutes) plus, since COP-68, a fade hold that keeps retrying at the most robust level whose budget fits the segment and only gives up after 180 s with zero peer evidence (any decoded peer PDU, or a header that decodes while the payload fails, counts as evidence and re-grants the budget), so a completely dead link ends in ~3 + 3 minutes at the worst while a link whose peer stays decodable is held indefinitely; the session wire format broke (ADR-010), so both stations must run 0.3.0. Residuals: no RF or real-Pat test, no block-ACK/window >1, and a lost CONNECT_CFM is still unhandled. Two hosts that write at the same moment can stall a session completely. On a clean simulated cable, two coppad stations whose hosts each wrote 2,048 bytes at once delivered 0 bytes either way in 600 s of virtual time (COP-273; ADR-010 records the collision). Since COP-383 (2026-12-31) a floor-negotiated coppad session applies the library Link's COP-298 two-way timing (SPEC §23, "Reference daemon two-way timing"): it holds its own data for 20 s after valid peer data, the station whose callsign sorts after its peer's waits 10 s longer past each retry, fragment deadline and fade-hold bound, and no keepalive keys while data is pending. On the noiseless 20 ms cable with each host writing 600 bytes on the tick the session came up and OFDM erased in both directions from 6 s after connection, both directions arrived exactly once and both sessions stayed up for 120 s after the last ACK: two coppads, 1,207.6 s after connection with the lower callsign dialing and 1,181.1 s with the higher; coppad and a Link, 1,167.5 s with coppad the lower callsign and 1,353.5 s with coppad the higher. The same two writes on a clean cable took 9.1 s (`cop383_*` in `crates/coppa-daemon/src/event_loop.rs` and `event_loop/tests/link_interop.rs`). The costs are the Link's: one direction moves at a time, and coppad has no COP-385 turn rule, so a coppad whose peer keeps sending data within the hold waits until that backlog drains (0 of 600 bytes in 360 s against a streaming Link; COP-408), while a Link held by a streaming coppad takes turns (its 600 bytes arrived 57.92 s after the write on a floor-negotiated session and 48.62 s after on v1, `cop385_link_takes_turns_against_a_streaming_coppad`), and the yielding station's retries are 10 s slower each. Since COP-389 (2027-01-01) the hold after peer data decoded on OFDM is one OFDM response window at that frame's level and codeword count and the greater of the local turnaround and 1.5 s, capped at 20 s (`ofdm_peer_data_hold`, about 5.73 s for one level 2 codeword); peer data decoded on the floor keeps the 20 s hold. A host's answer to the peer's data on a floor-negotiated session still on OFDM (a file offer and its accept or decline, a Winlink B2F turn) therefore keys about 6.1 s after the data's decode instead of about 19.6 s: on the noiseless 20 ms cable at level 2 with 30-byte messages each turn took about 7.5 s between two coppads (24.0 s for a request and three answers, against 21.5 s per turn with the 20 s hold and 3.4 s on a session with no floor) and 6.9 to 7.6 s between coppad and a Link (`cop389_ping_pong_answers_within_one_ofdm_response_window`, `cop389_mixed_pair_ping_pong_turn_time`). A turn still costs about 4 s more than on a session with no floor. The 1.5 s peer turnaround allowance is a guess at the slowest peer. The hold reaches the peer's next data frame only if it lasts until that frame's header decodes, about 0.2 s after the frame starts. So it covers a peer turnaround up to one codeword of the decoded frame, plus two times the greater of 1.5 s and the local turnaround, minus the local turnaround, minus about 0.2 s and both stations' PTT pre-delays and decode latency. Inside the allowance the spare is smallest with 1.5 s turnarounds at both ends. It is about 1.15 s at level 2 (one 1.365 s codeword less 0.2 s). At level 8 it is only 187.5 ms on the noiseless cable with no PTT delays, and 87.5 ms with the default 50 ms pre-delays (`cop397_level_8_slow_turnarounds_hold_until_the_long_frame`, `cop397_level_8_slow_turnarounds_default_ptt_hold_until_the_long_frame`). A real radio's audio and decode latency has not been measured against that spare. Past the allowance the hold can end before the peer's next frame, in some settings well below 3 s. The limit is a peer turnaround of about 3.6 s at level 2 against a 0.5 s local turnaround and about 2.6 s against 1.5 s. At level 8 it is about 2.7 s against 0.5 s and about 1.7 s against 1.5 s. The collision that then follows between two coppads was not measured, because the daemon-pair harness models no collision (COP-397). Since COP-405 (2027-01-02) the window also counts this station's ACK: when coppad answers at a slower level than the decoded frame, the hold grows by the time its one-codeword ACK outlasts that frame. A level 1 coppad that decodes one level 8 codeword with 1.5 s turnarounds held 3.79 s before and keyed its queued data 0.58 s before the peer's next frame could start (4.37 s after the decode). It now holds 4.76 s (`cop405_slow_local_ack_holds_queued_data_until_the_peer_could_answer`). The ACK level is recorded at the decode, so a later level change does not shrink the hold. Since COP-406 (2027-01-02) the window after an outer-coded packet (`OuterData`) counts coppad's block ACK as it keys: both ACK copies in one key-up, plus the wait from the packet's decode to the burst's estimated end (`ofdm_peer_data_hold_acked`). Outer coding is off in the default capabilities (`0xc7`), so default sessions are unaffected. A level 1 coppad that decodes the last of twelve level 8 outer packets with 1.5 s turnarounds held 4.76 s before and keyed its queued data 0.97 s into the peer's next frame, which cannot start before 5.73 s after the decode; it now holds 6.12 s. With packets 7 to 12 erased it held 4.76 s from the sixth packet and keyed the moment its ACK's PTT released; it now holds 8.49 s, ending at the same instant as after the full burst. Level 2 at both ends held exactly 5.73 s after a full burst, with no margin; it now holds 7.10 s (`cop406_outer_block_ack_holds_queued_data_until_the_peer_could_answer`). A block that never rebuilds (fewer than six packets decoded) keys no ACK but still gets the longer hold, so it over-holds by up to the recorded wait plus one ACK copy. The wait is the estimate made at the decode, so a block ACK keyed later than the burst's estimated end (a refused or deferred key-up retried on the next 500 ms tick) shortens the margin by that lateness. Still not counted: the PTT pre-delay and a station ID keyed before the ACK. A faster local station keeps the longer hold it had (5.73 s where 4.76 s would do for a level 8 coppad answering level 1). No harness models the collision, so the COP-405 and COP-406 fixes are proven by timing only. The window is sized from the peer's last frame, not its next one, but since the COP-389 review round (2027-01-01) the hold also covers a peer OFDM frame that is still arriving: while the receiver holds a sync-confirmed candidate whose header decoded, the hold ends only at that frame's expected last sample plus 1 s (`rx_in_progress`), so a coppad peer with `multi_frame_ack` negotiated that follows a one-codeword frame with a multi-codeword frame no longer gets keyed over — the flat 20 s hold covered that exchange, and the sized window alone did not (`cop389_hold_covers_a_longer_peer_frame_still_arriving`: the answer keys only after the long frame is delivered). The extension is bounded by the arriving frame's own airtime (at most one maximum-size frame, about 9.5 s on `hf_standard`) and its deadline is anchored once per frame, so a receiver whose input stops (a configured squelch closing mid-frame) cannot wedge the hold open. Any decodable OFDM frame extends the hold, not only the session peer's, and the start of a frame before its header decodes (about 0.2 s on the cable, its preamble and header) is uncovered; the busy gate's detector limits (OPERATING.md) still apply elsewhere, the collision itself is still not modeled by the daemon-pair harness, and none of this ran on the air. The Link is not affected, since its peers send one-codeword frames. The turn time was not measured with Pat. An OFDM-only session (floor disabled or a pinned speed level) applies none of these rules and keeps the collision above; the 2,048-byte probe was not rerun. These are cable measurements only, with no noise, Watterson fading or RF. Since COP-111 each session frame's timeout covers the audio it keyed, our own station ID included, but not a station ID the peer prepends to its ACK: the sender cannot see the peer's ID timer, and at level 2 with 8 codewords and coppad's default PTT timing the timeout then expires 0.615 s before that ACK can finish, about once per 540 s (the base RTO floor has the same gap for every frame). RTT samples from multi-codeword frames also feed the RFC 6298 estimator unnormalized, so they inflate the RTO of later short frames until about 40 of those have been ACKed (one 11.9 s sample then 3.6 s samples measured 8.63 s after 20, 4.95 s after 30 and 4.23 s after 40); this errs long, so it costs recovery time on a loss but never keys a duplicate. **Windowed session ARQ (COP-168) is only partly built.** `coppa-protocol` now defines the CONNECT capability flags bit 5 (`LinkCapabilities::windowed_arq`, negotiated as an AND and checked in CONNECT_CFM), `LinkCapabilities::windowed_window`, the PHY `seq_num` packing (`arq::windowed_phy_seq`), a per-level redundancy-version order (`arq::rv_for_session_attempt`, measured per HF level; see BENCHMARKS.md "COP-168 PHY HARQ schedule") and `ArqTx::unacked`. The receive and encode side of Phase 2 exists too: `modem::HarqPolicy` (`key_mask` keys the soft buffer on `seq_num & key_mask`, `rv0_starts_fresh` drops a key's buffer on an RV0 frame, `multi_codeword` enables per-codeword accumulation; the default is the old behaviour), a soft buffer that restarts when the payload length differs as well as the level, `harq_combined_successes`, `StreamingReceiver::take_failed_headers` (at most 16) and `CoppaCore::encode_bytes_tagged`, with `CoppaCore::set_harq_policy` surviving engine rebuilds. Nothing in coppad calls them yet. coppad does not advertise bit 5 and still runs stop-and-wait with RV0 on every attempt: the burst sender, the per-burst ACK, next-RV retransmissions, session throughput benches and SPEC §24 remain follow-up work under the COP-184 split. The PHY now supports opt-in multi-codeword soft combining via `HarqPolicy::multi_codeword`, bounded to 64 mother-codeword buffers with LRU eviction by frame key; every codeword must pass CRC in one attempt. The `session_harq` diagnostic measures the RV order separately from the deferred daemon integration. Two design points stay open for that work: an ACK carries HARQ key 0, the same key as data segments 0, 16, 32 and so on, so with data flowing both ways the receiver must keep ACK frames out of combining and out of the RV0 reset; and a retransmission never uses RV0, so a segment whose first RV0 frame was lost whole depends on RV1-RV3 frames combining with each other, which the `session_harq` measurement has to cover at levels where a lone RV1-RV3 frame does not decode.
- **Nothing on the wire tells a MAC frame from a bare transport PDU, so some opt-in sessionless ARQ data is misclassified and dropped (COP-130).** The receiver tries the MAC parser first, then the transport parser, then raw delivery (`docs/SPEC.md` §16.2). A sessionless `Reliable` PDU of 14 bytes or more parses as a MAC frame when its first byte's low nibble is 0-8 and bytes 1-12 decode as two callsigns: `TransportPdu::new_reliable(0, 0, 0, b"ABCDEFGHIJ")` (`010000000000004142434445464748494a`, SPEC §21 vector N03) parses as a MAC `Ack` from `PTICQDUF` with SSID 7 and is dropped because no session matches. Every such PDU passes the MAC type check (its first byte `0x01` reads as MAC type `Ack`); its sequence number gives a valid MAC destination for 118 of the 256 values, and its first six payload bytes decide the rest, so the share lost depends on the traffic. Retransmissions are byte-identical, so an affected PDU fails every time until the retransmit budget runs out. It needs `arq_enabled` and sessionless host data, both off by default; connected-session traffic is always MAC-framed and is not affected. See SPEC §16.3.
- **Sessionless ARQ data PDUs move the receiving station's own send window once its `send_base` reaches 128 (COP-130).** The sessionless receive path passes every inbound `Reliable` PDU's `ack_num`/`ack_bitmap` to the local `ArqTx::process_ack` (`crates/coppa-daemon/src/event_loop.rs`, `decode_and_dispatch_audio`), but data PDUs always carry `ack=0, bitmap=0`, and `ArqTx::process_ack` treats `ack_num = 0` as cumulatively acknowledging segments 128-255 (SPEC §19.2). Reproduced through `ArqTx` in `sessionless_zero_ack_moves_send_base_from_128` (`crates/coppa-protocol/tests/protocol_vectors.rs`): after 130 acknowledged sends with segment 130 in flight, `process_ack(0, 0)` reports 130 as newly acknowledged, moves `send_base` back to 0 and leaves 131 segments counted in flight, so the window stays full. It needs `arq_enabled`, sessionless data in both directions and at least 128 segments sent; connected sessions ignore the ACK fields of data frames and are not affected. See SPEC §19.5.
- **Multi-codeword frames (Phase 3 Task 5) do not extend ACK addressing or turbo re-estimation to the per-codeword level.** A multi-codeword frame is retransmitted, if at all, as a whole (same `seq`, cycling RV via the existing mechanism) rather than by `(seq, codeword-index)`; turbo re-estimation remains scoped to `codewords <= 1`. Persistent cross-retransmission combining now supports multi-codeword frames when `HarqPolicy::multi_codeword` is enabled. Its default is false, so existing callers retain single-shot multi-codeword decoding. These are real, deliberate scope cuts (not oversights) — see `docs/adr/007-multi-codeword-frames.md` (decisions 4-5) for the full reasoning
- **At level 3, an RV2 retransmission never rescues a failed RV0 frame (COP-129).** Probe: an RV0 frame then an RV2 frame of the same payload and `seq`, AWGN, fresh `StreamingReceiver`, 30 seeds per point. At 1, 2 and 3 dB, RV0 alone failed 29, 24 and 11 times and the pair decoded 0 times at every point. At 3 dB, RV1 rescued 6 of 11 failed RV0 frames and RV3 rescued 7 of 11. SPEC §5.3 tells a sender to try RV2 first. Production sends only RV0 (Chase), so no shipped path is affected; it matters to a transmitter that cycles RV. A lone RV2 frame also fails at L2, L3 and L6 (lone RV1-RV3 at L4, L5 and L7-L9), but at L4, L7 and L9 the RV0+RV2 pair combines. L5 and L6 left too few RV0 failures to measure. For these reasons the golden retransmission vectors cover L4 and L9 only. Not root-caused. See `BENCHMARKS.md`'s "COP-129: golden vectors" section. **COP-168 reproduced it on the real transceiver** (scratch paired probe in the COP-168 plan, not committed: 120 trials per row, `max_payload - 21` random bytes, 1200-sample tail, an independent channel draw per attempt; failed RV0 frames rescued by Chase / RV1 / RV2 / RV3): L2 Watterson Moderate 12 dB, 9 failures, 7 / 7 / 3 / 7; L3 Moderate 15 dB, 23 failures, 22 / 21 / 16 / 22; L4 Moderate 18 dB, 51 failures, 37 / 43 / 46 / 46; L3 AWGN 3 dB, 36 failures, 21 / 22 / 0 / 22; L4 AWGN 3 dB, 85 failures, 50 / 40 / 42 / 42. On that probe alone, COP-168's provisional `arq::RV_SCHEDULE` put RV2 last on every level; the measured per-level schedule has since replaced it, with RV2 last only at levels 1–2 and second at levels 3–9. COP-168's release diagnostic now measures all six nonzero-RV orders after RV0, with paired Chase repeats and 400 failed initial frames per HF level. Its selected schedules do not beat Chase on first-retry rescue at levels 1 and 2, with margins of -0.25 and -6.75 percentage points. Levels 4 through 8 never reached the requested 25–35% calibration FER in the sampled -10 through 50 dB range; those comparisons use the closest measured operating points. See BENCHMARKS.md "COP-168 PHY HARQ schedule" for calibration, Wilson intervals and discordant pairs. This does not resolve the RV2 root cause or demonstrate session goodput.
- **A mixed-profile session is raw only when its compressing station is updated (COP-274, COP-300).** Since COP-300 coppad and the library `Link` advertise the CONNECT `compression` bit from their engine and send every session frame raw when the negotiated bit is clear (SPEC §15.5), so an `HF_STANDARD` station and an `HF_ROBUST`, `EMERGENCY` or default library station exchange session data intact, at the airtime of raw frames (2,000 uppercase bytes take 3 frames instead of 2). Before COP-300 the same pair connected (COP-274 sends the handshake raw) and then failed: the first data frame of 2,000 uppercase bytes went on air as a 936-byte envelope starting `0xFE`, the `HF_ROBUST` host received those 936 bytes as mail, and the session stalled because the frame never ACKed. Residual gaps: a compressing peer from before COP-300 ignores the negotiated bit and still hands a compression-off host the envelope of every frame it shrinks; two compressing stations where only one is updated negotiate the bit clear (the older one advertises it clear) and forgo compression in that session, while the older station keeps compressing toward the updated one, which decompresses it; sessionless frames have no negotiation and still follow each station's own configuration (SPEC §15.5 consequence 1). Stations must still share a profile.
- **Decision 4's block-ACK cadence (Phase 3 Task 2) was never implemented.** The plan called for batching ACKs to once per received burst boundary or every 2 frames rather than one ACK per decoded frame; this sub-decision has no corresponding code (confirmed via grep across `arq.rs`/`transport.rs`) — every decoded frame still triggers its own ACK today. Does not compromise correctness (more ACKs than strictly necessary is airtime-inefficient, not incorrect), but is a real, previously-undocumented gap against the plan's literal text. See `docs/adr/008-phase3-system-layer.md` (decision 4)
- **Engine throughput benchmarks (COP-131) use a fixed 32-byte uncompressed payload and ideal clean loopback.** `cargo bench --bench throughput` covers levels 1–9 with level-derived HF/VHF routing. Its CPU processing latency and throughput depend on the host. Ideal frame goodput divides verified payload bits by encoded audio airtime; it excludes channel losses, ARQ, turnaround and session overhead and is not RF validation or a maximum-capacity figure. The channel benchmark limitations below still apply. See `BENCHMARKS.md`'s “Engine processing and ideal frame goodput” section.
- **The Phase 3 benchmark program (Task 8: `milstd`, `session`) does not clear its own acceptance targets, and both gaps are honestly measured rather than hidden.** `milstd` (`cargo run -p coppa-bench --release --example milstd`) passes 0 of 27 MIL-STD-188-110-style operating points, even with a generous +12 dB margin over the reference SNR — root-caused to the ladder's borrowed reference SNRs not transferring onto Coppa's own measured thresholds on any channel, including Good (not a fading-specific bug, though the already-tracked Watterson-Moderate/Poor channel-estimation gap below is a real, additional contributing factor for those specific rows). `session` (10-minute simulated ARQ sessions via the real `ArqTx`/`ArqRx` state machines) completes drop-free on only 3/5 Good, 0/5 Moderate, and 0/5 Poor sessions against a "zero drops on good/moderate" target — root-caused to level 2's real Good-preset FER not being zero even above its nominal threshold (~8-12% at 12 dB, ~2% by 18 dB), so a sustained low-SNR ramp trough can exhaust the ARQ's bounded retransmit budget on a non-trivial fraction of trials (not an ARQ state-machine bug). Level 9 (64-QAM 2/3) separately shows an unusually high, steep, and strongly seed-dependent AWGN SNR requirement (a real waterfall, not an SNR-independent floor, per a corrected re-measurement) that never converges at all under any tested Watterson fading up to 54 dB — worth its own future investigation. See `BENCHMARKS.md`'s "Phase 3 Task 8" section and `docs/adr/008-phase3-system-layer.md` (decision 9) for the complete, twice-corrected diagnosis. **UPDATE (2026-07-26): the AWGN-side half of this — the "steep, seed-dependent waterfall" — is FIXED, and was never a real codec/PHY limitation.** Root cause: `coppa-bench`'s `run_scenario`/`run_trial` hardcodes every synthetic trial's `seq_num` to `0` and reuses one `CoppaTransceiver` across an entire ascending SNR sweep; `CoppaTransceiver`'s IR-HARQ receive-side LLR accumulator (Phase 3 Task 3) only evicts on a successful decode, so any trial that genuinely fails at a low-SNR sweep point (expected and correct) left its accumulator un-evicted, and the next unrelated random-payload trial at the same seq got its LLRs added on top of that stale buffer — corrupting every later trial at that seq for the rest of the sweep, including ones at much higher SNR that should trivially decode. This exactly explains the reported seed-dependence (how much low-SNR contamination accumulates before the sweep reaches a genuinely-clearing SNR) and why it was invisible on levels 1-6 (their low real thresholds mean the first successful decode evicts the buffer before much poison accumulates). Fixed by unconditionally evicting each trial's HARQ buffer after every `receive()` call in `run_trial` regardless of outcome (`crates/coppa-bench/src/runner.rs`), with a regression test (`ascending_sweep_low_snr_failure_does_not_poison_later_high_snr_trials`) that reproduces the bug pre-fix. Re-measured AWGN ladder (400 trials/point, same sweep): level 9 now clears **both** FER≤10% and FER≤1% cleanly at **21.0 dB**, no residual floor (previously "18.0 dB / never, ~1-1.25% floor to 30 dB"); level 10 similarly tightens to 24.0/24.0 dB (previously 24.0/27.0 dB). **The Watterson-fading half of this bullet is NOT fixed by this and remains a real, separate, confirmed-still-open limitation**: re-measuring level 9 post-fix under both Watterson Good and Poor (200 trials/point, 6-30 dB) still shows it never clearing FER≤10% on either preset (peak goodput 330 bps Good / 132 bps Poor) — this is a genuine fading-specific gap, not a rehash of the AWGN bench bug, and the "worth its own future investigation" framing above still applies to it specifically. **UPDATE (2026-07-26, same day, follow-up task): `milstd` and `session` themselves have now been re-run against this fixed harness and re-baselined.** `milstd` (which calls `run_scenario`/`run_trial` directly and was therefore fully in-scope for the fix above) still passes 0/27 operating points at the literal reference SNR and 0/27 even at +12 dB margin — the ladder-mismatch diagnosis is unchanged — but the underlying per-cell FER numbers improved on nearly every row, most visibly at moderate/poor for levels 5-10 (e.g. level 6 poor 100%→71%, level 9 poor 100%→93%, level 10 poor 100%→97%). `session` (which manages its own `CoppaTransceiver` per session and never calls `run_trial`/`run_scenario`, so this specific fix does not apply to it directly) nonetheless also produced different numbers on re-run — Good drop-free sessions 3/5→2/5, Moderate avg goodput 363.1→1039.2 bytes/min — traced to a second, separate, already-landed fix (`4761faf`, PR #42) that changed the default Kalman payload equalizer's LLR/noise output (`TrackedTaps::equalize`, previously fed the decoder posterior tap-covariance variance instead of the intended fixed observation-noise floor) for every level's default decode path, not just `milstd`'s. Both fixes were already on `main` before this re-run; their individual contributions were not isolated (out of scope for a pure re-baseline). `session`'s acceptance verdict is unchanged (NOT MET — Good still drops on some trials, Moderate/Poor still drop on all 5). See `BENCHMARKS.md`'s "Phase 3 Task 8" section for the full fresh tables.

  **UPDATE (2026-08-05, COP-4):** The level-9 Watterson limitation is now instrumented rather than
  attributed to a physical 64-QAM ceiling. A corrected modulation-aware per-frame diagnostic shows
  LDPC non-convergence dominates and errors concentrate more strongly on high-noise-variance
  carriers. A 300-trial profile/CP matrix finds no arm clearing FER≤10% through 36 dB, but a
  perfect-CSI bound admits 91.6% of Watterson-Good frames at 30 dB (95% CI 88.84–93.73%) versus
  15.0% real decode success (95% CI 11.40–19.48%). This proves implementation headroom in
  fade-diversity/FEC coverage; it does not justify a profile-routing change. See BENCHMARKS.md's
  "Level 9 Watterson fading diagnosis (COP-4)" section.
- `coppa-channel` models AWGN + a two-tap Watterson/ITU-R F.1487 HF channel (Rayleigh taps, Gaussian Doppler) plus an `ssb_filter` helper emulating a realistic 300-2700 Hz SSB rig audio passband. The sinusoidal `fading()` helper is AGC-test-only. COP-132 adds synthetic impulsive noise, clipping, block AGC tracking stress and frequency tilt coverage through the `impairment_transfer` diagnostic; see `BENCHMARKS.md`, "Synthetic transfer impairments". These presets do not model physical rig/ALC behavior or group-delay ripple.
- The waveform occupies a realistic ~300-2700 Hz SSB passband (carrier offset + in-band Newman-phase preamble) with TX section leveling/bandpass conditioning and a streaming O(1) preamble sync detector (`SyncDetector`, ~0.008x realtime on the noise-only streaming example — BENCHMARKS.md, "COP-285 sync confirmation cost") — see `docs/adr/003-phase1-waveform-break.md`. This is a wire-format break from earlier waveform revisions; old and new are not interoperable
- The LDPC layer is a single 5G-NR-style BG2 mother code (Zc=176 lifting, `crate::fec::ldpc::NrLdpc`) shared by every speed level, rate-matched down per level via a circular buffer (`rate_match.rs`) instead of switching between nine separate per-rate 802.11 QC-LDPC codes — see `docs/adr/005-nr-bg2-ldpc.md`. Level 10's nominal code rate moved from 7/8 to **5/6** as part of this change (the audited `k_used` table). This is a wire-format break: frames encoded with the pre-this-change codec are not decodable by the new one, and vice versa, old and new are not interoperable — same pattern as the Phase 1 waveform break above. Two measured gaps from that change's own acceptance targets are kept open rather than hidden: (1) the coding gain at matched rate/block-length is real but smaller than the density-evolution-based prediction (measured +0.5 dB at level 2 isolated-FEC-layer AWGN vs. a predicted ~1.8 dB; a direct layered-vs-flooding A/B on identical trials ruled out a decoder-schedule bug, so this is believed to be a real finite-length effect, not investigated further); (2) the corrected warm, realistic-payload CPU instrument measures 1.48–4.33x the old codec: levels 1/2/3/4/5/6/7/9/10 measure 1.48/3.45/1.69/2.29/4.33/3.34/2.54/3.66/2.80x. Levels 1/3/4/7/10 meet the accepted ≤3x budget; levels 2/5/6/9 do not. The improvement from the older published 3.5–9.5x range is predominantly a measurement correction (allocator warm-up plus realistic pinned-payload input), not a code-driven multi-fold speedup. Levels 5 and 9 (old-codec rate 2/3) are tied within run variation at roughly 4.1–4.3x. A scalar extrinsic-scratch/scale-hoist follow-up regressed and was reverted; COP-291 then restructured the decoder's inner loops so the compiler vectorises them, with every output bit, iteration count and convergence flag unchanged; reusing a scratch message array measured no effect on x86-64 (-1.4% on a failing frame, +0.5% on a clean one) and was not adopted (`docs/benchmarks/2026-12-28-cop-291-ldpc-decoder-cpu.md`). See `BENCHMARKS.md`'s "COP-6 LDPC decode CPU" section.
- The frame header is soft-decoded (per-bit LLRs, full 4096-codeword Golay ML + CRC-assisted list-2, Phase 2 Task 2), a clean, verified improvement over the old hard-decision header — but the plan's original acceptance figure ("≥25 percentage points header-decode-rate gain, soft vs. hard, at 200 seeds of watterson-poor, 8 dB") was not achievable and was honestly re-derived: Task 1/7's estimation work (already merged before Task 2 started) had already made hard-decision header decoding fairly robust at 8 dB, leaving only 5-7 points of headroom. The real, reproducible gap is 6-8 percentage points at a lower SNR (~3 dB), before sync itself becomes the binding constraint
- Known-pad LLR pinning and exact max-log LLR scaling (Phase 2 Task 3) measure a real +3.0 dB gain at the FEC-isolated layer, but this gain is **invisible in a full end-to-end OFDM bench** at some operating points (e.g. `hf_standard`/level 2/short payload/AWGN) because OFDM sync, not LDPC convergence, is the sole binding constraint there — every measured frame failure at that operating point was `SyncFailed`/`HeaderCorrupt`, never `LdpcNotConverged`. Any future payload-side FEC improvement will not show up in end-to-end goodput/FER benchmarks until sync's own SNR floor is at or below the LDPC decode's floor — verify FEC-layer gains with an isolated (OFDM-bypassing) bench, not just the full pipeline
- **Watterson-fading regression on sparse-pilot HF profiles (`hf_standard`/`hf_wide`/`hf_narrow`, levels 1-4) — FIXED for levels 1-3, partially fixed for level 4.** Bisected to Phase 1 Task 5's `SyncDetector` anchoring sync timing on the first-arriving multipath tap rather than the strongest one; fixed by preferring the strongest tap unless it's more than half a cyclic prefix away from the first arrival (preserving the original anti-echo safety intent for delay spreads beyond anything this codebase's Watterson presets model). Levels 1-2 now match or exceed pre-Phase-1 Watterson-Moderate/Poor performance; level 3 is very close (within normal trial variance); level 4 (QPSK 3/4) improves substantially (peak goodput up from ~330-630 bps to ~555-1234 bps) but retains a real, smaller residual gap (72-76% of pre-Phase-1 peak goodput), now traced in historical ablations to a timing-backoff/interpolation interaction. See `docs/adr/004-strongest-path-timing.md`, BENCHMARKS.md's "2026-07 — Hotfix: sparse-pilot header Watterson-fading regression" section. [COP-134 causal diagnosis and fix plan](analysis/COP-134-fading-regressions.md) records paired timing/ramp controls. The limitation stays open pending current-head remedy validation.
- **Phase 2 channel estimation (Task 1 delay-domain estimator + Task 7 Kalman tracker) — a real, unresolved regression, shipped anyway.** Replacing `LinearInterpolationEstimator` with a delay-domain ridge-LS estimator (`crate::ofdm::delay_domain::DelayDomainEstimator`) regressed Watterson-Moderate/level 2's FER≤10% threshold from 18 dB to 24 dB (needed ≥1.5 dB *better*), root-caused to the estimator's frame-global coarse-delay reference not tracking real intra-frame drift (a per-window adaptive fix was built, tested, and reverted — it improved raw channel-estimate accuracy but let occasional low-SNR windows corrupt the LDPC-facing noise variance, making full-sweep FER *worse*). A Kalman/RTS tracker (`crate::ofdm::kalman_tracker::KalmanLagSmoother`) was pulled forward specifically to close this gap; it fixed one real bug (overlapping pooled-pilot windows double-counted as independent evidence) but a systematic sweep of its AR(1) forgetting coefficient across almost two orders of magnitude showed near-total FER flatness, and the final measured threshold is **30 dB** — worse than both the pre-Phase-2 baseline and Task 1's own regressed number. Believed to be a model-class mismatch (the intra-frame drift looks more like an accumulating phase/coarse-delay reference error than stationary Rayleigh amplitude fading, which an AR(1) tap-amplitude model doesn't represent), not a tuning problem — not fixed in Phase 2. See `docs/adr/006-phase2-parametric-estimation-nr-bg2.md` (decisions 1 and 3). **Two more attempts were built and measured (2026-07), both also shipped disabled, and the "model-class mismatch" theory above has since been falsified.** A `DriftTracker` (2-state random-walk Kalman filter tracking the coarse-delay reference per-window instead of once per frame) was combined first with fresh per-window `DelayDomainEstimator::fit` refits ("Replace," PR #41) and then with the existing AR(1) `KalmanLagSmoother` tap tracker ("Cascade," PR #42, which also fixed a real, separate bug: `TrackedTaps::equalize` was feeding the LDPC decoder Kalman posterior tap variance instead of genuine observation noise, unconditionally, applying to the default path too). Both measured Watterson-Moderate/level 2 FER≤10% at exactly **18.0 dB** — identical to each other despite different downstream mechanisms, still short of the 16.5 dB bar and a ~3 dB regression against the 15.0 dB baseline both started from. A follow-on investigation into why both landed on the same number found the theory that this is "an accumulating phase/coarse-delay reference error, not stationary Rayleigh amplitude fading" is very likely **backwards**: (1) this file's and `kalman_tracker.rs`'s own "amplitude-fading coherence time ~1-10s, much longer than one frame" assumption was never checked against `coppa-channel`'s actually-configured Watterson-Moderate Doppler spread (0.5 Hz, PSD sigma 0.25 Hz) — the channel's own verified autocorrelation formula shows a level-2 frame (1.365 s) decorrelates to ~10% by frame-end, not "much longer than a frame" at all; (2) a real-Watterson `LdpcNotConverged` failure-mode breakdown across 9-24 dB is SNR-*independent* (the signature of a hard fading-outage floor, not a fixable estimation problem), and a **flat single-tap channel** (where "stale coarse-delay reference" isn't even a coherent failure mode, since there's no multipath to have a delay reference about) at Moderate's real Doppler already produces FER comparable to or worse than the real 2-tap channel at low-to-mid SNR; (3) `DriftTracker`'s own per-window delay estimate was separately found to never converge/stabilize even at 24 dB on real Watterson-Moderate frames (unlike its clean AWGN-control convergence), because it's chasing a power-weighted average of two independently-fading taps — an inherently non-stationary quantity for a single scalar state. Net: all four attempts (Task 1, Task 7, Replace, Cascade) were very likely chasing a *symptom* of genuine Rayleigh amplitude fading — whose real coherence time is far shorter here than this codebase assumed — rather than its cause, which no phase/delay-reference correction can fix. **This closes the coarse-delay-reference line of investigation** — no further variant is planned. Untried candidate levers for whoever picks this up next: coherence-time/airtime reduction (shorter frames, e.g. the existing `hf_standard_short_cp` infrastructure) or fade-diversity interleaving, rather than further channel-estimation refinement. **UPDATE (2026-08-05): the first of those two is no longer untried — COP-2 measured short CP end-to-end under closed-loop rate adaptation** (full numbers in the `RateLoop` bullet above): a uniform CP change is one constant airtime divisor and therefore cannot move a *ratio* bar at all, but it is a real +16-19% absolute-goodput lever, and the evidence routes it as a **static (negotiated) HF levels-1-4 configuration** rather than as an adaptive control. It was measured for airtime/goodput, **not** against this bullet's own Watterson-Moderate/level-2 FER≤10% threshold, so whether shorter frames close *this* coherence-time gap specifically is still unmeasured. **Fade-diversity interleaving is now the one genuinely untried lever here.** See `BENCHMARKS.md`'s "Coarse-delay drift Kalman tracker," "Cascaded coarse-delay drift + AR(1) tap tracker," and "Fading root-cause investigation" sections, and `crates/coppa-bench/diagnostics/{drift_estimate_quality_diagnosis,regression_root_cause}.rs` for the measurement detail
- **Turbo re-estimation (Task 5) rescues frames on decode failure, but the benefit is heavily concentrated on low-order modulation.** One-round LDPC-aided re-estimation (soft virtual pilots from posterior LLRs, re-fit/re-demap/re-decode) rescues 21-50% of first-pass failures on level 2 (BPSK) under Watterson-Moderate/Poor (+6.0 dB at FER≤10% on Moderate), but only 1-2% on levels 5/6 (8PSK/16QAM) under Watterson-Poor. Plausibly connected to the still-open Task 1/7 estimation issue above (a first pass with overconfident wrong LLRs seeds virtual pilots with backwards-weighted confidence) but not confirmed.
- **16-QAM's fast soft demapper (Task 6) is allocation-bound, not arithmetic-bound.** The closed-form per-axis min-reduction replacement for `Qam16Mapper`/`Qam64Mapper::demap_soft` is 19-162x faster in raw arithmetic (verified against a brute-force oracle), and 64-QAM's full production-API call clears a ≥8x speedup target (28-34x). 16-QAM's full-API call only reaches 4.2-4.3x: both the old and new code pay an identical, fixed `Vec<f32>` heap-allocation cost (via the shared `ConstellationMapper` trait) that dominates at 16-QAM's smaller workload (4 bits × 16 points) — not something the closed-form replacement itself can fix without a cross-cutting trait-signature change affecting every modulation in `coppa-codec`
- **Phase 2's cumulative full-ladder re-baseline (Task 8) does not cleanly clear the phase's own acceptance bar.** AWGN is met and exceeded (level 4 +3 dB, level 7 +3 dB, level 9 +6 dB at FER≤10%; level 10 fixed from non-convergent to clearing cleanly), and the soft header's failure share on Poor is met in aggregate (4.3%). But watterson-poor/level 2's "≥+3 dB" bar and watterson-poor/level 6's "≥+1.5 dB" bar are both **not measurable as literally specified** — Poor is an irreducible-outage-floor channel where neither the pre- nor post-Phase-2 codec ever crosses 10% FER at either level. The underlying (non-threshold) FER curves show level 2 substantially better at every SNR (roughly halved at 30 dB), a real win the literal metric can't express, but level 6 shows no such gain (flat to marginally worse). Watterson-Moderate is a genuinely mixed cumulative result: levels 1-2 (BPSK) improve at FER≤10% (turbo re-estimation's concentrated benefit outweighing the estimator regression), but levels 3-6 (QPSK, 8PSK, 16QAM 1/2) show a **real regression at matched SNR** (e.g. level 6 at 30 dB: 10.25%→40.0% FER), while levels 7/9 (16QAM 3/4, 64QAM 2/3) improve consistently. A previously-unexercised CFO×level-4 interaction also surfaced: level 4 (QPSK 3/4) under a 40 Hz carrier offset goes from clearing FER≤10%/≤1% to never clearing at all (peak goodput −46%) — not caught by any single dev task's own bench gate. **This regression has since been investigated and FIXED**, root-caused to CFO-induced sync-timing jitter (a few hundredths to ~0.36 grid units) desyncing Task 1's frame-global `calibrated_bias` reference just enough to leak real energy into a spurious second delay-domain tap and corrupt the LDPC input LLRs — level 4's tight rate-3/4 margin is the first to lose convergence entirely. Fixed by `CoppaModem::bounded_coarse_delay` (`COARSE_DELAY_JITTER_BOUND = 0.15`, commit `5e7ba93`): clamping the per-frame correction to a small window restores clean convergence across the whole CFO band (FER→0.00) while costing no measurable regression against the Watterson-fading case this same code area previously broke (98.3-98.5% vs. 98.8-99.0% baseline header pass rate, within ~1.2σ of trial noise) — independently reverified safe under combined CFO+Watterson-fading conditions (commit `daf1d45`). See `BENCHMARKS.md`'s "2026-07 — Phase 2 (parametric estimation + NR BG2): cumulative re-baseline" section for the complete per-level, per-channel data, and `docs/adr/006-phase2-parametric-estimation-nr-bg2.md` for the full decision record. [COP-134 causal diagnosis and fix plan](analysis/COP-134-fading-regressions.md) reproduces the level-6 endpoints and isolates the historical estimator/equalizer replacement with a receiver-only rollback. The levels-3-to-6 limitation stays open pending current-head remedy validation. The fixed CFO interaction does not close it.
- **A `CoppaCore` engine reliably fails to decode any real frame after its first successful decode — found as a side effect of the CP-switch peer-negotiation work (2026-07-29), not fixed, not root-caused.** After a `CoppaCore` instance's `push_samples` successfully decodes one real, `CoppaCore::encode_bytes`-built frame, it fails to decode any subsequent frame at all — even a bit-for-bit-identical copy of audio a *fresh* engine decodes fine on its first try. This surfaced only as a side effect of removing a test workaround for the handshake-deadlock bug documented above; it has nothing to do with CP negotiation itself. Ruled out during diagnosis: CP profile mismatch, the CpControl/ArqTx reply path (reproduces with `arq_enabled = false`), audio-ring corruption (samples proven bit-identical), speed level, and compression/frame-type/content specifics. Does **not** reproduce with raw-`CoppaTransceiver`-built ("warmup"-style) frames decoded repeatedly on the same instance — only frames built via `CoppaCore::encode_bytes` trigger it on a second decode. Root cause not isolated further; the leading (unconfirmed) hypothesis is `StreamingReceiver` internal state not resetting correctly after a decode, in some content/config-dependent way. Tony was asked whether to pause and investigate immediately or continue and document as a follow-up, and chose the latter. **UPDATE (2026-08-01): this turned out to be two separate, unrelated bugs, one now FIXED.** A full 9-level ladder sweep of the exact repro found level-dependent behavior: levels 2, 4, 5, 9 show a spurious sync artifact but still decode anyway; levels 1, 3, 6 are clean; levels 7 and 10 hard-fail, via two structurally different mechanisms. **Bug A (VHF levels 5-10, root-caused and fixed):** `select_ofdm_profile` routes every speed level >= 5 to `vhf_wide()` (`cp_samples = 60`, no TX bandpass filter), unlike `hf_standard()` (`cp_samples = 300`, has one). `SyncDetector`'s `local_peak_abs.saturating_sub(TIMING_BACKOFF)` timing-anchor computation silently saturates to 0 whenever a frame's preamble sits at buffer position 0 — true of every existing clean-loopback test AND of `CoppaModem::measure_bulk_bias`'s one-time calibration frame, but never true of a real received frame (which always has some nonzero leading margin except literally the first sample of a session). This desynced `calibrated_bias` from what real VHF decodes actually needed, breaking LDPC convergence — not really a "second decode" bug at all, just one that happened to only reproduce past a session's first frame. `TIMING_BACKOFF` itself was correct and unaffected; a CP-proportional-scaling attempt was tried first and disproven. Fixed by guaranteeing a fixed leading-silence margin before every `SyncDetector` call at all three real production consumers of `calibrated_bias` (`measure_bulk_bias`, `demodulate_frame_impl`, `StreamingReceiver::header_peek` — the third found only via full-suite testing). Two earlier fix attempts each looked fully green in isolation before `phase_c_loopback`'s Monte Carlo FER sweep and `coppa-cli`'s `rx_golden` suite caught a real regression — see the "Phase 2 Task 4 alpha-calibration process" bullet above for why this project treats that pattern as expected, not exceptional. Independently reviewed: the reviewer reproduced the exact `LdpcNotConverged` failure on the pre-fix commit and confirmed the VHF-only gating never touches HF's path. See PR #69 and `docs/analysis/2026-08-01-vhf-timing-backoff-fix-report.md` for the full investigation. **Bug B (originally described as "HF level 7," still open) — fully root-caused at the mechanism/line level 2026-08-01; the "HF level 7, payload-size" framing above is WRONG and retracted.** A spurious second sync candidate appears inside the inter-frame silence gap (garbage CFO, low cross-correlation), consuming buffer margin before the real candidate is reached — that mechanism-class description was right, but the diagnosis of *what triggers it* was not: it was never HF (`select_ofdm_profile` routes every speed level >= 5, including 7, to `vhf_wide()`, same as Bug A), and it is not payload-size-dependent — a fine-grained gap sweep (0-300ms, 2ms steps) at a fixed small payload size showed levels 5 and 7 failing deterministically inside narrow, periodic gap windows (level 5: ~30ms period; level 7: ~40ms period) while levels 6, 9, 10 never fail. **Confirmed root cause via direct instrumentation** (temporary, reverted `eprintln!`s in `StreamingReceiver::push_samples`/`SyncDetector`): at level 7 with a 30ms gap, a spurious-but-`CONFIRM_THRESHOLD`-passing candidate lands at `frame_start=10591` (CFO ~12 Hz, confirm_xcorr ~0.55); `header_peek` correctly fails to decode a header there, and the recovery path's deliberate one-symbol skip (`resume_from = start + symbol_len`, documented as "resume right after just the first symbol, not the whole buffered header window") computes `resume_from = 10591 + 1020 = 11611` — one single sample past the real frame2 candidate at `frame_start = 11610` — so the real candidate is dropped by the `< resume_from` staleness filter and permanently lost. The bug is that this one-`symbol_len` skip is only safe when there's at least a full symbol of margin before the next real candidate; whether that holds depends on the exact gap length and frame content (both measured to matter), which is why it's periodic and content-sensitive rather than payload-size-dependent. **Not yet fixed** — a fix needs design (e.g. don't drop an already-queued higher-confirm_xcorr candidate purely on `resume_from` staleness, or bound the skip to strictly less than the distance to the next queued candidate) plus its own regression coverage. Whether HF profiles (levels 1-4) or the originally-flagged "spurious but still decodes" levels (2, 4, 9) share this same mechanism is unconfirmed — only VHF levels 5/6/7/9/10 got the fine-grained sweep. See memory `coppa-streaming-receiver-second-decode-bug` for the full trace. **UPDATE (2026-08-01): FIXED.** `StreamingReceiver::advance_resume_from_past` (`crates/coppa-protocol/src/modem/streaming.rs`) now clamps the post-header-failure `resume_from` skip to stop at (not past) the `frame_start` of any already-queued later candidate, closing exactly the one-sample (in the traced case) overshoot described above, at all three call sites that previously set `resume_from = start + symbol_len` unconditionally. Regression coverage added at `crates/coppa-engine/src/engine.rs`'s `second_frame_survives_spurious_tail_candidate_at_level7` — deliberately exercises the real `CoppaCore::encode_bytes` -> `push_samples` path rather than `coppa-protocol`'s lower-level primitives, since a raw `CoppaTransceiver::transmit`-built frame was tried first and does not reproduce the failure (content differences from `encode_bytes`'s own framing/compression evidently matter to whether the spurious candidate lands in the fatal window) — verified to fail on the pre-fix code and pass on the fix by temporarily reverting just the clamp and re-running. Full `cargo test --workspace --features cpal-backend,websocket`, `clippy -D warnings`, and `fmt --check` all clean. Whether this same mechanism also explains the original ladder sweep's "spurious but still decodes" levels (2, 4, 9), or affects HF profiles, remains unconfirmed — not re-swept as part of this fix.
  **COP-294 update (2026-12-24):** COP-294 found a third, later cause of streaming loss on VHF: COP-128's CFO hypothesis arg-max confirmed about half of clean frames at a ±94 Hz alias on a long-lived receiver. COP-294 fixed it (see the CFO acquisition bullet above).
- **The Morse (CW) ID (COP-84, 2026-11-02) follows only a DISCONNECT frame this station sends.** With `[station_id] cwid` on (`"always"`, or `"host"` after a host's `CWID ON`), coppad appends its callsign in Morse to the DISCONNECT frame of each session it ends. There is no closing ID after a remote disconnect, `ABORT`, a session timeout, `TUNE`, a beacon or sessionless data, so the general closing ID for every transmission that `docs/reviews/2026-09-05-product-ux-market-review.md` (H-152) asks for is still open. coppad skips the CW ID with a `WARN` when the frame plus the ID would overrun `[radio] max_tx_duration_s` less 2 s. While the ID keys, this station cannot hear: the peer hears the DISCONNECT frame first, so a peer that transmits at once (a call back right after its `DISCONNECTED`) is lost for the ID's airtime, about 4.7 s for a 6-character call at 20 WPM, and the ID's 7-unit silent lead-in can read as a clear channel to a busy gate. `crates/coppa-daemon/tests/pat_vara_session.rs` waits for the ending station's `PTT OFF` before its reverse call for this reason. `cwid_wpm` is capped at 20 WPM, the 47 CFR 97.119(b)(1) limit, for every station, not only US ones. VARA's own `CWID` semantics were not confirmed from a primary source; coppa's reading comes from Pat's driver, which sends `CWID ON` on every start. No real radio was keyed; the tests check the generated samples and the keyed audio buffer. See `docs/OPERATING.md`'s "Morse (CW) ID at session end".
- **Host rig control (COP-84, 2026-11-02) is VARA-command-port only and blocks the event loop.** `FREQ [hz]` and `MODE [name]` exist on the VARA command port only; the WebSocket API, the ARDOP command port and the C FFI have no frequency or mode control. coppad calls rigctld synchronously on its event loop, as it does for PTT, so a dead rigctld stalls the loop for up to about 4 s per query and about 6 s per set. Sets are off by default (`[radio] host_rig_control = false`) because the command port is unauthenticated and any local program can send it a line (web pages are refused since COP-269; see the WebSocket bullet above). A host can set only `USB`, `LSB`, `PKTUSB` and `PKTLSB`, and `RadioMode::Digital` in `coppa-radio` still means `PKTUSB`. Nothing ran against a real hamlib `rigctld` or radio; the tests use a fake rigctld. See `docs/OPERATING.md`'s "Rig frequency and mode from a host (FREQ, MODE)".
- **FX.25 tests prove byte-error correction, not noisy-audio gain (COP-114).**
  Tests decode the untouched clean Direwolf 1.7 fixture from input sample 0,
  since COP-113's recovered symbol clock. The damaged derivative is
  independently rendered at a symbol boundary. These prove byte-error
  correction and wire interoperability, not general noisy-audio gain. See
  `docs/testing/tnc-fx25-direwolf.md`.
- **The `session` bench hands the receiver bare frames, so its level-2 frames lose their last OFDM symbol (COP-118, 2026-11-02).** The HF RX bandpass delays a frame by 300 samples, so `demodulate_frame` on a buffer cut at the frame's last transmitted sample cannot read the final OFDM symbol. A copy of `CoppaTransceiver::receive`'s chain (RX bandpass, then `CoppaModem::demodulate_frame`) returned 1936 of 1944 level-2 payload symbols for a bare clean frame and 1980 with a 1200-sample tail (the report's `CHECK bare-frame symbols` line), so `crates/coppa-bench/examples/session.rs` decodes every frame with 8 coded bits erased. Other levels and other benches were not measured. Found while measuring fade-diversity prototypes; see `docs/analysis/COP-118-fade-diversity.md`.
- **CM108/CM119 HID PTT (COP-52) has been tested only against a regular-file stand-in.** `ptt_method = "cm108:<hidraw-path>[:<gpio>]"` writes Direwolf's 5-byte report layout to a Linux hidraw node. It is Linux only, does not find the node from the audio device, and does not read the pin back. Nobody has keyed a real AIOC, Digirig Lite or DRA with it, or checked the guardian's release on one after `kill -9`.
- **`ptt_invert = true` with serial PTT is refused at startup (COP-52, COP-144).** Inverted serial PTT would hold DTR or RTS asserted for RX and deassert it for TX. `docs/OPERATING.md` ("What releases PTT") relies on the operating system deasserting both lines when it closes the port, so once coppad exited, by any path including SIGTERM, an inverted line would sit at its TX level, and the PTT guardian does not cover serial PTT. The owner chose to refuse the combination (COP-144, option A): coppad exits with an error that names the hazard. An active-low rig needs gpio or cm108 PTT. The keyed-after-exit hazard follows from that close behaviour and has not been measured on hardware.
- **Health and mDNS discovery cover startup state and one Linux host (COP-140, 2026-11-02).** `GET /health` on the WebSocket port reports the startup verdict, the same one that logs `Daemon ready` or `Daemon running degraded`, except that three consecutive failed key-down attempts change it to HTTP 200 `{"status":"degraded","fault":"ptt"}`. Successful release retries do not clear that fault; the next successful key-down restores the startup verdict. There is no idle PTT probe, so rigctld lost after startup is detected only at a key attempt. A build without `cpal-backend` logs `Daemon ready` and reports `ok` although it moves no audio. The route exists only where the WebSocket listener exists (`--features websocket` and `[host] websocket_enabled = true`); elsewhere a probe gets "connection refused". The mDNS name is fixed at `coppad.local.`; a second station on the same LAN is renamed by `mdns-sd`'s RFC 6762 conflict handling (for example `coppad-2.local.`) and the daemon logs a WARN, but no real conflict was staged in testing, so the rename is read from `mdns-sd`'s source, not observed. Only the WebSocket port is advertised (`_coppa._tcp`); the VARA-style, ARDOP and KISS ports are not. When the event loop stops, cleanly or with an error, the daemon unregisters and sends goodbye packets; a process that is killed or crashes does not, and peers keep the records until their TTL expires. mDNS was verified only between two processes on one Linux host, over IPv4; no IPv6 advertisement, macOS, Windows, second physical host, Avahi or `dns-sd` tool, or phone client was tested. A Linux client resolves `.local` only with nss-mdns (`getent hosts coppad.local` fails without it). A dead audio stream no longer leaves `/health` reporting `ok`: since COP-304 a lost audio device ends the process (exit status 1), so the probe fails to connect.
- **A lost sound card ends coppad, verified only in process (COP-304, 2026-12-25).** No real USB card was unplugged under test; the chain from a failing source or sink to the event loop's stop, PTT release and error is proven with fake devices in `coppa-daemon`'s unit tests, and the exit status 1 is the existing error path. That cpal's ALSA host calls the error callback with `DeviceNotAvailable` and then ends the stream thread on an unplug is read from cpal 0.18.1's source, not observed. A `DeviceChanged` on macOS or Windows (the default device changed) also ends coppad, which was not tested on either. The KISS TNC exits the same way since COP-330 (next bullet). A backend that gives no usable playback timestamp (`crates/coppa-audio/src/playout.rs` fails the stream when the callback-to-playback delay is missing or over 10 s) now makes coppad exit and restart repeatedly instead of silently never transmitting.
- **A lost sound card ends the KISS TNC, verified with fake devices and an ALSA fault shim (COP-330, 2026-12-29).** `coppad --tnc` and `coppa tnc` log `Audio device lost; stopping the TNC so its supervisor can restart it`, release PTT if a frame is keyed or queued, and exit with status 1. Unit tests in `coppa-daemon` drive the TNC's workers with a failing fake source and sink. On the real binaries, an `LD_PRELOAD` shim returning `ENODEV` from `snd_pcm_readi` or `snd_pcm_writei` over ALSA's null device made both exit 1 within 0.1 s of the fault, and an `EPIPE` xrun left them running. No real USB card was unplugged. The 10 s exit bound assumes the PTT backend answers: a stalled rigctld's 2 s timeouts run before the 5 s exit grace starts, because PTT release comes first. No packaged unit runs the TNC, so its restart depends on a supervisor the operator supplies (`docs/TNC.md`). macOS and Windows were not tested.
- **KISS framing is fixed for split TCP reads; nonzero ports remain unsupported (COP-138, COP-148).** The server uses a streaming decoder that holds a partial frame until `FEND`, including an escape split across reads, and since COP-148 the standalone `kiss_decode` API returns only frames closed by `FEND` instead of its historical buffer-end behavior. Regression tests in `crates/coppa-host/src/kiss.rs` cover every split of a 200-byte payload, byte-at-a-time delivery, both escape sequences, shared delimiters, EOF and the 64 KiB pending-byte bound. TCP handler tests observe the TX channel; no RF or audio verification was performed. Data frames with a nonzero KISS port nibble are still dropped, as reproduced by COP-76. Since COP-276 the TNC follows TXDELAY, persistence, slot time and full duplex on port 0 (see the channel-access bullet below). See `docs/HOST-API.md` for the host contract.
- **KISS datagrams on OFDM are bounded, unacknowledged broadcasts (COP-138).** One KISS frame is one uncompressed MAC Datagram frame, with no fragmentation or retry. Maximum payloads at levels 1-8 are 434, 922, 922, 1410, 1250, 922, 1410 and 1250 bytes. Full 500-byte Reticulum packets require level 2 or above. The newest packet is dropped when eight wait. Sessions and handshakes refuse datagrams and discard the queue. With `sessionless_tx_enabled` and `arq_enabled` together, datagrams may key between a sessionless ARQ frame and its ACK. Old stations hand unknown type-9 frames raw to VARA-style and ARDOP data clients. The real RNS loop with the default audio ring delivered both 300-byte payloads but logged input overflow while the sender's pre-COP-258 inline encoder blocked its event loop; the harness and setup guide use `buffer_size = 131072`. No RF, fading, collision, multi-hop or HF Reticulum timer assessment has been performed. See [RETICULUM.md](RETICULUM.md).
- **The 9600 baud G3RUH demodulator is a bank of five fixed-phase decoders without symbol-timing recovery (COP-116).**
  The committed 100-frame 10 dB fixture delivers 100 frames, matching Direwolf.
  In the planning prototype, individual banks delivered 57–64 percent and their
  union delivered 100 percent on the prototype fixture. The Rust-noised fixture
  is separately pinned; the per-bank figures were not remeasured on it.
  Identical frames less than 150 ms apart are delivered once on the 9600 path.
  Clock drift and RF performance remain unmeasured. See the
  [measurement record](testing/tnc-direwolf-g3ruh-9600.md).
- **TNC channel access: what the busy flag still misses (COP-276, COP-299).** KISS and AGWPE frames and digipeater repeats wait for a clear channel. The flag combines the packet receivers' carrier detect with the spectral BusyGate. On modulator audio, carrier detect starts after 32 ms at the AFSK receiver (45 ms as published in 1024-sample blocks), or 6 ms at the G3RUH receiver (24 ms as published). The spectral detector still holds the flag until about 268 ms after a packet of at least 250 ms ends. Lead-ins shorter than 5 flags at 1200 baud, 7 flags at 9600 baud, or 3 IL2P bytes are seen only by the spectral detector. An IL2P packet with a header that fails to decode loses carrier about 160 ms after its lead-in; the spectral detector covers it after about 237 ms. Bit errors can make G3RUH carrier drop mid-body: at the two weakest measured noise levels, 19 of 20 and 17 of 20 packets held through the body. The spectral detector covers packets longer than 250 ms. On 10 minutes of white noise, false busy was at most 0.03 percent at 1200 baud and zero at 9600 baud over three seeds. On SSB-filtered noise the spectral detector read busy 99.95 percent of the time, while carrier detect read busy 0.004 percent; a follow-up ticket covers this latch. A host frame held by that reading drops after 60 s. If input audio stops, the busy flag clears after 500 ms; while input is stalled, frames key without a real channel test. Receive audio containing this station's own transmission can delay its next frame. The receiver cost on x86-64 did not change beyond run-to-run spread. All measurements used virtual-clock modulator audio or synthetic noise; no RF or real-radio check was made.
- **Listening is one daemon-wide switch, and WebSocket clients do not see pending inbound attempts (COP-76, 2026-11-02; COP-270, 2026-12-24).** Since COP-270 a WebSocket client turns listening on or off with the `listen` request (the dashboard's `Listen` switch sends it), and `[host] listen_on_start = true` starts coppad listening. What stays true: listening is one switch for the whole daemon, not per client, and the last host to change it wins. A value set by a host or the dashboard lasts until coppad restarts, which returns to `listen_on_start`; a SIGHUP reload does not change it, because `listen_on_start` is restart-only. With no callsign set (`[engine] callsign` or a host's `MYCALL`) nothing is answered, even while listening. WebSocket clients get `listening` and `session` messages but are not told about pending or cancelled inbound attempts (`PENDING`, `CANCELPENDING`). A WebSocket `connect` refused because another session holds the link now gets an `error` with the request's `id` that names the station holding it; the COP-270 research reproduced that refusal as silent (an `ack` and nothing else) before the fix. If the link is taken between the WebSocket task's check and the daemon's dial, the client gets the `ack` and then the same `error` without an `id`. All of this is measured with in-process two-station tests in `crates/coppa-daemon/src/event_loop/tests/listen.rs` and with the real binary in `crates/coppa-daemon/tests/cli.rs`, not on the air. See `docs/HOST-API.md`.
- **Operator dashboard (COP-83, 2026-11-02).** The page at `GET /` on the WebSocket port sets a speed level, keys TUNE and shows PTT, BUSY, S/N and event-loop liveness, with these gaps: the waterfall, RX level meter, S/N, BUSY and CFO need a `cpal-backend` build with live audio, so a headless daemon shows only their empty states; the heard list holds session peers and decoded station-ID beacons, and is still not "all RF activity" (frames that fail to decode and non-coppa signals never appear); `ack` means accepted for processing, and a refusal the daemon makes later (an invalid `MYCALL`, a level the engine rejects) shows only as a WARN line in the log pane; a TUNE cannot be stopped early (it ends after its `seconds`, at most `max_tune_s`); `status` carries the last S/N without its arrival time, so after a reconnect the S/N card shows no age until the next frame decodes; a manual speed level is not persisted and is forgotten on restart; pinning a slower level mid-session raises the session link's RTO floor but never lowers it again for that session, and a segment already in flight that no longer fits the new level's budget spends its retries without playing (COP-38 D7) until the fade hold or a link failure, so change levels between sessions where possible; the page's 14 contract tests in `crates/coppa-daemon/src/web/mod.rs` run in CI's `--lib` run, but `tests/cli.rs`'s real-binary page test is compiled out under `cpal-backend` in `ci-full.yml`; the one real-browser check is `crates/coppa-daemon/tests/dashboard_touch.rs` (COP-122), which runs headless Chrome at 390 px in `ci-full.yml`'s `test-full` job and checks that every control on the Station tab and the tab bar is at least 44 x 44 px, stays inside the screen and answers a touch tap (the Chat tab's controls are not measured); the page has not been tried on a physical phone, in Safari, or with real `.local` resolution in a browser. See `docs/OPERATING.md`'s "Operator dashboard".
- **Dashboard chat (COP-121, 2026-11-08).** The Chat tab and the WebSocket `chat` request send text to the session peer with a delivery receipt (SPEC §23, ADR-013), with these gaps: `Delivered` means the peer coppad's ARQ acknowledged the last frame of the message, not that anyone read it, and there are no read receipts; there is no per-message timeout, so a message on a dead link stays `Sending…` through the retry budget and the COP-68 fade hold (about 3 minutes plus up to 3 more) and turns `Not delivered` only when the session ends; history is the last 100 messages in memory, lost when coppad restarts (ids start again at 1); chat needs coppad 0.11.0 or later with the `websocket` feature and `[host] websocket_enabled = true` on both stations, and the library `Link`, the C FFI and the VARA, ARDOP and KISS ports have no chat; the order between `send` data and `chat` messages is not kept, and queued chat can delay host data by up to 32 messages of 518 bytes; the receipt depends on one segment in flight (`SESSION_ARQ_WINDOW = 1`); the called station must be listening (its dashboard's `Listen` switch, `[host] listen_on_start`, or a host's `LISTEN ON`); ping and SNR exchange over a session are not built, and session file transfer has its own gaps (see the COP-280 bullet below). See `docs/OPERATING.md`'s "Chat" and "The Chat tab".
- **Session file transfer (COP-280, 2026-12-23).** The WebSocket `file_offer`, `file_accept`, `file_decline` and `file_cancel` requests send one file to the session peer with progress, a final state and a SHA-256 check (SPEC §23.9, ADR-016), with these gaps: a file is at most 64 KiB (65,536 bytes), only one file each way can be in progress at a time, coppad saves nothing to disk, and a transfer cut off by a dropped session cannot resume; a finished file goes once, in the `file_complete` push, to the WebSocket clients connected at that moment, and coppad keeps no copy, so a client that connects later never sees it; any connected WebSocket client can accept, decline or cancel an offer, and the first answer coppad processes wins; the sender's `delivered` means the peer's coppad acknowledged every byte and comes before the receiver's SHA-256 check, so a mismatch shows only on the receiving station; file data gets no session-compression gain, because coppad pulls DATA records to fit the uncompressed segment budget; a coppad from 0.11.0 to 0.21.0 negotiates chat but skips file records silently, so the sender learns of it only when the 120 s offer timer ends as `unanswered`; SHA-256 detects accidental corruption and does not authenticate the sender; the library `Link`, the C FFI and the VARA, ARDOP, KISS and AGW ports have no file transfer; the two-station tests run on the repository's simulated audio, not over the air, and no two separate `coppad` processes or real radios were tried. See `docs/OPERATING.md`'s "Files".
- **`coppa-protocol`'s `Session`, `ArqTx` and `CpNegotiator` compile for `wasm32-unknown-unknown` but cannot run there (COP-90, H-136).** Before COP-90, `Session::new` read the clock itself, and a Node 24 probe of a `wasm32-unknown-unknown` `cdylib` trapped with `RuntimeError: unreachable` on the first `Session::new` call. Since COP-90 every `Session`/`SessionManager` method that needs the time takes `now: std::time::Instant`, like `ArqTx` and `CpNegotiator` already did, and `crates/coppa-protocol/clippy.toml` bans `Instant::now`/`Instant::elapsed` in the library, so the crate itself never reads the clock. The trap has moved to the caller: on `wasm32-unknown-unknown` a caller cannot construct the `Instant` it must pass, because `Instant::now()` traps there too. `ci.yml` only compiles the crate for that target; it runs nothing. Follow-up: a crate-wide caller-supplied timestamp type for `Session`, `ArqTx` and `CpNegotiator`.
<<<<<<< HEAD
- **The library link (`coppa_engine::link::Link`, `coppa_link_*`) is a subset of coppad's session (COP-139, 2026-11-03; COP-272, 2026-12-25; COP-309, 2026-12-27).** It has no fade hold (COP-68), carries one codeword per frame (COP-69; it advertises `multi_frame_ack = false`), and has no PTT, beacon or CW ID: the caller owns the radio. Since COP-309 it has an opt-in busy-channel wait for the opening CONNECT_REQ and its retries (`LinkConfig::busy_wait`, C `coppa_link_set_busy_wait`, Python `busy_wait_ms`; off by default, so a caller that sets nothing keys over a busy channel as before). It reads the same spectral `BusyGate` coppad uses, so the detector limits in [OPERATING.md](OPERATING.md#busy-lines-on-the-command-port) apply: a change must last about 250 ms before it is reported, so a request that becomes eligible in the first 250 ms of another station's frame can still key over it, and quiet SSB-shaped audio can latch the reading busy while a steady broadband signal can read clear while still on the air. Tuning the detector is COP-135. `channel_busy()` keeps its last reading while the link transmits, and it can read clear while the call still waits out the turnaround plus 500 ms after a busy reading. The wait was tested with Coppa-generated frames on the virtual cable only, not on the air. Nothing inside an established session uses that gate: replies (CONNECT_ACK, CFM, ACKs) key at the turnaround, and data retransmits and keepalives key on their own timers, so the collisions within a session described below remain. Retry exhaustion ends the link with `RetriesExhausted` and one best-effort DISCONNECT frame. Since COP-272 it follows coppad's restart and idle rules (ADR-015). A listening link answers a CONNECT_REQ from its connected peer that arrives 30 s or more after the session was established: it ends the old session with `Disconnected { Remote }`, keys no DISCONNECT, and answers the request as a new call. The old session's unsent data is discarded, and bytes already delivered stay readable. A request inside those 30 s is ignored as a late copy. So a v1 caller that restarts right after connecting keys all four of its requests inside 15 s, ends with `HandshakeFailed` and must dial again, while a default floor-enabled caller is still answered on its late floor request (measured: connected 54.6 s after the dial). Each end of an idle link keys its own keepalive every 30 s (40 s on a floor session), because a received keepalive no longer resets the receiver's timer. An idle link (nothing in flight or queued) that has decoded no frame from its peer for 180 s, and no peer data frame for 375 s, keys one DISCONNECT and ends with `Disconnected { Timeout }` (measured at level 1: 181.4 s after the last decode, the extra 1.4 s being the DISCONNECT's airtime). `session_timeout` stays, but the link's own keepalives refresh it, so it ends an idle link only when they are slower than it. Unlike coppad it re-sends CONNECT_REQ after the greater of `initial_rto` and the request/response airtime plus two configured turnarounds, up to `connect_retries` times and re-sends its cached CONNECT_CFM before each data retransmission until the first ACK, so a lost handshake frame costs one RTO instead of stalling the link. Since COP-272 the initiator also re-sends that CFM on a timer, up to three times at its CONNECT_REQ retry interval while nothing is in flight, until it hears the responder. A lost CFM with no data to send no longer leaves the initiator `Connected` while the responder times out its handshake (measured: the responder connected 10.2 s after the dial). The cost falls on a clean connection where neither side sends in the first 15 s: the caller keys up to three extra CFM frames of 1.365 s each at level 1, once per connection (5 frames in the first 20 s against 2 before). When the listener sends first, no replay is keyed. `disconnect()` during the handshake ends the attempt at once with `Disconnected { Local }`, and an answering link that is mid-handshake reports `Connecting`. Both ends must use the same profile, because a receiver with compression off cannot parse a compressed frame. Since COP-273, CI runs it against coppad's event loop. `crates/coppa-daemon/tests/link_interop.rs` (full suite) moves 2,048 bytes with the Link calling and with coppad calling, and connects a coppad whose optional features (floor, outer code, multi-codeword frames, app messages) negotiate down to none; `event_loop::tests::link_interop` (every push) exchanges a few bytes both ways. Both sides' data and ACK builders are pinned to the SPEC §21 vectors. These tests use a clean simulated cable on HF_STANDARD, one transfer direction at a time and no floor fallback; since COP-383 the fast tier also runs a concurrent two-way floor session with OFDM erased in both callsign orders. Noise, fading, a lost CONNECT_CFM and a restart stay untested against coppad (`docs/testing/link-interop.md`); the COP-272 tests cover the last two between two links only. Since COP-308, `Link::stats()` (C `coppa_link_stats`, Python `Link.stats`) reports the last decoded frame's SNR, carrier offset and speed level, and two per-session counters, with these limits. `frames_failed` misses frames whose header never decoded, every floor-waveform failure, and failures heard while no session is open. A floor frame carries no SNR or offset, so during a floor fallback `last_frame` keeps the last OFDM frame's numbers. Rust hosts can read `phy_mode()` to see the fallback; C and Python have no such call. Any station's decoded frame updates `last_frame`, not only the session peer's. Handshake re-sends (CONNECT_REQ retries and the cached CONNECT_CFM) do not count as retransmissions, and after the peer restarts a fragment exchange only the first re-sent fragment counts. The report was measured on the clean virtual cable only. Its chunker is a private copy of `tx_chunker::next_chunk_len` until COP-110 (PR #204) lands. Residuals of COP-272: the idle bound is a fixed 180 s, not tied to `keepalive_interval`, so a caller that sets the interval above 60 s leaves fewer than three keepalives in each 180 s, and above 180 s the peer ends a healthy idle session (the `keepalive_interval` doc says to keep it at 60 s or less). Both ends now key keepalives on their own timers with no busy-channel wait, so two keepalives that start while the other is on the air collide, and if that repeats for 180 s the idle rule ends a working session. No such lock appeared in 1,800 s idle soaks on the v1 and floor-enabled pairs at levels 1, 4 and 8, after no traffic and after one-way and both-way 30-byte sends: both ends kept keying keepalives (about 60 each on v1, 45 on floor). Two of those runs failed for a reason that predates COP-272: on the v1 pair at levels 1 and 4, the both-way 30-byte send ended both ends with `RetriesExhausted`, because each side's retransmission keyed over the other's frame every round. The code before COP-272 fails the same way (the caller reached `Disconnecting` at about 140 s with the listener's 30 bytes still pending); it belongs to the missing busy-channel wait inside a session, which COP-309's dial wait does not cover. Since COP-298 (2026-12-31) a floor-negotiated session serializes the two directions instead (SPEC §23, "Reference library two-way timing"): while the peer's data arrived less than 20 s ago a link keys only replies and pauses its own retransmission timer, the station whose callsign sorts after its peer's waits 10 s longer (at the default turnaround) past each retransmission timeout and fragment deadline, and no keepalive keys while data is in flight. Before it, two floor links with 600 bytes queued each way at level 4 both ended with `RetriesExhausted` at about 260 s, through an OFDM fade and on a clean cable alike. Now both directions arrive exactly once: measured 924 to 1,532 s through the fade on 78 cases at 200 ms blocks (both callsign orders, each station's send staggered up to 30 s, the called station's turnaround at 250, 500 and 1,500 ms; `cop298_two_way_floor_stagger_sweep`, release only), 1,375 s on the ticket's scenario at 20 ms blocks, and about 58 s on a clean cable in either callsign order. The costs: only one direction moves at a time (since COP-385 a held Link takes one-frame turns, below); the yielding station's retries in a fade are 10 s slower each (its one-way 600-byte fade transfer went from about 406 s to about 428 s in planning measurements), while the other station's timing and every clean one-way transfer are unchanged. Since COP-389 (2027-01-01) the hold after peer data decoded on OFDM is one OFDM response window for one codeword at that frame's level and the greater of the local turnaround and 1.5 s (`ofdm_peer_data_hold`, about 5.73 s at level 2 by default) rather than 20 s; floor-carried peer data keeps the 20 s hold. The Link answers on the level it heard, so COP-405's ACK term is zero for it: a level 1 Link answers a level 8 frame with a level 8 ACK (`cop405_link_acks_at_the_decoded_level_so_its_window_is_unchanged`). Since COP-409 (2027-01-02), a due retry that would select the floor cannot take an R4 turn: the Link sends the OFDM ACK, leaves the retry and RTO untouched, and waits for the R1 hold to end. In the level 4 two-loss virtual-cable replay, both links stayed connected with zero floor turns and zero overlapping transmit ticks; the held station delivered 600 bytes only after about 398 s. The guard trades faster progress under synthetic consecutive loss for half-duplex safety; a continuous peer backlog can keep the held station waiting for that hold to end. Since COP-385 (2027-01-02) the Link takes turns (SPEC §23, R4): when OFDM peer data decodes while its own data waits, it keys one own data frame in its ACK slot, keys the ACK once the peer answers or the reply deadline passes, and holds again under R1. Before, a Link whose peer kept its backlog full delivered 0 of 600 queued bytes in 30 minutes at level 4 on a clean cable. Now 600 bytes queued 120 s into the peer's stream arrive 21.76 s later, in both callsign orders, on floor-negotiated and v1 pairs, with no retransmission; queued on the connection tick they arrive 18.18 to 53.36 s later (`cop385_held_link_gets_its_data_through_a_full_peer_backlog`). With both backlogs full, each direction gets 22.1 to 23.7 B/s at level 4 (`cop385_full_backlogs_both_ways_share_the_channel`). A lost turn frame or a lost answer to it cost the held station one retransmission in each of four runs, all with the held station's callsign sorting last (`cop385_lost_turn_frame_or_answer_is_retried`); the streaming station's retransmissions there were not counted. The held station's retransmission timer stays paused until the turn's answer decodes or its reply deadline passes, so a lost answer ends nothing before that deadline (`cop385_lost_answer_waits_out_the_reply_deadline`), and a turn declined in its reply slot charges no retry (`cop385_declined_turn_spends_no_retry`). The COP-385 costs and residuals: the two-way aggregate is 16 to 22% below one-way throughput (45.5 and 46.6 B/s against 58.0 and 59.5 B/s on floor-negotiated and v1 pairs at level 4, and 20.4 against 24.4 B/s on a floor-negotiated pair at level 2 in planning), because the streaming peer waits out part of its own R1 window after each turn; finite two-way transfers at level 1 end 1 to 16% later (the `cop384_*` figures below); floor-carried peer data takes no turn, so a pair that fell back to the floor still serializes with no fairness (measured in planning with OFDM erased: first byte 225 s and last byte 1,446.66 s after the write, the same as without R4; `cop385_floor_carried_peer_data_takes_no_turn` guards the no-turn rule); a coppad held by a streaming Link still starves (0 of 600 bytes in 360 s, COP-408); a peer without R1 (coppad on a v1 session) may retransmit during a turn, and that was not counted; under periodic loss (every 7th frame one way, every 5th the other) a floor-negotiated pair with one full backlog ended `RetriesExhausted` at 1,470 s with and without R4, since its traffic was floor-carried and took no turn; and no noise, fading or air tests ran. A floor-negotiated Link pair at level 1 with 600 bytes written each way on the same tick stays on OFDM and delivers both ways, and so does a pair at levels 1 and 4 with 1.5 s against 250 ms turnarounds (`cop389_ofdm_hold_keeps_level1_two_way_on_ofdm`, `cop389_floor_pair_asymmetric_turnarounds_stay_connected`). Since COP-383 coppad applies the same rules (see the COP-38 bullet for its cable measurements), and a two-way floor session between a Link and coppad, with 600 bytes each way and OFDM erased 6 s after connection, delivers both directions exactly once in both callsign orders (1,167.5 s and 1,353.5 s after connection). Watterson fading and the air are untested for either pairing. Since COP-384 (2026-12-31) a v1 (OFDM-only) link pair no longer fails that way: a v1 session holds and yields too (SPEC §23, "Reference library two-way timing"), sized from its own frames. The hold is two single-codeword frame airtimes plus the local turnaround plus the larger of that turnaround and 1.5 s plus 1 s (about 5.73 s at level 1 and 4.58 s at level 4 at the default turnaround), and the station whose callsign sorts after its peer's waits that long past each retransmission timeout and give-up; the keepalive rule R3 stays floor-only. Before it, two v1 links with 30 bytes queued each way both ended with `RetriesExhausted` about 137 s after connection with nothing delivered. On the noiseless 20 ms cable they now deliver both directions exactly once in both callsign orders, counted from the tick both were connected: last byte at 14.00 to 14.90 s at level 1 and 11.68 to 12.00 s at level 4, final ACK at 15.88 to 16.78 s and 12.98 to 13.30 s, and both stay connected with no further event for 120 s after it (`cop384_v1_two_way_30_bytes`). With 600 bytes each way, written on the same tick or with the called side writing 15 s later, the final ACK came 157.48 to 168.30 s after connection at level 1 and 24.92 to 30.38 s at level 4 (`cop384_v1_two_way_multichunk`; 138.24 to 144.62 s and 24.92 to 28.90 s before COP-385's turns). With one station's turnaround at 1.5 s and the other's at 250 ms, 600 bytes each way and the called side writing 15 s later, the final ACK came at 173.94 to 174.18 s at level 1 (164.82 to 164.84 s before COP-385) and 28.42 s at level 4 in both callsign orders (`cop384_v1_two_way_asymmetric_turnarounds`); a window sized from the local turnaround alone dropped one of those level 1 sessions at 248.84 s, and a peer turnaround above 1.5 s is untested. A clean one-way 600-byte send is unchanged: last byte at 65.32 s at level 1 and 8.62 s at level 4 with either callsign calling (`cop384_v1_clean_one_way_timing`). The costs on v1: only one direction moves at a time, so a peer with a full backlog gets every other frame slot, not all of them (COP-385); a local reply to the peer's data (the next turn of a request and reply exchange) waits out the hold; and each of the yielding station's retries is one hold window slower. These measurements cover two library links only. coppad applies none of these rules on a v1 session, so only the Link side of a v1 session between coppad and the Link holds and yields; that two-way pairing was tested only with a streaming coppad holding a Link, whose 600 bytes reached coppad 48.62 s after the write (`cop385_link_takes_turns_against_a_streaming_coppad`), and noise, fading and the air are untested on v1. Only a listening link answers a restart: after `set_listening(false)` the request is ignored, as coppad with `LISTEN OFF` ignores it, and the new caller ends with `HandshakeFailed`. A restart is not accepted while the old session drains a local `disconnect()`. Link tests are slower under `cargo test` than in release: before COP-272 added its tests, the 39 link unit tests took 4.0 s in release and 26.5 s under `cargo test`. See `docs/adr/011-cop139-library-link.md`.
=======
- **The library link (`coppa_engine::link::Link`, `coppa_link_*`) is a subset of coppad's session (COP-139, 2026-11-03; COP-272, 2026-12-25; COP-309, 2026-12-27).** It has no fade hold (COP-68), carries one codeword per frame (COP-69; it advertises `multi_frame_ack = false`), and has no PTT, beacon or CW ID: the caller owns the radio. Since COP-309 it has an opt-in busy-channel wait for the opening CONNECT_REQ and its retries (`LinkConfig::busy_wait`, C `coppa_link_set_busy_wait`, Python `busy_wait_ms`; off by default, so a caller that sets nothing keys over a busy channel as before). It reads the same spectral `BusyGate` coppad uses, so the detector limits in [OPERATING.md](OPERATING.md#busy-lines-on-the-command-port) apply: a change must last about 250 ms before it is reported, so a request that becomes eligible in the first 250 ms of another station's frame can still key over it, and quiet SSB-shaped audio can latch the reading busy while a steady broadband signal can read clear while still on the air. Tuning the detector is COP-135. `channel_busy()` keeps its last reading while the link transmits, and it can read clear while the call still waits out the turnaround plus 500 ms after a busy reading. The wait was tested with Coppa-generated frames on the virtual cable only, not on the air. Nothing inside an established session uses that gate: replies (CONNECT_ACK, CFM, ACKs) key at the turnaround, and data retransmits and keepalives key on their own timers, so the collisions within a session described below remain. Retry exhaustion ends the link with `RetriesExhausted` and one best-effort DISCONNECT frame. Since COP-272 it follows coppad's restart and idle rules (ADR-015). A listening link answers a CONNECT_REQ from its connected peer that arrives 30 s or more after the session was established: it ends the old session with `Disconnected { Remote }`, keys no DISCONNECT, and answers the request as a new call. The old session's unsent data is discarded, and bytes already delivered stay readable. A request inside those 30 s is ignored as a late copy. So a v1 caller that restarts right after connecting keys all four of its requests inside 15 s, ends with `HandshakeFailed` and must dial again, while a default floor-enabled caller is still answered on its late floor request (measured: connected 54.6 s after the dial). Each end of an idle link keys its own keepalive every 30 s (40 s on a floor session), because a received keepalive no longer resets the receiver's timer. An idle link (nothing in flight or queued) that has decoded no frame from its peer for 180 s, and no peer data frame for 375 s, keys one DISCONNECT and ends with `Disconnected { Timeout }` (measured at level 1: 181.4 s after the last decode, the extra 1.4 s being the DISCONNECT's airtime). `session_timeout` stays, but the link's own keepalives refresh it, so it ends an idle link only when they are slower than it. Unlike coppad it re-sends CONNECT_REQ after the greater of `initial_rto` and the request/response airtime plus two configured turnarounds, up to `connect_retries` times and re-sends its cached CONNECT_CFM before each data retransmission until the first ACK, so a lost handshake frame costs one RTO instead of stalling the link. Since COP-272 the initiator also re-sends that CFM on a timer, up to three times at its CONNECT_REQ retry interval while nothing is in flight, until it hears the responder. A lost CFM with no data to send no longer leaves the initiator `Connected` while the responder times out its handshake (measured: the responder connected 10.2 s after the dial). The cost falls on a clean connection where neither side sends in the first 15 s: the caller keys up to three extra CFM frames of 1.365 s each at level 1, once per connection (5 frames in the first 20 s against 2 before). When the listener sends first, no replay is keyed. `disconnect()` during the handshake ends the attempt at once with `Disconnected { Local }`, and an answering link that is mid-handshake reports `Connecting`. Both ends must use the same profile, because a receiver with compression off cannot parse a compressed frame. Since COP-273, CI runs it against coppad's event loop. `crates/coppa-daemon/tests/link_interop.rs` (full suite) moves 2,048 bytes with the Link calling and with coppad calling, and connects a coppad whose optional features (floor, outer code, multi-codeword frames, app messages) negotiate down to none; `event_loop::tests::link_interop` (every push) exchanges a few bytes both ways. Both sides' data and ACK builders are pinned to the SPEC §21 vectors. These tests use a clean simulated cable on HF_STANDARD, one transfer direction at a time and no floor fallback; since COP-383 the fast tier also runs a concurrent two-way floor session with OFDM erased in both callsign orders. Noise, fading, a lost CONNECT_CFM and a restart stay untested against coppad (`docs/testing/link-interop.md`); the COP-272 tests cover the last two between two links only. Since COP-308, `Link::stats()` (C `coppa_link_stats`, Python `Link.stats`) reports the last decoded frame's SNR, carrier offset and speed level, and two per-session counters, with these limits. `frames_failed` misses frames whose header never decoded, every floor-waveform failure, and failures heard while no session is open. A floor frame carries no SNR or offset, so during a floor fallback `last_frame` keeps the last OFDM frame's numbers. Rust hosts can read `phy_mode()` to see the fallback; C and Python have no such call. Any station's decoded frame updates `last_frame`, not only the session peer's. Handshake re-sends (CONNECT_REQ retries and the cached CONNECT_CFM) do not count as retransmissions, and after the peer restarts a fragment exchange only the first re-sent fragment counts. The report was measured on the clean virtual cable only. Its chunker is a private copy of `tx_chunker::next_chunk_len` until COP-110 (PR #204) lands. Residuals of COP-272: the idle bound is a fixed 180 s, not tied to `keepalive_interval`, so a caller that sets the interval above 60 s leaves fewer than three keepalives in each 180 s, and above 180 s the peer ends a healthy idle session (the `keepalive_interval` doc says to keep it at 60 s or less). Both ends now key keepalives on their own timers with no busy-channel wait, so two keepalives that start while the other is on the air collide, and if that repeats for 180 s the idle rule ends a working session. No such lock appeared in 1,800 s idle soaks on the v1 and floor-enabled pairs at levels 1, 4 and 8, after no traffic and after one-way and both-way 30-byte sends: both ends kept keying keepalives (about 60 each on v1, 45 on floor). Two of those runs failed for a reason that predates COP-272: on the v1 pair at levels 1 and 4, the both-way 30-byte send ended both ends with `RetriesExhausted`, because each side's retransmission keyed over the other's frame every round. The code before COP-272 fails the same way (the caller reached `Disconnecting` at about 140 s with the listener's 30 bytes still pending); it belongs to the missing busy-channel wait inside a session, which COP-309's dial wait does not cover. Since COP-298 (2026-12-31) a floor-negotiated session serializes the two directions instead (SPEC §23, "Reference library two-way timing"): while the peer's data arrived less than 20 s ago a link keys only replies and pauses its own retransmission timer, the station whose callsign sorts after its peer's waits 10 s longer (at the default turnaround) past each retransmission timeout and fragment deadline, and no keepalive keys while data is in flight. Before it, two floor links with 600 bytes queued each way at level 4 both ended with `RetriesExhausted` at about 260 s, through an OFDM fade and on a clean cable alike. Now both directions arrive exactly once: measured 924 to 1,532 s through the fade on 78 cases at 200 ms blocks (both callsign orders, each station's send staggered up to 30 s, the called station's turnaround at 250, 500 and 1,500 ms; `cop298_two_way_floor_stagger_sweep`, release only), 1,375 s on the ticket's scenario at 20 ms blocks, and about 58 s on a clean cable in either callsign order. The costs: only one direction moves at a time (since COP-385 a held Link takes one-frame turns, below); the yielding station's retries in a fade are 10 s slower each (its one-way 600-byte fade transfer went from about 406 s to about 428 s in planning measurements), while the other station's timing and every clean one-way transfer are unchanged. Since COP-389 (2027-01-01) the hold after peer data decoded on OFDM is one OFDM response window for one codeword at that frame's level and the greater of the local turnaround and 1.5 s (`ofdm_peer_data_hold`, about 5.73 s at level 2 by default) rather than 20 s; floor-carried peer data keeps the 20 s hold. The Link answers on the level it heard, so COP-405's ACK term is zero for it: a level 1 Link answers a level 8 frame with a level 8 ACK (`cop405_link_acks_at_the_decoded_level_so_its_window_is_unchanged`). Since COP-385 (2027-01-02) the Link takes turns (SPEC §23, R4): when OFDM peer data decodes while its own data waits, it keys one own data frame in its ACK slot, keys the ACK once the peer answers or the reply deadline passes, and holds again under R1. Before, a Link whose peer kept its backlog full delivered 0 of 600 queued bytes in 30 minutes at level 4 on a clean cable. Now 600 bytes queued 120 s into the peer's stream arrive 21.76 s later, in both callsign orders, on floor-negotiated and v1 pairs, with no retransmission; queued on the connection tick they arrive 18.18 to 53.36 s later (`cop385_held_link_gets_its_data_through_a_full_peer_backlog`). With both backlogs full, each direction gets 22.1 to 23.7 B/s at level 4 (`cop385_full_backlogs_both_ways_share_the_channel`). A lost turn frame or a lost answer to it cost the held station one retransmission in each of four runs, all with the held station's callsign sorting last (`cop385_lost_turn_frame_or_answer_is_retried`); the streaming station's retransmissions there were not counted. The held station's retransmission timer stays paused until the turn's answer decodes or its reply deadline passes, so a lost answer ends nothing before that deadline (`cop385_lost_answer_waits_out_the_reply_deadline`), and a turn declined in its reply slot charges no retry (`cop385_declined_turn_spends_no_retry`). The COP-385 costs and residuals: the two-way aggregate is 16 to 22% below one-way throughput (45.5 and 46.6 B/s against 58.0 and 59.5 B/s on floor-negotiated and v1 pairs at level 4, and 20.4 against 24.4 B/s on a floor-negotiated pair at level 2 in planning), because the streaming peer waits out part of its own R1 window after each turn; finite two-way transfers at level 1 end 1 to 16% later (the `cop384_*` figures below); floor-carried peer data takes no turn, so a pair that fell back to the floor still serializes with no fairness (measured in planning with OFDM erased: first byte 225 s and last byte 1,446.66 s after the write, the same as without R4; `cop385_floor_carried_peer_data_takes_no_turn` guards the no-turn rule); a coppad held by a streaming Link still starves (0 of 600 bytes in 360 s, COP-408); a peer without R1 (coppad on a v1 session) may retransmit during a turn, and that was not counted; under periodic loss (every 7th frame one way, every 5th the other) a floor-negotiated pair with one full backlog ended `RetriesExhausted` at 1,470 s with and without R4, since its traffic was floor-carried and took no turn; and no noise, fading or air tests ran. A floor-negotiated Link pair at level 1 with 600 bytes written each way on the same tick stays on OFDM and delivers both ways, and so does a pair at levels 1 and 4 with 1.5 s against 250 ms turnarounds (`cop389_ofdm_hold_keeps_level1_two_way_on_ofdm`, `cop389_floor_pair_asymmetric_turnarounds_stay_connected`). Since COP-383 coppad applies the same rules (see the COP-38 bullet for its cable measurements), and a two-way floor session between a Link and coppad, with 600 bytes each way and OFDM erased 6 s after connection, delivers both directions exactly once in both callsign orders (1,167.5 s and 1,353.5 s after connection). Watterson fading and the air are untested for either pairing. Since COP-384 (2026-12-31) a v1 (OFDM-only) link pair no longer fails that way: a v1 session holds and yields too (SPEC §23, "Reference library two-way timing"), sized from its own frames. The hold is two single-codeword frame airtimes plus the local turnaround plus the larger of that turnaround and 1.5 s plus 1 s (about 5.73 s at level 1 and 4.58 s at level 4 at the default turnaround), and the station whose callsign sorts after its peer's waits that long past each retransmission timeout and give-up; the keepalive rule R3 stays floor-only. Before it, two v1 links with 30 bytes queued each way both ended with `RetriesExhausted` about 137 s after connection with nothing delivered. On the noiseless 20 ms cable they now deliver both directions exactly once in both callsign orders, counted from the tick both were connected: last byte at 14.00 to 14.90 s at level 1 and 11.68 to 12.00 s at level 4, final ACK at 15.88 to 16.78 s and 12.98 to 13.30 s, and both stay connected with no further event for 120 s after it (`cop384_v1_two_way_30_bytes`). With 600 bytes each way, written on the same tick or with the called side writing 15 s later, the final ACK came 157.48 to 168.30 s after connection at level 1 and 24.92 to 30.38 s at level 4 (`cop384_v1_two_way_multichunk`; 138.24 to 144.62 s and 24.92 to 28.90 s before COP-385's turns). With one station's turnaround at 1.5 s and the other's at 250 ms, 600 bytes each way and the called side writing 15 s later, the final ACK came at 173.94 to 174.18 s at level 1 (164.82 to 164.84 s before COP-385) and 28.42 s at level 4 in both callsign orders (`cop384_v1_two_way_asymmetric_turnarounds`); a window sized from the local turnaround alone dropped one of those level 1 sessions at 248.84 s, and a peer turnaround above 1.5 s is untested. A clean one-way 600-byte send is unchanged: last byte at 65.32 s at level 1 and 8.62 s at level 4 with either callsign calling (`cop384_v1_clean_one_way_timing`). The costs on v1: only one direction moves at a time, so a peer with a full backlog gets every other frame slot, not all of them (COP-385); a local reply to the peer's data (the next turn of a request and reply exchange) waits out the hold; and each of the yielding station's retries is one hold window slower. These measurements cover two library links only. coppad applies none of these rules on a v1 session, so only the Link side of a v1 session between coppad and the Link holds and yields; that two-way pairing was tested only with a streaming coppad holding a Link, whose 600 bytes reached coppad 48.62 s after the write (`cop385_link_takes_turns_against_a_streaming_coppad`), and noise, fading and the air are untested on v1. Only a listening link answers a restart: after `set_listening(false)` the request is ignored, as coppad with `LISTEN OFF` ignores it, and the new caller ends with `HandshakeFailed`. A restart is not accepted while the old session drains a local `disconnect()`. Link tests are slower under `cargo test` than in release: before COP-272 added its tests, the 39 link unit tests took 4.0 s in release and 26.5 s under `cargo test`. See `docs/adr/011-cop139-library-link.md`.
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
- **AGWPE is connectionless only (COP-137).** The optional listener (AFSK 1200 or G3RUH 9600) supports
  registration, UI TX and raw/UI RX, not AX.25 connected sessions. A follow-up needs
  SABM/UA/DISC, I/RR/REJ handling, timers and retransmissions before Winlink Express
  packet or Outpost BBS sessions can work. UI-View and monitor text have not been
  checked with real Windows clients. Simulated audio tests do not prove hardware
  or RF performance. At 9600 the `g` reply's baud code is 3, taken from Direwolf's
  `src/server.c` comment, and no AGWPE client has been run against a 9600 TNC (COP-164).
  See [TNC setup](TNC.md#optional-connectionless-agwpe).
- **C ABI packaging ships for Linux, iOS and Android only (COP-139, 2026-11-03; COP-277, 2026-12-24; COP-171, 2026-12-27).** Since COP-171 each release also carries the same library as an iOS XCFramework and an Android AAR; their gaps are in the COP-171 section at the end of this file. Since COP-277, `tools/ffi/install.sh` builds the library with SONAME `libcoppa_ffi.so.1` and installs it with `coppa.pc`, and each Linux release carries a `coppa-dev-<version>-<target>.tar.gz` developer archive. The in-tree `target/` library still has no SONAME, so `-Ltarget/debug -lcoppa_ffi` keeps working. The remaining packaging gaps are in the COP-277 bullet at the end of this file. `coppa_config_t` has no `struct_size` until the next ABI major, because adding one is a semver major for the CI gate (`constructible_struct_adds_field`, measured) and a binary break for every C caller of `coppa_engine_new_with`; the new `coppa_link_config_t` starts with one. See `docs/DECISIONS/2026-11-03-c-abi-versioning.md`.
- **The SAFETY-comment lint does not reach the exported FFI function bodies (COP-265, 2026-12-12).** `coppa-ffi` denies `clippy::undocumented_unsafe_blocks` in its own `[lints]` table, so every explicit `unsafe {}` block in it needs a `// SAFETY:` comment. (`coppa-audio` has no unsafe code since COP-266 and inherits the workspace's `unsafe_code = "forbid"`.) In `coppa-ffi` all 196 explicit blocks are in the test module. The crate is Rust 2021, where the body of an `unsafe fn` is already an unsafe context, so the raw-pointer work inside the 25 `pub unsafe extern "C" fn`s and 3 private `unsafe fn`s needs no block and no comment: `cargo clippy -p coppa-ffi --lib -- -W unsafe_op_in_unsafe_fn` counts 65 such operations in 28 functions. Their contracts are the `# Safety` doc sections only. Enabling `unsafe_op_in_unsafe_fn` there is the separate G#54 item in `docs/reviews/2026-09-05-dim-G-rust-library.md`.
- **The Python binding (`bindings/python`) is Linux-tested only and unpublished (COP-139, 2026-11-03).** It is a plain directory used through `PYTHONPATH`, with no `pyproject.toml` or PyPI package. CI runs its tests on Ubuntu only; the two-process test uses `subprocess.Popen(pass_fds=...)`, which Windows lacks. It wraps the link API only, not the engine API (`coppa_encode_bytes` and friends), and it is not the WebSocket/VARA Python client H-125 also asks for.
- **`coppa_engine_new_with` now rejects a `sample_rate` other than 0 and 48000 (behaviour change, COP-139, 2026-11-03).** Before, a caller that passed 44100 got a handle that silently ran at 48 kHz. It now gets `NULL`, and `coppa_last_error()` reads `coppa_engine_new_with: sample_rate 44100 is not supported: coppa runs at 48000 Hz (pass 0 or 48000)`.
- **coppa's AFSK 1200 TNC decodes 1002 packets on WA8LMF TNC Test CD track 2, as many as Direwolf 1.7 (COP-113, 2026-11-09; COP-288, 2026-12-28; COP-99's 95 percent bar of 950 is met).** On the 25:50 de-emphasized traffic recording, fed through the TNC's 44.1-to-48 kHz resampler, coppa's demodulator decodes 1002 packets with a valid FCS, and 1000 to 1002 when the input starts up to 35 samples later (COP-113's receiver: 1000, and 998 to 1000). Dire Wolf 1.7 decodes 1000 as `direwolf` (its default profile `A+`) and 982 as `atest` (its default profile `A`). COP-112 measured 412 (41.2 percent) with the fixed-window receiver that COP-113 replaced. What remains: the comparison is by count, not by frame identity; it used one Direwolf build on one platform; and no sound card, KISS stage or RF was tested. The receiver's CPU cost is in the COP-288 idle AFSK receive path entry below. Method and pins: `docs/testing/tnc-direwolf-wa8lmf.md`. Reproduce with `tools/tnc-bench/run.sh`.
- **Streaming-receive sync front end (COP-126).** `StreamingReceiver` now runs `SyncDetector::new_prefiltered`: a 121-tap 250-2850 Hz band-pass decimated by 4 ahead of the plateau search, with full-rate timing refinement, which moved the 50% sync point on full-band AWGN from about 12.3 dB to about 2.3 dB (levels 1-2, `hf_standard`; BENCHMARKS.md "COP-126"). Remaining gaps: the band is fixed for every HF profile, so `hf_narrow` (carriers 350-800 Hz) gains less (1/20 detected at 3 dB versus 15-19/20 on the other HF profiles in the plan-phase probe); false alarms were measured only on 300 s each of white noise, SSB-band noise and a tone with noise (0 candidates), not on real voice or digital interference; and the streaming path has no Watterson-channel sweep.

- **IL2P is verified against Direwolf 1.7 on clean 1200-baud audio only (COP-115).** Automatic RX handles type-0 and type-1 UI/I/S/U, both tone polarities and both FEC levels. Opt-in TX uses maximum FEC, type-1 lossless UI or transparent type 0. Type 1 allows 1023 information bytes; type 0 allows 1023 complete AX.25 bytes. The 1.7 format has no trailing CRC: RS may miscorrect beyond its correction bound, so some damaged frames can be delivered undetected. No v0.6 trailing-CRC format, 9600-baud IL2P, noisy-channel 95-percent result, carrier sense or live RF test is claimed. See `docs/testing/tnc-direwolf-il2p.md` for byte-equality evidence and fixture pins.
- **Broadcast files (COP-124).** The application caps files at 1 MiB and
  accumulates repeated KISS datagrams without acknowledgments. CRC64 is
  not authentication. Collisions, busy gates, sessions and the eight-entry
  daemon queue can lose chunks. Finite copies recover a late join only
  when all missing chunks still arrive. Default pacing makes a 1 MiB copy
  take about 22.8 hours. Validation is virtual-audio bench only, with no
  RF, fading or real-time audio claim. See [BROADCAST.md](BROADCAST.md).
- **Release binaries (COP-47) are verified only in CI and emulation.** The release workflow (`.github/workflows/release.yml`) is the verification of record: its run on a pull request that touches the release machinery, or a `workflow_dispatch` rehearsal, builds all five targets and checks them before anything is published. What it checks: each Linux binary's ELF machine type, a highest needed glibc version of at most 2.31, a `NEEDED` list limited to the C library family and `libasound.so.2`, and no `libudev.so.1` (`tools/release/smoke-linux.sh inspect`); `coppa --version`, `coppa loopback`, `coppad --version` and the `coppad` start-up banner against Debian 11's glibc 2.31 and ALSA 1.2.4, through the 2.31 loader on x86-64 and qemu-user on aarch64 and armv7 (`smoke-linux.sh run`); on Windows, `--version` and loopback, and no `VCRUNTIME*.dll` or `api-ms-win-crt-*.dll` import; on macOS, a two-architecture universal binary with a minimum OS of 11.0, a valid ad-hoc signature, and arm64 runs of `--version`, loopback and the `coppad` banner (the x86-64 half runs only if the runner has Rosetta, otherwise the job prints a notice). What it does not check: no release archive has been run on real Raspberry Pi hardware or with a real sound card or radio; the macOS and Windows binaries are not signed or notarized, so Gatekeeper and SmartScreen may warn; there are no ARMv6 (Raspberry Pi 1, Zero, Zero W), musl or fully static Linux builds, and the Linux binaries need glibc 2.31 or later and `libasound.so.2`; `cargo binstall` needs `--git` and an explicit `@version` until the crates are on crates.io (H-130), and its `universal-apple-darwin` fallback has not been tried on a real Mac. In the COP-47 implement session the three Linux builds were also cross-built locally with the workflow's scripts and passed `smoke-linux.sh inspect` and `run` (x86-64 through the 2.31 loader, aarch64 and armv7 under qemu-user 7.2); the Windows and macOS builds were checked only on GitHub runners. The first published release, and the first run on a Pi, are post-merge steps in `docs/RELEASING.md`. See `docs/DECISIONS/2026-11-09-release-binaries-and-versioning.md`.
- **The sync confirm's real-part score depends on the frame's carrier phase (COP-294, COP-295).** When the real-part and magnitude scores pick the same CFO hypothesis, `SyncDetector` reports the real-part correlation, which falls with the cosine of the residual carrier phase; the strongest-path timing moves to follow it. For a +150 Hz `hf_standard` frame at 20 dB, 16 carrier phases at stream position zero gave confirm scores of 0.787 to 0.991 and frame starts 6 samples early to 7 late. Since COP-295 the derotation phase is exact at any uptime, but at long uptimes the residual phase is effectively arbitrary (one `f32` step of a 150 Hz hypothesis turns it by about 2 rad after 2^30 samples), so one frame's score can differ by up to about 0.2 between stream positions, the same range it has across carrier phases. The confirmed hypothesis and acceptance held in every measured case. A phase-aligned real-part score and a magnitude-only score remove the dependence but fail 3 of 42 `rx_golden` vectors (`L8_poor25`, `L7_poor25`, `L9_awgn12_rtx_rv0`). COP-295's end-to-end check (`long_running_receiver_decodes_distant_offsets_after_2_pow_30_samples`) feeds 2^30 samples of silence; hours of band noise through the coarse stage's `f32` sliding sums were not measured. Since COP-361 the coarse stage re-adds those sums exactly every 8192 windows, so their rounding error no longer grows with uptime. See `docs/benchmarks/2026-12-29-cop-295-long-uptime-confirm.md`.
- **The packet TNC's PTT release retry (COP-319) has three gaps.** The TNC logs a refused rigctld PTT release once at ERROR and retries it every 5 ms, and drops a frame whose key-down fails; `docs/TNC.md` ("PTT failures") describes the behaviour.
  - **A rig can stay keyed until rigctld accepts a release.** The retry runs as long as the
    TNC does, with no limit and no guardian process: if rigctld never accepts the release,
    the rig stays keyed until the TNC exits and the rigctld client's release on close runs.
    Nothing keys in the meantime. The one frame already queued behind the keyed frame waits
    with no limit; a host frame waiting for the channel is dropped after 60 s and a
    digipeater repeat after 5 s, as before. Only the first refusal is logged, so a host frame
    dropped meanwhile shows just the channel-access warning; the earlier release ERROR is
    the cause.
  - **An unresponsive rigctld holds up the TNC loop.** `set_ptt` runs on the TNC's event
    loop and waits up to 2 s for rigctld's reply, or for a reconnect. The release retry has
    no back-off, so while rigctld stays unresponsive the retries keep the loop blocked almost
    all the time, delaying receive forwarding and host intake. A rigctld that refuses
    connections is instead reconnected to on every 5 ms tick until it accepts a release.
  - **A key-down with a lost reply can leave the rig keyed.** A frame whose key-down fails
    is dropped and no release follows. If the `T 1` reached the rig but its reply did not
    reach the TNC (a 2 s time-out), the rig stays keyed until the next frame's release or
    the rigctld client's release on close.

## COP-119 session fade protection

- RS(12,6) session protection is simulation and cable tested, with no RF trial.
  `[session] fade_protection` defaults to `"accept"`; one peer must request it.
- A receiver can key over a burst before it decodes its first packet. The
  burst-end hold can only start once a packet supplies its index and level.
- RS blocks bypass compression. The plain data path still shares PHY HARQ
  key zero. The protected mode uses separate keys and clears them on delivery.
- The original session bench uses bare frames, window eight and retry seeds
  derived from sequence number. Its historical baseline is distinct from the
  new window-one MAC/transport arms. New arms use independent channel seeds
  per physical packet and a 1200-sample receive tail, not a continuous channel.
  A retry is transmitted, and given its ACK opportunity, before a drop is
  recorded, matching the daemon's send-then-mark order.
- There is no host command to request protection; set the session config key.
  Clean throughput, latency and ACK-loss results are recorded in BENCHMARKS.
- Measured ACK loss: protected Good, Moderate and Poor completed 5/5 sessions,
  at 1395.7, 1379.6 and 738.1 B/min. The matched plain arm completed 2/5 Good,
  2/5 Moderate and 3/5 Poor at 1015.3, 935.6 and 196.6 B/min. Clean protected
  throughput was 1814.5 B/min in the bench, versus 1901.0 for matched plain
  stop-and-wait. These are independent-per-packet simulated channels, not RF.
- The session RTO budget still omits a peer's due station-ID prepend before
  an ACK. This also affects the existing plain multi-codeword path. The new
  protected-mode bound covers two slow HF ACKs, but does not reserve a third
  frame for a peer ID. A lost first ACK during that prepend can cause a retry.

## COP-169 robust low-rate floor

<a id="cop-169-robust-low-rate-floor-session-integration-open"></a>

- The OFDM ladder still cannot serve the floor's job: below about +3 dB
  (3 kHz reference) on AWGN, `hf_narrow` level 1 loses nearly every frame,
  and the failures are `SyncFailed`. The COP-169 acceptance bars are the
  50% FER crossing at or below −8 dB AWGN and −2 dB Watterson Poor (with
  the sync-share clause), a connect within 60 s at −6 dB in 9 of 10
  trials, and surviving a 20 → −6 → 20 dB Poor ramp. At −6 dB AWGN, Link
  and coppad each connected in 10 of 10 trials within 60 seconds with
  VK3ABC calling W1AW, meeting the 9-of-10 connect bar. Link recorded 0 of
  10 in the reverse direction. The 20 → −6 → 20 dB Watterson Poor ramp
  acceptance remains unmet, and the sweep sync-share clause still fails
  (see the COP-191 results below).
- What exists now is the production floor's physical layer: air-protocol
  version 2 is allocated (SPEC §0.3.3, ADR-014), the 16-FSK modulation
  lives in `coppa-codec::floor`, the framing plus a separately detected
  streaming receiver (`FloorFrame`, `FloorStream`) live in
  `coppa-protocol::modem::floor` (guarded by `air_v2_conformance.rs` and
  `floor_receive.rs`), and `CoppaCore` constructs the floor receive path
  next to its OFDM paths (`CoppaCore::floor`, `push_floor_samples`), with
  the v1 OFDM paths untouched. The library Link now negotiates bits 6 and 7,
  accepts floor handshakes, falls back after two unanswered response windows,
  and probes OFDM after five newly acknowledged floor exchanges. It cuts
  floor-sized (19-byte) segments only while it is on the floor or probing
  (COP-293), so good-channel frames keep the speed level's segment size, and
  when it falls back with an OFDM-sized segment in flight it carries that
  segment as floor fragments under its original sequence. A Link facing a
  peer without bit 7 keeps the whole-session 19-byte cut. On a floor session
  a lost OFDM data frame still waits the 20 s floor RTO before its retry
  (COP-297). A library Link and coppad have been tested against each other
  only on a clean cable where neither falls back (COP-273), so a floor
  session between them is untested. The Link's deterministic audio tests
  cover delivery and recovery, not connection probability.
  COP-202: coppad now runs the same shared `FloorController` for
  its handshake (bit 6 in Auto, floor CONNECT_REQ after two unanswered OFDM
  windows, replies in the received waveform), and the −6 dB connect bar is
  met for both adapters in the recorded direction (link 10/10, daemon 10/10,
  `results/cop-190/connect/`). A daemon session established on the floor also
  carries data, ACKs, keepalives and DISCONNECT through the controller:
  floor-sized segments with no outer code while it is on the floor or
  probing, the floor RTO floor, and one level-1 OFDM probe after five
  acknowledged floor segments. Two unanswered data windows move a
  floor-negotiated session to the floor mid-session (COP-211), and a fitting
  in-flight RS(12,6) segment is retried as ordinary floor Data (COP-222).
  Two upgraded peers that negotiated bit 7 can carry an OFDM-sized in-flight
  segment as floor fragments under its original ARQ sequence. A mixed-version
  pair retains OFDM retries for an oversized segment, so the old fade-hold
  failure remains for that pairing. The 252-byte segment needs 15 floor
  fragments and progress replies, adding substantial airtime. Seeded AWGN
  tests cover the recovery; Watterson fading and radio measurements remain
  open. A session that moves to
  the floor mid-session keeps its 30 s keepalive interval; RS(12,6) block ACKs
  stay on OFDM; no lost-CONNECT_CFM replay. Two daemons that dial each other at
  once connect through the library's lexical tie break (COP-210), but a
  lexically higher Auto caller staggers each OFDM repeat by one more retry
  interval plus one floor response window, so on a weak channel it reaches the
  floor later than a lower caller would. Hosts see the active waveform through
  the WebSocket `status.phy_mode` field, the `phy_mode` push and the dashboard
  (COP-210); the VARA command port and the C ABI do not report it. With a turnaround above
  about 5.5 s, the last floor request's reply window and the inbound floor
  handshake can outlast the flat 30 s handshake timeout. Link records 0/10 in the
  reversed direction (lexically higher caller). Production development sweeps now
  cover batch and streaming reception on AWGN and Poor. COP-191 records
  final-seed 200-trial sweeps and adds `--waveform floor`; the `connect` and
  `ramp` sweep drivers remain unimplemented, and the Poor ramp acceptance
  bar remains unmet.
- What exists for judgement is the measurement contract the floor will be
  judged by: `coppa_bench::floor_sweep` (nine-point −12…+4 dB grid, locked
  seed bases `0x00C0FFEE`, `0x16900000` and `0x16910000`, conservative
  `SyncFailed` with diagnostic subcounts, Wilson intervals, the
  interpolated 50% crossing and the sync-share clause) and the `floor_mode`
  diagnostic, which measures the production receiver through the new
  persistent channel. COP-191 adds `--waveform floor` through production
  batch and continuous receivers on one capture per attempt; omitting it
  preserves the `ofdm:1` baseline. See BENCHMARKS,
  "COP-191 production floor sweeps".
- `coppa_channel::persistent` is the session channel: one continuous
  Watterson process per direction, carried across calls and turnarounds,
  with noise set from a fixed clean power and an SNR schedule (including the
  COP-169 ramp). Its fading is generated at 100 Hz and linearly interpolated,
  and its streaming Hilbert FIR adds a fixed 511-sample (10.6 ms) latency on
  faded paths. Two paired trial harnesses drive it: `run_link_trial` in
  `crates/coppa-engine/tests/floor_session.rs` and the daemon's `FloorStation`
  and `move_block` in `crates/coppa-daemon/src/event_loop.rs`. Each harness
  uses a separate `PersistentChannel` per direction and passes audio through
  it on every block.
- The 16-FSK design now exists twice: COP-190 moved it into the production
  crates, while the measurement-only bench copy (`floor_candidate.rs`)
  retains its historical measurements. Link uses the production floor for
  negotiated sessions; coppad uses it for floor handshakes (COP-202). The design's
  development Poor sweep, measured on the frozen bench copy, fails the conservative sync-share clause:
  header sync dominates near the crossing. Production development sweeps
  also fail sync share, at −12 dB AWGN and −8/−6 dB Poor for both paths.
  Production 50% crossings are at or below −12 dB AWGN and −9 dB Poor.
  These ten-trial development points do not establish final acceptance.
  See BENCHMARKS, "COP-190 production floor development measurements".
- COP-187 repairs the experimental candidate's independent hard header
  decisions by jointly decoding legal length/CRC combinations. Paired Poor
  development runs reduce frame errors from 24/90 to 20/90, but header
  failures still dominate above the crossing.
- The `floor_mode sweep` diagnostic accepts `--rx batch|streaming|both` and
  measures the production batch (`CoppaTransceiver::receive`) and streaming
  (`StreamingReceiver`) receive paths over the same grid, seeds and channel
  realizations; it is a receiver diagnostic, and its `connect` and `ramp`
  subcommands remain unimplemented (COP-191). Session-level connect evidence
  comes from the paired Link and coppad trials
  (`results/cop-190/connect/`), not from this sweep.
- COP-189's separate continuous experimental receiver
  (`floor_candidate --streaming`) retains at most 480,000 samples, attempts
  one window decode per second and tries at most 16 sync candidates per CFO
  hypothesis, with 13 hypotheses from −150 to +150 Hz in 25 Hz steps, or at
  most 208 per window; the production `FloorStream` carries the same joint
  header decode and the same CFO and sync-candidate search bounds. Chunk,
  corrupt/truncated-header, nonfinite-input and duplicate-delivery
  regressions pass, and an explicit release test delivers nothing during
  300 seconds each of seeded white noise, block-filtered SSB noise and
  1 kHz tone plus noise. These checks are not a production acquisition or
  FER claim. Batch and chunked regressions recover noiseless frames at CFO
  −150, −75, +75 and +150 Hz without an offset oracle. This fixed grid does
  not track intra-frame drift or guarantee reception between grid points.
  BPSK comparison, fading tracking and final
  acceptance measurements remain open.
- COP-190 allocates the candidate's header version value 2 as production
  air-protocol version 2 (SPEC §0.3.3, ADR-014), freezing the tone
  alphabet, header layout, FEC envelope, 40-byte capacity, 8.0 s airtime
  and receiver search bounds. Frozen v1 formats and the C ABI are
  unchanged; COP-210 adds the optional WebSocket `phy_mode` status field and
  push.
- See [BENCHMARKS](../BENCHMARKS.md#cop-187-experimental-header-repair) for
  raw development evidence. COP-191 records final-seed sweeps below; the
  sweeps claim no session result, and the paired connect trials above carry
  the session evidence.

## COP-178 versioned wire contract

- There is no in-band air-protocol version negotiation and no automatic
  downgrade. The receiver decodes exactly one air-protocol version. A peer
  sending another version most likely just fails preamble acquisition: the
  receiver does not reliably report the mismatch to its host. SPEC §0.3.
- The air-protocol version 1 promise starts at crate 0.12.0. Earlier releases
  also put `version: 1` in their headers but broke the format several times
  (SPEC §0.1), so a pre-0.12.0 peer is not covered even though it claims
  version 1.
- The PHY header version field is four bits. Versions 2 to 15 remain; a
  framing decision is needed before version 15 is allocated.
- The per-codeword payload CRC-32 (SPEC §5.5) has a literal guard for its
  polynomial and trailer length only. Its big-endian trailer byte order is
  pinned end to end by the golden WAV vectors, not by a standalone test.
- The C ABI compatibility check compares the header and exported symbols on
  Linux x86_64 only. It does not prove the ABI on macOS, Windows or other
  architectures. While the repository has no release tag, it compares against
  a pinned pre-release baseline commit (C ABI 1.0) rather than a published
  release. Until the first release tag exists, anything added after that
  commit, including the ABI 1.1 accessors `coppa_air_protocol_version` and
  `coppa_host_api_version` and the ABI 1.2 call `coppa_link_stats` with its
  `coppa_link_stats_t` (COP-308), is compared only as an addition: a later
  change to one of them is not caught. Tagging the 0.12.0 release closes
  this.

## LinBPQ/BPQ32 gateway (COP-172)

The lab uses LinBPQ 6.0.26.1 i386 Linux as a B2F BBS peer, with no RMS
account, CMS or RMS-user forwarding queue. BPQ32, RF, a rig, Raspberry Pi
and the root apt installation route were not run. Use a dwell of at least
7 s so five intervals cover the 35 s handshake timeout; LISTEN OFF cancels
a shorter scanner hold. A gateway dying mid-session leaves Pat waiting
for dead-link detection (prior black-box measurements: DISCONNECT at 174 s,
exit 1 at 263 s). Pat never sends RETRIES, so it gets the unset default:
four requests while the speed level is automatic, one with a pinned level. LinBPQ needs a tmpfs working directory where the host
filesystem allocates inode numbers above 2**32. See [BPQ.md](BPQ.md).

Since COP-271 (ADR-015) an idle session ends 180 to 185 s after the last
frame coppad decoded from its peer, and at least 375 s after the peer's
last data frame: coppad keys one DISCONNECT and the host gets
DISCONNECTED. A caller that restarts can reconnect once the session is
30 s old. The COP-172 restart probes above predate this and were not rerun;
before COP-271 one stayed up for the full 400 s harness limit when the
gateway was killed before the BBS banner. The restart experiment interrupts
an outstanding B2F write, so it exercises the COP-68 data-retry bound, not
the idle rule. Residuals of ADR-015: each station of an idle session now
keys its own keepalive, so idle keepalive traffic doubles (about 1.37 s of
audio every 30 s per station at OFDM level 2, every 40 s on a floor
session). A peer that still resets its keepalive timer on receipt (coppad
built before COP-271, or a library `Link` built before COP-272) stays
quiet, so coppad ends an
idle session with it after about 180 s. A one-way fade longer than 180 s
ends an idle session from the side that cannot hear. Decodable header-only
traffic from a third station delays the idle end. Both stations key
keepalives on their own 30 s timers with nothing to re-phase them, so two
keepalives that start within the busy-channel detector's latency can
collide period after period and end a working session after 180 s; this
was not measured. A restart request inside
the first 30 s is ignored as a late copy, so a dial that keys one request
must be dialled again. The idle end's DISCONNECT can cancel a redial the
peer starts at that moment. None of it has run on air, on the live `run()`
loop or in the bpq-loop and pat-loop harnesses.

Closing a VARA command connection does not end the dial that client
started. The dial lasts until the handshake reaper ends it, 30 to 35 s
after its last request, and in the COP-172 lab a new dial on that coppad
in that window was refused with `another session is active`. A host that
drops its connection mid-dial should send `ABORT` first; the BPQ lab's
stall scenario does (`docs/testing/bpq-session.md`).

## COP-169 floor measurement and remaining acceptance work

- COP-190 builds the production floor framing: air-protocol version 2 is
  allocated (SPEC §0.3.3, ADR-014), the 16-FSK modulation lives in
  `coppa-codec::floor`, and the framing plus a separately detected
  streaming receiver (`FloorFrame`, `FloorStream`) live in
  `coppa-protocol::modem::floor`, guarded by `air_v2_conformance.rs` and
  `floor_receive.rs`. CoppaCore constructs a floor codec and continuous receive path.
  COP-195 gives Link a floor-aware session controller and COP-202 runs the
  same controller in coppad's sessions; the −6 dB connect bar (9 of 10
  within 60 s) is met for both adapters in the recorded direction (link
  10/10, daemon 10/10, `results/cop-190/connect/`). Poor ramp
  acceptance remains unmet. COP-191 adds the
  production sweep driver; its `connect` and `ramp` subcommands remain
  unimplemented.
- COP-187 repairs the experimental 16-FSK candidate's independent hard header
  decisions by jointly decoding legal length/CRC combinations. Paired Poor
  development runs reduce frame errors from 24/90 to 20/90, but header failures
  still dominate above the crossing. The candidate remains unselected.
- The `floor_mode sweep` diagnostic accepts `--rx batch|streaming|both` and
  measures the production batch (`CoppaTransceiver::receive`) and streaming
  (`StreamingReceiver`) receive paths over the same grid, seeds and channel
  realizations. COP-191 adds `--waveform floor` through `FloorFrame` and
  `FloorStream`. Floor non-delivery without trusted-header diagnostics is
  SyncFailed. The floor capture includes a 1.25 s noisy tail for its
  one-second decode schedule. `connect` and `ramp` remain unimplemented.
  See BENCHMARKS, "COP-191 production floor sweeps", for final-seed results.
- The capture adapter still decodes only when asked. COP-189 adds a separate
  continuous experimental receiver, available with `floor_candidate --streaming`.
  It retains at most 480,000 samples, attempts one window decode per second and
  tries at most 16 sync candidates per CFO hypothesis, with 13 hypotheses
  from -150 to +150 Hz in 25 Hz steps, or at most 208 per window.
  Chunk, corrupt/truncated header,
  nonfinite-input and duplicate-delivery regressions pass. An explicit release
  test delivers nothing during 300 seconds each of seeded white noise,
  block-filtered SSB noise and 1 kHz tone plus noise. These checks are not a
  production acquisition or FER claim. Batch and chunked regressions recover
  noiseless frames at CFO -150, -75, +75 and +150 Hz without an offset oracle.
  This fixed grid does not track intra-frame drift or guarantee reception
  between grid points. BPSK comparison, fading tracking and final acceptance
  measurements remain open.
- COP-190 allocates the candidate's header version value 2 as production
  air-protocol version 2 (SPEC §0.3.3, ADR-014), freezing the tone
  alphabet, header layout, FEC envelope, 40-byte capacity, 8.0 s airtime
  and receiver search bounds. Frozen v1 formats and the C ABI are
  unchanged; COP-210 adds the optional WebSocket `phy_mode` status field and
  push.
- See [BENCHMARKS](../BENCHMARKS.md#cop-187-experimental-header-repair) for raw
  development evidence. COP-191's production final-seed sweeps are in
  [BENCHMARKS](../BENCHMARKS.md#cop-191-production-floor-sweeps): both receivers
  cross at or below -12 dB AWGN and at -10.148936 dB Poor, with zero wrong
  payloads, but both fail the sync-share clause on both channels. These sweeps
  claim no session result; the paired connect trials in the COP-169 section
  above carry the session evidence.
- **COP-286 idle floor cost.** `FloorStream` now keeps its matched-filter
  block results and energy rows across calls (ADR-014, COP-286 amendment).
  On the x86-64 container class, 20 s of -26 dBFS noise in 960-sample chunks
  costs 2.0 ms of thread CPU per audio second, down from 73.5 ms, and 10 s of
  steady-state idle audio allocates 0 bytes, down from 47,305,120
  (`floor_idle_cost.rs`, `coppa-ffi/tests/floor_idle_alloc.rs`). The ticket's
  bar is 3% of one Raspberry Pi 4 core; the release test checks 7.0 ms per
  audio second, that bar divided by the 4.33x Pi 4 to x86 ratio measured on
  the old receiver. No Pi 4, Pi 5 or other aarch64 host has run the new
  receiver, so its Pi figure (about 0.4 to 0.9% of a core by that ratio) is an
  estimate until COP-283's in-repo harness runs on hardware. That harness now
  exists: `cargo run --release -p coppa-bench -- efficiency --workload floor-idle`
  reports thread CPU per audio second with the CPU's clock and the load, and
  on the x86-64 container it measured 0 allocations per 10 s and about 1.6 ms
  per audio second (`docs/benchmarks/2026-12-28-cop-283-efficiency.md`). A
  board run of that command is what remains. Whether the
  armv7 release build vectorizes the block loop is unverified. The CPU test
  reads a 10 ms tick clock, so its value is quantized to 0.5 ms per audio
  second. Each `FloorStream` now holds about 2.1 MB of cached bank state.

- **COP-290 per-frame allocations.** A warm level 4 frame makes 25
  allocation events to encode and 253 to decode in the `cargo test` profile
  (budgets 40 and 300, `coppa-bench/tests/alloc_per_frame.rs`), down from 361
  and 3,204. The counts were taken on x86-64 only; no Raspberry Pi or other
  aarch64 host has run them, and no CPU time was measured. With debug
  assertions on, 56 of the decode's events come from `SyncDetector`'s
  debug-only reference comparator. Fixed per-frame costs stay: `SyncDetector`
  construction, `DelayDomainEstimator` internals, the LDPC decoder's buffers,
  the RX band-pass output, the encoder above the modem, header FEC and the TX
  conditioning chain, and the turbo-retry path. A level 6 frame with 8
  codewords still makes 121 encode and 489 decode events. The idle streaming
  receiver's per-chunk allocations are gone (COP-347, below), and FX.25
  receive has its own bullet below (COP-348)
  (`docs/benchmarks/2026-12-28-cop-290-per-frame-allocations.md`). COP-283's
  `coppa-bench efficiency` now records every frame row's count with CPU time,
  and `efficiency_allocations_within_ceilings` fails at twice a recorded count;
  aarch64 counts and Pi CPU figures are still unmeasured.

- **COP-348 FX.25 receive allocations.** A fresh AFSK demodulator receiving
  eight 100-byte FX.25 frames makes 507 allocation events in the `cargo test`
  profile (budget 1 200 in `coppa-bench/tests/alloc_per_frame.rs`, ceiling
  1 013 in the `afsk-fx25-rx` efficiency row), down from 84 189. Eight blocks
  needing 16 or 32 corrected symbols make 423 and 513, down from 75 693 and
  149 943. What remains is bounded per block, not per bit. Each of the six
  lanes still decodes every block, and each successful decode allocates the
  frame's bytes plus two small buffers in the check parser. Each lane keeps up
  to 1 912 bytes of parser scratch after its first FX.25 block. No test pins
  the delivery order of two frames whose blocks end on the same bit; the
  receiver keeps start order by construction. Counts were taken on x86-64
  only; no aarch64 host or Pi has run them. On x86-64 with glibc the CPU
  change was within run-to-run noise (cpu_ratio 0.56 before, about 0.52
  after). COP-402 re-recorded the CPU ceilings of the four older AFSK receive
  rows on COP-288's receiver
  (`docs/benchmarks/2027-01-01-cop-402-afsk-cpu-ceilings.md`). Their
  allocation baselines still date from `0329926` (13, 273, 277 and 571
  recorded; 18, 286, 297 and 585 measured at `5de39bb`), under their limits.
  See `docs/benchmarks/2027-01-01-cop-348-fx25-receive-allocations.md`.

- **COP-347 idle streaming receive allocations.** `StreamingReceiver::push_samples`
  fed -26 dBFS noise makes no heap allocation in steady state on `hf_standard`
  and `vhf_wide`, at 100, 960 and 4,096-sample chunks. Before, it made 6
  allocation events per push on HF and 3 on VHF (3,000 and 1,500 per 10 s at
  960 samples). `coppa-bench/tests/alloc_per_frame.rs` guards the receiver and
  `CoppaCore::push_samples`, and the `hf-stream-idle`, `vhf-stream-idle` and
  `link-idle-*` efficiency rows now cap at zero. `StreamingFir`,
  `DecimatingFir` and `SyncDetector` keep the capacity of the largest chunk
  pushed, with no shrink: about 13 KB per receiver at 960 samples, and about
  0.58 MB after one 48,000-sample push (computed). Input that opens a sync
  plateau, such as a frame or a preamble-like signal, still allocates while it
  is confirmed and decoded. `hf_narrow` keeps growing its sample ring until
  about 52 s of audio, so it is not guarded. The counts were taken on x86-64
  only; no aarch64 host or Pi has run them, and no CPU change is claimed. See
  `docs/benchmarks/2027-01-01-cop-347-idle-stream-allocations.md`.

- **COP-403 efficiency ceilings that stay above current cost.** COP-403
  re-recorded the eight rows of `crates/coppa-bench/efficiency-ceilings.toml`
  whose recorded CPU ratio or allocation count differed from the measured
  median by more than 1.5x. The other rows keep recordings within 1.5x of the
  current cost, so their limits sit up to about 3x above it: at `d33ea9a` the
  `hf-decode-l1` release allocation limit is 2.9x its count (489 against 166)
  and the `hf-decode-l6-watterson` CPU limit is 2.7x its median (6.8164
  against 2.5405). No test flags a baseline that has fallen out of date, so a
  change that makes a row cheaper must re-record it by hand. The counts are
  Linux x86-64 recordings; macOS and Windows run the same allocation limits,
  checked only by the CI platform job. See
  `docs/benchmarks/2027-01-02-cop-403-efficiency-ceilings.md`.

- **COP-291 decoder speed on ARM is unmeasured.** The LDPC decoder's
  failing level 4 decode takes 0.254-0.267 of the pre-COP-291 time, and its
  aarch64 code has 30 vector float compares and no per-lane branches. Both
  come from x86-64 timing and an aarch64 compile. No Raspberry Pi has run
  the restructured decoder, so the ticket's Pi 4 bar (at most half the
  decoder time) and bit-exactness under NEON are open. On a Pi,
  `cargo test --release -p coppa-protocol --lib nr_bg2 -- --include-ignored --nocapture`
  checks both
  (`docs/benchmarks/2026-12-28-cop-291-ldpc-decoder-cpu.md`).

- **COP-292 idle daemon wakeups.** Audio rings notify sleeping readers;
  the output worker, TNC demodulator and capture reader wait for input instead
  of polling every 2-10 ms, and the modem TX feeder waits while its queue is
  empty. The modem event loop wakes on input ring writes instead of a 20 ms
  timer. The capture reader waits for 20 ms of audio rather than the first
  write, so a callback that delivers one period in pieces wakes the input pump
  once. Measured on a shared x86 host with release `coppad`
  (`cpal-backend,kiss-tnc`), one station on a `tools/pat-loop`-style ALSA
  file-PCM cable fed paced -26 dBFS noise, 40 s windows of per-thread
  voluntary switches: the idle modem daemon wakes 414 times/s (451 before the
  20 ms capture wait), against the ticket's at most 150. TNC mode wakes 210
  times/s (255 before), and its process CPU is 1.27 times the demodulator
  thread's (1.28 before), against at most 1.15. COP-292's validation measured
  1047 and 877 at `bee6794`, before COP-292, on another host. The bars are
  unmet because the two ALSA callback threads take 100/s of the 150 on this
  cable, and each 20 ms chunk still wakes the input pump thread, a
  blocking-pool decode thread, and the event loop and runtime driver threads
  about twice each (100/s on each). COP-344 removed one more event-loop wake.
  A write that the loop read during a decode left a stored tokio wake behind,
  and the loop then woke once with nothing to read. At a 20 ms write cadence
  that happened 0 to 2 times per 100 writes in an in-process test, so the
  counts above stand. The output worker also
  wakes every 100 ms while idle, which is how it notices a lost output device
  without a transmission. Meeting 150/s needs one receive thread that reads
  the capture source and decodes, waking the event loop only when there is
  work. The Pi 4 kernel-time bar (at most 1% of one core) is unmeasured.
  COP-283's `coppa-bench efficiency process` measures process and per-thread
  CPU, kernel time and voluntary switches over the ALSA cable. The reproduction
  commands and x86-64 results are in
  [the efficiency log](benchmarks/2026-12-28-cop-283-efficiency.md).
  The Pi 4 kernel-time bar still needs a board run.

- **COP-288 idle AFSK receive path.** The AX.25 demodulator
  (`afsk::Demodulator`) now evaluates its 417-tap band-pass only at every
  fourth 48 kHz sample, folded on its symmetry, and runs the mixer, one
  4-channel 25-tap matched filter, the level trackers and the six slicers at
  12 kHz. Magnitudes use `sqrt(i*i + q*q)` instead of `hypot`, and each slicer
  decides on the soft value interpolated at the decision instant. The IL2P
  receiver reads a 240-entry oscillator table instead of calling `sin`, `cos`
  and `fmod` per sample. On the x86-64 container class (AMD Ryzen 9 5950X,
  shared, load average 13-17), 20 s of -26 dBFS noise in 1024-sample reads
  costs 1.20-1.25 ms of thread CPU per audio second through the AX.25
  demodulator alone and 1.65-1.70 ms through it plus the IL2P receiver, down
  from 8.45-8.80 and 9.85-10.05 ms at `eb48839`. These ranges cover four runs
  per tree with `afsk_idle_cost.rs`. Across three alternating runs per tree,
  the median CPU cost fell from 8.49 to 1.25 ms for AX.25 (6.8x) and from
  10.00 to 1.65 ms for the pair (6.1x). The release test
  checks 2.6 ms per audio second for both figures: the ticket's bar of 1% of
  one Raspberry Pi 4 core (10 ms) divided by 3.84, the largest Pi 4 to x86
  ratio measured on the old receiver (the ticket comment's full-clock Pi 4
  figures, 32.6-33.5 and 36.8-39.0 ms, against 8.75-9.57 and 10.15-10.57 ms
  on this host class in planning). On aarch64 and arm the same test checks
  10 ms directly. No Pi has run the new receivers, so their Pi 4 figure,
  about 0.6-0.7% of a core for the pair and 0.4-0.5% for AX.25 alone, is an
  estimate by that ratio; the old code's `hypotf` was 12% of its Pi 4 profile
  against about 3% on x86, so the real ratio is more likely lower. On track 2
  (`tools/tnc-bench/run.sh`) coppa decodes 1002 packets, 1000 to 1002 across
  the eight start offsets, against 1000 and 998 to 1000 before. What remains:
  the constants were checked on one tuning track; informally, in planning, through the
  same offsets, track 1 went from 1020 (1020-1022) to 1022 (1020-1024), track
  3 stayed at 100 and track 4 went from 108 (108-109) to 108 (107-108, 107 at
  offsets 5, 20 and 35). The 25-tap matched filter is a narrow optimum
  (23 taps gave 996-999, 29 gave 997-998; see the constants in
  `crates/coppa-codec/src/afsk.rs`). Frame end positions are now resolved to
  4 input samples, inside the merge's 10-symbol tolerance. The busy detector
  (COP-289) and process polling (COP-292) are outside this bar, and on a Pi 4
  whose governor holds the lowest clock step `top` reads roughly three times
  these figures.

- **COP-289 idle busy detector.** `SpectrumSensor` keeps up to 8 FFT plans and
  Hann windows, most recently used first, plus its buffer and scratch, behind a
  `Mutex`; `BusyGate` transforms each segment once instead of twice; and the
  noise floor reads its 25th percentile with a partial selection instead of a
  full sort. Every spectrum, noise floor and busy transition is bit-identical
  (unit tests in `crates/coppa-ml/src/spectrum_sensor.rs`). Measured on a
  shared x86-64 container: 10 s of -26 dBFS noise in 960-sample blocks
  allocates 0 times and 0 bytes, down from 12,500 allocations and 29,405,000
  bytes, and the same holds for a mix of 960-, 1920-, 8192- and 100-sample
  calls (`coppa-ffi/tests/busy_gate_idle_alloc.rs`). The release test
  `busy_gate_idle_cost.rs` measured the gate at 4.20-4.23 ms per 10 s of audio,
  6.32x-6.60x cheaper than a copy of the old per-block work in the same
  process (0.92x on the unmodified tree), against the 4.53x the ticket's 1.36%
  to 0.3% of a Pi 4 core needs. The daemon's 4096-point WebSocket spectrum now
  allocates only its returned vector: 40 allocations and 655,360 bytes per
  10 s at 4 calls a second, down from 360 and 4,606,560. No Pi 4, Pi 5 or
  other aarch64 host has run the new detector, so its Pi 4 figure (about
  0.21% of a core, 1.36% divided by the measured speed-up) is a projection
  that assumes the ratio carries over, until COP-283's in-repo harness runs
  on hardware (`cargo run --release -p coppa-bench -- efficiency --workload
  busy-idle`; 0 allocations and about 0.5 ms per audio second on the x86-64
  container). A source that cycles through more than 8 block lengths plans
  again on each call, which is still one plan per transform where there used
  to be two per segment. The per-bin `log10` is now most of the remaining
  cost. A busy gate holds about 40-110 KB and the WebSocket sensor about
  130 KB of cached plans and buffers (planning measurement).

- **Full-CI hosted verdict budget (COP-200).** Local optimized groups pass below 25 minutes, but three same-revision hosted workflow verdicts below 30 minutes remain unverified. Other required jobs, runner queue time and cold caches can affect the complete result. See [full-CI measurements](testing/full-ci.md).
- **Fast-tier duration (COP-203).** ci.yml's platform and feature jobs take 40-63.5 minutes, mostly `cargo test --workspace --lib`. The required `CI` verdict waits for them, so it cannot arrive under 30 minutes. The fan-in waits up to 75 minutes. Cutting that wall time is not done. See [the fast-tier wait](testing/full-ci.md#fast-tier-wait).
- **coppa-daemon lib test duration (COP-239).** In a debug build the daemon lib binary took 3819.89 s on a 2-CPU quota, and most of that was CPU-bound DSP in paired-audio simulations that already run on a paused clock, which a paused clock cannot shorten. `cargo test` now builds dependencies and the DSP-path crates at opt-level 2, with debug assertions and overflow checks still on: the binary took 301.99 s on a 2-CPU quota in planning and 109.77 s on a 6-CPU quota in the implement phase, a per-test sum of 560.9 s against 7635 s (see [the duration record](testing/daemon-lib-durations.md)). `cargo build` and `cargo test` no longer share dependency artifacts, so running both compiles dependencies twice, and the cold compile cost at base is unmeasured. The effect on ci.yml's hosted fast tier is unmeasured, and it still skips `floor_connect::cop222_`. The websocket chat retransmit test still sleeps one RTO on the real thread. COP-249 removed the duplicate daemon-module tests from the binary; see [the daemon-unit counts](testing/full-ci.md#cop-249-daemon-unit-deduplication).

## COP-170 same-simulator comparison (first slice)

- **COP-214 black-box cable limits.** The Linux ALSA FIFO cable is a bare
  `file` PCM in the format a profile's `[audio]` table declares: `f32le` or
  `s16le`, mono, at 8000, 12000, 16000, 24000 or 48000 Hz (COP-221). The
  relay converts to the channel's f32le, 48 kHz, mono with integer-factor
  linear-phase FIR filters, so 44.1 kHz and other rates that do not divide 48000 are
  refused. The COP-214 planning probe found that ALSA `plug` conversion at
  12, 8 and 44.1 kHz gave RMS ratios of 0.772, 0.773 and 0.744, with about
  one third of samples zeroed, which is why the relay converts instead. The
  f32 path passed the integrity probe with correlation 1.000000, level error
  +0.00 dB and about 355 ms cable lead. In the COP-221 implement container
  the probe, opened in the declared format, printed correlation 1.000000 for
  s16le at 8000, 12000 and 48000 Hz and f32le at 24000 Hz, with leads of
  80 to 322 ms. Below 48 kHz the probe is noise limited to 0.35 of the rate,
  and the conversion passband ends near 0.38 of it, so a modem that puts
  energy closer to its Nyquist edge loses some of it. Each native FIFO is
  resized to hold about as much time as the f32 one; that needs Linux 2.6.35
  or later. If a sample an s16le modem would capture is past full scale,
  the relay stops, the trial is not recorded and the run exits with an
  error; f32le carries such samples unchanged. Since COP-256 the cable has a
  per-trial capture gain for s16le: one fixed whole-dB attenuation derived
  from the larger calibrated TX power (a 12 dB crest allowance), the cell's
  channel (a 4x fading allowance on MPG and MPP), its SNR and the native
  capture rate's filter, applied to both captures after the channel and
  before quantization, so the SNR is unchanged and the low end of the grid
  records instead of refusing. The gain is an estimate, not a bound: a
  modem whose crest exceeds 12 dB over its calibrated power, a fade beyond
  the allowance or a TX level that changes between frame types can still
  clip, and that block is still refused. The integrity probe and the
  calibration run at unity gain, so AC10's level check still measures the
  cable itself. The modem hears the attenuated level; a modem that gates
  on absolute level would behave differently from one on a real radio,
  and the CSV's `capture_gain_db` column records the attenuation so a
  reader can see it. At the published self-test reference powers
  (0.023498 and 0.020689) a fading cell attenuates about -9 to -15 dB
  across the SNR grid, but the derived attenuation grows with TX power
  and with noise (a TX power of 0.125 at 0 dB SNR computes -21 dB), so
  the column, not any fixed range, is the record of what a trial
  applied. A resumed run must derive the same gain for the requested
  cell, so recalibration across a whole-dB boundary needs a fresh
  `--out-dir` or `--ref-power A,B` copied from the recorded row's
  `ref_power_a` and `ref_power_b` fields, and a CSV from before the
  column is refused. The
  channel noise covers the whole 24 kHz band at a level set by
  the modem's TX power: at 48 kHz and a TX power of 0.125 its standard
  deviation is 1.0 at 0 dB and 0.32 at 10 dB. No
  non-coppad modem has run a trial through the native cable yet; the s16le
  path is proven with a scripted station, not a real modem.
  A resumed CSV is matched on the profile's name, not its `[audio]` table, so
  a profile that changes its format needs a new name or a fresh `--out-dir`.
  The f32 probe still builds its signal after starting the streams: in the
  same container, writing from the first callback lost about 1000 samples and
  gave correlation 0.998959. In the COP-221 container one coppad VARA trial
  (wgn, 30 dB, 2048 bytes) capped at 512 bytes once, then completed in
  52.2 s on rerun; the base commit completed it in 52.4 s. Real-time trials keep fixed channel seeds but
  scheduling can change their results. PathSim's delay offset is not measured.
  The six published self-test rows counted starved and overflow ticks from
  the payload write, so each trial's roughly 7 s connect is outside their
  counts. That includes COP-227's re-record, which ran before COP-224 moved
  the count to the dial; the rows have not been re-recorded since.

- **COP-261 CRLF comparison pages.** `.gitattributes` pins LF for
  `docs/benchmarks/comparison.md` and everything under `results/compare/`, so
  a fresh `core.autocrlf=true` checkout passes `coppa-bench compare --check`.
  A checkout made before COP-261 keeps its CRLF copies until Git writes them
  again. Commit or stash any edit under those paths, then run `git diff
  --name-status --exit-code HEAD -- docs/benchmarks/comparison.md
  results/compare && git diff --name-status --exit-code --cached --
  docs/benchmarks/comparison.md results/compare && git rm -q --cached -r --
  docs/benchmarks/comparison.md results/compare && git checkout HEAD --
  docs/benchmarks/comparison.md results/compare` once to rewrite them. On a
  clean checkout it prints nothing. While the paths still hold a staged or
  unstaged edit, which the checkout step would otherwise discard, one of its
  two `git diff` steps lists the edited files and exits 1 without touching
  them. Git does not report an edit to a file marked assume-unchanged or
  skip-worktree, so the guard misses it and the checkout overwrites it. If the
  last step fails or is interrupted, the index may already lack the paths, so
  a rerun lists each one as `D` and stops, and a file may be missing. Fix what
  made it fail, run `git checkout HEAD -- docs/benchmarks/comparison.md
  results/compare` to restore the index and the files as LF, then run the
  refresh again. The renderer does not normalize line endings itself: a CRLF
  page, such as one an editor saved or one passed with `--page` outside those
  paths, still checks as stale, and `compare` rewrites it with mixed line
  endings.

- **COP-244 KISS ring history.** COP-246 runs coppad's receive decode and floor
  detector off the event loop and drains the input ring while the job runs.
  The default 8192-sample ring now preserves the next frame when a decode takes
  longer than the ring holds audio: the loaded 2 KB KISS trial completed with
  zero receiver-side overflow warnings. Before this change, a 16384-sample
  ring under four busy loops on two CPUs lost a datagram and reached the 600 s
  cap at 1148 of 2048 bytes. The published COP-244 profile keeps its measured
  131072-sample ring; those older rows used that setting. Whether receive
  overflow contributed to COP-237's capped VARA-style and ARDOP trials remains
  unmeasured.

- **COP-258 drains the input ring during sender-side TX encode.** COP-258
  moved every transmit encode (KISS datagrams, sessionless sends, ARQ replies
  and retransmits, session data, outer-code bursts, floor fragments,
  keepalives, handshakes and station IDs) onto one blocking job at a time,
  through the additive `coppa-engine` `TransmitHalf` take/put API, and made
  the PTT pre-delay a draining wait, mirroring COP-246's receive-side fix.
  While a job runs, the event loop polls the input ring on a 5 ms interval.
  At the default 8192-sample ring size, the loaded 2 KB KISS trial delivered
  all 2048 bytes exactly, with zero warnings during payload encode, station-ID
  encode, and PTT pre-delay. The receiver logged zero warnings. The sender
  reported 960 dropped samples at startup, before its first datagram.
  An actual overflow still logs `Audio input buffer overflow` once per counter
  increase, including one discovered while keyed. Deterministic tests check
  for zero drops during a 400 ms encode hold and a 400 ms pre-delay
  (COP-258, AC1-AC4).
  Before the fix, the loaded trial logged three sender warnings about 52 ms
  after each key-up, dropping up to 31168 samples; COP-258's research showed
  most of that audio arrived before keying, while the loop was blocked in the
  encode, and the warning only printed at the next drain after the pre-delay —
  so the loss was mostly unkeyed channel audio, not self-monitor audio as the
  old bullet claimed. Host scheduling stalls outside the encode path, a
  blocking PTT backend, and delivery under eight busy loops remain uncovered:
  the existing overflow warning still reports such loss.

- **COP-227 re-recorded self-test.** COP-227 re-recorded the six black-box
  self-test rows with coppad 0.18.0 and the seeded payload: 2/6 completed
  (2/3 WGN 30 dB, 0/3 MPG 20 dB, 2 KB). The coppad 0.16.0 rows it
  replaced completed all six with a 256-byte ramp payload. Each capped trial
  had delivered 518 to 1620 bytes when the 600 s cap ended it. COP-236
  diagnosed a WGN 30 dB stall with the same signature (next bullet).
  Whether it explains these rows is not measured; COP-237 tracks them.

- **COP-236 retransmit allowance and capture integrity.** At WGN 30 dB on
  the black-box cable, coppad resent a level-2 eight-codeword frame just
  before it processed the frame's ACK: the 12.341 s timeout had no term for
  decode or audio-path latency, and the ACK was decoded 12.60 to 12.69 s
  after the send. The duplicate cost the next segment and the session fell
  back to the floor. The research traces were stopped at 300 s, so for
  them running to the 600 s cap is inferred from the floor's ~18 s
  fragment exchanges. The COP-236 report's cap rows (512 and 517 bytes
  delivered) are evidence of the original symptom; no trace ties them to
  this race. coppad now adds a
  fixed 1 s to the OFDM segment floor (`SESSION_ACK_PROCESSING_ALLOWANCE`),
  0.65 s past the latest measured decode. It does not scale with level,
  codeword count or host load, so a slower decode can reopen the race, and
  a lost frame is resent later than before. Floor frames now share the
  -6.02 dBFS digital peak (COP-251), but their constant-envelope RMS still
  differs from OFDM. The black-box integrity probe can
  also fail on its own, before any coppad starts. In the COP-236 runs it
  failed 3 times, each time on a run pinned to two cores and with
  correlation 0.998959. None of the 30 unpinned supporting runs failed. The
  COP-236 record analyses one of the three failed captures, in which the
  first 20 ms block arrived about 335 ms early. The record has no capture
  analysis for the other two, so it does not show whether their first
  block also arrived early. The score alone cannot show it. In the COP-221
  container, a probe variant that lost about 1000 samples also scored
  0.998959, as the COP-214 bullet above records. A failed probe fails the
  COP-236 release matrix for the binary it ran on, and a later successful
  restart on the same binary cannot qualify it. The 30 supporting runs
  are the second attempt on a binary whose first attempt had already
  failed its probe, and the first matrix, on another binary, also failed
  a probe. No recorded batch qualifies as the COP-236 release matrix, so
  COP-236's release acceptance is unproven. COP-253 changed the gate to
  discard the signal's leading 20 ms tick before alignment and scoring, as
  the owner's scope note sanctioned. The correlation threshold, level bound
  and starvation and overflow gates are unchanged. A capture shaped like
  the analysed one now passes, and a dropped or reordered block after the
  first 20 ms still fails. The gate no longer checks those first 20 ms, so
  a cable that loses only them also passes. The fix rests on the one
  analysed capture: if the other two failed for another reason, such as
  lost samples mid-signal, the probe can still fail on those runs. See
  [the COP-236 record](testing/blackbox-cop236.md).

- **`coppa-bench compare` publishes coppa rows only, with 8 trials in each of its 42 cells.** [docs/benchmarks/comparison.md](benchmarks/comparison.md) holds 8 trials per cell of the `link-l2` row (library `Link`, level 2, floor off) on WGN, MPG and MPP at 30 to 0 dB, for 2 KB and 16 KB transfers. COP-215 recorded the fading 16 KB cells, so the bare `compare` runs no trial on the committed data. With 8 trials a cell's 95% interval is wide wherever trials vary. The numbers come from two library `Link`s in virtual time, not from coppad, and the two stacks were seen to disagree under fading during COP-170 research. The runner writes the payload at the caller's CONNECTED, which avoids the half-open state that waiting for both ends hits under fading (COP-169 section). Each row's SNR reference is the clean frame power at that row's level, so rows at different levels see different absolute noise at one SNR label. The page's numbers were recorded on Linux x86_64 and are bit-reproducible there only. COP-214 adds a Linux ALSA FIFO black-box harness with an integrity probe and VARA-style, ARDOP and KISS adapters. The published self-test uses two unmodified coppad processes; its real-time results can vary with scheduling. The KISS adapter sends a datagram only while fewer than eight, coppad's queue depth, are unaccounted for at the receiver, and presumes the oldest lost after 60 s with nothing received. A KISS modem with a shorter queue, or one that pauses or takes longer than 60 s to send a datagram, can still drop datagrams before they reach the channel. The Watterson cross-check is now recorded in `results/compare/channel-check.csv` (COP-214): Good, Moderate and Poor met the delay, path-power, Doppler and 3 kHz noise tolerances at 48 kHz. The documented codec2 Poor delay is 1 ms, half coppa MPP's 2 ms; PathSim defines no matching preset delay, so its offset is not measured.

- **COP-136 hardware simulator harness.** `coppa-bench compare hardware`
  is tested only against scripted VARA-style stations
  (`crates/coppa-bench/tests/compare_hardware.rs`). No simulator, sound card
  or radio has run it, and no stage of the run book
  (`docs/testing/hardware-matrix.md`) has run, so the comparison page's
  "Hardware simulator" region shows no rows. One rehearsal ran it on
  2026-12-27 in a Linux container against two release coppads joined by
  `tools/pat-loop/relay.py`, which adds no noise or fading: WGN, 30 dB, 2 KB,
  2 trials, both `complete` with all 2048 bytes (connect 6.3 s and 3.6 s,
  wall 36.4 s and 33.7 s). Its rows were written outside the repository and
  are not a stage 1 result. A hardware row's SNR is the
  simulator's own setting, and the IONOS manual pages read so far do not
  define its signal reference, so a library row and a hardware row at the
  same nominal SNR can differ by that reference. Both coppads keep running
  across the trials of one cell, unlike the black-box self-test, which
  starts fresh ones for each trial; the run book restarts them between
  cells.

- **Debian appliance candidate (COP-123, 2026-11-19).** The release workflow builds three `.deb` candidates and the setup server has process-level tests on Linux with no sound card. This phase did not install a candidate on a systemd host or test a physical radio. Publication is pending the maintainer's release decision. See `docs/tutorials/debian-appliance.md`.

- **Daemon telemetry test timing (COP-216, COP-219, COP-238, COP-250, COP-268).** macOS Platform Checks for PRs #272 and #278 failed when wall-clock quiet windows ended before the CONNECT_REQ PTT bracket arrived. Under CPU load, the later retry could also appear during the host-data check. The connecting test uses COP-219's `await_ptt_bracket` to wait for `PTT ON` followed by `PTT OFF` and report the lines seen if the bracket is missing. COP-216 pauses the Tokio clock in both host-data tests, so the 15 s bracket deadline and the 1500 ms quiet windows for host data use virtual time. The macOS Platform Check for PR #296 failed when a 2 s `read_line` wait in `connect_gets_ok_before_its_outcome` expired before the daemon's `OK`. COP-238 pauses the clock in that test and moves it to OS-assigned ports. COP-250 moves `disconnect_gets_ok`, `pat_startup_commands_each_get_their_reply`, `replies_go_only_to_the_client_that_asked` and `iamalive_reaches_the_command_port_while_running` to a paused Tokio clock and OS-assigned command and data ports. A paused clock does not protect a wait from a reply that is still crossing the loopback socket. Tokio advances a paused clock to the next timer whenever the runtime is idle, and that check cannot see bytes the kernel has not yet delivered. `connect_gets_ok_before_its_outcome` failed this way on PR #335's macOS Platform Check (job 152361457547), and on Linux a proxy that delays each reply by 100 µs reproduces the failure. COP-268 reads the replies in that test, in `disconnect_gets_ok`, `pat_startup_commands_each_get_their_reply` and `replies_go_only_to_the_client_that_asked`, and the `VERSION` greeting of every test that uses `connect_bridged_vara_client_ephemeral`, with `read_reply_line`. That wait keeps the runtime busy, so virtual time does not move until the line arrives, and it fails after 10 s of real time, not counting time the thread spends frozen. `connect_gets_ok_before_its_outcome` is no longer exposed: on Linux it passes with 3 s of added delay per reply and with 40 s thread freezes. Its 300 ms quiet windows still use virtual time, so a late stray line can slip past them, but they cannot fail a correct daemon. Two paused tests are still exposed because their waits need virtual time to pass: `iamalive_reaches_the_command_port_while_running` fails from 5 ms of added reply delay, and the `await_ptt_bracket` wait in `host_data_while_connecting_is_not_transmitted` fails at 100 ms. The golden-WAV SNR window and `read_line` waits in tests that still use a live clock remain subject to wall-clock delays.

## COP-262 trusted dispatch

- **Heads the Codex gate's trust guard blocks (fork, untrusted author, draft, unknown input) get only the fast `ci.yml` tier via the native `pull_request` path, not the full suite.** `wait-for-codex.yml` dispatches `ci-full.yml` only for a head in this repository, opened by a trusted author, and not a draft (see `docs/DECISIONS/2026-12-03-codex-gate-trusted-dispatch.md`). manta runs its full suite natively for those PRs (MAN-243 decision D3); coppa deliberately does not, because `ci-full.yml` has no `pull_request` trigger and adding one changes cost, required-check topology and risks the HAG-106/108 double-check-run problem. So full-suite coverage for an outside contribution requires a maintainer's manual `workflow_dispatch` of `ci-full.yml` with the head SHA — the blocked-case comment on the PR says exactly that. The guard is proven only by the mocked pre-merge harness (`tests/codex_gate_trusted_dispatch.rs`), which is the same evidence standard COP-141 set, because a PR that edits this workflow never runs its own change under `pull_request_target`.
- **The Codex gate's severity check reads the badge, not the substance, and its thread list still has a size ceiling (COP-326, 2026-12-25).** `compute-verdict` in `wait-for-codex.yml` blocks on, and never auto-resolves, an unresolved Codex thread whose first comment is badged P0 or P1 or has no readable `P<n> Badge`. It trusts the badge: a serious finding Codex badged P2 still auto-resolves when its file changes, and a P1 a person resolves without fixing passes. The thread list reaches `jq` as one `--argjson` argument, which Linux caps at 128 KiB; cutting each first comment to 200 characters and compacting the JSON keeps 200 threads at 112,401 bytes, but at roughly 230 to 250 threads, depending on path length and replies, the step fails with `Argument list too long` again. Proven only by the mocked harness `tests/codex_gate_severity_gate.rs`, since a PR that edits the workflow never runs its own change. See `docs/DECISIONS/2026-12-25-codex-gate-high-severity-findings.md`.

## COP-278 received-audio recording

- A frame that straddles a roll (a new pair started while the frame was on
  the air) is logged in the later file with a negative `sample`. It replays
  from neither file.
- A frame that decoded only by HARQ combining with an earlier copy can fail
  on replay when that copy is in an earlier file, because a replay of one
  file has nothing to combine it with.
- After a receiver rebuild (a CP or band change, a `reconfigure`, or a level
  change that moves a level-derived engine between HF and VHF), the logged
  `sample` of a later frame can differ from the `frame_start` that `coppa rx`
  reports by a few samples. The planning probe measured 1 and 10 samples.
  Offsets before the first rebuild match exactly. Since COP-287 a level change
  within one profile does not rebuild.
- Spans received in short-CP mode do not replay, because `coppa rx` has no CP
  option. A `receiver` line in the log marks where the CP mode changed.
- Floor frames are logged with only `sample_end`, the position where decoding
  finished, and `coppa rx` does not decode floor frames.
- Candidates whose protected header never decoded are not logged, so a frame
  lost before its header leaves no line. Logging them would log every noise
  burst.
- `tx_on`, `tx_off` and `ring_overflow` positions are accurate to one input
  ring drain (`[audio] buffer_size` samples), not to the sample.
- No daemon code enables squelch today. If a later change does, the offset
  mapping must count squelched chunks, or every later `sample` drifts.
- Owner-only modes (0700 directory, 0600 files) are applied on Unix only.
  On Windows the files take the directory's default ACL.
- Recording is not available in TNC mode (`coppad --tnc`), and coppad never
  uploads recordings.

## COP-284 HF band-pass CPU cost

`Fir::filter_block` runs the 601-tap HF band-pass by FFT overlap-save on long
blocks. On an x86-64 host (Ryzen 9 5950X, shared), a level-4 maximum-size
single-codeword frame encodes in 0.86 ms (17.0 ms before), and the band-pass
is 1.0 percent of its clean decode (46.5 percent before). Measurements and
method: `docs/benchmarks/2026-12-23-cop-284-hf-band-pass-cpu.md`.

- **No Raspberry Pi run.** No Pi hardware was reachable. The Pi 4 figures in
  the log are projections through measured Pi 4 to x86-64 ratios, not
  measurements. `cargo test --release -p coppa-engine --test hf_frame_cpu`
  asserts the ticket's literal bars (15 ms encode, band-pass under 15 percent
  of decode) on aarch64, so a run on a Pi 4 checks them directly.
- **Long blocks are no longer bit-identical.** A finite block of at least
  1,748 samples with a peak in `[1e-25, 1e25]` now differs from the direct sum
  by up to about 2e-6 of the block peak (measured 1.8e-6 of the input peak,
  2.1e-6 of the output peak), against the 1e-5 contract in the
  `filter_block` doc comment. Short blocks, blocks holding a NaN or infinity,
  blocks with an extreme peak, and filters whose taps are non-finite or whose
  absolute sum (alone or times the peak) is outside `[1e-25, 1e25]` stay
  bit-identical. `StreamingFir` and `DecimatingFir` stay bit-identical.
- **armv7 was not measured.** rustfft 6.4.1 has a NEON path on aarch64 only,
  so armv7 runs its scalar FFT, which is still O(N log N).
- **`Fir::new` costs about 0.14 ms for 64 or more taps**, because it plans the
  FFT. Modems and transceivers pay it once. `coppa_channel::ssb_filter` builds
  its filter per call and pays it every call.
- **The streaming header window is still filtered twice** (once in
  `demodulate_header`, once in `receive_core`). That second pass now costs two
  FFT block pairs, about 0.1 percent of a streamed frame's receive, so reusing
  the first pass was dropped.
- **Idle streaming sync search: x86-64 only.** It now measures 0.00095x real
  time (`streaming_perf` `[1]`, 0.0060x before), under the phase-1 0.005x sync
  CPU target that COP-126's pre-filtered detector measured at 0.00557x. That
  is an x86-64 measurement; the Pi was not measured.

## COP-301 sync confirmation share

- **Confirmation is 5-8% of a clean HF level 8 decode, not under 5%.** On an
  x86-64 host (Ryzen 9 5950X, shared), the median `confirm_perf` share was
  5.4% at load 13 before the plan's Phase 5, and 5.9% at load 27-29 after it
  (7.5% at load 46), down from 11.5-13.3% before COP-301. The share moves
  with host load. Phase 5 (the real-input analytic transform and paired
  energies) is built and saves about 7% of the confirmation time. What
  remains is the per-hypothesis correlation and scoring work. The two levers
  left, fewer hypotheses and a 5-smooth analytic size (which re-records two
  VHF pins), are outside the COP-301 plan. Measurements: BENCHMARKS.md,
  "COP-301 sync confirmation cost on current main".

## COP-277 C library packaging

- **C library packaging covers Linux, plus iOS and Android as mobile
  libraries (COP-277, 2026-12-24; COP-171, 2026-12-27).**
  `tools/ffi/install.sh` and the `coppa-dev-<version>-<target>.tar.gz`
  archives cover x86-64, aarch64 and armv7 Linux. The iOS and Android
  libraries and their gaps are in "COP-171 mobile libraries" below. What is
  not covered:
  - There is no macOS or Windows install path and no macOS or Windows
    developer archive. The script exits 2 on any system other than Linux.
  - The aarch64 and armv7 libraries run only under qemu-user in the release
    rehearsal. No ARM hardware has run them.
  - `cc -static` fails with `cannot find -lgcc_s`, because `Libs.private`
    is rustc's `native-static-libs` line verbatim and that line names
    `-lgcc_s` (measured). A fully static program must drop that flag.
  - With both libraries in one prefix, `-lcoppa_ffi` always takes the shared
    library, even with `pkg-config --static`. A static link must name the
    archive with `-l:libcoppa_ffi.a` (measured).
  - A prefix outside the loader's search path needs `LD_LIBRARY_PATH` or an
    `ldconfig` run. The script sets no rpath and runs no `ldconfig`.
  - The library always goes to `<prefix>/lib`. There is no `lib64` or
    multiarch option.
  - The Python binding is not tested against an installed library. Its
    `ctypes.util.find_library` fallback is untested.
  See `docs/DECISIONS/2026-12-24-c-library-install-and-developer-archives.md`.

## COP-171 mobile libraries

- **The release builds the iOS and Android libraries, but no sample host or
  phone has run them yet (COP-171, 2026-12-27).** Each release carries
  `coppa-ffi-<version>-ios.xcframework.zip` (static, arm64 device and arm64
  simulator, iOS 15.0) and `coppa-ffi-<version>-android.aar` (shared,
  arm64-v8a and x86_64, API 24, 16 KB pages). `tools/ffi/mobile.py` checks
  their architecture, platform, minimum OS, SONAME, page alignment, linked
  libraries and exports. What is not done yet:
  - The Kotlin sample (`bindings/kotlin-sample/lib`) runs its link exercise,
    `ModemPump` and the 2 KB audio-deadline bench on a desktop JVM only, and
    ci.yml runs its tests (not the bench) on every pull request. Its Android
    app, the Swift sample (`bindings/swift-sample`) and the CI jobs that would
    run them on an Android emulator and an iOS simulator are not in the
    repository yet.
  - No Android lint checks the Kotlin sample's calls against `minSdk = 24`,
    because the Android app is not in the repository. `AndroidApiTest`
    refuses only the one newer JDK method a review found
    (`ByteArrayOutputStream.toString(Charset)`, API 33, COP-342). Another
    call newer than API 24 would still pass the JVM tests.
  - The Kotlin sample's Gradle build pins its plugin and JNA by version, not
    by checksum, and there is no Gradle wrapper (clean-room policy decision
    5). `tools/ffi/install-gradle.sh` pins Gradle itself by sha256.
  - No phone has run the libraries (COP-340).
  - The XCFramework has no x86_64 simulator slice and no macOS slice; the
    AAR has no 32-bit ABIs and no Prefab package for NDK C/C++ builds.
  - At speed levels 1-4, `coppa_next_frame` returns a frame only after 20 ms
    more audio follows it (measured in the COP-171 plan phase). `coppa.h`
    does not say so.
  - `coppa_link_process` took up to 12.5 ms per call from C on a desktop
    Ryzen 9 5950X (COP-171 plan phase). An app that calls it from a 20 ms
    audio callback on a phone has little margin; call it from a worker
    thread instead.
  See `docs/DECISIONS/2026-12-27-mobile-libraries-and-sample-hosts.md`.

## COP-311 push short-circuit

- **Semgrep Cloud's default-branch view refreshes only on direct pushes and
  manual dispatches.** Since COP-311, `semgrep.yml`'s push run skips when the
  SHA was already scanned by the merge-queue run; that queue scan uploads under
  the `gh-readonly-queue/*` ref, so the `refs/heads/main` findings view in
  Semgrep Cloud no longer updates per merge (7.8% of the runner minutes the
  ticket saved). A manual `workflow_dispatch` of `semgrep.yml` refreshes it.
  Proven only by the offline harness `tests/semgrep_contract.rs`, because a
  workflow that edits itself never runs its own change on `push`.
- **Gated-tier main-scope caches are seeded only by `workflow_dispatch`.**
  After COP-311, push runs skip the gated tier, so `clippy`/`msrv`/`ffi-abi`
  keys under `refs/heads/main` are written only when a person or the Codex gate
  dispatches `ci-full.yml`. COP-312's `save-if` rule must keep allowing
  `workflow_dispatch`, or the gated tier loses its main-scope seeds entirely.
  Restore still works from older entries via rust-cache's prefix fallback, so
  the effect is slower builds, not failures.
- **The short push run is proven offline, not live.** The contract tests run the
  real probe and fan-in scripts against fake check-run pages. The two live gates
  (one real merge showing the short push run; one dispatch/manual run of an
  unproven commit still running fully) are recorded under the ticket and run
  after the change merges.

## COP-176 image packages

COP-176 added a DigiPi package (`contrib/digipi/`, guide `docs/tutorials/digipi.md`) and an
X6100 Buildroot package (`contrib/buildroot/package/coppa/`, guide `docs/tutorials/x6100.md`).
Their upstream pull requests are recorded in `docs/tutorials/upstream-packages.md`.

- **Neither package has run on its device or over the air.** Tests render the DigiPi config and
  the X6100 init script's config and run them through `coppad --check`, and start coppad on ALSA
  `null` PCMs named like the X6100's. No DigiPi, no X6100, no Buildroot build and no radio were
  used, and no Winlink session has been carried by either package.
- **The X6100 package is receive only.** The X6100 GUI is the only program that keys the radio
  (CAT PTT over its own i2c link) and documents no PTT interface for other programs, and the
  GUI's rule is that nothing transmits on its own. The default config sets `ptt_method = "none"`,
  VARA off and an empty callsign. Finding an undocumented interface would mean reading the GUI's
  copyleft source, which the clean-room policy forbids. A rigctld-protocol PTT listener in the
  GUI would need no coppad change.
- **Cortex-A7 CPU load and the X6100's 16 kHz audio path are unmeasured.** The image's
  `mixcapture` and `mixplayback` PCMs are `plug` over `dsnoop` and `dmix` of `hw:0,0` at
  16000 Hz; coppad runs at 48 kHz, so ALSA resamples both ways. Whether an X6100's CPU keeps up
  with receive while the GUI runs is not known.
- **The X6100 token sits on the DATA partition.** `/mnt/coppa/coppad.toml` holds the dashboard
  token in plain text next to the image's SSH key backup. Anyone who can read the SD card, or
  browse `/mnt` through the radio's own web server on port 80, can read it.
- **coppad runs as root on the X6100.** `S97coppad` starts it through `start-stop-daemon`
  without a user, so the WebSocket dashboard on `0.0.0.0:8400` and the mDNS responder run with
  root rights on the radio. A bug in coppad's WebSocket or HTTP handling would be reachable from
  the radio's Wi-Fi with those rights. The package creates no unprivileged user with access to
  the image's ALSA devices; doing so needs a build on the image, which COP-176 did not have.
- **DigiPi PTT depends on DigiPi's rigctld.** `coppa.service` requires `rigctld.service`. If
  rigctld is not answering within 15 s, the launcher starts coppad without PTT control
  (`active=none`), and it stays without PTT until coppa restarts, even once rigctld answers;
  stop and start coppa after fixing rigctld.
- **A Pi Zero 2 W is unmeasured.** DigiPi runs on it, and the armv7 build may run there, but no
  CPU or timing figure exists for it. ARMv6 boards (Pi Zero W, Pi 1) have no build at all.
- **Both stations must run coppa.** coppa is not RF-compatible with VARA, so a VARA station or a
  VARA RMS gateway cannot hear a DigiPi or X6100 running coppa. The only Pat throughput figure is
  the dated 17 B/s in `docs/PAT.md`, measured before COP-38.
- **The address-origin rule trusts the address a connection reached.** With
  `[host] websocket_allow_address_origin = true` (both packaged configs), a page served from
  `http://<host IP>:<port>` may open the WebSocket with the token. A host name never matches, so
  a DNS-rebinding page cannot use the rule, but any page served from that exact address and port
  can.

## COP-282 TCI client

The client has not been tested against a real ExpertSDR3 or Thetis station.
The TCI PDF does not state byte order; the implementation assumes little-endian.
Only float32 mono audio and one receiver are supported. Whether the radio
unkeys when a keyed client disconnects is unknown. PTT confirmation and fresh
FREQ reads can each block the daemon event loop for up to 1 s, as rigctld does.
If coppad stops while the link is down and the lost session may have keyed the
radio, it makes one connection attempt that sends `TRX:0,false;`, and waits at
most 5 s for it (COP-395). An unreachable or unresponsive server, a wait that
runs out (for example, behind a reconnect already in progress), or a forced
exit (a second stop signal, `kill -9`) can still leave the radio keyed. The
attempt has not been tried against a real radio program.
If the server confirms 8000 or 12000 Hz instead of the requested 48000 Hz,
coppad resamples without checking that the profile's carriers fit below half
that rate, so a profile with carriers above 4 or 6 kHz loses them.

## COP-283 process-mode efficiency measurement

`coppa-bench efficiency process` measures release `coppad` and `coppa tnc`
processes over a private ALSA file-PCM cable. A station's window fails if the
cable dropped a block from that station's capture, or delivered less than 90%
of the station's wall window as audio. Method and results:
`docs/benchmarks/2026-12-28-cop-283-efficiency.md`.

- **A stall near the end of a window can go undetected.** The relay aims to
  write one 3,840-byte block every 20 ms. A write shares a pipe page only if the
  whole block fits in the space left on the page. The FIFO keeps the size
  Linux assigns, which can vary with page size and per-user pipe limits.
  With 16 pages of 4 KiB, an empty FIFO has a nominal capacity of 64 KiB and
  holds 16 blocks or 0.32 s of audio, as measured on Linux. For 16 pages of
  16 KiB, the calculation gives 256 KiB nominal and 64 blocks or 1.28 s of
  audio. The first refused write depends on how much is already queued and
  when the relay writes. If there are no drops and the window meets the 90%
  rule, the measurement can count unread audio and understate CPU time per
  second of audio read.
- **The 90% rule assumes the relay keeps its 20 ms cadence.** A relay thread
  that runs late skips the periods it missed instead of catching up, so it
  delivers fewer blocks than the wall clock allows. On a host loaded enough to
  delay it by more than a tenth of a window, a healthy case fails. At load
  averages of 10 to 24 on the cloud x86-64 host, `audio_s` stayed within
  0.02 s of `wall_s`. No run above load average 24 was made.

## COP-305 connected-session speed level

`[session] adaptive_speed_level` lets a connected session follow the
receiver's recommendation carried on each session ACK (SPEC §18.3,
`docs/OPERATING.md` "Session speed level").

- **Off by default: measured and not adopted.** The COP-368 bench session
  arm (BENCHMARKS.md, "COP-305: connected-session speed-level adaptation")
  failed Decision D8 against fixed level 2: on Watterson Moderate 24 dB, adaptive moved 0.3 B/s against fixed level 2's 0.5 B/s; on Watterson Poor 24 dB, adaptive moved 0.7 B/s against fixed level 2's 0.8 B/s. The key
  stays `false` until a change to the controller or the receiver's
  recommendation passes the same rule.
- **The bench session arm simplifies coppad.** `crates/coppa-bench/src/session_rate.rs`
  models no low-rate floor (a default session moves to the floor after two
  unanswered windows, so "fixed level 2" is not exactly today's default
  session on bad channels), no station IDs, no keepalives from the sending
  station and no air collisions (a key-up due while the other station is
  keyed waits for it, which coppad does not). Each frame is decoded from a
  capture with 0.35 s of lead-in and 0.25 s of tail, not continuous audio.
  ACKs and keepalives always go at level 2. The receiver's keepalive goes
  exactly 30 s after its last activity, not on coppad's 5 s cleanup tick, and
  evidence from a keepalive that starts before a poll tick counts at that
  tick even if it ends after it. A frame keyed before the 1,800 s cap that
  ends after it still delivers its bytes, and a transfer it completes counts
  as completed with elapsed past the cap. The five private daemon constants
  and the fade-hold level rule are copied into that file with nothing tying
  them to `event_loop.rs`. Each channel has ten realizations.
- **A retransmission steps down only within its codeword count.** Each
  unanswered window lowers the controller one level, and the retry goes at
  the most robust level from the controller's level up to its first-send
  level whose budget holds the segment at the codeword count of its first
  send; the count never grows, and a level too small is skipped. With per-codeword budgets of 56, 117,
  117, 178, 158, 117, 178 and 158 bytes for levels 1 to 8, a full segment cut
  at level 6 can drop to levels 2 to 5, one cut at level 7 only to level 4,
  and one cut at level 8 only to levels 4, 5 or 7. Otherwise it repeats at its
  first-send level, and only the next segment or fade hold goes lower.
- **Inactive on HF_NARROW and under RS(12,6) fade protection.** Those
  sessions keep a fixed level. The receiver still sends the recommendation.
- **No probing in sessions.** The controller climbs only on recommendations
  and never sends a frame above one to test the channel, so a recommendation
  that reads low holds the session low.
- **Slower retransmission while engaged.** The per-transmission RTO floor
  budgets the peer's ACK at level 1, because the peer picks its own ACK level,
  so a lost frame waits longer before it is sent again than in a fixed-level
  session.
- **Older binaries were not run against the new ACK byte.** That coppad
  releases before 0.22.0 ignore it rests on SPEC §18.4's parse rule
  (`TransportPdu::from_bytes` keeps trailing bytes as payload) and on the
  current readers using only `ack_num` and `ack_bitmap`.
- **The library `Link` adapts only when opted in, and was accepted on a
  clean cable only (COP-307, 2027-01-01).** `LinkConfig::adaptive_speed_level`
  (C: `coppa_link_config_v2_t.adaptive_speed_level`) is off by default, as
  coppad's flag is, because COP-368's daemon bench missed its fading
  threshold. Its acceptance tests run two Links, and a Link against coppad,
  on noiseless virtual cables; no fading, noise or on-air run measured it. A
  Link's session ACKs to OFDM data carry the recommendation whether or not it
  adapts, so an adaptive coppad now adapts against any 0.24.0 Link. A Link
  never changes its OFDM profile: the ladder is the configured level's
  profile (levels 1-8 on HF; 1-4 or 5-9 on a level-derived band). The
  retry step-down and the level-1 ACK allowance above apply to it too, and
  an engaged v1 session, or one whose peer has sent data below the starting
  level, holds for the peer's data at the ladder's slowest level. A segment
  cut full at a high level cannot retry below the lowest level whose budget
  holds it (level 4 for a full level-4, 7 or 8 segment on HF). On a session
  without the robust floor, a fade that needs a lower level can therefore
  exhaust the retries where a link fixed at that lower level would not. The
  Link has no fade hold and never re-cuts an in-flight segment. `Link::tx_speed_level` reports transmit levels only; the receive
  level is in `Link::stats`.

## COP-275 channel monitor

coppad's opt-in `monitor` WebSocket stream and the dashboard's Monitor tab list
every coppa MAC frame the station decodes or keys. The message is described in
`docs/HOST-API.md` ("Channel monitor") and the tab in `docs/OPERATING.md`
("The Monitor tab").

- **Floor frames have no S/N or level.** The floor decoder reports neither, so a
  floor frame's message has no `snr_db` or `speed_level`, and the tab shows
  `S/N —` and `floor`.
- **Frames without a MAC header, and failed decodes, are not listed.**
  Sessionless ARQ data and ACKs, CP-control frames, raw non-ARQ chunks, TUNE
  and CW-ID tones carry no source or destination. Failed and header-only
  decodes show only in the `decode_fail` count. A busy channel full of such
  traffic can look quiet on the Monitor tab.
- **Lossy delivery has no gap marker.** `monitor` shares the 64-message lossy
  broadcast channel with `spectrum`, `audio_level` and `log`. A slow client
  skips messages and is not told how many it missed.
- **No history.** A client sees only frames decoded or keyed after it opts in,
  and a dashboard reload starts with an empty list. coppad keeps no monitor log
  and saves none to disk.
- **RX time is decode time.** `timestamp_ms` on an `rx` message is when coppad
  finished decoding the frame, not when it was on the air, and a floor frame can
  surface one audio chunk later than an OFDM frame heard at the same moment.
- **Content is shown raw or not at all.** A chat-stream segment shows as its raw
  bytes, because a third station cannot tell whether the pair negotiated chat.
  A fade-protected (`outer_data`) frame shows its size only; coppad does not
  rebuild another pair's block, byte stream or files.
- **A TX frame is reported when it is keyed.** If the transmission is cut short
  by `max_tx_duration_s` or by ABORT, its frames were still reported as `tx`.

- **COP-310 and COP-335 fuzz scope.** The gated fuzz smoke job covers production byte parsers, including the WebSocket and dashboard port's request head, handshake gate and text requests (COP-335). It does not cover in-demodulator AFSK/G3RUH FX.25 tag and flag search or OFDM/floor/LDPC sample paths. `fuzz_websocket` does not reach the daemon's handling of the events the port emits, server pushes (broadcast and reliable queue), the 5-second head deadline or the 500 ms linger, messages larger than the runner's 4 KiB input cap (so not the 1 MiB message cap), a server without auth, an IPv6 listener, or the `degraded` health answer. `fuzz_tci` (COP-354) covers the four TCI wire parsers, `StreamHeader::parse`, `parse_tx_chrono`, `parse_rx_block` at 8, 12, 24 and 48 kHz, and `parse_text`, but not the client's state handling or its binary dispatch. Under the 4 KiB input cap, with a 64-byte header and 4-byte samples, it reaches RX blocks of at most 1,008 samples, not the 4,096-sample maximum. Only pure-code targets repeat exactly: the OFDM Golay HashMap uses random hashing, and the loopback TCP targets vary with scheduling. A failing input still represents a real crash.

- **COP-279 HF_NARROW.** The 450 Hz session profile is intended for normal
  signal levels. At +15 dB in 3 kHz, the post-filter batch FER on
  Watterson Moderate is 16.7% at level 3 and 53.5% at level 4; all four
  levels exceed 10% on Watterson Poor (BENCHMARKS.md, "COP-279 HF_NARROW").
  A 100-frame streaming-receiver spot check on Watterson Moderate lost 11
  frames at level 3 and 22 at level 4.
  The streaming receiver's sync prefilter still passes 250–2850 Hz, so narrow reception collects extra noise. The profile disables the
  low-rate floor, short CP and RS fade protection; the library `Link` refuses
  it because its timers assume wide HF.
- **COP-359 narrow handshake holds.** An HF_NARROW answerer keeps a pending
  call for the caller's `CONNECT_CFM` longer than the flat 30 s handshake
  timeout (see `docs/OPERATING.md`, "Narrow segments (HF_NARROW)"). The cost is
  a longer half-open wait. When the caller never confirms, the answerer reports
  `CANCELPENDING` 41.1 s after `PENDING` at default delays, 51.1 s with a 5 s
  `ptt_pre_delay_ms` and 58.1 s with 8 s, against 30-35 s on other profiles,
  and it answers no other station until then. The window assumes the caller's
  confirmation fits in one narrow frame plus a station ID, and it counts the
  answerer's own PTT delays for the caller too, so a caller with a longer
  `ptt_pre_delay_ms` than the answerer's can confirm too late. These figures come
  from two in-process coppads on a virtual clock and a clean audio cable.
  Successful handshakes were also run at 15 dB AWGN and with pre-delays up to
  10 s. Watterson paths, on-air timing and a `ptt_pre_delay_ms` above 10 s were
  not run. The scanner dwell advice in `docs/BPQ.md` is sized for the flat
  35 s and was not re-measured for HF_NARROW.
