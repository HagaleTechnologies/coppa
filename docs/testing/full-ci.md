# Full CI test groups

COP-200 separates the full suite into four independently scheduled jobs.
The `ci` Cargo profile inherits `test`, uses optimization level 2 and line
tables, and explicitly retains debug assertions and overflow checks.
Incremental compilation is disabled. The release profile keeps its settings.
Since COP-239, local `cargo test` builds third-party crates and the DSP-path
crates at optimization level 2, with debug assertions and overflow checks
still on; see [the daemon lib duration record](daemon-lib-durations.md).

Run a group with:

```sh
COPPA_REQUIRE_BROWSER=1 RUST_TEST_THREADS=2 bash tools/ci/run-full-tests.sh workspace
COPPA_REQUIRE_BROWSER=1 RUST_TEST_THREADS=2 bash tools/ci/run-full-tests.sh daemon-unit
COPPA_REQUIRE_BROWSER=1 RUST_TEST_THREADS=2 bash tools/ci/run-full-tests.sh daemon-integration
COPPA_REQUIRE_BROWSER=1 RUST_TEST_THREADS=2 bash tools/ci/run-full-tests.sh no-audio
```

All commands use `--locked --profile ci`. The runner records compile,
execution and doctest wall times, including nonzero exits. An error stops
the group with Cargo's exit code. The matrix disables fail-fast, and the
required `CI` fan-in requires the matrix aggregate to succeed. Its queue
watchdog names every matrix job. Dispatch checkout attribution is
unchanged.

## Coverage boundaries

The workspace group excludes only the daemon. It runs library, binary and
integration targets, compiles examples separately, then runs doctests.
The daemon unit group runs library and binary targets. The daemon
integration group runs all integration targets, doctests and example
compilation. No group executes benchmarks.

The full feature set is `cpal-backend,websocket,ardop,mdns,kiss-tnc`.
The workspace group omits only `mdns`: Cargo rejects that feature when
the daemon, its sole defining package, is excluded. Both daemon groups
retain it.

The no-audio commands keep their original selections, plus the COP-269 additions below:

```sh
cargo test --locked --profile ci -p coppa-cli --features kiss-tnc --test tnc_agw
cargo test --locked --profile ci -p coppa-daemon --features websocket,mdns,kiss-tnc,ardop --test cli --test ptt_release --test reload --test runtime_smoke --test web_request_refusal
```

COP-269 added the `ardop` feature and `--test web_request_refusal` to the
daemon command, so its web-request tests run against one coppad that serves
every host port.

These cover process tests compiled out with CPAL. They run in separate
Cargo invocations so full-feature selection cannot unify audio into them.
Existing ignored/manual tests remain ignored. No test assertions, payloads,
seeds, retry budgets or clocks were changed. The production VARA command
server now enables TCP_NODELAY for command replies, as described in the
local execution record below.

`tests/full_ci_contract.rs` checks runner arguments against Cargo target
metadata and rejects an intentionally incomplete selection. It also
executes the profile's debug checks, injects errors into every command
position, executes the actual fan-in shell, and exercises the actual
watchdog against queued, running and completed job fixtures. It also runs
the fan-in's fast-tier poll against slow, never-completing, absent and
failed fixtures. Since COP-311 it also runs the push probe's lookup and the
fan-in's already-proven branch against fake check-run fixtures, and
`tests/semgrep_contract.rs` does the same for `semgrep.yml`.

## Measurement environment

Implementation measurements use rustc 1.98.0 on Linux x86_64, with
`/sys/fs/cgroup/cpu.max = 600000 100000` (six CPU quota cores) and
`memory.max = 9663676416` (9 GiB). Chromium is available at
`/usr/local/bin/chromium`, and ALSA development headers are installed.
Measurements set `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2`.
Dependency downloads were cached; each group's first target directory was
empty. Initial runs were isolated; later runs overlapped to fit the phase window.
The detailed record below distinguishes these conditions. The workspace warm
repeat reused its corresponding target directory.

