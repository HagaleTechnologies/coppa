---
id: full-ci-tests
title: What keeps full CI coverage intact when splitting optimized tests?
kind: gotcha
status: current
maintainer: agent
sources:
  - docs/testing/full-ci.md
  - tools/ci/run-full-tests.sh
  - tools/ci/run-fuzz.sh
  - .github/workflows/ci-full.yml
  - crates/coppa-host/src/vara/command.rs
verified:
  commit: ee3c515
  date: 2026-12-27
links:
  - paused-clock-timers
  - cpal-feature-gate
---
Full CI uses a test-derived optimized profile that retains debug assertions and
overflow checks. See [the commands and measurements](../../docs/testing/full-ci.md)
before changing group boundaries or claiming a hosted performance result.
Since COP-239 the local `test` profile also builds dependencies and the
DSP-path crates at opt-level 2; `coppa-daemon` stays unoptimized.

The no-audio group is separate coverage. Enabling CPAL compiles out some daemon
process tests. Cargo rejects the daemon-only mdns feature when that package is
excluded from the workspace group.

The dropped-file-chunk test runs with a paused Tokio clock. Its 29.5/30-second
sleeps advance virtual time; they do not demonstrate minutes of wall-clock
waiting. Since COP-239, default-feature event-loop RTO waits also run on the
paused clock; only the websocket chat retransmit test still sleeps on the real
thread. Preserve that distinction when profiling simulations.

A paused Tokio deadline can outrun the real TCP delayed-ACK timer. Full-CI
measurement exposed this in BPQ startup replies; the VARA command server
disables Nagle buffering so small replies do not wait for real-time ACKs.
See the measurement document for the baseline reproduction and fix.

The `ci` fan-in waits for ci.yml's fast tier. That wait must stay under the
`ci` job's `timeout-minutes` and under the merge queue's check-response
timeout. The queue timeout is set in a ruleset outside this repository, so a
ruleset change can break the budget without a diff here. A GitHub App token
minted before a long wait expires after an hour; mint it after the wait. A
ready or reopened PR re-runs ci.yml on the same SHA, so the fan-in must choose
between same-named check-runs from two runs. See
[the fast-tier wait](../../docs/testing/full-ci.md#fast-tier-wait).

A push to main whose SHA already has a successful `CI` check-run from the
github-actions app of another run skips the gated tier and the fast-tier wait
(COP-311); the lookup job fails open, so a direct push still runs everything, and
only `workflow_dispatch` runs still save gated-tier caches in main's scope. See
[the push short-circuit](../../docs/testing/full-ci.md#push-short-circuit).

COP-310 adds a fixed-seed fuzz smoke job. Per-target run counts live in `tools/ci/run-fuzz.sh`; the cargo-fuzz release binary needs `--target x86_64-unknown-linux-gnu` because it otherwise defaults to musl. `fuzz/Cargo.lock` is separate from the workspace lockfile and can become stale after a release.
