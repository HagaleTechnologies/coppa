# Codex gate: trusted dispatch for ci-full.yml

Recorded by COP-262 on 2026-12-03. Ports manta's MAN-243 guard
(`HagaleTechnologies/manta`, `scripts/tests/test_ci_trust_boundary.py`, decision record
`docs/DECISIONS/2026-10-10-man243-ci-trust-boundary.md`) into coppa's hand-ported
`wait-for-codex.yml`. pancetta and propagation guard the same boundary; this brings coppa in
line with the fleet.

## Context

coppa restored `pull_request_target` on its public repos after GitHub's 2026-12-02 default
block. `wait-for-codex.yml` dispatches `ci-full.yml` — which runs with a dispatch PAT
(`CODEX_REVIEW_PAT`) and normal repository secrets — for a PR head in two places:

1. the request job's pass-through step ("Dispatch full CI (pass-through success -- no Codex
   round to wait on)", POST at what was line 412 of the pre-COP-262 file), which fires
   whenever `create-check` concluded success (draft, dependabot, bootstrap-not-ready, or an
   existing clean label);
2. the response job's clean-verdict branch ("Update the check-run", POST at what was line
   1141), which fires on a clean Codex verdict.

Neither site checked that the head lives in this repository, that the PR author is trusted,
or that the PR is not a draft. coppa is public, so a clean Codex verdict on a stranger's
fork PR would run that PR's code in `ci-full` with the dispatch PAT and repository secrets.
A fork PR is the only head class the gate dispatched without anyone having pushed a branch
into this repository.

## Decision

1. **A `trust` step in both jobs, byte-identical `run:` bodies.** Each gate job carries a
   step named "Decide whether this revision may run CI in the default-branch context"
   (`id: trust`) that reads `REPO`, `HEAD_REPO`, `AUTHOR`, `IS_DRAFT` from `env:` only and
   writes `dispatch=true|false` plus a blocking `reason` to `GITHUB_OUTPUT`. One rule, one
   implementation: `tests/codex_gate_trusted_dispatch.rs`'s `trust_steps_are_byte_identical`
   fails if the copies drift.
2. **Three inputs, each failing closed.** Dispatch requires all three to hold: the head
   repository equals this repository (an empty `HEAD_REPO` — a deleted fork — blocks), the
   PR opener is on the trusted list, and `IS_DRAFT` is exactly `false` (an unset or
   non-`false` draft flag blocks). The identity checked is the PR opener
   (`pull_request.user.login` / the pulls API `.user.login`), not `github.actor`, which is
   whoever pushed on `synchronize`.
3. **The trusted list is coppa's own admission list:** `thagale`,
   `catalyst-cloud-connector[bot]`, `dependabot[bot]` — exactly the allowlist
   `.github/workflows/auto-merge-trigger.yml` gates auto-merge on. manta's list has only the
   first two because manta withholds secrets from dependabot-actor runs; coppa's dispatch
   demonstrably works for dependabot (live evidence below), so coppa keeps all three.
   `trusted_authors_match_the_auto_merge_allowlist` pins the equality.
4. **Both dispatch sites gate in-body on `DISPATCH`, not a step `if:`.** The producer feeds
   the trust step from the `pull_request_target` event payload; the consumer feeds it from
   the same single `GET /pulls/{n}` response that supplies the dispatched SHA — an
   `issue_comment` payload carries none of those fields, and reading them from the same
   response means a changed head can never inherit another revision's eligibility
   (`pr-context` now emits `head_repo`, `author`, `is_draft` alongside `head_sha`).
   `DISPATCH` is empty whenever the trust step could not run, and the in-body
   `[ "$DISPATCH" != "true" ]` guard reads that as blocked — fail closed.
5. **Blocked is not failed.** When the guard blocks, the Codex check is still concluded
   success and the step exits 0: the verdict was clean; only the secret-bearing dispatch is
   skipped. A human remains the merge path for anything the guard blocked. Failure handling
   for eligible dispatches is unchanged: an empty dispatch token or a failing POST still
   concludes the check failure and exits 1 (`eligible_dispatch_failure_still_fails_the_check`).
