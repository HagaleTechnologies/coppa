# Codex gate: open P0 and P1 findings block until a person resolves them

Recorded by COP-326 on 2026-12-25. A design port of the verdict-step half of the shared gate's
fix (credenza commit `a622cc0`, HAG-124). No credenza code was read or copied; the change was
written from COP-326's description, as decision 5 of
[2026-11-09-clean-room-and-licensing-policy.md](2026-11-09-clean-room-and-licensing-policy.md)
requires.

## Context

coppa is public, so it cannot call the shared gate's reusable workflow and carries an inlined
copy in `.github/workflows/wait-for-codex.yml`. Its `compute-verdict` step read each review
thread's id, path, resolved state and comment authors, but never a comment body. It could not
tell a P1 finding from a P2.

On a genuine push, an unresolved Codex thread counted as baseline. Baseline threads block only a
rerun, so the head got the `codex-clean:<sha12>` label and the check passed. The auto-resolve
loop then replied "Auto-resolved: Codex re-reviewed commit ..." to every baseline thread whose
file the push touched, and resolved it, P1 or not. A P1 thread on a file the push did not touch
stayed open, but the check was green anyway. The shared gate fixed the same hole after
vanity#593 merged an unfixed P1 this way.

## Decision

1. **Which threads block.** Every unresolved thread whose first comment is by
   `chatgpt-codex-connector` and whose severity is P0, P1 or unreadable. Baseline membership,
   replies and the files the push touched do not matter. Threads a person started are still
   ignored.
2. **Severity.** The first match of `P<digits> Badge` in the thread's first comment,
   case-sensitive. Codex posts the badge as
   `![P1 Badge](https://img.shields.io/badge/P1-orange?style=flat)`. A number of 0 or 1, or no
   match at all, is high severity. That follows the convergence policy's "when genuinely unsure,
   treat it as P1" ([2026-08-07-pr-review-convergence-policy.md](2026-08-07-pr-review-convergence-policy.md)).
   `P10` parses as 10, so it is low.
3. **Names.** The jq program defines `severity` (the number, or null) and `high_severity_safe`.
   The latter is true for a thread that is not safe to auto-resolve, a name kept from the ticket.
   A bash comment above `result=` says so, because the name reads both ways.
4. **The failing branch.** `high_severity_open` lists `{id, path}` for each blocking thread. When
   it is not empty, the step prints one line per thread and writes `outcome=failure`:
   `::error::Open P0/P1 (or unreadable-severity) Codex finding in <path> (thread <id>) -- resolve the thread on purpose, then push a commit or re-request Codex review.`
   The branch runs after the "new concern" and "restated concern" branches, so a P1 raised this
   round still reports as a new concern, and before the rerun branch and the clean label, so it
   fails a rerun and a genuine push alike.
5. **Never auto-resolved.** `resolvable` gains `select(high_severity_safe | not)`. One accepted
   edge: a thread that `github-actions` started with no badge is no longer auto-resolved and
   does not block. coppa's review history has no such thread.
6. **The body is cut to 200 characters and the thread list is compact JSON.** See "Argument
   size" below. Every Codex badge sits within the first 20 characters of the comment. A badge
   the cut removed would read as unreadable, which blocks: the safe direction.
7. **Path sanitising.** CR and LF in a path become spaces on the new `::error::` line, so a path
   cannot start a second workflow command. The loop's existing warnings read `$path` from
   `@tsv`, which already escapes newlines.

COP-141's head check (the loop stops once the PR head moves) is unchanged. So are the `baseline`
step, the request job, the check-run title ("Codex raised new concerns") and `ci-full.yml`.

## How to unblock

Fix the finding, or decide it is wrong, then resolve the thread by hand in the GitHub UI. Then
push a commit or comment `@codex review` to start a new round. The next verdict no longer sees
the thread. Leaving a reply without resolving does not unblock.

A blocked round stops before the auto-resolve loop, so P2 and P3 threads on files the push
touched stay open too. A bare `@codex review` is a rerun, and a rerun still fails on any open
baseline thread ("This is a rerun with N still-unresolved baseline concern(s)"), as it did
before COP-326. If such threads are open, resolve them as well, or push a commit: a genuine push
auto-resolves them as usual.

## Argument size

The step hands the whole thread list to `jq` as one `--argjson` argument, and Linux caps a single
argument at 128 KiB (131,072 bytes). Adding full first-comment bodies would have broken large
PRs that pass today. Measured through the real step on 200 resolved P2 threads with
1,100-character first comments, 90-character paths and 20-character ids:

| Variant | Thread list | Result |
|---|---|---|
| Before COP-326 (no body) | n/a | exit 0 |
| Full bodies, pretty JSON | n/a | exit 126, `Argument list too long` |
| 200-character cut, pretty JSON | 154,402 bytes | exit 126, `Argument list too long` |
| 200-character cut, compact JSON (shipped) | 112,401 bytes | exit 0 |

COP-141's largest case (160 threads, 400-character paths) is 109,543 bytes compact and still
passes at its old size.

## Test

`tests/codex_gate_severity_gate.rs` extracts the real `compute-verdict` `run:` body and runs it
under `bash --noprofile --norc -e` against a mock `gh` (bash and `jq`) that serves each case's
threads. The mock returns `firstComment` only when the query asks for it, so dropping the alias
fails the P2 cases. Twenty cases cover P1 on touched and untouched files, P0, an unreadable badge
(no badge, a null body, lowercase), P2, P3, `P10`, the first badge winning, a maintainer reply, P1
beside P2, a rerun, the second thread page, a thread a person resolved (on a push and on a bare
re-request), a human-started thread, a P1 raised this round, a newline in a path, and the
200-thread size case. Against the pre-COP-326 workflow, 11 of them fail.

`tests/codex_gate_auto_resolve_head.rs` (COP-141) now serves P2 threads, because its cases need
threads the loop may auto-resolve.

Both tests belong to the root `coppa` package, so `cargo test --workspace` and `ci-full.yml`'s
`test-full` job run them; `cargo test --workspace --lib` does not. The workflow runs from the base
branch, so a pull request that edits it never runs its own edit, and these tests are the only
pre-merge evidence.

## Limits

- **The gate reads the badge, not the substance.** A P1 finding Codex badged P2 auto-resolves as
  before, and a P1 a person resolved without fixing passes.
- **The argument limit is still there.** Compact JSON and the cut buy headroom, not a fix. A
  thread of the size above takes about 560 bytes, so at roughly 230 to 250 threads, depending on
  path length and replies, the list passes 128 KiB again and the step fails. The `baseline` step
  has the same `--argjson` plumbing without bodies.