The dropped-file-chunk test uses `start_paused = true`. Its 29.5/30-second
Tokio sleeps advance virtual time. Since COP-239, default-feature
event-loop tests also let session RTOs pass on the paused clock. Only the
websocket chat retransmit test still sleeps one RTO on the real thread.

## Fast-tier wait

The `ci` fan-in also waits for ci.yml's six fast-tier checks on the same
SHA. ci.yml's platform checks run for 40 to 63.5 minutes, so COP-203 sets
the wait to 75 minutes (`fast_tier_wait_minutes` in
`.github/workflows/ci-full.yml`). That covers the slowest run seen even
when the fan-in starts at the same moment as ci.yml. Those durations
exclude runner queue time; in practice the fan-in starts about 15 minutes
after ci.yml, which absorbs a normal queue.

The wait sits under two limits:

- The `ci` job's `timeout-minutes` is 90, 15 minutes above the wait, so
  the wait's own error fires before the job is cancelled. The Check step
  itself is capped at 80 minutes, so a hung API call fails that step and
  the relay steps after it still conclude `CI`.
- The merge queue's `check_response_timeout_minutes` is 120. It is set in
  the "Coppa - Native Merge Queue" ruleset (id 23405672), outside this
  repository. The fan-in starts after the other full-CI jobs, usually
  `test-full` with its 25-minute cap, so the verdict lands by about 100
  minutes, 20 minutes under the queue's limit. Recheck this budget if the
  ruleset changes.

A check still running at the deadline fails as "still running". A check
that never appeared fails as "Missing". Each annotation names the checks
on one line. A check that completes with any conclusion other than
`success` fails the step once all six checks have completed. The poll
does not stop early for it: if another check is still running or missing
at the deadline, the annotation names that check instead.

One SHA can carry more than one ci.yml run. Marking a draft PR ready for
review, or reopening a PR, starts another run on an unchanged head, and
GitHub lists each run's check-runs separately. The fan-in reads only
GitHub Actions check-runs. For each name, a pass in any run counts
(COP-225). A name with no pass takes its newest check-run. So a newer run
still running keeps the fan-in waiting, and a failure with no pass in any
run fails it. An earlier pass also beats a later failure of the same name.
The PR head is the same in both runs, and the later failure stays visible
on the PR. A `pull_request` run tests that head merged with main as main
stood when the run started, so two runs can differ on main's side. The
merge queue re-tests the PR on its own merge SHA against current main.
Inside one run, GitHub's default check-run listing shows only the latest
attempt of a re-run job, so that attempt decides.

The relay step's GitHub App token is minted after the wait, because an
installation token expires after an hour. ci.yml's `test-features` and
`platform` jobs keep their own 90-minute cap (COP-207), which frees a hung
runner.

## Push short-circuit (COP-311)

A push to main whose SHA already carries a completed, successful `CI`
check-run from the `github-actions` app of a different run is not re-tested:
the queue fast-forwards main onto the exact commit its `merge_group` run
tested, so the push SHA is the queue SHA. A push-only lookup job
(`probe-prior-ci`) reads the commit's check-runs and outputs
`already_proven=true` only for that case; the eleven gated job definitions
skip on that output, and the `ci` fan-in accepts exactly the
skipped-or-success set, skips the fast-tier wait (the merge-group run's
`CI` success already cross-checked it on the same SHA) and reports the
required check successful. The lookup fails open: a direct or admin push,
an API error, a malformed page, a check from another app, or a check still
running or failed leaves `already_proven=false` and every gated job runs.
`merge_group` and `workflow_dispatch` runs skip the probe job itself and
are otherwise unchanged. `semgrep.yml` short-circuits its push scan the
same way, keyed on a prior successful `semgrep/ci`.