6. **The PR is told.** Every blocked case (fork, untrusted, draft, unknown) posts one
   comment with `github.token` — not the PAT, which is the dispatch credential; a
   `github.token` comment also triggers no workflow (anti-recursion). Comment failure is a
   warning, never a gate failure. The comment names the reason and states CI runs only
   through GitHub's isolated `pull_request` path (`.github/workflows/ci.yml`), and that a
   maintainer can dispatch `ci-full.yml` manually if the full suite is needed.
7. **Drafts are never dispatched, trusted or not** (manta D2). A trusted draft previously
   WAS dispatched (the pass-through marks drafts success); after this change it is
   dispatched on the `ready_for_review` event that follows marking it ready. Deliberate
   behavior change, not a regression.

## Live evidence the dependabot pass-through dispatch works and must keep working

Dependabot PR #320 (head `fbbfcd44b947a5fdee606d8d23e77bd21c3a750f`), checked 2026-12-03:

- `gh api repos/HagaleTechnologies/coppa/commits/fbbfcd44.../check-runs?per_page=100` lists
  `Codex review clean (gate before expensive downstream jobs): success` and `CI: success`
  — `CI` is the check-run `ci-full.yml`'s `create-ci-check` job manages on the input
  `head_sha`.
- Request run `46394103580` shows the step `Dispatch full CI (pass-through success -- no
  Codex round to wait on): success`.
- Dispatched `ci-full` run `46394337177` (`event=workflow_dispatch`) concluded success.

Keeping `dependabot[bot]` on the trusted list preserves this path.

## COP-327: Dependabot review pass-through

The request gate passes a Dependabot update through only when the triggering actor and PR
author are both `dependabot[bot]` and the PR head belongs to this repository. A Dependabot
event on another author's PR takes the normal review path. If `CODEX_REVIEW_PAT` is empty
on that path, the request step uses the App token to fail the existing check with
`Codex review not requested` and an explanation of the missing credential. Genuine
Dependabot updates still complete the check successfully and dispatch full CI through
the existing trusted-author rule.

## Test

`tests/codex_gate_trusted_dispatch.rs` (root `coppa` package, so `cargo test --workspace`
and `ci-full.yml`'s "workspace" group run it; the fast `ci.yml` runs `--lib` only) extracts
the real `run:` bodies and runs them under `bash --noprofile --norc -e` against a stateful
mock `gh` — the same pre-merge evidence standard `tests/codex_gate_auto_resolve_head.rs`
set for COP-141, for the same reason: this workflow runs from the base branch under
`pull_request_target`/`issue_comment`, so a PR that edits it never exercises its own change.
The original sixteen COP-262 cases pin: the twelve-row decision table (including deleted-fork, glob-look-alike
login, case-variant head repo), the one-fetch `pr-context` outputs, both dispatch sites
blocking a fork head and still concluding success, the exact PR comment text, the trusted
dispatch shape (`ref=<default branch>`, `inputs[head_sha]`, `inputs[is_dependabot]`), the
unchanged failure handling for eligible dispatches, the byte-identical bodies, the
env-only inputs, the trusted-list equality with `auto-merge-trigger.yml`, and that both
`ci-full.yml/dispatches` sites in the file are guarded. Each case's working directory holds
a file named `catalyst-cloud-connectorb` (manta's trick) so an unquoted
`catalyst-cloud-connector[bot]` glob would expand and fail the look-alike cases.

Against the pre-COP-262 workflow (`CODEX_GATE_WORKFLOW` pointed at it) 13 of the 16 fail.

## Not ported, and rejected alternatives

- **manta D3: native `pull_request` runs of `ci-full.yml`.** coppa's full suite does not
  run on `pull_request` (`ci-full.yml`: dispatch, push, merge_group only), and adding it
  changes cost, required-check topology and risks the HAG-106/108 double-check-run problem.
  The ticket asks for the guard and the message, not equal CI coverage; the coverage gap is
  recorded in `docs/LIMITATIONS.md` instead.
- **An org Actions event policy** limiting who can trigger the gate workflows. Tony is
  adding one as defence in depth; this change is the real fix and stands alone.
- **Gating with a step `if:` on the producer** (manta's shape): coppa's Rust harness
   executes the extracted `run:` body, so an in-body guard at both sites is directly
   provable by the same tests, and the two sites stay uniform.
- **`CODEX_REVIEW_PAT` for the explanation comment:** the PAT is the dispatch credential
  and need not be spent on an informational comment.
