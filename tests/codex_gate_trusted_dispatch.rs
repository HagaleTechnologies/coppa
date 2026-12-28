//! COP-262: the Codex gate may dispatch `ci-full.yml` only for a head in this
//! repository, opened by a trusted author, and not a draft.
//!
//! `.github/workflows/wait-for-codex.yml` dispatches `ci-full.yml` -- which
//! runs with a dispatch PAT and normal repository secrets -- for a PR head in
//! two places: the request job's pass-through step and the response job's
//! clean-verdict branch. Neither checked where the head lived or who opened
//! the PR, so a clean Codex verdict on a stranger's fork PR would run that
//! PR's code with repository secrets. Both sites are now gated on a `trust`
//! step, ported from manta's MAN-243 guard: a head in THIS repository, opened
//! by a trusted author (`thagale`, `catalyst-cloud-connector[bot]`,
//! `dependabot[bot]` -- the `auto-merge-trigger.yml` allowlist), and not a
//! draft. Every input fails closed: an empty `HEAD_REPO` (a deleted fork), an
//! unknown author and an unset draft flag all block. A blocked gate still
//! concludes the Codex check success -- the verdict was clean; only the
//! secret-bearing dispatch is skipped -- while telling the PR that its CI runs
//! through GitHub's isolated `pull_request` path. The rule and its limits are
//! in `docs/DECISIONS/2026-12-03-codex-gate-trusted-dispatch.md`.
//!
//! The workflow runs from the base branch under `pull_request_target` and
//! `issue_comment`, so a PR that edits it never exercises its own change.
//! These cases are the only pre-merge evidence, exactly as
//! `tests/codex_gate_auto_resolve_head.rs` is for COP-141. They extract the
//! real `run:` bodies (the `trust` step, `pr-context`, the request job's
//! pass-through dispatch step and the response job's "Update the check-run"
//! step), substitute the `${{ ... }}` expressions the body reads, and run
//! them under `bash --noprofile --norc -e` against a stateful mock `gh`
//! placed first on `PATH`, with a cleared environment. GitHub runs a `run:`
//! step with no `shell:` as `bash -e {0}`; the extra flags only make the
//! non-interactive shell explicit.
//!
//! Every case's working directory holds a file named
//! `catalyst-cloud-connectorb` (manta's trick): an unquoted
//! `catalyst-cloud-connector[bot]` glob would expand to it and fail the
//! look-alike cases, proving the trusted-author array entries stay quoted.
//!
//! The `run:` bodies are extracted by hand rather than with a YAML crate, for
//! the reason `tests/codex_gate_auto_resolve_head.rs` gives: a tooling guard
//! test is not worth a new crate in a dependency graph guarded by cargo-deny,
//! a RustSec audit, an MSRV job and Dependabot.
//!
//! Set `CODEX_GATE_WORKFLOW` to another workflow file to run these cases
//! against it; the pre-COP-262 workflow must fail them.
//!
//! The cases need `bash` and `jq`. Without them the cases print a skip reason
//! and pass, unless `CI` is set, in which case they fail.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Runs one case at a time, for the reason `tests/codex_gate_auto_resolve_head.rs`
/// gives: a spawn in another test thread must not inherit the mock's open
/// write descriptor, which would make its exec fail with ETXTBSY.
static SERIAL: Mutex<()> = Mutex::new(());

const REPO: &str = "HagaleTechnologies/coppa";
const PR: &str = "17";
const RUN_ID: &str = "46394103580";
const FORK_HEAD_REPO: &str = "someone/coppa";
const FORK_REASON: &str = "head repository 'someone/coppa' is not HagaleTechnologies/coppa -- this pull request's CI runs through the isolated pull_request path instead";
const COMMENT_PREFIX: &str = "Full CI (`ci-full.yml`) was not dispatched for this revision: ";
const COMMENT_SUFFIX: &str = ". CI for this pull request runs only through GitHub's isolated `pull_request` path (`.github/workflows/ci.yml`); a maintainer can dispatch `ci-full.yml` manually if the full suite is needed.";

/// The decision table the ticket and the plan pin: (label, head_repo, author,
/// is_draft, expected dispatch). The `draft unknown`, `deleted fork`, `unset
/// author` and `case-variant head repo` rows are the fail-closed cases.
const TRUST_CASES: &[(&str, &str, &str, &str, &str)] = &[
    ("trusted owner, ready", REPO, "thagale", "false", "true"),
    (
        "trusted agent bot, ready",
        REPO,
        "catalyst-cloud-connector[bot]",
        "false",
        "true",
    ),
    (
        "dependabot, ready",
        REPO,
        "dependabot[bot]",
        "false",
        "true",
    ),
    ("trusted owner, draft", REPO, "thagale", "true", "false"),
    ("trusted owner, draft unknown", REPO, "thagale", "", "false"),
    (
        "fork head, trusted login",
        FORK_HEAD_REPO,
        "thagale",
        "false",
        "false",
    ),
    (
        "fork head, outsider, draft",
        FORK_HEAD_REPO,
        "someone",
        "true",
        "false",
    ),
    (
        "deleted fork (null head repo)",
        "",
        "someone",
        "false",
        "false",
    ),
    ("unset author", REPO, "", "false", "false"),
    (
        "in-repo head, codex connector",
        REPO,
        "chatgpt-codex-connector[bot]",
        "false",
        "false",
    ),
    (
        "glob look-alike login",
        REPO,
        "catalyst-cloud-connectorb",
        "false",
        "false",
    ),
    (
        "case-variant head repo",
        "hagaletechnologies/coppa",
        "thagale",
        "false",
        "false",
    ),
];

