//! COP-326: the Codex gate must keep a P0 or P1 finding open until a person
//! resolves it on purpose.
//!
//! `compute-verdict` in `.github/workflows/wait-for-codex.yml` used to read no
//! comment body, so it could not tell P1 from P2. On a new push an unresolved P1
//! thread counted as baseline, the head got the clean label, and the
//! auto-resolve loop replied "Auto-resolved" and resolved the P1 thread itself.
//! The step now reads each thread's first comment. A Codex-started thread badged
//! P0 or P1, or with no readable `P<n> Badge`, fails every round while it is
//! unresolved and is never auto-resolved. P2 and lower keep the old behaviour.
//! The rule and its limits are in
//! `docs/DECISIONS/2026-12-25-codex-gate-high-severity-findings.md`.
//!
//! The workflow runs from the base branch, so a PR that edits it never exercises
//! its own change. This test is the pre-merge evidence. Like
//! `tests/codex_gate_auto_resolve_head.rs` (COP-141), it extracts the real
//! `compute-verdict` `run:` body by hand, substitutes the two `${{ ... }}`
//! baseline expressions, and runs it under `bash --noprofile --norc -e` against a
//! mock `gh` placed first on `PATH`, with a cleared environment. The mock is
//! bash plus `jq` and serves the case's threads from `$MOCK_STATE/threads.json`.
//! It returns a thread's `firstComment` only when the query asks for it, so the
//! P2 cases fail if the alias is dropped.
//!
//! Set `CODEX_GATE_WORKFLOW` to another workflow file to run these cases against
//! it. The pre-COP-326 file must fail them:
//!
//! ```text
//! git show e3ee0e9:.github/workflows/wait-for-codex.yml > /tmp/base.yml
//! CODEX_GATE_WORKFLOW=/tmp/base.yml cargo test -p coppa --test codex_gate_severity_gate
//! ```
//!
//! The cases need `bash` and `jq`. Without them the cases print a skip reason
//! and pass, unless `CI` is set, in which case they fail.

#![cfg(unix)]

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Runs one case at a time, for the reason the COP-141 test gives: a spawn in
/// another test thread must not inherit the mock's open write descriptor.
static SERIAL: Mutex<()> = Mutex::new(());

/// The two step expressions that `compute-verdict` reads from the `baseline`
/// step, in the order `[pure, initiated]`.
const BASELINE_EXPRESSIONS: [&str; 2] = [
    "'${{ steps.baseline.outputs.baseline_pure }}'",
    "'${{ steps.baseline.outputs.baseline_initiated }}'",
];

const CODEX: &str = "chatgpt-codex-connector";

/// The start of the line the step prints for each open P0/P1 thread.
const SEVERITY_LINE: &str = "::error::Open P0/P1 (or unreadable-severity) Codex finding in ";

/// Stateful fake `gh`. State lives in files under `$MOCK_STATE`:
///
/// - `threads.json`, `touched`: seeded by the test. Each thread has `id`,
///   `path`, `body` (string or null), `resolved`, `author` and `replies`.
/// - `labels`: one line per label POST, naming the label.
/// - `pages`: the start offset of each thread page served.
/// - `replied.<id>`, `resolved.<id>`: reply and resolve mutations.
/// - `unexpected`: any call the mock does not model.
///
/// The thread query pages at 100 by the `after` cursor. `firstComment` is in a
/// node only when the query contains the alias, as with the real API.
const MOCK_GH: &str = r##"#!/usr/bin/env bash
set -u
S="$MOCK_STATE"
F=cccccccccccccccccccccccccccccccccccccccc
line=$(printf '%s' "$*" | tr '\n' ' ' | cut -c1-200)
unexpected() { printf '%s\n' "$1" >> "$S/unexpected"; echo "UNEXPECTED gh call: $1" >&2; exit 99; }
arg_val() { local k="$1"; shift; for a in "$@"; do case "$a" in "$k="*) printf '%s' "${a#"$k="}"; return;; esac; done; }
[ "$#" -ge 2 ] || unexpected "$line"
if [ "$1" = label ] && [ "$2" = create ]; then exit 0; fi
[ "$1" = api ] || unexpected "$line"
case "$*" in
  *"--paginate repos/test/repo/issues/17/comments"*)
    printf '[{"body":"<!-- codex-review-request head_sha=%s -->","user":{"login":"trusted"}}]\n' "$HEAD_SHA"
    exit 0;;