Two consequences. First, once push runs skip, `workflow_dispatch` is the
only trigger that saves gated-tier caches in `refs/heads/main`'s cache
scope (merge-group saves land under `gh-readonly-queue/*` refs no PR can
read, and ci.yml's push runs seed only the fast tier); any later
`save-if` rule must keep allowing `workflow_dispatch` (COP-312). Second,
the Semgrep push run was the only scan uploaded to Semgrep Cloud under
`refs/heads/main`; the default-branch view there now refreshes only on a
direct push or a manual `workflow_dispatch` of `semgrep.yml`.

## Hosted confirmation

Local measurements do not prove an end-to-end hosted verdict below 30
minutes. For one unchanged revision, collect three hosted Ubuntu full
workflow runs, including a build-cold run and warm repeats, with fast CI
already green. Require each workflow-start-to-required-`CI` conclusion
below 1800 seconds and no test/job timeouts. Report queue time separately
and include other required jobs in the critical path. Hosted confirmation
is pending.

## COP-249 daemon-unit deduplication

On 2026-11-27, COP-249 moved `coppad`'s shared daemon modules to the
`coppa_daemon` library. With the `daemon-unit` group's exact features and `ci`
profile, the library retains 774 test paths (770 passed, 4 ignored). The binary
retains 22 bin-only paths (22 passed, 0 ignored). The group now runs 796
distinct paths: 792 passed and 4 ignored. Before the change, its library and
binary inventories contained 774 and 743 paths respectively, with 721 shared
paths. The union of paths and the union of ignored paths are unchanged; each
shared path now runs once. The COP-200 counts below are a dated historical
measurement before this deduplication.

## Local execution record

Measured on 2026-11-13 in the COP-200 working tree. Each cold run started
with an empty target directory and cached downloads.

| Group | Cold total seconds | Warm total seconds | Cold passed / ignored |
|---|---:|---:|---:|
| workspace | 746.06 | 264.8 | 2006 / 18 |
| daemon-unit | 1015.99 | not run | 1420 / 5 |
| daemon-integration | 259.42 | not run | 79 / 0 |
| no-audio | 290.93 | not run | 87 / 0 |

All four cold totals are below 1500 seconds. The workspace cold and warm
runs were isolated. Overlap began at 07:54 UTC, during the tail of daemon-unit
execution. Remaining cold groups ran alongside inventory compilation,
exact-name repetitions and lint/build checks. These are successful bounds
under additional load, not a controlled speedup comparison. Each Cargo
invocation used two build jobs; simultaneous invocations shared six quota
cores. Only the workspace warm repeat was completed. Other warm repeats
were omitted to reserve the mandatory final default-profile gate within
the phase window. No workload is omitted from the actual CI runner.

Initial setup attempts failed before tests because Cargo rejects mdns when
its owning daemon package is excluded, and because adding the JSON
dev-dependency required the root lockfile entry to change. Those attempts
are excluded here; successful cold runs used new target directories.
No failing simulation was retried to obtain the 24 named-repeat results.
The first integration run did fail four BPQ startup tests at line 49.
Pinned baseline sources built with the proposed profile also failed all four
in 0.68 seconds. Client-side TCP_NODELAY did not help and was reverted.
Disabling Nagle buffering on server command replies made all four pass in
5.01 seconds, without changing deadlines or assertions. The integration
table row is a new build-cold full-group execution after that fix. Other
group timings and named repetitions precede this socket-policy change.
No existing Rust test source was edited. This is not a cross-revision
speedup comparison.

## Before/after test inventory

The baseline is fa4de8eb0fa18d8613180b11141c3914e5310ffb in a temporary
worktree. Its only modification was the matching ci profile for compilation.
The three original commands were run with --locked --profile ci and
-- --list. New selections used the same settings, with library/binary,
integration and doctest lists collected separately. Normalization retained
feature configuration, target executable and exact test name. The new
full_ci_contract target is excluded from this comparison of existing tests.

Inventory: 3607 identities before, 3607 after, 0 missing, 0 added existing identities.

- full: 3520 before, 3520 after.
- no-audio-cli: 4 before, 4 after.
- no-audio-daemon: 83 before, 83 after.

Doctests have a separate doc target prefix. Cargo metadata provides the
package/target-kind inventory in the executable contract test, whose
negative control removes daemon integration selection. No existing Rust
test source was edited, so ignored annotations are unchanged. Successful
execution counts above retain their ignores.

Baseline inventory commands:

    cargo test --locked --profile ci --workspace --features cpal-backend,websocket,ardop,mdns,kiss-tnc -- --list
    cargo test --locked --profile ci -p coppa-cli --features kiss-tnc --test tnc_agw -- --list
    cargo test --locked --profile ci -p coppa-daemon --features websocket,mdns,kiss-tnc --test cli --test ptt_release --test reload --test runtime_smoke -- --list

After commands are the runner selections with -- --list appended,
including both separate --doc selections. Example compilation is verified
by the successful cold groups and Cargo metadata.

## Exact-name simulation repeats

The actual binaries from the measured ci-profile builds supplied --list.
Each invocation used BINARY --exact FULL_NAME --nocapture and had to report
exactly 1 passed; 0 failed. Each test ran three consecutive times without
retry. Different names ran concurrently; each name kept its own three-run
sequence. All seven daemon cases used all five CI features. The engine
defines no feature flags. Times include shared load.

- dropped_file_chunk_is_repaired_by_next_copy_without_return_channel: 7.19s, 7.24s, 7.39s; all passed.
- engine::tests::encoded_payload_len_predicts_encode_bytes_acceptance: 8.52s, 8.80s, 8.68s; all passed.
- event_loop::tests::data_delivery::session_data_survives_a_host_that_is_not_reading: 14.21s, 13.38s, 11.95s; all passed.
- event_loop::tests::impaired_hf_session_delivers_data_and_audio_ack: 10.63s, 10.88s, 10.63s; all passed.
- event_loop::tests::session_write_of_8000_bytes_is_chunked_acked_and_reassembled: 10.94s, 11.26s, 10.89s; all passed.
- event_loop::tests::telemetry::a_retransmission_that_no_longer_encodes_still_spends_the_budget: 202.71s, 202.35s, 202.31s; all passed.
- event_loop::tests::telemetry::fade_hold_fallback_accepts_multi_codeword_segment: 158.64s, 158.04s, 157.91s; all passed.
- event_loop::tests::telemetry::large_raw_write_chunks_into_modem_sized_frames: 9.23s, 9.77s, 9.50s; all passed.

These 24 successes establish the requested repeat check, not a zero flake
rate. RTO-heavy cases still wait in real time; optimizing DSP preserves
their clock semantics.

## Tool checks

The contract suite passed in the optimized workspace run. Shellcheck
accepts the runner. Actionlint 1.7.12 with shellcheck integration disabled
accepts the workflow; pre-existing workflow shellcheck warnings are
unchanged. The offline wiki manifest tests pass. Private sunto wiki-lint
is unavailable; the local guard verifies page fields and body hashes.
The final default-profile workspace gate is reported by the phase.

## COP-310 fuzz smoke

`bash tools/ci/run-fuzz.sh install` installs pinned nightly and cargo-fuzz after checksum checks. `FUZZ_OUT=$(mktemp -d) bash tools/ci/run-fuzz.sh smoke` runs all twelve targets; `cargo run --example write_fuzz_seeds -- --check` verifies the committed corpus. Each target gets `-seed=1 -entropic=0`, a fixed run count, and `-max_total_time=30`; the job has a 10-minute timeout. Planning measured a 76-second cold fuzz build and a 45-51-second run phase.

To verify crash propagation, temporarily change the `MacPdu::decode` length guard in `crates/coppa-protocol/src/mac.rs` to `bytes.len() < 2`, then run `FUZZ_TARGETS=fuzz_mac_stack FUZZ_OUT=$(mktemp -d) bash tools/ci/run-fuzz.sh smoke`. The runner must print `exit=77`, exit nonzero, and retain a `crash-*` input and `fuzz.log`. Restore the guard immediately afterward.

Local COP-310 verification on 2026-12-27: `install` reported `channel-rust-nightly.toml: OK`, `cargo-fuzz.tgz: OK`, and `cargo-fuzz 0.13.2`. The cold nightly fuzz build took 56 s. The smoke run exited 0 and reported: `fuzz_callsign` 1 s, `fuzz_outer_packet` 2 s, `fuzz_mac_stack` 5 s, `fuzz_floor_broadcast` 1 s, `fuzz_ofdm_header` 10 s, `fuzz_ax25_link` 24 s, `fuzz_kiss` 9 s, `fuzz_agw` 15 s, `fuzz_host_ports` 13 s, and `fuzz_decompress` 4 s. The deliberately weakened MAC guard made `fuzz_mac_stack` exit 77 after two inputs; the runner exited 1 and retained `crash-17afb21cb329464baefa0972b8fa12c27da5ee42` plus `fuzz.log`. Restoring the guard left `git diff -- crates/coppa-protocol/src/mac.rs` empty.

After reducing the committed corpus to one seed per target, the same injected MAC fault still failed on the first run: `fuzz_mac_stack seconds=0 exit=77`, runner exit 1, crash input `AwU=` and `fuzz.log`. The guard was restored afterward.

PR #367 review: `fuzz_ax25_link` now also decodes the raw input as an FX.25 block, so the decoder sees blocks it cannot correct. That doubled its cost per run, so its smoke count went from 10,000 to 5,000 runs. Measured locally on 2026-12-27 with the CI build flags (`-O -a`) on a loaded host: the old target took 24 s for 10,000 runs (coverage 956), and the new one took 25 s for 5,000 runs (coverage 1,157).

The implementation checks passed locally: `cargo build --all-targets`; `cargo test --test full_ci_contract` (36 passed); `cargo run --example write_fuzz_seeds -- --check`; `cd fuzz && cargo check && cargo check --locked`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy -p coppa-codec --features _fuzzing -- -D warnings`; `cargo fmt --all -- --check`; and `cargo test --workspace`. The hosted `Fuzz smoke` duration will be available after the branch's gated CI run.

## COP-335 WebSocket fuzz target

`fuzz_websocket` drives the real `WebSocketServer` over loopback TCP with 5,000 smoke runs. To verify that the gate catches a short-read regression in the pre-auth head reader, temporarily add `let _injected = bytes[7];` after `bytes.extend_from_slice(&chunk[..n]);` in `read_head` (`crates/coppa-host/src/http_route.rs`), then run `FUZZ_TARGETS=fuzz_websocket FUZZ_OUT=$(mktemp -d) bash tools/ci/run-fuzz.sh smoke`. The runner must print `fuzz-smoke target=fuzz_websocket ... exit=77`, exit 1, and keep a `crash-*` input and `fuzz.log` in `$FUZZ_OUT/fuzz_websocket/`. The crash input is the committed `short-head.bin` seed. Remove the line afterwards.

Local verification on 2026-12-29 (a loaded 32-core host, load average about 40): cold fuzz build of all eleven targets 102 s; `fuzz_websocket` smoke 14 s alone and 11 s inside a run of all eleven targets, which exited 0 in 120 s of runner wall time; the 18 seeds alone (`-runs=0`) reached `cov: 5844` and exited 0. The injected fault made the runner print `fuzz-smoke target=fuzz_websocket seconds=0 exit=77` with `index out of bounds: the len is 1 but the index is 7` and exit 1, keeping `crash-68c6a5e3c41116b371365a576b6f783a2ad1bef7` (bytes `00 00 47`, the `short-head.bin` seed) and `fuzz.log`. Replaying the crash file exited 77 with the same panic. The fault was injected in a disposable worktree, never on the branch.
