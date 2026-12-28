//! Executable contracts for semgrep.yml's push short-circuit (COP-311).
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const WORKFLOW: &str = include_str!("../.github/workflows/semgrep.yml");
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "cop311-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn executable(&self, name: &str, body: &str) {
        let p = self.0.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn shell(step: &str) -> String {
    let after = WORKFLOW.split(step).nth(1).expect("step missing");
    let body = after.split("        run: |\n").nth(1).expect("run missing");
    body.lines()
        .take_while(|l| l.is_empty() || l.starts_with("          "))
        .map(|l| l.strip_prefix("          ").unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}
/// A job's text from its `  <id>:` header line to the next job header (a line of exactly
/// two spaces, an identifier and a colon; job keys sit at four spaces, so only a job
/// header matches).
fn job_body<'a>(workflow: &'a str, job: &str) -> &'a str {
    let header = format!("\n  {job}:\n");
    let start = workflow
        .find(&header)
        .unwrap_or_else(|| panic!("job {job} missing"))
        + 1;
    let rest = &workflow[start..];
    let is_job_header = |line: &str| {
        let id = line
            .trim_end_matches(['\n', '\r'])
            .strip_prefix("  ")
            .unwrap_or("");
        !id.is_empty()
            && !id.starts_with(' ')
            && id.ends_with(':')
            && id[..id.len() - 1]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let mut consumed = 0;
    for (i, line) in rest.split_inclusive('\n').enumerate() {
        if i > 0 && is_job_header(line) {
            break;
        }
        consumed += line.len();
    }
    &rest[..consumed]
}
/// One fake check-run row with an explicit status, conclusion and details_url (the URL
/// the probe's self-exclusion filters on). A not-yet-completed row renders its JSON
/// `null` conclusion as the string "null", which the probe's select never matches.
fn proof_row(name: &str, app: &str, status: &str, conclusion: &str, details: &str) -> String {
    format!(
        r#"{{"name":"{name}","app":{{"slug":"{app}"}},"status":"{status}","conclusion":"{conclusion}","details_url":"{details}"}}"#
    )
}
/// One fake `gh api --paginate` response page wrapping the comma-joined rows.
fn page(rows: &str) -> String {
    format!(r#"{{"check_runs":[{rows}]}}"#)
}
/// Runs the probe-prior-semgrep step's real script against a fake `gh` that prints
/// `body` and exits `gh_exit`. Returns the step's process output and what it wrote to
/// `$GITHUB_OUTPUT`. RUN_ID is 7, so a check-run from run 7 is this run's own.
fn probe(body: &str, gh_exit: i32) -> (std::process::Output, String) {
    let script = shell("- name: Look up a prior successful semgrep/ci check-run on this SHA");
    let s = Scratch::new();
    fs::write(s.0.join("page"), body).unwrap();
    s.executable(
        "gh",
        &format!(
            r#"#!/usr/bin/env bash
cat "$MOCK_STATE/page"
exit {gh_exit}
"#
        ),
    );
    let out = Command::new("bash")
        .args(["-e", "-c", &script])
        .env(
            "PATH",
            format!("{}:{}", s.0.display(), std::env::var("PATH").unwrap()),
        )
        .env("MOCK_STATE", &s.0)
        .env("REPO", "test/repo")
        .env("HEAD_SHA", "d1ee7d15")
        .env("RUN_ID", "7")
        .env("GITHUB_OUTPUT", s.0.join("out"))
        .output()
        .unwrap();
    let github_output = fs::read_to_string(s.0.join("out")).unwrap_or_default();
    (out, github_output)
}
#[test]
fn probe_proves_a_sha_with_a_prior_successful_scan_from_another_run() {
    const PROOF: &str = "https://github.com/test/repo/actions/runs/42/job/1";
    let single = page(&proof_row(
        "semgrep/ci",
        "github-actions",
        "completed",
        "success",
        PROOF,
    ));
    let (out, output) = probe(&single, 0);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(output, format!("already_proven=true\nproof_url={PROOF}\n"));
    // Two pages, the way `gh api --paginate` concatenates them: page 1 is this run's own
    // semgrep/ci check-run (RUN_ID 7), page 2 the merge-queue run's proof.
    let two = format!(
        "{}{}",
        page(&proof_row(
            "semgrep/ci",
            "github-actions",
            "completed",
            "success",
            "https://github.com/test/repo/actions/runs/7/job/1"
        )),
        page(&proof_row(
            "semgrep/ci",
            "github-actions",
            "completed",
            "success",
            PROOF
        ))
    );
    let (out, output) = probe(&two, 0);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(output, format!("already_proven=true\nproof_url={PROOF}\n"));
}
#[test]
fn probe_fails_open_and_ignores_everything_else() {
    let details = |run: u32| format!("https://github.com/test/repo/actions/runs/{run}/job/1");
    let own = page(&proof_row(
        "semgrep/ci",
        "github-actions",
        "completed",
        "success",
        &details(7),
    ));
    let cases = vec![
        // A ci-full.yml "CI" success does not imply the scan ran; it must not prove it.
        page(&proof_row(
            "CI",
            "github-actions",
            "completed",
            "success",
            &details(42),
        )),
        // This run's own semgrep/ci check-run must not prove itself.
        own.clone(),
        // A check still running, a failed one, and one from another app.
        page(&proof_row(
            "semgrep/ci",
            "github-actions",
            "in_progress",
            "null",
            &details(42),
        )),
        page(&proof_row(
            "semgrep/ci",
            "github-actions",
            "completed",
            "failure",
            &details(42),
        )),
        page(&proof_row(
            "semgrep/ci",
            "some-other-app",
            "completed",
            "success",
            &details(42),
        )),
        // An empty page, and a body without check_runs.
        page(""),
        "{\"message\":\"Server Error\"}".to_owned(),
    ];
    for body in &cases {
        let (out, output) = probe(body, 0);
        assert!(
            out.status.success(),
            "{body}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(output, "already_proven=false\n", "{body}");
    }
    // gh failing outright also fails open, and the step still exits 0.
    let (out, output) = probe(&own, 1);
    assert!(out.status.success());
    assert_eq!(output, "already_proven=false\n");
}
#[test]
fn scan_job_skips_only_when_the_push_sha_is_already_proven() {
    let probe = job_body(WORKFLOW, "probe-prior-semgrep");
    assert!(probe.contains("if: github.event_name == 'push'"), "{probe}");
    assert!(probe.contains("checks: read"), "{probe}");
    assert!(probe.contains("timeout-minutes: 5"), "{probe}");
    let scan = job_body(WORKFLOW, "semgrep");
    assert!(scan.contains("needs: probe-prior-semgrep"), "{scan}");
    assert!(
        scan.contains(
            "if: ${{ !cancelled() && needs.probe-prior-semgrep.outputs.already_proven != 'true' }}"
        ),
        "{scan}"
    );
    // The scan job itself is unchanged: pinned container, fail-closed token gate, and
    // the surviving triggers.
    assert!(WORKFLOW.contains("image: semgrep/semgrep@sha256:"));
    assert!(WORKFLOW.contains("SEMGREP_APP_TOKEN: ${{ secrets.SEMGREP_APP_TOKEN }}"));
    assert!(WORKFLOW.contains("semgrep ci"));
    assert!(WORKFLOW.contains("workflow_dispatch: {}"));
    assert!(WORKFLOW.contains("push:\n    branches:\n      - main"));
    // The probe stays a plain runner job: the pinned container belongs to the scan only.
    assert!(!probe.contains("container:"), "{probe}");
}