/// Stateful fake `gh`. State lives in files under `$MOCK_STATE`:
///
/// - `pr_json`: the PR the `pulls/17` fetch returns, seeded by the test.
/// - `calls`: every invocation's argv, one line each, cut to 4000 characters
///   (the no-dispatch comment body is ~330).
/// - `dispatches`, `check_patches`, `comment_posts`: one line per POST/PATCH,
///   so a case can assert on the exact calls and on their absence.
/// - `unexpected`: any call the mock does not model. The step sends some
///   stderr to `/dev/null`, so the test reads this file rather than stderr.
///
/// Controls: `dispatch_post_fails` makes the `ci-full.yml/dispatches` POST
/// exit 1; `comment_post_fails` makes the issue-comment POST exit 1.
const MOCK_GH: &str = r##"#!/usr/bin/env bash
set -u
S="$MOCK_STATE"
line=$(printf '%s' "$*" | tr '\n' ' ' | cut -c1-4000)
printf '%s\n' "$line" >> "$S/calls"
unexpected() { printf '%s\n' "$1" >> "$S/unexpected"; echo "UNEXPECTED gh call: $1" >&2; exit 99; }
[ "$#" -ge 2 ] || unexpected "$line"
[ "$1" = "api" ] || unexpected "$line"

# The check-run lookup every dispatching step starts from.
if [ "$2" = "--paginate" ]; then
  case "$3" in
    repos/HagaleTechnologies/coppa/commits/*/check-runs)
      printf '%s\n' '{"total_count":1,"check_runs":[{"id":4242,"name":"Codex review clean (gate before expensive downstream jobs)","status":"in_progress","started_at":"2026-12-03T10:00:00Z","external_id":"46394103580"}]}'
      exit 0;;
    *) unexpected "$line";;
  esac
fi

case "$2" in
  repos/HagaleTechnologies/coppa/pulls/17)
    cat "$S/pr_json"
    exit 0;;
  repos/HagaleTechnologies/coppa/issues/17/comments)
    if [ -e "$S/comment_post_fails" ]; then
      echo 'gh: comment POST failed (HTTP 403)' >&2
      exit 1
    fi
    printf '%s\n' "$line" >> "$S/comment_posts"
    exit 0;;
esac

if [ "$2" = "-X" ] && [ "$#" -ge 4 ]; then
  case "$4" in
    repos/HagaleTechnologies/coppa/actions/workflows/ci-full.yml/dispatches)
      if [ -e "$S/dispatch_post_fails" ]; then
        echo 'gh: dispatch POST failed (HTTP 422)' >&2
        exit 1
      fi
      printf '%s\n' "$line" >> "$S/dispatches"
      exit 0;;
    repos/HagaleTechnologies/coppa/check-runs/*)
      printf '%s\n' "$line" >> "$S/check_patches"
      printf '%s\n' "${GH_TOKEN:-}" >> "$S/check_patch_tokens"
      if [[ "$line" == *"--jq .id"* ]]; then echo 4242; fi
      exit 0;;
    repos/HagaleTechnologies/coppa/check-runs)
      printf '%s\n' "$line" >> "$S/check_patches"
      printf '%s\n' "${GH_TOKEN:-}" >> "$S/check_patch_tokens"
      if [[ "$line" == *"--jq .id"* ]]; then echo 4242; fi
      exit 0;;
  esac
fi

# The default-branch lookup: `gh api "repos/$REPO" --jq '.default_branch'`.
if [ "$2" = "repos/HagaleTechnologies/coppa" ]; then
  echo "main"
  exit 0
fi
unexpected "$line"
"##;

fn head_sha() -> String {
    "a".repeat(40)
}

/// The exact comment the workflow posts when it blocks a dispatch.
fn expected_comment(reason: &str) -> String {
    format!("{COMMENT_PREFIX}{reason}{COMMENT_SUFFIX}")
}

/// The root `coppa` package's manifest dir is the repo root.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workflow_path() -> PathBuf {
    match std::env::var_os("CODEX_GATE_WORKFLOW") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => repo_root().join(".github/workflows/wait-for-codex.yml"),
    }
}

fn read_workflow() -> String {
    let path = workflow_path();
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Indices of every line whose trimmed content equals `marker`.
fn marker_lines(src: &str, marker: &str) -> Vec<usize> {
    src.lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == marker)
        .map(|(i, _)| i)
        .collect()
}

fn unique_marker(src: &str, marker: &str) -> usize {
    let at = marker_lines(src, marker);
    assert_eq!(
        at.len(),
        1,
        "expected exactly one `{marker}` line, found {}",
        at.len()
    );
    at[0]
}

/// The indent of a step's sibling keys (`id:`, `env:`, `run:`, ...): the same
/// as the marker's own indent for a key line, two deeper for the list-item
/// `- name:` line.
fn step_key_indent(line: &str) -> usize {
    let base = indent_of(line);
    if line.trim_start().starts_with("- ") {
        base + 2
    } else {
        base
    }
}

/// The `run: |` block of the step whose marker line (an `id:` or
/// `- name:` line) is at `at`, dedented as the YAML loader would: block
/// content dedented by the first content line's indent, trailing blank lines
/// dropped, ending in one newline.
fn step_run_body_at(src: &str, at: usize) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let key_indent = step_key_indent(lines[at]);
    let mut run_at = None;
    for (i, line) in lines.iter().enumerate().skip(at + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent_of(line) < key_indent {
            break; // left the step
        }
        if indent_of(line) == key_indent && line.trim() == "run: |" {
            run_at = Some(i);
            break;
        }
    }
    let run_at = run_at.unwrap_or_else(|| panic!("no `run: |` in the step at line {}", at + 1));
    let block: Vec<&str> = lines[run_at + 1..]
        .iter()
        .copied()
        .take_while(|l| l.trim().is_empty() || indent_of(l) > key_indent)
        .collect();
    let content_indent = block
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| indent_of(l))
        .unwrap_or_else(|| panic!("empty `run:` body at line {}", run_at + 1));
    let mut out: Vec<&str> = block
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                ""
            } else {
                assert!(
                    indent_of(l) >= content_indent,
                    "line indented less than the block's first line: {l:?}"
                );
                &l[content_indent..]
            }
        })
        .collect();
    while out.last() == Some(&"") {
        out.pop();
    }
    let mut body = out.join("\n");
    body.push('\n');
    body
}

/// The `env:` mapping of the step whose marker line is at `at`: every
/// deeper-indented `KEY: VALUE` line of the step's `env:` block, comments
/// skipped.
fn step_env_at(src: &str, at: usize) -> Vec<(String, String)> {
    let lines: Vec<&str> = src.lines().collect();
    let key_indent = step_key_indent(lines[at]);
    let mut env_at = None;
    for (i, line) in lines.iter().enumerate().skip(at + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent_of(line) < key_indent {
            break; // left the step
        }
        if indent_of(line) == key_indent && line.trim() == "env:" {
            env_at = Some(i);
            break;
        }
    }
    let Some(env_at) = env_at else {
        panic!("no `env:` in the step at line {}", at + 1);
    };
    let mut out = Vec::new();
    for line in lines.iter().skip(env_at + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent_of(line) <= key_indent {
            break; // `run: |` or the next step
        }
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(": ") else {
            panic!("unparsable env line: {line:?}");
        };
        out.push((key.to_string(), value.trim().to_string()));
    }
    out
}

/// `(job id, start line, end line)` for every job under `jobs:`.
fn job_ranges(src: &str) -> Vec<(String, usize, usize)> {
    let lines: Vec<&str> = src.lines().collect();
    let jobs_at = lines
        .iter()
        .position(|l| l.trim() == "jobs:")
        .expect("no `jobs:` key");
    let mut starts: Vec<(String, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate().skip(jobs_at + 1) {
        if line.starts_with("  ") && !line.starts_with("   ") {
            let trimmed = line.trim_end();
            if trimmed.ends_with(':') && !trimmed.trim_start().starts_with('#') {
                let name = trimmed.trim().trim_end_matches(':').to_string();
                starts.push((name, i));
            }
        }
    }
    let mut out = Vec::new();
    for (n, (name, start)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map(|(_, e)| *e).unwrap_or(lines.len());
        out.push((name.clone(), *start, end));
    }
    out
}

/// The line of the `id: trust` step inside `job`.
fn trust_line_in_job(src: &str, job: &str) -> usize {
    let ranges = job_ranges(src);
    let (start, end) = ranges
        .iter()
        .find(|(j, _, _)| j == job)
        .map(|(_, s, e)| (*s, *e))
        .unwrap_or_else(|| panic!("no `{job}` job"));
    src.lines()
        .enumerate()
        .find(|(i, l)| *i >= start && *i < end && l.trim() == "id: trust")
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("no `id: trust` step in `{job}`"))
}

/// The `run:` bodies of the two `id: trust` steps, in file order.
fn trust_run_bodies(src: &str) -> Vec<String> {
    let ids = marker_lines(src, "id: trust");
    assert_eq!(
        ids.len(),
        2,
        "expected exactly two `id: trust` steps (one per gate job), found {}",
        ids.len()
    );
    ids.iter().map(|&at| step_run_body_at(src, at)).collect()
}

fn substitute(body: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = body.to_string();
    for (from, to) in pairs {
        out = out.replace(from, to);
    }
    out
}

fn write(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
}

fn read_or_empty(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn read_lines(path: &Path) -> Vec<String> {
    read_or_empty(path).lines().map(str::to_string).collect()
}

fn output_value(github_output: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    github_output
        .lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("GITHUB_OUTPUT lacks {key}=: {github_output:?}"))
        .to_string()
}

/// Returns true when `bash` and `jq` both run. Panics instead of skipping when
/// `CI` is set, so CI cannot pass by skipping.
fn tools_available() -> bool {
    let missing: Vec<&str> = ["bash", "jq"]
        .into_iter()
        .filter(|tool| {
            !Command::new(tool)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
        .collect();
    if missing.is_empty() {
        return true;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "{missing:?} not runnable, and CI is set: install them rather than skip this test"
    );
    eprintln!("skipping: {missing:?} not runnable; install them to run this test");
    false
}

/// A per-process, per-case scratch directory, removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(case: &str) -> Self {
        let slug: String = case
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let path = std::env::temp_dir().join(format!("coppa-cop262-{}-{slug}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("failed to create {}: {e}", path.display()));
        Scratch { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct StepRun {
    exit: Option<i32>,
    output: String,
    calls: Vec<String>,
    dispatches: Vec<String>,
    check_patches: Vec<String>,
    check_patch_tokens: Vec<String>,
    comment_posts: Vec<String>,
    github_output: String,
    unexpected: Option<String>,
}

/// Runs a real step `run:` body for one case. `None` means the tools are
/// missing outside CI and the case is skipped.
fn run_step(
    case: &str,
    body: &str,
    envs: &[(&str, String)],
    pr_json: Option<&str>,
    fail_dispatch_post: bool,
    fail_comment_post: bool,
) -> Option<StepRun> {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !tools_available() {
        return None;
    }

    let scratch = Scratch::new(case);
    let bin = scratch.path.join("bin");
    let state = scratch.path.join("state");
    for dir in [&bin, &state] {
        fs::create_dir_all(dir)
            .unwrap_or_else(|e| panic!("failed to create {}: {e}", dir.display()));
    }
    let gh = bin.join("gh");
    write(&gh, MOCK_GH);
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("failed to chmod {}: {e}", gh.display()));
    if let Some(json) = pr_json {
        write(&state.join("pr_json"), json);
    }
    if fail_dispatch_post {
        write(&state.join("dispatch_post_fails"), "");
    }
    if fail_comment_post {
        write(&state.join("comment_post_fails"), "");
    }
    // manta's trick: a file an unquoted `catalyst-cloud-connector[bot]` glob
    // would expand to, so the cases fail if the quoting regresses.
    write(&scratch.path.join("catalyst-cloud-connectorb"), "");
    let script = scratch.path.join("step.sh");
    write(&script, body);
    let github_output = scratch.path.join("github_output");
    write(&github_output, "");

    let mut path_env = bin.clone().into_os_string();
    if let Some(inherited) = std::env::var_os("PATH") {
        path_env.push(":");
        path_env.push(inherited);
    }

    let mut cmd = Command::new("bash");
    cmd.args(["--noprofile", "--norc", "-e"])
        .arg(&script)
        .current_dir(&scratch.path)
        .env_clear()
        .env("PATH", path_env)
        .env("MOCK_STATE", &state)
        .env("GITHUB_OUTPUT", &github_output);
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("failed to spawn bash");

    let mut output = String::from_utf8_lossy(&out.stdout).into_owned();
    output.push_str(&String::from_utf8_lossy(&out.stderr));

    Some(StepRun {
        exit: out.status.code(),
        output,
        calls: read_lines(&state.join("calls")),
        dispatches: read_lines(&state.join("dispatches")),
        check_patches: read_lines(&state.join("check_patches")),
        check_patch_tokens: read_lines(&state.join("check_patch_tokens")),
        comment_posts: read_lines(&state.join("comment_posts")),
        github_output: read_or_empty(&github_output),
        unexpected: fs::read_to_string(state.join("unexpected")).ok(),
    })
}

impl StepRun {
    fn assert_no_unexpected(&self) {
        assert!(
            self.unexpected.is_none(),
            "the step made calls the mock does not model:\n{:?}\n--- step output ---\n{}",
            self.unexpected,
            self.output
        );
    }
}

/// The response job's "Update the check-run" `run:` body.
fn response_update_body() -> String {
    let src = read_workflow();
    let at = unique_marker(&src, "- name: Update the check-run");
    let body = step_run_body_at(&src, at);
    assert!(
        !body.contains("${{"),
        "`Update the check-run` has a `${{ ... }}` expression the harness does not substitute"
    );
    body
}

/// The request job's pass-through dispatch `run:` body.
fn request_dispatch_body() -> String {
    let src = read_workflow();
    let at = unique_marker(
        &src,
        "- name: Dispatch full CI (pass-through success -- no Codex round to wait on)",
    );
    let body = step_run_body_at(&src, at);
    assert!(
        !body.contains("${{"),
        "the pass-through dispatch step has a `${{ ... }}` expression the harness does not substitute"
    );
    body
}

fn create_check_body() -> String {
    let src = read_workflow();
    step_run_body_at(&src, unique_marker(&src, "id: create-check"))
}

fn review_request_body() -> String {
    let src = read_workflow();
    step_run_body_at(&src, unique_marker(&src, "- name: Request a review"))
}

fn create_check_envs(is_dependabot: &str) -> Vec<(&'static str, String)> {
    vec![
        ("GH_TOKEN", "app-token".into()),
        ("REPO", REPO.into()),
        ("HEAD_SHA", head_sha()),
        ("RUN_ID", RUN_ID.into()),
        ("ALREADY_CLEAN", "false".into()),
        ("BOOTSTRAP_STATUS", "ready".into()),
        ("IS_DEPENDABOT", is_dependabot.into()),
        ("IS_DRAFT", "false".into()),
    ]
}

fn review_request_envs(pat: &str, actor: &str) -> Vec<(&'static str, String)> {
    vec![
        ("GH_TOKEN", pat.into()),
        ("REPO", REPO.into()),
        ("PR", PR.into()),
        ("HEAD_SHA", head_sha()),
        ("PRE_EXISTING_STATUS", "in_progress".into()),
        ("IS_DEPENDABOT_ACTOR", actor.into()),
        ("CHECK_ID", "4242".into()),
        ("APP_TOKEN", "app-token".into()),
    ]
}

#[test]
fn dependabot_actor_on_other_pr_requests_review() {
    let src = read_workflow();
    let env = step_env_at(&src, unique_marker(&src, "id: create-check"));
    assert_eq!(
        env.iter().find(|(key, _)| key == "IS_DEPENDABOT").unwrap().1,
        "${{ github.actor == 'dependabot[bot]' && github.event.pull_request.user.login == 'dependabot[bot]' && github.event.pull_request.head.repo.full_name == github.repository }}"
    );
    let Some(created) = run_step(
        "other-pr-create",
        &create_check_body(),
        &create_check_envs("false"),
        None,
        false,
        false,
    ) else {
        return;
    };
    created.assert_no_unexpected();
    assert_eq!(created.exit, Some(0));
    assert_eq!(output_value(&created.github_output, "conclusion"), "");
    assert_eq!(output_value(&created.github_output, "check_run_id"), "4242");
    assert!(created
        .check_patches
        .iter()
        .any(|call| call.contains("status=in_progress")));

    let Some(requested) = run_step(
        "other-pr-review",
        &review_request_body(),
        &review_request_envs("pat", "true"),
        None,
        false,
        false,
    ) else {
        return;
    };
    requested.assert_no_unexpected();
    assert_eq!(requested.exit, Some(0));
    assert!(requested
        .comment_posts
        .iter()
        .any(|call| call.contains("body=@codex review")));
    assert!(requested.dispatches.is_empty());
}

#[test]
fn genuine_dependabot_update_skips_review() {
    let src = read_workflow();
    let request_at = unique_marker(&src, "- name: Request a review");
    let request_line = src
        .lines()
        .skip(request_at)
        .find(|line| line.trim_start().starts_with("if: "))
        .unwrap();
    assert!(request_line.contains("steps.create-check.outputs.conclusion != 'success'"));
    let Some(created) = run_step(
        "bot-create",
        &create_check_body(),
        &create_check_envs("true"),
        None,
        false,
        false,
    ) else {
        return;
    };
    created.assert_no_unexpected();
    assert_eq!(created.exit, Some(0));
    assert_eq!(
        output_value(&created.github_output, "conclusion"),
        "success"
    );
    assert_eq!(
        output_value(&created.github_output, "is_dependabot"),
        "true"
    );
    assert!(created
        .check_patches
        .iter()
        .any(|call| call.contains("conclusion=success")));

    let mut envs = request_envs(Some("true"), "");
    envs.iter_mut()
        .find(|(key, _)| *key == "IS_DEPENDABOT")
        .unwrap()
        .1 = "true".into();
    let Some(dispatched) = run_step(
        "bot-dispatch",
        &request_dispatch_body(),
        &envs,
        None,
        false,
        false,
    ) else {
        return;
    };
    dispatched.assert_no_unexpected();
    assert_eq!(dispatched.exit, Some(0));
    assert_eq!(dispatched.dispatches.len(), 1);
    assert!(dispatched.dispatches[0].contains("inputs[is_dependabot]=true"));
    assert!(dispatched.comment_posts.is_empty());
}

#[test]
fn dependabot_review_without_pat_fails_existing_check() {
    let src = read_workflow();
    let env = step_env_at(&src, unique_marker(&src, "- name: Request a review"));
    for key in ["IS_DEPENDABOT_ACTOR", "CHECK_ID", "APP_TOKEN"] {
        assert!(env.iter().any(|(found, _)| found == key), "missing {key}");
    }
    let Some(run) = run_step(
        "bot-no-pat",
        &review_request_body(),
        &review_request_envs("", "true"),
        None,
        false,
        false,
    ) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(run.exit, Some(1));
    assert_eq!(run.check_patches.len(), 1);
    assert_eq!(run.check_patch_tokens, ["app-token"]);
    let patch = &run.check_patches[0];
    for expected in ["repos/HagaleTechnologies/coppa/check-runs/4242", "status=completed", "conclusion=failure", "output[title]=Codex review not requested", "CODEX_REVIEW_PAT was unavailable for a Dependabot-triggered event that requires Codex review."] {
        assert!(patch.contains(expected), "missing {expected}: {patch}");
    }
    assert!(run.comment_posts.is_empty());
    assert!(run.dispatches.is_empty());

    let Some(control) = run_step(
        "human-no-pat",
        &review_request_body(),
        &review_request_envs("", "false"),
        None,
        false,
        false,
    ) else {
        return;
    };
    control.assert_no_unexpected();
    assert_eq!(control.exit, Some(0));
    assert!(control.check_patches.is_empty());
}

fn response_envs(
    outcome: &str,
    dispatch: Option<&str>,
    reason: &str,
    dispatch_token: &str,
) -> Vec<(&'static str, String)> {
    let mut envs = vec![
        ("GH_TOKEN", "app-token".to_string()),
        ("DISPATCH_TOKEN", dispatch_token.to_string()),
        ("REPO", REPO.to_string()),
        ("HEAD_SHA", head_sha()),
        ("RUN_ID", RUN_ID.to_string()),
        ("OUTCOME", outcome.to_string()),
        ("REASON", reason.to_string()),
        ("PR", PR.to_string()),
        ("COMMENT_TOKEN", "comment-token".to_string()),
    ];
    if let Some(dispatch) = dispatch {
        envs.push(("DISPATCH", dispatch.to_string()));
    }
    envs
}

fn request_envs(dispatch: Option<&str>, reason: &str) -> Vec<(&'static str, String)> {
    let mut envs = vec![
        ("GH_TOKEN", "pat".to_string()),
        ("APP_TOKEN", "app-token".to_string()),
        ("REPO", REPO.to_string()),
        ("HEAD_SHA", head_sha()),
        ("IS_DEPENDABOT", "false".to_string()),
        ("CHECK_ID", "4242".to_string()),
        ("REASON", reason.to_string()),
        ("PR", PR.to_string()),
        ("COMMENT_TOKEN", "comment-token".to_string()),
    ];
    if let Some(dispatch) = dispatch {
        envs.push(("DISPATCH", dispatch.to_string()));
    }
    envs
}

#[test]
fn trust_decision_table() {
    let src = read_workflow();
    let bodies = trust_run_bodies(&src);
    let body = &bodies[0];
    for (label, head_repo, author, is_draft, expected) in TRUST_CASES {
        let envs = [
            ("REPO", REPO.to_string()),
            ("HEAD_REPO", head_repo.to_string()),
            ("AUTHOR", author.to_string()),
            ("IS_DRAFT", is_draft.to_string()),
        ];
        let Some(run) = run_step(&format!("trust-{label}"), body, &envs, None, false, false) else {
            return;
        };
        run.assert_no_unexpected();
        assert_eq!(
            run.exit,
            Some(0),
            "case {label} did not exit 0\n--- step output ---\n{}",
            run.output
        );
        assert_eq!(
            output_value(&run.github_output, "dispatch"),
            *expected,
            "case {label} decided wrongly\n--- step output ---\n{}",
            run.output
        );
        if *expected == "false" {
            assert!(
                !output_value(&run.github_output, "reason").is_empty(),
                "case {label} blocked without a reason"
            );
        }
    }
}

#[test]
fn pr_context_reads_all_trust_inputs_from_one_fetch() {
    let src = read_workflow();
    let at = unique_marker(&src, "id: pr-context");
    let body = step_run_body_at(&src, at);
    for selector in [
        ".head.repo.full_name // \"\"",
        ".user.login // \"\"",
        "jq -r '.draft'",
    ] {
        assert!(
            body.contains(selector),
            "pr-context no longer selects {selector}"
        );
    }
    assert!(
        !body.contains(".draft //"),
        "jq's `//` treats false as falsy: a `// \"\"` fallback would erase a real non-draft"
    );
    let body = substitute(
        &body,
        &[
            ("${{ github.event_name }}", "issue_comment"),
            ("${{ github.event.pull_request.number }}", PR),
            ("${{ github.event.issue.number }}", PR),
        ],
    );
    assert!(
        !body.contains("${{"),
        "pr-context reads an expression this harness does not substitute"
    );

    let sha = head_sha();
    let same_repo = format!(
        r#"{{"number":{PR},"head":{{"sha":"{sha}","repo":{{"full_name":"{REPO}"}}}},"user":{{"login":"thagale"}},"draft":false}}"#
    );
    let fork = format!(
        r#"{{"number":{PR},"head":{{"sha":"{sha}","repo":{{"full_name":"{FORK_HEAD_REPO}"}}}},"user":{{"login":"someone"}},"draft":true}}"#
    );
    let deleted_fork = format!(
        r#"{{"number":{PR},"head":{{"sha":"{sha}","repo":null}},"user":{{"login":"someone"}},"draft":false}}"#
    );
    let cases = [
        ("same-repo head", &same_repo, REPO, "thagale", "false"),
        ("fork head", &fork, FORK_HEAD_REPO, "someone", "true"),
        ("deleted fork", &deleted_fork, "", "someone", "false"),
    ];
    for (label, json, head_repo, author, is_draft) in cases {
        let envs = [
            ("GH_TOKEN", "github-token".to_string()),
            ("REPO", REPO.to_string()),
        ];
        let Some(run) = run_step(
            &format!("pr-context-{label}"),
            &body,
            &envs,
            Some(json),
            false,
            false,
        ) else {
            return;
        };
        run.assert_no_unexpected();
        assert_eq!(
            run.exit,
            Some(0),
            "case {label} did not exit 0\n--- step output ---\n{}",
            run.output
        );
        assert_eq!(output_value(&run.github_output, "pr"), PR, "case {label}");
        assert_eq!(
            output_value(&run.github_output, "head_sha"),
            sha,
            "case {label}"
        );
        assert_eq!(
            output_value(&run.github_output, "head_repo"),
            head_repo,
            "case {label}"
        );
        assert_eq!(
            output_value(&run.github_output, "author"),
            author,
            "case {label}"
        );
        assert_eq!(
            output_value(&run.github_output, "is_draft"),
            is_draft,
            "case {label}"
        );
        let pulls: Vec<&String> = run
            .calls
            .iter()
            .filter(|c| c.contains("pulls/17"))
            .collect();
        assert_eq!(
            pulls.len(),
            1,
            "case {label}: expected exactly one pulls fetch, got {pulls:?}"
        );
    }
}

#[test]
fn response_update_check_blocks_a_fork_head() {
    let body = response_update_body();
    for dispatch in [Some("false"), None] {
        let label = dispatch.unwrap_or("unset");
        let envs = response_envs("success", dispatch, FORK_REASON, "dispatch-token");
        let Some(run) = run_step(
            &format!("resp-block-fork-{label}"),
            &body,
            &envs,
            None,
            false,
            false,
        ) else {
            return;
        };
        run.assert_no_unexpected();
        assert_eq!(
            run.exit,
            Some(0),
            "a blocked head must not fail the step\n--- step output ---\n{}",
            run.output
        );
        assert!(
            run.dispatches.is_empty(),
            "a blocked head was dispatched: {:?}",
            run.dispatches
        );
    }
}

#[test]
fn response_update_check_blocks_dispatch_but_concludes_success() {
    let body = response_update_body();
    let envs = response_envs("success", Some("false"), FORK_REASON, "dispatch-token");
    let Some(run) = run_step("resp-block-concludes", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.exit,
        Some(0),
        "the verdict stands, only the dispatch is skipped\n--- step output ---\n{}",
        run.output
    );
    assert_eq!(
        run.check_patches.len(),
        1,
        "expected one check-run PATCH, got {:?}",
        run.check_patches
    );
    assert!(
        run.check_patches[0].contains("check-runs/4242")
            && run.check_patches[0].contains("conclusion=success"),
        "the check was not concluded success: {:?}",
        run.check_patches[0]
    );
    assert!(
        run.output
            .contains(&format!("Not dispatching ci-full.yml for {}", head_sha())),
        "the step log should name the blocked head:\n{}",
        run.output
    );
}

#[test]
fn comment_is_posted_when_the_response_path_blocks() {
    let body = response_update_body();
    let envs = response_envs("success", Some("false"), FORK_REASON, "dispatch-token");
    let Some(run) = run_step("resp-comment", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.comment_posts.len(),
        1,
        "expected exactly one PR comment, got {:?}",
        run.comment_posts
    );
    assert!(
        run.comment_posts[0].contains(&expected_comment(FORK_REASON)),
        "comment body mismatch:\n{:?}\nexpected it to contain:\n{}",
        run.comment_posts[0],
        expected_comment(FORK_REASON)
    );

    // A comment failure is a warning, never a gate failure.
    let Some(run) = run_step("resp-comment-fails", &body, &envs, None, false, true) else {
        return;
    };
    run.assert_no_unexpected();
    assert!(run.comment_posts.is_empty());
    assert_eq!(run.exit, Some(0), "comment failure must not fail the step");
    assert!(
        run.output
            .contains("::warning::Could not post the no-dispatch explanation comment"),
        "expected a warning about the failed comment:\n{}",
        run.output
    );
    assert_eq!(
        run.check_patches.len(),
        1,
        "the check is still concluded when the comment fails"
    );
}

#[test]
fn response_update_check_dispatches_for_a_trusted_head() {
    let body = response_update_body();
    let envs = response_envs("success", Some("true"), "", "dispatch-token");
    let Some(run) = run_step("resp-dispatch", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.exit,
        Some(0),
        "a trusted head must still dispatch\n--- step output ---\n{}",
        run.output
    );
    assert_eq!(run.dispatches.len(), 1, "expected one dispatch POST");
    assert!(
        run.dispatches[0]
            .contains("repos/HagaleTechnologies/coppa/actions/workflows/ci-full.yml/dispatches"),
        "wrong dispatch endpoint: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.dispatches[0].contains("ref=main"),
        "dispatch is not against the default branch: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.dispatches[0].contains(&format!("inputs[head_sha]={}", head_sha())),
        "dispatch input mismatch: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.comment_posts.is_empty(),
        "no comment for a trusted head"
    );
    assert_eq!(run.check_patches.len(), 1);
    assert!(
        run.check_patches[0].contains("conclusion=success"),
        "the check was not concluded success: {:?}",
        run.check_patches[0]
    );
    // The check is concluded only after the dispatch POST succeeded.
    let post = run
        .calls
        .iter()
        .position(|c| c.contains("ci-full.yml/dispatches"))
        .expect("no dispatch POST in the call log");
    let patch = run
        .calls
        .iter()
        .position(|c| c.contains("-X PATCH") && c.contains("check-runs/4242"))
        .expect("no check-run PATCH in the call log");
    assert!(
        post < patch,
        "the check was concluded before the dispatch POST"
    );
}

#[test]
fn eligible_dispatch_failure_still_fails_the_check() {
    let body = response_update_body();
    // A failing POST for an eligible (trusted) head.
    let envs = response_envs("success", Some("true"), "", "dispatch-token");
    let Some(run) = run_step("resp-post-fails", &body, &envs, None, true, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.exit,
        Some(1),
        "a failed dispatch for an eligible head must fail the step\n--- step output ---\n{}",
        run.output
    );
    assert!(
        run.check_patches
            .iter()
            .any(|p| p.contains("conclusion=failure")),
        "the check was not flipped to failure: {:?}",
        run.check_patches
    );
    // An empty dispatch token for an eligible head.
    let envs = response_envs("success", Some("true"), "", "");
    let Some(run) = run_step("resp-token-empty", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(run.exit, Some(1), "an empty token must fail the step");
    assert!(run.dispatches.is_empty());
    assert!(
        run.check_patches
            .iter()
            .any(|p| p.contains("conclusion=failure")),
        "the check was not flipped to failure: {:?}",
        run.check_patches
    );
}

#[test]
fn request_dispatch_body_blocks_a_fork_head() {
    let body = request_dispatch_body();
    for dispatch in [Some("false"), None] {
        let label = dispatch.unwrap_or("unset");
        let envs = request_envs(dispatch, FORK_REASON);
        let Some(run) = run_step(
            &format!("req-block-{label}"),
            &body,
            &envs,
            None,
            false,
            false,
        ) else {
            return;
        };
        run.assert_no_unexpected();
        assert_eq!(
            run.exit,
            Some(0),
            "a blocked head must not fail the pass-through step\n--- step output ---\n{}",
            run.output
        );
        assert!(
            run.dispatches.is_empty(),
            "a blocked head was dispatched: {:?}",
            run.dispatches
        );
        // fail_check is never reached: create-check already concluded success.
        assert!(
            run.check_patches.is_empty(),
            "the blocked branch must not touch the check-run: {:?}",
            run.check_patches
        );
    }
}

#[test]
fn request_dispatch_body_dispatches_for_a_trusted_head() {
    let body = request_dispatch_body();
    let envs = request_envs(Some("true"), "");
    let Some(run) = run_step("req-dispatch", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.exit,
        Some(0),
        "a trusted head must still dispatch\n--- step output ---\n{}",
        run.output
    );
    assert_eq!(run.dispatches.len(), 1, "expected one dispatch POST");
    assert!(
        run.dispatches[0].contains("ref=main"),
        "dispatch is not against the default branch: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.dispatches[0].contains(&format!("inputs[head_sha]={}", head_sha())),
        "dispatch input mismatch: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.dispatches[0].contains("inputs[is_dependabot]=false"),
        "the dependabot input is gone: {:?}",
        run.dispatches[0]
    );
    assert!(
        run.comment_posts.is_empty(),
        "no comment for a trusted head"
    );
}

#[test]
fn comment_is_posted_when_the_request_path_blocks() {
    let body = request_dispatch_body();
    let envs = request_envs(Some("false"), FORK_REASON);
    let Some(run) = run_step("req-comment", &body, &envs, None, false, false) else {
        return;
    };
    run.assert_no_unexpected();
    assert_eq!(
        run.comment_posts.len(),
        1,
        "expected exactly one PR comment, got {:?}",
        run.comment_posts
    );
    assert!(
        run.comment_posts[0].contains(&expected_comment(FORK_REASON)),
        "comment body mismatch:\n{:?}\nexpected it to contain:\n{}",
        run.comment_posts[0],
        expected_comment(FORK_REASON)
    );
    assert_eq!(run.exit, Some(0));
}

#[test]
fn trust_steps_are_byte_identical() {
    let src = read_workflow();
    let bodies = trust_run_bodies(&src);
    assert_eq!(
        bodies[0], bodies[1],
        "the two `trust` steps' `run:` bodies differ"
    );
    let expected_per_job = [
        ("codex-review-request", 1),
        ("codex-review-response", 1),
        ("codex-review-request-failsafe", 0),
        ("codex-review-merge-group-passthrough", 0),
    ];
    for (job, want) in expected_per_job {
        let (start, end) = job_ranges(&src)
            .iter()
            .find(|(j, _, _)| j == job)
            .map(|(_, s, e)| (*s, *e))
            .unwrap_or_else(|| panic!("no `{job}` job"));
        let count = marker_lines(&src, "id: trust")
            .into_iter()
            .filter(|&at| at >= start && at < end)
            .count();
        assert_eq!(count, want, "job `{job}` carries {count} `id: trust` steps");
    }
}

#[test]
fn trust_bodies_use_env_not_expressions() {
    let src = read_workflow();
    for body in trust_run_bodies(&src) {
        assert!(
            !body.contains("${{"),
            "the trust body reads a `${{ ... }}` expression instead of `env:`"
        );
        for var in ["$REPO", "$HEAD_REPO", "$AUTHOR", "$IS_DRAFT"] {
            assert!(body.contains(var), "the trust body no longer reads {var}");
        }
        assert!(
            body.contains(">> \"$GITHUB_OUTPUT\""),
            "the trust body no longer writes its outputs"
        );
    }
}

/// The trusted-author list parsed out of the trust body's `trusted_authors=(...)`
/// array line.
fn parse_trusted_authors(body: &str) -> BTreeSet<String> {
    let line = body
        .lines()
        .find(|l| l.trim_start().starts_with("trusted_authors=("))
        .expect("no trusted_authors line");
    let trimmed = line.trim();
    let inner = &trimmed["trusted_authors=(".len()..trimmed.len() - 1];
    inner
        .split('\'')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn trusted_authors_match_the_auto_merge_allowlist() {
    let expected: BTreeSet<String> = [
        "thagale",
        "catalyst-cloud-connector[bot]",
        "dependabot[bot]",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();

    let src = read_workflow();
    let bodies = trust_run_bodies(&src);
    for body in &bodies {
        assert_eq!(
            parse_trusted_authors(body),
            expected,
            "the trust step's trusted list drifted"
        );
    }

    let allowlist_src = fs::read_to_string(
        repo_root()
            .join(".github")
            .join("workflows")
            .join("auto-merge-trigger.yml"),
    )
    .expect("failed to read auto-merge-trigger.yml");
    let mut allowlist = BTreeSet::new();
    for part in allowlist_src
        .split("github.event.pull_request.user.login == '")
        .skip(1)
    {
        let end = part.find('\'').expect("unterminated login literal");
        allowlist.insert(part[..end].to_string());
    }
    assert_eq!(
        allowlist, expected,
        "auto-merge-trigger.yml's admission allowlist changed"
    );
}

#[test]
fn producer_trust_inputs_come_from_the_event() {
    let src = read_workflow();
    let at = trust_line_in_job(&src, "codex-review-request");
    let env = step_env_at(&src, at);
    let expected = [
        ("REPO", "${{ github.repository }}"),
        (
            "HEAD_REPO",
            "${{ github.event.pull_request.head.repo.full_name }}",
        ),
        ("AUTHOR", "${{ github.event.pull_request.user.login }}"),
        ("IS_DRAFT", "${{ github.event.pull_request.draft }}"),
    ];
    let got: BTreeSet<(String, String)> = env.into_iter().collect();
    let want: BTreeSet<(String, String)> = expected
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    assert_eq!(
        got, want,
        "the request job's trust step must read the event payload"
    );
}

#[test]
fn response_trust_inputs_come_from_pr_context() {
    let src = read_workflow();
    let at = trust_line_in_job(&src, "codex-review-response");
    let env = step_env_at(&src, at);
    let expected = [
        ("REPO", "${{ github.repository }}"),
        ("HEAD_REPO", "${{ steps.pr-context.outputs.head_repo }}"),
        ("AUTHOR", "${{ steps.pr-context.outputs.author }}"),
        ("IS_DRAFT", "${{ steps.pr-context.outputs.is_draft }}"),
    ];
    let got: BTreeSet<(String, String)> = env.into_iter().collect();
    let want: BTreeSet<(String, String)> = expected
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    assert_eq!(
        got, want,
        "the response job's trust step must read pr-context's outputs"
    );
}

#[test]
fn every_ci_dispatch_site_is_gated_on_trust() {
    let src = read_workflow();
    assert_eq!(
        src.matches("actions/workflows/ci-full.yml/dispatches")
            .count(),
        2,
        "expected exactly two ci-full.yml dispatch sites in the workflow"
    );
    let sites = [
        (
            "codex-review-request",
            "- name: Dispatch full CI (pass-through success -- no Codex round to wait on)",
        ),
        ("codex-review-response", "- name: Update the check-run"),
    ];
    for (job, marker) in sites {
        let at = unique_marker(&src, marker);
        // A preceding `id: trust` step in the same job.
        let trust_at = trust_line_in_job(&src, job);
        assert!(
            trust_at < at,
            "the trust step must precede the dispatch step in `{job}`"
        );
        // The DISPATCH env is bound to the trust step's output.
        let env = step_env_at(&src, at);
        let dispatch_env = env
            .iter()
            .find(|(k, _)| k == "DISPATCH")
            .unwrap_or_else(|| panic!("the dispatch step in `{job}` has no DISPATCH env"));
        assert_eq!(
            dispatch_env.1, "${{ steps.trust.outputs.dispatch }}",
            "the dispatch step in `{job}` is not wired to the trust step"
        );
        // The body guards before the POST and exits 0 when blocked.
        let body = step_run_body_at(&src, at);
        let guard = body
            .find("[ \"$DISPATCH\" != \"true\" ]")
            .unwrap_or_else(|| panic!("no in-body DISPATCH guard in `{job}`"));
        let exit_0 = body[guard..]
            .find("exit 0")
            .unwrap_or_else(|| panic!("the blocked branch in `{job}` does not exit 0"))
            + guard;
        let post = body
            .find("actions/workflows/ci-full.yml/dispatches")
            .unwrap_or_else(|| panic!("no dispatch POST in `{job}`'s step body"));
        assert!(
            guard < post && exit_0 < post,
            "the guard in `{job}` must fire before the dispatch POST"
        );
    }
}