esac
if [ "$2" = "repos/test/repo/pulls/17" ]; then
  echo "$HEAD_SHA"
  exit 0
fi
if [ "$2" = "-X" ] && [ "$#" -ge 4 ] && [ "$4" = "repos/test/repo/issues/17/labels" ]; then
  printf '%s\n' "$(arg_val 'labels[]' "$@")" >> "$S/labels"
  exit 0
fi
case "$2" in
  repos/test/repo/compare/*)
    fsha="${2#repos/test/repo/compare/}"; fsha="${fsha%%...*}"
    jq -n --arg f "$fsha" --rawfile t "$S/touched" \
      '{merge_base_commit: {sha: $f}, files: [$t | split("\n")[] | select(length > 0) | {filename: .}]}'
    exit 0;;
esac
if [ "$2" = graphql ]; then
  q=$(arg_val query "$@"); id=$(arg_val id "$@")
  case "$q" in
    *"reviewThreads(first: 100"*)
      after=$(arg_val after "$@")
      case "$after" in null|"") start=0;; *) start=$after;; esac
      echo "$start" >> "$S/pages"
      fc=false
      case "$q" in *"firstComment: comments(first: 1) { nodes { body } }"*) fc=true;; esac
      jq -c --argjson start "$start" --argjson fc "$fc" --arg f "$F" '
        def node:
          {id, isResolved: .resolved, path,
           comments: {nodes: ([{author: {login: .author}, createdAt: "2026-11-01T10:00:00Z", originalCommit: {oid: $f}}]
                              + [.replies[] | {author: {login: .author}, createdAt, originalCommit: {oid: $f}}])}}
          + (if $fc then {firstComment: {nodes: [{body}]}} else {} end);
        . as $all
        | {data: {repository: {pullRequest: {reviewThreads: {
            pageInfo: {hasNextPage: (($start + 100) < ($all | length)), endCursor: (($start + 100) | tostring)},
            nodes: [$all[$start:($start + 100)][] | node]}}}}}' "$S/threads.json"
      exit 0;;
    *addPullRequestReviewThreadReply*)
      touch "$S/replied.$id"
      echo '{"data":{}}'
      exit 0;;
    *resolveReviewThread*)
      [ "$GH_TOKEN" = resolve-token ] || unexpected "resolve without RESOLVE_TOKEN: $line"
      touch "$S/resolved.$id"
      echo '{"data":{}}'
      exit 0;;
    *"node(id:"*)
      now=false; [ -e "$S/resolved.$id" ] && now=true
      rep=false; [ -e "$S/replied.$id" ] && rep=true
      jq -c --arg id "$id" --argjson now "$now" --argjson rep "$rep" '
        (map(select(.id == $id))[0]) as $t
        | {data: {node: {isResolved: ($t.resolved or $now),
            comments: {nodes: ([{author: {login: $t.author}, createdAt: "2026-11-01T10:00:00Z"}]
                               + [$t.replies[] | {author: {login: .author}, createdAt}]
                               + (if $rep then [{author: {login: "github-actions"}, createdAt: "2026-11-01T11:30:00Z"}] else [] end))}}}}' \
        "$S/threads.json"
      exit 0;;
  esac
fi
unexpected "$line"
"##;

fn head_sha() -> String {
    "a".repeat(40)
}

/// The label the step applies to a clean head.
fn clean_label() -> String {
    format!("codex-clean:{}", &head_sha()[..12])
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

/// Returns the `run: |` block of the step whose id is `compute-verdict`, as the
/// YAML loader would: dedented by the first content line's indent, trailing
/// blank lines dropped, ending in one newline.
fn compute_verdict_body(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let ids: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim() == "id: compute-verdict")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        ids.len(),
        1,
        "expected exactly one `id: compute-verdict` line, found {}",
        ids.len()
    );
    let id_at = ids[0];
    let id_indent = indent_of(lines[id_at]);
    let run_at = lines[id_at + 1..]
        .iter()
        .position(|l| l.trim() == "run: |")
        .map(|i| id_at + 1 + i)
        .expect("no `run: |` after `id: compute-verdict`");
    for line in &lines[id_at + 1..run_at] {
        assert!(
            line.trim().is_empty() || indent_of(line) >= id_indent,
            "`run: |` found after `id: compute-verdict` belongs to a later step (crossed {line:?})"
        );
    }
    let key_indent = indent_of(lines[run_at]);
    let block: Vec<&str> = lines[run_at + 1..]
        .iter()
        .copied()
        .take_while(|l| l.trim().is_empty() || indent_of(l) > key_indent)
        .collect();
    let content_indent = block
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| indent_of(l))
        .expect("`compute-verdict` has an empty `run:` body");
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

/// The step body with the two baseline expressions replaced by the case's
/// `[pure, initiated]` id lists as JSON arrays.
fn runnable_body(src: &str, baselines: [&[String]; 2]) -> String {
    let mut body = compute_verdict_body(src);
    for (expr, ids) in BASELINE_EXPRESSIONS.into_iter().zip(baselines) {
        assert!(
            body.contains(expr),
            "`compute-verdict` no longer reads {expr}"
        );
        let json = Value::from(ids.to_vec()).to_string();
        body = body.replace(expr, &format!("'{json}'"));
    }
    assert!(
        !body.contains("${{"),
        "`compute-verdict` has a `${{{{ ... }}}}` expression this harness does not substitute"
    );
    body
}

/// Points the step's fixed `/tmp/` error-log paths at `dir` when every
/// character of `dir` is shell-safe.
fn redirect_tmp_logs(body: &str, dir: &Path) -> String {
    let safe = dir.to_str().filter(|d| {
        d.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    });
    match safe {
        Some(d) => body.replace("/tmp/", &format!("{d}/")),
        None => body.to_string(),
    }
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
        let path = std::env::temp_dir().join(format!("coppa-cop326-{}-{case}", std::process::id()));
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

/// One review thread as the mock serves it.
#[derive(Clone)]
struct Thread {
    id: String,
    path: String,
    body: Option<String>,
    resolved: bool,
    author: &'static str,
    /// `(author, createdAt)` of each reply after the first comment.
    replies: Vec<(&'static str, &'static str)>,
}

impl Thread {
    /// An unresolved Codex thread with `body` as its first comment.
    fn codex(id: &str, path: &str, body: Option<String>) -> Self {
        Thread {
            id: id.to_string(),
            path: path.to_string(),
            body,
            resolved: false,
            author: CODEX,
            replies: Vec::new(),
        }
    }

    fn resolved(mut self) -> Self {
        self.resolved = true;
        self
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "path": self.path,
            "body": self.body,
            "resolved": self.resolved,
            "author": self.author,
            "replies": self
                .replies
                .iter()
                .map(|(author, at)| json!({"author": author, "createdAt": at}))
                .collect::<Vec<_>>(),
        })
    }
}

/// A first comment in the format Codex posts, badged `level` (for example `P1`).
fn badged(level: &str) -> Option<String> {
    Some(format!(
        "**<sub><sub>![{level} Badge](https://img.shields.io/badge/{level}-orange?style=flat)</sub></sub>  Guard the buffer length**\n\nThe slice can run past the end."
    ))
}

struct Case {
    name: &'static str,
    threads: Vec<Thread>,
    /// Thread ids Codex raised this round, left out of both baselines.
    new_ids: Vec<&'static str>,
    /// Files the commits since the finding touched.
    touched: Vec<&'static str>,
    /// `false` makes the round a rerun rather than a genuine synchronize.
    is_marked: bool,
}

impl Case {
    fn new(name: &'static str, threads: Vec<Thread>) -> Self {
        Case {
            name,
            threads,
            new_ids: Vec::new(),
            touched: vec!["src/tx.rs"],
            is_marked: true,
        }
    }

    /// The two baselines as the `baseline` step computes them: unresolved
    /// threads that predate the round; `initiated` when Codex started them,
    /// `pure` when every comment is Codex's or this workflow's.
    fn baselines(&self) -> (Vec<String>, Vec<String>) {
        let old: Vec<&Thread> = self
            .threads
            .iter()
            .filter(|t| !t.resolved && !self.new_ids.contains(&t.id.as_str()))
            .collect();
        let ignorable = |a: &str| a == CODEX || a == "github-actions";
        let pure = old
            .iter()
            .filter(|t| ignorable(t.author) && t.replies.iter().all(|(a, _)| ignorable(a)))
            .map(|t| t.id.clone())
            .collect();
        let initiated = old
            .iter()
            .filter(|t| t.author == CODEX)
            .map(|t| t.id.clone())
            .collect();
        (pure, initiated)
    }
}

struct Run {
    exit: Option<i32>,
    output: String,
    pages: Vec<String>,
    labels: Vec<String>,
    replied: BTreeSet<String>,
    resolved: BTreeSet<String>,
    github_output: String,
    unexpected: Option<String>,
}

impl Run {
    fn lines_with(&self, needle: &str) -> Vec<&str> {
        self.output.lines().filter(|l| l.contains(needle)).collect()
    }

    fn outcome(&self) -> Option<&str> {
        self.github_output
            .lines()
            .find_map(|l| l.strip_prefix("outcome="))
    }

    /// Exit 0 and nothing the mock does not model.
    fn assert_ran(&self) {
        assert!(
            self.unexpected.is_none(),
            "the step made calls the mock does not model:\n{}\n--- step output ---\n{}",
            self.unexpected.as_deref().unwrap_or_default(),
            self.output
        );
        assert_eq!(
            self.exit,
            Some(0),
            "compute-verdict did not exit 0\n--- step output ---\n{}",
            self.output
        );
    }

    /// `outcome=failure`, no clean label, and no thread replied to or resolved.
    fn assert_blocked(&self) {
        self.assert_ran();
        assert_eq!(
            self.outcome(),
            Some("failure"),
            "expected outcome=failure, GITHUB_OUTPUT is {:?}\n--- step output ---\n{}",
            self.github_output,
            self.output
        );
        assert!(
            self.labels.is_empty(),
            "a blocked round applied {:?}\n{}",
            self.labels,
            self.output
        );
        assert!(
            self.replied.is_empty() && self.resolved.is_empty(),
            "a blocked round touched threads: replied {:?}, resolved {:?}\n{}",
            self.replied,
            self.resolved,
            self.output
        );
    }

    /// Blocked, with exactly one P0/P1 line per path in `paths`.
    fn assert_blocked_naming(&self, paths: &[&str]) {
        self.assert_blocked();
        let lines = self.lines_with(SEVERITY_LINE);
        assert_eq!(
            lines.len(),
            paths.len(),
            "expected one P0/P1 line per open finding\n{}",
            self.output
        );
        for path in paths {
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains(&format!("{SEVERITY_LINE}{path} (thread "))),
                "no P0/P1 line names {path}\n{}",
                self.output
            );
        }
    }

    /// `outcome=success` and the clean label applied once.
    fn assert_clean(&self) {
        self.assert_ran();
        assert_eq!(
            self.outcome(),
            Some("success"),
            "expected outcome=success, GITHUB_OUTPUT is {:?}\n--- step output ---\n{}",
            self.github_output,
            self.output
        );
        assert_eq!(
            self.labels,
            vec![clean_label()],
            "expected the clean label once\n{}",
            self.output
        );
        assert!(
            self.lines_with(SEVERITY_LINE).is_empty(),
            "a clean round printed a P0/P1 line\n{}",
            self.output
        );
    }

    /// Clean, and exactly `ids` got one auto-resolve reply and one resolve.
    fn assert_auto_resolved(&self, ids: &[&str]) {
        self.assert_clean();
        let want = set_of(ids);
        assert_eq!(self.replied, want, "replied threads\n{}", self.output);
        assert_eq!(self.resolved, want, "resolved threads\n{}", self.output);
        for id in ids {
            assert_eq!(
                self.lines_with(&format!("Auto-resolved thread {id}")).len(),
                1,
                "{id} was not auto-resolved once\n{}",
                self.output
            );
        }
    }

    /// Clean, and no thread replied to or resolved.
    fn assert_clean_untouched(&self) {
        self.assert_clean();
        assert!(
            self.replied.is_empty() && self.resolved.is_empty(),
            "threads touched: replied {:?}, resolved {:?}\n{}",
            self.replied,
            self.resolved,
            self.output
        );
    }
}

fn set_of(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_string()).collect()
}

fn write(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
}

fn read_or_empty(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn marked_files(dir: &Path, prefix: &str) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to list {}: {e}", dir.display()))
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_prefix(prefix).map(str::to_string)
        })
        .collect()
}

/// Runs the real `compute-verdict` body for `case`. `None` means the tools are
/// missing outside CI and the case is skipped.
fn run_case(case: &Case) -> Option<Run> {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !tools_available() {
        return None;
    }

    let scratch = Scratch::new(case.name);
    let bin = scratch.path.join("bin");
    let state = scratch.path.join("state");
    let logs = scratch.path.join("logs");
    for dir in [&bin, &state, &logs] {
        fs::create_dir_all(dir)
            .unwrap_or_else(|e| panic!("failed to create {}: {e}", dir.display()));
    }

    let (pure, initiated) = case.baselines();
    let body = redirect_tmp_logs(&runnable_body(&read_workflow(), [&pure, &initiated]), &logs);
    let gh = bin.join("gh");
    write(&gh, MOCK_GH);
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("failed to chmod {}: {e}", gh.display()));

    let threads = Value::from(case.threads.iter().map(Thread::json).collect::<Vec<_>>());
    write(&state.join("threads.json"), &threads.to_string());
    write(
        &state.join("touched"),
        &format!("{}\n", case.touched.join("\n")),
    );

    let script = scratch.path.join("compute-verdict.sh");
    write(&script, &body);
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
        .env_clear()
        .env("PATH", path_env)
        .env("MOCK_STATE", &state)
        .env("GH_TOKEN", "github-token")
        .env("RESOLVE_TOKEN", "resolve-token")
        .env("REPO", "test/repo")
        .env("PR", "17")
        .env("HEAD_SHA", head_sha())
        .env("RUN_STARTED", "2026-11-01T11:00:00Z")
        .env("IS_MARKED", if case.is_marked { "true" } else { "false" })
        .env("GITHUB_OUTPUT", &github_output);
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    let out = cmd.output().expect("failed to spawn bash");

    let mut output = String::from_utf8_lossy(&out.stdout).into_owned();
    output.push_str(&String::from_utf8_lossy(&out.stderr));

    Some(Run {
        exit: out.status.code(),
        output,
        pages: read_or_empty(&state.join("pages"))
            .lines()
            .map(str::to_string)
            .collect(),
        labels: read_or_empty(&state.join("labels"))
            .lines()
            .map(str::to_string)
            .collect(),
        replied: marked_files(&state, "replied."),
        resolved: marked_files(&state, "resolved."),
        github_output: read_or_empty(&github_output),
        unexpected: fs::read_to_string(state.join("unexpected")).ok(),
    })
}

// AC1: the ticket's first scenario.

#[test]
fn p1_on_a_touched_file_fails_and_stays_open() {
    let Some(run) = run_case(&Case::new(
        "p1-touched",
        vec![Thread::codex("T1", "src/tx.rs", badged("P1"))],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
    assert!(
        run.lines_with(SEVERITY_LINE)[0].contains("(thread T1)"),
        "the P0/P1 line does not name the thread\n{}",
        run.output
    );
}

// AC2: a badge that cannot be read counts as P1.

#[test]
fn no_badge_text_fails() {
    let Some(run) = run_case(&Case::new(
        "no-badge",
        vec![Thread::codex(
            "T1",
            "src/tx.rs",
            Some("**Guard the buffer length**\n\nNo badge here.".to_string()),
        )],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
}

#[test]
fn null_first_comment_body_fails() {
    let Some(run) = run_case(&Case::new(
        "null-body",
        vec![Thread::codex("T1", "src/tx.rs", None)],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
}

#[test]
fn lowercase_badge_counts_as_unreadable() {
    let Some(run) = run_case(&Case::new(
        "lowercase-badge",
        vec![Thread::codex(
            "T1",
            "src/tx.rs",
            Some("![p2 badge](x) Guard the buffer length".to_string()),
        )],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
}

// AC3: P2 and lower keep auto-resolving.

#[test]
fn p2_on_a_touched_file_auto_resolves() {
    let Some(run) = run_case(&Case::new(
        "p2-touched",
        vec![Thread::codex("T1", "src/tx.rs", badged("P2"))],
    )) else {
        return;
    };
    run.assert_auto_resolved(&["T1"]);
}

#[test]
fn p3_on_a_touched_file_auto_resolves() {
    let Some(run) = run_case(&Case::new(
        "p3-touched",
        vec![Thread::codex("T1", "src/tx.rs", badged("P3"))],
    )) else {
        return;
    };
    run.assert_auto_resolved(&["T1"]);
}

/// `P10` must parse as 10, not match `P1`.
#[test]
fn p10_badge_counts_as_low() {
    let Some(run) = run_case(&Case::new(
        "p10",
        vec![Thread::codex("T1", "src/tx.rs", badged("P10"))],
    )) else {
        return;
    };
    run.assert_auto_resolved(&["T1"]);
}

/// The first badge sets the severity; a later `P1 Badge` in the text does not.
#[test]
fn first_badge_wins() {
    let body = format!(
        "{}\n\nUnlike the P1 Badge finding on the old revision, this one is minor.",
        badged("P2").unwrap()
    );
    let Some(run) = run_case(&Case::new(
        "first-badge",
        vec![Thread::codex("T1", "src/tx.rs", Some(body))],
    )) else {
        return;
    };
    run.assert_auto_resolved(&["T1"]);
}

// AC4: an open P0 or P1 Codex thread fails the round whatever else holds.

#[test]
fn p0_fails() {
    let Some(run) = run_case(&Case::new(
        "p0",
        vec![Thread::codex("T1", "src/tx.rs", badged("P0"))],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
}

#[test]
fn p1_on_an_untouched_file_fails() {
    let Some(run) = run_case(&Case::new(
        "p1-untouched",
        vec![Thread::codex("T1", "src/rx.rs", badged("P1"))],
    )) else {
        return;
    };
    run.assert_blocked_naming(&["src/rx.rs"]);
}

#[test]
fn p1_with_a_maintainer_reply_fails() {
    let mut thread = Thread::codex("T1", "src/tx.rs", badged("P1"));
    thread.replies = vec![("maintainer", "2026-11-01T10:30:00Z")];
    let Some(run) = run_case(&Case::new("p1-reply", vec![thread])) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
}

#[test]
fn p1_beside_p2_names_only_the_p1_path() {
    let mut case = Case::new(
        "p1-and-p2",
        vec![
            Thread::codex("T1", "src/a.rs", badged("P1")),
            Thread::codex("T2", "src/b.rs", badged("P2")),
        ],
    );
    case.touched = vec!["src/a.rs", "src/b.rs"];
    let Some(run) = run_case(&case) else {
        return;
    };
    run.assert_blocked_naming(&["src/a.rs"]);
    assert!(
        run.lines_with("src/b.rs").is_empty(),
        "the P2 path was named\n{}",
        run.output
    );
}

/// A rerun prints the P0/P1 line, which names the file, rather than the
/// generic rerun line.
#[test]
fn p1_on_a_rerun_prints_the_severity_line() {
    let mut case = Case::new(
        "p1-rerun",
        vec![Thread::codex("T1", "src/tx.rs", badged("P1"))],
    );
    case.is_marked = false;
    let Some(run) = run_case(&case) else {
        return;
    };
    run.assert_blocked_naming(&["src/tx.rs"]);
    assert!(
        run.lines_with("This is a rerun with").is_empty(),
        "the rerun line was printed instead\n{}",
        run.output
    );
}

#[test]
fn p1_on_page_two_fails() {
    let mut threads: Vec<Thread> = (1..=100)
        .map(|i| Thread::codex(&format!("T{i}"), &format!("src/f{i}.rs"), badged("P2")).resolved())
        .collect();
    threads.push(Thread::codex("T101", "src/late.rs", badged("P1")));
    let Some(run) = run_case(&Case::new("p1-page-two", threads)) else {
        return;
    };
    run.assert_blocked_naming(&["src/late.rs"]);
    assert_eq!(
        run.pages,
        vec!["0", "100"],
        "the step did not read both thread pages"
    );
}

// AC5: a person unblocks on purpose by resolving the thread.

#[test]
fn p1_resolved_by_a_person_passes() {
    let Some(run) = run_case(&Case::new(
        "p1-resolved",
        vec![Thread::codex("T1", "src/tx.rs", badged("P1")).resolved()],
    )) else {
        return;
    };
    run.assert_clean_untouched();
}

#[test]
fn p1_resolved_by_a_person_passes_a_bare_rerequest() {
    let mut case = Case::new(
        "p1-resolved-rerun",
        vec![Thread::codex("T1", "src/tx.rs", badged("P1")).resolved()],
    );
    case.is_marked = false;
    let Some(run) = run_case(&case) else {
        return;
    };
    run.assert_clean_untouched();
}

#[test]
fn human_thread_without_badge_is_ignored() {
    let mut thread = Thread::codex(
        "T1",
        "src/tx.rs",
        Some("Could this be renamed?".to_string()),
    );
    thread.author = "maintainer";
    let Some(run) = run_case(&Case::new("human-thread", vec![thread])) else {
        return;
    };
    run.assert_clean_untouched();
}

// AC6: a P1 Codex raised this round keeps the new-concern line.

#[test]
fn p1_new_this_round_keeps_the_new_concern_line() {
    let mut case = Case::new(
        "p1-new",
        vec![Thread::codex("T1", "src/tx.rs", badged("P1"))],
    );
    case.new_ids = vec!["T1"];
    let Some(run) = run_case(&case) else {
        return;
    };
    run.assert_blocked();
    assert_eq!(
        run.lines_with("::error::Codex raised 1 new concern(s)")
            .len(),
        1,
        "the new-concern line is missing\n{}",
        run.output
    );
    assert!(
        run.lines_with(SEVERITY_LINE).is_empty(),
        "the new-concern branch no longer comes first\n{}",
        run.output
    );
}

// AC7: hostile or large input does not break the step.

/// A newline in a path must not start a second workflow-command line.
#[test]
fn newline_in_path_stays_on_one_error_line() {
    let Some(run) = run_case(&Case::new(
        "newline-path",
        vec![Thread::codex(
            "T1",
            "src/a\n::add-mask::secret.rs",
            badged("P1"),
        )],
    )) else {
        return;
    };
    run.assert_blocked();
    let commands: Vec<&str> = run.output.lines().filter(|l| l.starts_with("::")).collect();
    assert_eq!(
        commands.len(),
        1,
        "expected only the P0/P1 line to start with `::`\n{}",
        run.output
    );
    assert!(
        commands[0].starts_with(SEVERITY_LINE) && commands[0].contains("secret.rs (thread T1)"),
        "the one workflow command is not the P0/P1 line: {:?}",
        commands[0]
    );
}

/// The thread list reaches `jq` as one argument, which Linux caps at 128 KiB.
/// 200 threads with long first comments must still fit.
#[test]
fn two_hundred_long_threads_stay_under_the_argument_limit() {
    let threads: Vec<Thread> = (1..=200)
        .map(|i| {
            let mut body = badged("P2").unwrap();
            body.push_str(&"x".repeat(1100 - body.len()));
            Thread::codex(
                &format!("PRRT_kwDO{i:011}"),
                &format!("src/{}{i:04}.rs", "d".repeat(79)),
                Some(body),
            )
            .resolved()
        })
        .collect();
    assert_eq!(threads[0].id.len(), 20);
    assert_eq!(threads[0].path.len(), 90);
    assert_eq!(threads[0].body.as_ref().map(String::len), Some(1100));
    let Some(run) = run_case(&Case::new("two-hundred", threads)) else {
        return;
    };
    run.assert_clean_untouched();
}
