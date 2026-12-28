//! COP-170: audits the committed comparison data and page. The page must be
//! exactly what the committed CSV renders, every published row must be a
//! coppa row, and every trial must carry the seed the grid gives it.

use std::fs;
use std::path::{Path, PathBuf};

use coppa_bench::compare::grid::{cells, Channel, SEED_BASE, SIZES, SNRS_DB};
use coppa_bench::compare::link_stack::row_spec;
use coppa_bench::compare::render::{
    anchor, data_regions, first_difference, recorded_version, regions, render_page,
};
use coppa_bench::compare::trial::{read_csv, Outcome, HEADER};
use coppa_bench::compare::{default_out_dir, default_page, hardware, repo_root};

/// Reads a committed file as LF text. COP-261's `.gitattributes` pins LF for
/// the comparison page and `results/compare/`, but other files these tests
/// read (docs, workflows) still come out as CRLF on a `core.autocrlf=true`
/// checkout (COP-259), and the audits compare LF text.
/// `published_compare_files_use_lf` checks the pinned files' raw bytes.
fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn published_csv() -> PathBuf {
    default_out_dir().join("link-l2.csv")
}

fn expected_page() -> (String, String) {
    let page = read(&default_page());
    let trials = read_csv(&published_csv()).unwrap();
    let metadata = fs::read_to_string(default_out_dir().join("metadata.md")).ok();
    let version = recorded_version(metadata.as_deref());
    let rows = [row_spec("link-l2").unwrap()];
    let mut bodies = regions(&rows, &trials, &version);
    bodies.extend(data_regions(&default_out_dir()).unwrap());
    let expected = render_page(&page, &bodies).unwrap();
    (page, expected)
}

#[test]
fn published_page_matches_committed_trials() {
    let (page, expected) = expected_page();
    assert_eq!(
        first_difference(&page, &expected),
        None,
        "docs/benchmarks/comparison.md is stale; run cargo run --release -p coppa-bench -- compare"
    );
}

#[test]
fn rendering_the_committed_data_is_a_no_op() {
    let (page, expected) = expected_page();
    let trials = read_csv(&published_csv()).unwrap();
    let rows = [row_spec("link-l2").unwrap()];
    let metadata = fs::read_to_string(default_out_dir().join("metadata.md")).ok();
    let version = recorded_version(metadata.as_deref());
    let mut bodies = regions(&rows, &trials, &version);
    bodies.extend(data_regions(&default_out_dir()).unwrap());
    let again = render_page(&expected, &bodies).unwrap();
    assert_eq!(again, expected);
    assert_eq!(page, expected);
}

#[test]
fn published_trials_follow_the_grid() {
    let text = read(&published_csv());
    assert!(text.starts_with(&format!("{HEADER}\n")));
    let trials = read_csv(&published_csv()).unwrap();
    assert!(!trials.is_empty());
    let grid = cells(&Channel::ALL, &SNRS_DB, &SIZES);
    for t in &trials {
        let cell = grid
            .iter()
            .find(|c| {
                c.channel == t.channel && c.snr_db == t.snr_db && c.size_bytes == t.size_bytes
            })
            .unwrap_or_else(|| panic!("trial off the grid: {}", t.to_line()));
        assert_eq!(
            Some(t.seed),
            cell.seed(SEED_BASE, t.trial),
            "{}",
            t.to_line()
        );
        assert!(t.exact, "inexact delivery: {}", t.to_line());
        assert!(t.trial < 8, "{}", t.to_line());
    }
    // Every one of the 42 cells (3 channels x 7 SNRs x 2 sizes) holds exactly
    // trials 0-7 (COP-215 recorded the last 16 KB cells), so the bare
    // `compare` has no trial left to run.
    for cell in &grid {
        let mut idx: Vec<usize> = trials
            .iter()
            .filter(|t| {
                t.channel == cell.channel
                    && t.snr_db == cell.snr_db
                    && t.size_bytes == cell.size_bytes
            })
            .map(|t| t.trial)
            .collect();
        idx.sort_unstable();
        assert_eq!(idx, (0..8).collect::<Vec<_>>(), "{cell:?}");
    }
    assert_eq!(grid.len(), SNRS_DB.len() * Channel::ALL.len() * SIZES.len());
    assert_eq!(
        trials.len(),
        SNRS_DB.len() * Channel::ALL.len() * SIZES.len() * 8
    );
    // The file is sorted, so its bytes do not depend on --jobs.
    let mut sorted = trials.clone();
    coppa_bench::compare::runner::sort_rows(&mut sorted);
    assert_eq!(sorted, trials);
    assert!(trials.iter().any(|t| t.outcome == Outcome::Complete));
}

/// AC6: `compare --check` exits 0 on the committed tree. COP-215 AC3: it
/// renders all 336 trials of the 42-cell grid. COP-261 AC1: the bare command
/// checks the default page and data directory, which `.gitattributes` keeps
/// LF on a `core.autocrlf=true` checkout too.
#[test]
fn check_passes_on_the_committed_tree() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_coppa-bench"))
        .args(["compare", "--check"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "compare --check failed ({:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("matches"), "{stderr}");
    let all = SNRS_DB.len() * Channel::ALL.len() * SIZES.len() * 8;
    assert!(stderr.contains(&format!("({all} trials)")), "{stderr}");
}

/// The published comparison data files, by name under `results/compare/`.
const PUBLISHED_DATA: [&str; 4] = [
    "link-l2.csv",
    "blackbox-coppad.csv",
    "channel-check.csv",
    "metadata.md",
];

/// COP-261 AC2: `compare` restores a stale generated region and writes the
/// page with LF endings only. The page and the four data files are copied
/// byte for byte into a scratch dir, so the run records no new trial and
/// never writes the checkout's files.
#[test]
fn compare_rewrites_a_stale_page_with_lf_endings() {
    let dir = audit_dir("stale-page");
    let published = fs::read(default_page())
        .unwrap_or_else(|e| panic!("reading {}: {e}", default_page().display()));
    for name in PUBLISHED_DATA {
        let from = default_out_dir().join(name);
        fs::copy(&from, dir.0.join(name))
            .unwrap_or_else(|e| panic!("copying {}: {e}", from.display()));
    }
    let marker = b"<!-- compare:begin channel-check -->";
    let at = published
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("comparison.md has no channel-check begin marker")
        + marker.len();
    let mut stale = published[..at].to_vec();
    stale.extend_from_slice(b"COP-261 stale");
    stale.extend_from_slice(&published[at..]);
    let page = dir.0.join("comparison.md");
    fs::write(&page, &stale).unwrap();

    let bin = env!("CARGO_BIN_EXE_coppa-bench");
    let check = std::process::Command::new(bin)
        .args(["compare", "--check", "--out-dir"])
        .arg(&dir.0)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert_eq!(check.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("region \"channel-check\""), "{stderr}");
    // `--check` notes any trial the default plan has not recorded. Stop here
    // rather than let the bare `compare` run it in a debug build.
    assert!(!stderr.contains("compare: note:"), "{stderr}");

    let run = std::process::Command::new(bin)
        .args(["compare", "--out-dir"])
        .arg(&dir.0)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "compare failed ({:?}): {stderr}",
        run.status.code()
    );
    let rewritten = fs::read(&page).unwrap();
    assert!(
        !rewritten.contains(&b'\r'),
        "{} has a carriage return after compare",
        page.display()
    );
    assert!(
        rewritten == published,
        "compare did not restore the published page bytes: {stderr}"
    );
}

/// COP-261 AC3: the published page and data files are LF on disk, whatever
/// `core.autocrlf` says, because `.gitattributes` pins `eol=lf` for them.
/// The other audits read through [`read`], which hides CRLF, so this one
/// reads raw bytes.
#[test]
fn published_compare_files_use_lf() {
    let files = std::iter::once(default_page()).chain(
        PUBLISHED_DATA
            .iter()
            .map(|name| default_out_dir().join(name)),
    );
    for path in files {
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        assert!(bytes.contains(&b'\n'), "{} has no LF", path.display());
        assert!(
            !bytes.contains(&b'\r'),
            "{} has a carriage return. .gitattributes checks it out as LF, but a \
             checkout made before COP-261 keeps CRLF until Git rewrites it: run \
             {}. While Git reports staged or unstaged edits under those paths \
             it lists them and stops before changing anything, so commit or \
             stash them first. Git does not report an edit to a file marked \
             assume-unchanged or skip-worktree, and the checkout overwrites it. \
             If the last step fails, fix the cause, run {}, then run the \
             refresh again.",
            path.display(),
            lf_refresh_command(),
            lf_recovery_command()
        );
    }
}

/// The paths `.gitattributes` pins to LF, as Git pathspecs. Like the
/// `results/compare/**` pattern, `results/compare` covers subdirectories.
const LF_PATHS: [&str; 2] = ["docs/benchmarks/comparison.md", "results/compare"];

/// The CRLF files [`pre_cop261_repo`] commits under [`LF_PATHS`]. The nested
/// one checks that the `.gitattributes` pin covers subdirectories too.
const LF_FILES: [(&str, &str); 4] = [
    ("docs/benchmarks/comparison.md", "page\r\n"),
    ("results/compare/link-l2.csv", "a,b\r\n"),
    ("results/compare/metadata.md", "meta\r\n"),
    ("results/compare/sub/nested.csv", "x,y\r\n"),
];

/// The one-time LF refresh for a checkout made before COP-261: `git` runs
/// each argument list on [`LF_PATHS`], in order, until one fails, as `&&`
/// does. The two `diff --exit-code` steps list edited files and fail before
/// the paths are touched. `--exit-code` also keeps Git from starting a pager.
/// They miss an edit to a file marked assume-unchanged or skip-worktree,
/// because `git diff` does not report one.
const LF_REFRESH: [&[&str]; 4] = [
    &["diff", "--name-status", "--exit-code", "HEAD", "--"],
    &["diff", "--name-status", "--exit-code", "--cached", "--"],
    &["rm", "-q", "--cached", "-r", "--"],
    &["checkout", "HEAD", "--"],
];

/// [`LF_REFRESH`] as one shell command.
fn lf_refresh_command() -> String {
    LF_REFRESH
        .iter()
        .map(|args| git_command(args))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// `git args` on [`LF_PATHS`], as a shell command.
fn git_command(args: &[&str]) -> String {
    format!("git {} {}", args.join(" "), LF_PATHS.join(" "))
}

/// The recovery for a refresh whose last step failed: the step itself. Once
/// `rm --cached` has run, it restores the index entries, and any file the
/// failed checkout removed, as LF. Then the refresh can run again.
fn lf_recovery_command() -> String {
    git_command(LF_REFRESH[LF_REFRESH.len() - 1])
}

/// Runs `git -C repo args` with no hooks: `core.hooksPath` names a dir that
/// does not exist, so a global hook never runs in the scratch repo. A Git
/// hook that runs the tests exports these variables for the outer
/// repository, and they would win over `-C`.
fn git_in(repo: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = std::process::Command::new("git");
    let no_hooks = repo.join(".git").join("coppa-no-hooks");
    cmd.arg("-c")
        .arg(format!("core.hooksPath={}", no_hooks.display()));
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(var);
    }
    cmd.arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("running git {args:?}: {e}"))
}

/// Runs `git -C repo args` and panics unless it succeeds.
fn git_ok(repo: &Path, args: &[&str]) -> Vec<u8> {
    let out = git_in(repo, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// The failing step's output, or None if [`LF_REFRESH`] finished.
fn run_lf_refresh(repo: &Path) -> Option<std::process::Output> {
    LF_REFRESH.iter().find_map(|args| {
        let mut full = args.to_vec();
        full.extend(LF_PATHS);
        let out = git_in(repo, &full);
        (!out.status.success()).then_some(out)
    })
}

/// Whether `tool --version` runs. If not, this panics when `ci` is set, so
/// CI cannot pass by skipping, and otherwise prints a skip note.
fn tool_available(tool: &str, ci: bool) -> bool {
    if std::process::Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return true;
    }
    assert!(
        !ci,
        "{tool} is not runnable, and CI is set: install it rather than skip this test"
    );
    eprintln!("skipping: {tool} is not runnable; install it to run this test");
    false
}

/// Whether the git tests can run; GitHub Actions sets `CI`.
fn git_available() -> bool {
    tool_available("git", std::env::var_os("CI").is_some())
}

/// A scratch `core.autocrlf=true` repo made before COP-261: [`LF_FILES`]
/// committed as CRLF, then the real `.gitattributes` committed on top.
fn pre_cop261_repo(tag: &str) -> AuditDir {
    let dir = audit_dir(tag);
    let repo = dir.0.as_path();
    git_ok(repo, &["init", "-q"]);
    for (key, value) in [
        ("core.autocrlf", "true"),
        ("core.safecrlf", "false"),
        ("user.name", "coppa"),
        ("user.email", "coppa@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        git_ok(repo, &["config", key, value]);
    }
    for (name, contents) in LF_FILES {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
    }
    git_ok(repo, &["add", "-A"]);
    git_ok(repo, &["commit", "-q", "-m", "before COP-261"]);
    let attributes = repo_root().join(".gitattributes");
    fs::copy(&attributes, repo.join(".gitattributes"))
        .unwrap_or_else(|e| panic!("copying {}: {e}", attributes.display()));
    git_ok(repo, &["add", ".gitattributes"]);
    git_ok(repo, &["commit", "-q", "-m", "COP-261"]);
    dir
}

/// Asserts every [`LF_FILES`] path is LF on disk and the tree is clean.
fn assert_refreshed(repo: &Path) {
    for (name, _) in LF_FILES {
        let bytes = fs::read(repo.join(name)).unwrap();
        assert!(!bytes.contains(&b'\r'), "{name} still has CRLF");
    }
    let status = git_ok(repo, &["status", "--porcelain"]);
    assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));
}

/// COP-261: the refresh `published_compare_files_use_lf` prints keeps a
/// staged or unstaged edit under the pinned paths, and rewrites a clean
/// checkout made before COP-261 as LF. The scratch repo copies the real
/// `.gitattributes` onto CRLF copies of the pinned files.
#[test]
fn lf_refresh_keeps_local_edits() {
    if !git_available() {
        return;
    }
    let dir = pre_cop261_repo("lf-refresh");
    let repo = dir.0.as_path();
    let refused = |what: &str| {
        let out = run_lf_refresh(repo).unwrap_or_else(|| panic!("the refresh ran over {what}"));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("results/compare/metadata.md"),
            "{what}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    };

    let meta = repo.join("results/compare/metadata.md");
    let edited = b"meta\r\nedit\r\n";
    let staged_differs = || {
        !git_in(repo, &["diff", "--quiet", "--cached", "--"])
            .status
            .success()
    };

    fs::write(&meta, edited).unwrap();
    refused("an unstaged edit");
    assert_eq!(fs::read(&meta).unwrap(), edited, "unstaged edit lost");

    git_ok(repo, &["add", "results/compare/metadata.md"]);
    refused("a staged edit");
    assert_eq!(fs::read(&meta).unwrap(), edited, "staged edit lost");
    assert!(staged_differs(), "staged edit lost from the index");

    // Staged, then edited back to HEAD in the worktree only.
    fs::write(&meta, "meta\r\n").unwrap();
    refused("a staged edit");
    assert!(staged_differs(), "staged edit lost from the index");

    git_ok(repo, &["reset", "-q", "--", "results/compare/metadata.md"]);
    assert!(
        run_lf_refresh(repo).is_none(),
        "the refresh failed on a clean checkout"
    );
    assert_refreshed(repo);
}

/// COP-264: when the refresh's checkout step fails after `rm --cached`, a
/// rerun names every pinned path and stops, and [`lf_recovery_command`]
/// restores the index so the refresh then runs to the end. A required smudge
/// filter that exits 1 on `metadata.md` makes the checkout fail.
#[test]
fn lf_refresh_recovers_from_a_failed_checkout() {
    if !git_available() {
        return;
    }
    let dir = pre_cop261_repo("lf-recover");
    let repo = dir.0.as_path();
    for (key, value) in [
        // Without a clean command the first guard fails instead.
        ("filter.coppa-fail.clean", "cat"),
        ("filter.coppa-fail.smudge", "false"),
        ("filter.coppa-fail.required", "true"),
    ] {
        git_ok(repo, &["config", key, value]);
    }
    let info_attributes = repo.join(".git/info/attributes");
    fs::create_dir_all(info_attributes.parent().unwrap()).unwrap();
    fs::write(
        &info_attributes,
        "results/compare/metadata.md filter=coppa-fail\n",
    )
    .unwrap();

    assert!(run_lf_refresh(repo).is_some(), "checkout should fail");
    let deleted = git_ok(repo, &["diff", "--cached", "--name-status", "HEAD", "--"]);
    for (name, _) in LF_FILES {
        assert!(
            String::from_utf8_lossy(&deleted).contains(&format!("D\t{name}")),
            "{name} was not removed from index"
        );
    }
    let rerun = run_lf_refresh(repo).expect("half-run refresh should refuse");
    for (name, _) in LF_FILES {
        assert!(
            String::from_utf8_lossy(&rerun.stdout).contains(name),
            "rerun did not name {name}"
        );
    }
    fs::remove_file(info_attributes).unwrap();
    let mut recovery = LF_REFRESH[LF_REFRESH.len() - 1].to_vec();
    recovery.extend(LF_PATHS);
    git_ok(repo, &recovery);
    assert!(
        git_in(repo, &["diff", "--cached", "--quiet", "HEAD", "--"])
            .status
            .success(),
        "the recovery left the index unlike HEAD"
    );
    assert!(
        run_lf_refresh(repo).is_none(),
        "refresh should rerun after recovery"
    );
    assert_refreshed(repo);
}

/// COP-264: `docs/LIMITATIONS.md` quotes the refresh and the recovery the
/// tests run. The backticks matter: the recovery is a substring of the
/// refresh.
#[test]
fn limitations_documents_the_lf_refresh() {
    let limitations = read(&repo_root().join("docs/LIMITATIONS.md"));
    let comparison = section(&limitations, "## COP-170 same-simulator comparison")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for command in [lf_refresh_command(), lf_recovery_command()] {
        assert!(
            comparison.contains(&format!("`{command}`")),
            "LIMITATIONS lacks `{command}`"
        );
    }
}

/// COP-264: without git the git tests skip locally and fail under CI.
#[test]
fn a_missing_tool_skips_locally_and_fails_in_ci() {
    assert!(!tool_available("coppa-no-such-tool", false));
    assert!(std::panic::catch_unwind(|| tool_available("coppa-no-such-tool", true)).is_err());
}

/// The body of the page's generated region `name`.
fn region<'a>(page: &'a str, name: &str) -> &'a str {
    let begin = format!("<!-- compare:begin {name} -->");
    let end = format!("<!-- compare:end {name} -->");
    let start = page
        .find(&begin)
        .unwrap_or_else(|| panic!("comparison.md has no {begin}"))
        + begin.len();
    let stop = page[start..]
        .find(&end)
        .unwrap_or_else(|| panic!("comparison.md has no {end}"))
        + start;
    &page[start..stop]
}

/// COP-215 AC3: the published page has a value in all 42 cells. No table
/// cell is the dash an unrecorded cell renders as, every cell's value ends
/// in `k/8` and links to its cell anchor, and the replay region holds that
/// anchor.
#[test]
fn published_page_has_a_value_in_every_cell() {
    let page = read(&default_page());
    let tables = region(&page, "tables");
    let replay = region(&page, "replay");
    let dashed: Vec<_> = tables.lines().filter(|l| l.contains("| - ")).collect();
    assert!(
        dashed.is_empty(),
        "{} table rows show an unrecorded cell: {dashed:?}",
        dashed.len()
    );
    for cell in cells(&Channel::ALL, &SNRS_DB, &SIZES) {
        let id = anchor("link-l2", cell.channel, cell.snr_db, cell.size_bytes);
        assert!(
            tables.contains(&format!("/8](#{id})")),
            "no 8-trial value links to #{id}"
        );
        assert!(
            replay.contains(&format!("<a id=\"{id}\"></a>")),
            "no replay row for #{id}"
        );
    }
}

/// Decision 10: every CSV in `dir` is a coppa CSV. `channel-check.csv` and
/// `blackbox-coppad.csv` keep their own checks; any other CSV must be a
/// `link-*.csv` whose every row the link reader reads as a coppa row.
fn audit_published_csvs(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "csv") {
            if path
                .file_name()
                .is_some_and(|name| name == "channel-check.csv")
            {
                assert!(read(&path).starts_with("preset,sample_rate,seed,"));
                continue;
            }
            if path
                .file_name()
                .is_some_and(|name| name == "blackbox-coppad.csv")
            {
                let text = read(&path);
                assert!(text.starts_with("modem,adapter,version_reply,"));
                // Decision 10: the modem column is coppad and the version
                // reply column itself starts with "VERSION Coppa".
                for row in text.lines().skip(1) {
                    let fields: Vec<_> = row.split(',').collect();
                    assert_eq!(
                        fields.len(),
                        coppa_bench::compare::blackbox::CSV_COLUMNS,
                        "{}: malformed row {row}",
                        path.display()
                    );
                    assert_eq!(fields[0], "coppad", "{}: foreign row {row}", path.display());
                    assert!(
                        fields
                            .get(2)
                            .is_some_and(|v| v.starts_with("VERSION Coppa")),
                        "{}: foreign version reply in {row}",
                        path.display()
                    );
                }
                continue;
            }
            // COP-136: hardware-simulator rows. The setup column names the
            // bench; the version reply column must be coppad's.
            if path.file_name().is_some_and(|name| name == "hardware.csv") {
                let text = read(&path);
                let mut lines = text.lines();
                assert_eq!(
                    lines.next(),
                    Some(hardware::CSV_HEADER),
                    "{}: not a hardware CSV header",
                    path.display()
                );
                for row in lines {
                    let fields: Vec<_> = row.split(',').collect();
                    assert_eq!(
                        fields.len(),
                        hardware::CSV_COLUMNS,
                        "{}: malformed row {row}",
                        path.display()
                    );
                    assert!(
                        fields[4].starts_with("VERSION Coppa"),
                        "{}: foreign version reply in {row}",
                        path.display()
                    );
                }
                continue;
            }
            assert!(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("link-")),
                "unknown published CSV {}",
                path.display()
            );
            for t in read_csv(&path).unwrap() {
                assert!(
                    t.row.starts_with("link-") && row_spec(&t.row).is_some(),
                    "{}: non-coppa row {}",
                    path.display(),
                    t.row
                );
            }
        }
    }
}

#[test]
fn published_data_is_coppa_only() {
    audit_published_csvs(&default_out_dir());
    let page = read(&default_page());
    for line in page
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Row"))
    {
        let first = line.split('|').nth(1).unwrap_or_default().trim();
        assert!(
            first.starts_with("coppa ")
                || first.starts_with("<a id=\"cell-link-")
                || first.starts_with("Good (")
                || first == "Moderate"
                || first.starts_with("Poor (")
                || first == "Preset"
                || first.starts_with("coppad ")
                || first == "Modem"
                || first == "Cell",
            "non-coppa table row: {line}"
        );
    }
}

/// A real `link-l4` row, written by `coppa-bench compare --rows link-l4
/// --channel wgn --snr 30 --size 2048 --trials 1 --jobs 1` at `d2bcc0a`.
const LINK_L4_ROW: &str = "link-l4,link,4,false,wgn,30,2048,0,0x17000000,0.015971,600,complete,2.10,2048,true,35.90,3422.8,0,38.00";

/// A temp dir removed on drop, so a test that panics on purpose leaves none.
struct AuditDir(PathBuf);

impl Drop for AuditDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fresh, empty pid-named temp dir. Each test passes its own `tag`, so
/// tests running in parallel never share a dir.
fn audit_dir(tag: &str) -> AuditDir {
    let dir =
        std::env::temp_dir().join(format!("coppa-compare-audit-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    AuditDir(dir)
}

/// Writes `{HEADER}\n{row}\n` as `name` in a fresh [`audit_dir`] and returns
/// the dir.
fn published_dir_with(tag: &str, name: &str, row: &str) -> AuditDir {
    let dir = audit_dir(tag);
    fs::write(dir.0.join(name), format!("{HEADER}\n{row}\n")).unwrap();
    dir
}

/// COP-224 AC3: a `link-l4.csv` written by `compare --rows link-l4` passes the
/// coppa-only audit, as the link-l2 CSV does.
#[test]
fn a_link_l4_csv_passes_the_coppa_only_audit() {
    let dir = published_dir_with("l4", "link-l4.csv", LINK_L4_ROW);
    assert_eq!(read_csv(&dir.0.join("link-l4.csv")).unwrap().len(), 1);
    audit_published_csvs(&dir.0);
}

/// COP-224 AC3: a `link-*.csv` holding a row that is not a coppa link row
/// still fails the audit.
#[test]
#[should_panic(expected = "non-coppa row vara-x")]
fn a_link_csv_with_a_foreign_row_fails_the_audit() {
    let row = LINK_L4_ROW.replacen("link-l4,", "vara-x,", 1);
    let dir = published_dir_with("foreign", "link-x.csv", &row);
    audit_published_csvs(&dir.0);
}

/// COP-224 AC3: a CSV whose name is outside `link-*.csv` still fails the
/// audit, even when its rows are coppa rows.
#[test]
#[should_panic(expected = "unknown published CSV")]
fn a_csv_outside_link_star_fails_the_audit() {
    let dir = published_dir_with("other", "results.csv", LINK_L4_ROW);
    audit_published_csvs(&dir.0);
}

#[test]
fn page_states_documented_offsets() {
    let page = read(&default_page());
    for expected in [
        "IONOS",
        "README_ofdm.md",
        "PathSim",
        "1 ms",
        "2 ms",
        "not measured",
    ] {
        assert!(page.contains(expected), "missing {expected}");
    }
}

#[test]
fn ci_full_lints_the_blackbox_feature() {
    let workflow = read(&repo_root().join(".github/workflows/ci-full.yml"));
    assert!(workflow.contains(
        "cargo clippy -p coppa-bench --features cpal-backend --all-targets -- -D warnings"
    ));
}

#[test]
fn channel_cross_check_records_three_passing_presets() {
    let rows =
        coppa_bench::compare::channel_check::read_csv(&default_out_dir().join("channel-check.csv"))
            .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter().map(|r| r.preset).collect::<Vec<_>>(),
        ["good", "moderate", "poor"]
    );
    assert!(rows
        .iter()
        .all(|r| r.sample_rate == 48_000 && r.within_tolerance));
}

#[test]
fn blackbox_selftest_records_every_field() {
    let path = default_out_dir().join("blackbox-coppad.csv");
    let text = read(&path);
    let mut rows = text.lines();
    assert_eq!(rows.next(), Some("modem,adapter,version_reply,binary_sha256,mode,channel,snr_db,size_bytes,trial,seed,ref_power_a,ref_power_b,cap_s,outcome,connect_s,delivered_bytes,exact,transfer_s,net_bytes_per_min,drops,wall_s,cable_latency_ms,starved_ticks,overflow_ticks,payload_crc32,capture_gain_db"));
    let lines: Vec<_> = rows.collect();
    assert_eq!(lines.len(), 6);
    for (channel, snr) in [(Channel::Wgn, 30), (Channel::Mpg, 20)] {
        let cell = coppa_bench::compare::grid::Cell {
            channel,
            snr_db: snr,
            size_bytes: 2048,
        };
        for trial in 0..3 {
            let fields: Vec<_> = lines
                .iter()
                .map(|l| l.split(',').collect::<Vec<_>>())
                .find(|f| {
                    f[5] == channel.name() && f[6] == snr.to_string() && f[8] == trial.to_string()
                })
                .unwrap();
            assert_eq!(fields.len(), 26);
            assert_eq!(fields[0], "coppad");
            assert!(fields[2].starts_with("VERSION Coppa"));
            assert_eq!(
                fields[9],
                format!("0x{:x}", cell.seed(SEED_BASE, trial).unwrap())
            );
            // COP-256: the published f32le rows carry a 0 dB capture gain.
            assert_eq!(fields[25], "0");
            assert!(fields
                .iter()
                .enumerate()
                .all(|(i, value)| !value.is_empty() || i == 14 && fields[13] == "no_connect"));
            // COP-227 (AC9): the published row follows the delivered_bytes rule.
            let size: usize = fields[7].parse().unwrap();
            let delivered: usize = fields[15].parse().unwrap();
            let exact: bool = fields[16].parse().unwrap();
            let transfer_s: f64 = fields[17].parse().unwrap();
            let rate: f64 = fields[18].parse().unwrap();
            assert!(
                delivered <= size,
                "delivered_bytes above size_bytes: {fields:?}"
            );
            assert_eq!(
                fields[13] == "complete",
                exact,
                "complete must mean exact: {fields:?}"
            );
            assert!(
                !exact || delivered == size,
                "an exact row delivered less than its payload: {fields:?}"
            );
            let expected = if transfer_s > 0.0 {
                delivered as f64 * 60.0 / transfer_s
            } else {
                0.0
            };
            assert!(
                (rate - expected).abs() <= 0.01 + 1e-4 * expected,
                "net_bytes_per_min {rate} is not delivered_bytes per minute {expected}: {fields:?}"
            );
        }
    }
}

/// COP-227 (AC1): every published row carries the seeded payload for its own
/// seed, recorded by one coppad binary that is not the ramp-era one. The CRC
/// is computed here with the `crc` crate, not through the harness.
#[test]
fn blackbox_selftest_rows_carry_the_seeded_payload() {
    use crc::{Crc, CRC_32_ISO_HDLC};
    let text = read(&default_out_dir().join("blackbox-coppad.csv"));
    let mut lines = text.lines();
    let header: Vec<_> = lines.next().unwrap().split(',').collect();
    assert_eq!(header.last(), Some(&"capture_gain_db"));
    let column = |name: &str| {
        header
            .iter()
            .position(|h| *h == name)
            .unwrap_or_else(|| panic!("no {name} column"))
    };
    let (sha, seed, size, crc, gain) = (
        column("binary_sha256"),
        column("seed"),
        column("size_bytes"),
        column("payload_crc32"),
        column("capture_gain_db"),
    );
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    assert_eq!(rows.len(), 6);
    let first_sha = rows[0][sha];
    assert_ne!(
        first_sha, "9b8b4957d0c18b1df65c23d26a97b2a855101fff94fb6902757ff0c1d6d1327e",
        "a ramp-era row is still published"
    );
    for row in &rows {
        assert_eq!(row.len(), header.len(), "{row:?}");
        assert_eq!(row[sha], first_sha, "rows from two binaries: {row:?}");
        // COP-256: f32le rows never pass a gain stage, so the appended
        // column is a schema migration, not a re-record.
        assert_eq!(row[gain], "0", "a gained f32le row: {row:?}");
        let seed = u64::from_str_radix(row[seed].strip_prefix("0x").unwrap(), 16).unwrap();
        let size: usize = row[size].parse().unwrap();
        let payload = coppa_bench::compare::link_stack::payload(seed, size);
        let expected = format!(
            "0x{:08x}",
            Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&payload)
        );
        assert_eq!(row[crc], expected, "seed 0x{seed:x}: {row:?}");
    }
}

/// COP-227 (AC10): the page states what a trial writes and how
/// `delivered_bytes` is scored.
#[test]
fn blackbox_section_states_the_scoring_rule() {
    let page = read(&default_page());
    let text = section(&page, "## Black-box self-test")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for needle in [
        "same seeded bytes",
        "`payload_crc32`",
        "before the first byte that differs from the payload",
        "do not count",
        "equal the payload exactly",
        "counts once",
    ] {
        assert!(
            text.contains(needle),
            "Black-box self-test lacks {needle:?}"
        );
    }
}

/// COP-227 (AC2): `metadata.md` records the re-recorded rows as the CSV has
/// them, and an incomplete re-record is stated in LIMITATIONS.md.
#[test]
fn metadata_matches_the_blackbox_rows() {
    let metadata = read(&default_out_dir().join("metadata.md"));
    let value = |key: &str| -> String {
        let prefix = format!("{key}=");
        metadata
            .lines()
            .find_map(|line| line.trim().strip_prefix(&prefix).map(str::to_string))
            .unwrap_or_else(|| panic!("metadata.md lacks {prefix}"))
    };
    let text = read(&default_out_dir().join("blackbox-coppad.csv"));
    let rows: Vec<Vec<&str>> = text
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect())
        .collect();
    let version = value("blackbox_version_reply");
    let sha = value("blackbox_binary_sha256");
    for row in &rows {
        assert_eq!(row[2], version, "{row:?}");
        assert_eq!(row[3], sha, "{row:?}");
    }
    assert_eq!(value("blackbox_payload"), "seeded");
    let count = rows.len();
    let completed = rows.iter().filter(|r| r[13] == "complete").count();
    assert_eq!(value("blackbox_rows"), count.to_string());
    assert_eq!(value("blackbox_completed"), completed.to_string());
    let joined = metadata.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !joined.contains("predate the payload fix"),
        "metadata.md still describes the ramp-era rows as published"
    );
    if completed < count {
        assert!(
            !joined.contains("All six trial rows completed exactly"),
            "metadata.md says every row completed"
        );
        let limitations = read(&repo_root().join("docs/LIMITATIONS.md"));
        let comparison = section(&limitations, "## COP-170 same-simulator comparison")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for needle in [
            "COP-227".to_string(),
            "COP-237".to_string(),
            format!("{completed}/{count} completed"),
        ] {
            assert!(
                comparison.contains(&needle),
                "LIMITATIONS.md lacks {needle}"
            );
        }
    }
}

#[test]
fn metadata_names_version_commands_and_sources() {
    let m = read(&default_out_dir().join("metadata.md"));
    for needle in [
        "coppa_version=",
        "seed_base=0x17000000",
        "trials_per_cell=8",
        "platform=linux-x86_64",
        "rustc=",
        "coppa-bench compare --channel wgn --size 2048",
        "coppa-bench compare channel-check",
        "coppa-bench compare blackbox --modem tools/compare/coppad.toml",
        "2020 Winlink",
    ] {
        assert!(m.contains(needle), "metadata.md lacks {needle:?}");
    }
}

/// COP-226: the payload-fix note reports the measured frame outcome.
#[test]
fn ramp_note_states_the_measured_frame_outcome() {
    let m = read(&default_out_dir().join("metadata.md"));
    // Join wrapped lines so a phrase split across a line break still counts.
    let m = m.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(!m.contains("would have overstated"));
    for needle in [
        "no frame holds more than 1424",
        "matched in every case",
        "re-record all six",
    ] {
        assert!(m.contains(needle), "metadata.md lacks {needle:?}");
    }
}

/// COP-226: no coppad frame holds enough raw ramp bytes to compress better
/// than seeded bytes.
#[test]
fn no_coppad_frame_holds_enough_ramp_to_compress() {
    use coppa_engine::{profiles::HF_STANDARD, CoppaCore, EngineConfig, HF_MAX_SPEED_LEVEL};
    use coppa_protocol::modem::{
        speed_levels::max_multi_payload_for_level, transceiver::MAX_CODEWORDS,
    };
    let largest = (1..=HF_MAX_SPEED_LEVEL)
        .filter_map(|l| max_multi_payload_for_level(l, MAX_CODEWORDS))
        .max()
        .unwrap();
    assert_eq!(
        largest, 1424,
        "update results/compare/metadata.md if this changes"
    );
    let core = CoppaCore::with_config(EngineConfig::from_profile(&HF_STANDARD));
    // The six recorded trials' seeds. Before PR #281's payload fix, the
    // harness wrote `(seed + i) & 0xff` for each.
    let csv = read(&default_out_dir().join("blackbox-coppad.csv"));
    let mut rows = csv.lines();
    let column = rows
        .next()
        .and_then(|h| h.split(',').position(|name| name == "seed"))
        .unwrap();
    let seeds: Vec<u64> = rows
        .map(|row| {
            let hex = row.split(',').nth(column).unwrap();
            u64::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap()
        })
        .collect();
    assert_eq!(seeds.len(), 6);
    for seed in seeds {
        let ramp: Vec<u8> = (0..2048u64)
            .map(|i| (seed.wrapping_add(i) & 0xff) as u8)
            .collect();
        let seeded = coppa_bench::compare::link_stack::payload(seed, 2048);
        assert!(core.encoded_payload_len(&ramp) > largest);
        for n in [512, 1024, 2048] {
            let (r, s) = (
                core.encoded_payload_len(&ramp[..n]),
                core.encoded_payload_len(&seeded[..n]),
            );
            assert!(
                r * 100 >= s * 98,
                "seed {seed:#x}, {n} B: ramp {r}, seeded {s}"
            );
        }
    }
}

/// COP-226: the black-box section names its payload and the stack differences.
#[test]
fn blackbox_section_states_payload_and_compression() {
    let page = read(&default_page());
    let blackbox = section(&page, "## Black-box self-test");
    // Join wrapped lines so a phrase split across a line break still counts.
    let blackbox = blackbox.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "same seeded bytes",
        "256-byte repeating ramp",
        "do not compress",
    ] {
        assert!(
            blackbox.contains(needle),
            "black-box section lacks {needle:?}"
        );
    }
}

#[test]
fn page_records_clean_room_provenance() {
    let page = read(&default_page());
    assert!(page.contains("## Provenance and clean-room statement"));
    assert!(page.contains("No other modem's source was read"));
    assert!(page.contains("no other modem was run for any number on this page"));
    assert!(page.contains("This page publishes coppa rows only"));
    // COP-214 (AC11): the provenance section names the public source of each
    // host dialect and channel model.
    let provenance = section(&page, "## Provenance and clean-room statement");
    for source in [
        "docs/HOST-API.md",
        "docs/ARDOP.md",
        "KISS TNC paper",
        "IONOS manual",
        "README_ofdm.md",
        "PathSim's page",
    ] {
        assert!(provenance.contains(source), "provenance lacks {source}");
    }
}

/// A hardware row as `compare hardware` writes it (COP-136 Design section 3).
const HARDWARE_ROW: &str = "ionos-1,Teensy IONOS HF rev 2.03,3000,HF_STANDARD,VERSION Coppa 0.20.0,mpg,20,2048,0,0x17120000,600,complete,7.100,2048,true,91.300,1345.892,0,98.400,0xb3f15e0c,1798380000";

/// COP-136 AC8: a `hardware.csv` whose rows are coppad rows passes the audit.
#[test]
fn audit_accepts_coppa_hardware_rows() {
    let dir = audit_dir("hardware-coppa");
    let second = HARDWARE_ROW.replacen(",0,0x17120000,", ",1,0x17120001,", 1);
    fs::write(
        dir.0.join("hardware.csv"),
        format!("{}\n{HARDWARE_ROW}\n{second}\n", hardware::CSV_HEADER),
    )
    .unwrap();
    assert_eq!(HARDWARE_ROW.split(',').count(), hardware::CSV_COLUMNS);
    audit_published_csvs(&dir.0);
}

/// COP-136 AC8: a hardware row another modem answered fails the audit.
#[test]
#[should_panic(expected = "foreign version reply")]
fn audit_rejects_a_foreign_hardware_row() {
    let dir = audit_dir("hardware-foreign");
    let foreign = HARDWARE_ROW.replacen("VERSION Coppa 0.20.0", "VERSION FooModem 2.1", 1);
    fs::write(
        dir.0.join("hardware.csv"),
        format!("{}\n{HARDWARE_ROW}\n{foreign}\n", hardware::CSV_HEADER),
    )
    .unwrap();
    audit_published_csvs(&dir.0);
}

/// COP-136 AC9: the run book names the exact matrix the code runs.
#[test]
fn hardware_runbook_names_the_grid() {
    let runbook = read(&repo_root().join("docs/testing/hardware-matrix.md"));
    let words = runbook.split_whitespace().collect::<Vec<_>>().join(" ");
    let snrs: Vec<String> = SNRS_DB.iter().map(ToString::to_string).collect();
    let (last, rest) = snrs.split_last().unwrap();
    let snr_list = format!("{} and {last} dB", rest.join(", "));
    assert_eq!(snr_list, "30, 25, 20, 15, 10, 5 and 0 dB");
    let sizes: Vec<String> = SIZES.iter().map(ToString::to_string).collect();
    let mut expected: Vec<&str> = vec![
        "WGN",
        "MPG",
        "MPP",
        "0.5 ms",
        "0.1 Hz",
        "2 ms",
        "1 Hz",
        &snr_list,
        "600 s",
        "1800 s",
        "coppa-bench compare hardware",
        "tools/compare/hardware-setup.example.toml",
        "VHF_FAST",
        "band = \"2m\"",
        "Pat",
        "results/ota/",
        "No stage has run yet.",
    ];
    expected.extend(sizes.iter().map(String::as_str));
    for text in expected {
        assert!(
            words.contains(text),
            "docs/testing/hardware-matrix.md lacks {text:?}"
        );
    }
}

/// The text of one `## ` section of a Markdown page, heading included. The
/// heading must start a line, so `### Status` or prose quoting a heading
/// cannot stand in for it.
fn section<'a>(page: &'a str, heading: &str) -> &'a str {
    let start = if page.starts_with(heading) {
        0
    } else {
        page.find(&format!("\n{heading}"))
            .unwrap_or_else(|| panic!("page lacks {heading}"))
            + 1
    };
    let rest = &page[start..];
    let end = rest[heading.len()..]
        .find("\n## ")
        .map_or(rest.len(), |i| heading.len() + i);
    &rest[..end]
}

#[test]
fn docs_point_at_the_comparison_page() {
    let root = repo_root();
    let benchmarks = read(&root.join("BENCHMARKS.md"));
    assert!(benchmarks.contains("## COP-170 same-simulator comparison"));
    assert!(benchmarks.contains("(docs/benchmarks/comparison.md)"));
    let readme = read(&root.join("crates/coppa-bench/README.md"));
    assert!(readme.contains("-- compare"));
    let limitations = read(&root.join("docs/LIMITATIONS.md"));
    assert!(limitations.contains("## COP-170 same-simulator comparison"));
    let changelog = read(&root.join("CHANGELOG.md"));
    assert!(changelog.contains("coppa-bench compare"));
    // COP-227 (AC12): the payload column is documented where the harness is.
    let readme_words = readme.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(readme_words.contains("CRC-32 of the generated trial payload as `payload_crc32`"));
    assert!(changelog.contains("payload_crc32"));

    // COP-214 (AC10): every document says what shipped.
    for (name, text) in [
        ("BENCHMARKS.md", &benchmarks),
        ("crates/coppa-bench/README.md", &readme),
        ("CHANGELOG.md", &changelog),
    ] {
        for command in ["compare blackbox", "compare channel-check"] {
            assert!(text.contains(command), "{name} lacks {command}");
        }
    }
    for expected in ["--features cpal-backend", "f32le", "release `coppad`"] {
        assert!(
            readme.contains(expected),
            "crates/coppa-bench/README.md lacks {expected}"
        );
    }
    let comparison = section(&limitations, "## COP-170 same-simulator comparison");
    assert!(
        !comparison.contains("Still open from the COP-170 plan"),
        "LIMITATIONS.md still lists the harness and cross-check as open"
    );
    // The f32-only cable and the planning probe's numbers.
    for expected in [
        "f32le",
        "48 kHz, mono",
        "0.772",
        "correlation 1.000000",
        "PathSim's delay offset is not measured",
    ] {
        assert!(
            comparison.contains(expected),
            "LIMITATIONS.md lacks {expected}"
        );
    }
    // COP-136 (AC10): the hardware harness and its run book are documented,
    // and LIMITATIONS says what has not run.
    for (name, text) in [
        ("BENCHMARKS.md", &benchmarks),
        ("crates/coppa-bench/README.md", &readme),
        ("CHANGELOG.md", &changelog),
    ] {
        assert!(
            text.contains("compare hardware"),
            "{name} lacks compare hardware"
        );
    }
    assert!(
        limitations.contains("COP-136"),
        "LIMITATIONS.md lacks COP-136"
    );
    let docs_index = read(&root.join("docs/README.md"));
    assert!(
        docs_index.contains("testing/hardware-matrix.md"),
        "docs/README.md lacks testing/hardware-matrix.md"
    );
    let page = read(&default_page());
    let status = section(&page, "## Status");
    assert!(status.contains("(COP-214)"), "page Status: {status}");
    assert!(status.contains("(COP-136)"), "page Status: {status}");
    assert!(!status.contains("Still to come"), "page Status: {status}");
}

/// Re-runs four committed trials, one of them a fading 16 KB trial (COP-215),
/// and compares the rows byte for byte.
/// Run with `cargo test --release -p coppa-bench --test compare_results
/// committed_trials_reproduce -- --ignored`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "re-runs committed trials; run by hand at publication"]
fn committed_trials_reproduce() {
    use coppa_bench::compare::link_stack::{
        reference_power, run_link_trial, TrialOptions, TrialSpec,
    };
    let row = row_spec("link-l2").unwrap();
    let p = reference_power(row.level).unwrap();
    let trials = read_csv(&published_csv()).unwrap();
    for (channel, snr, size) in [
        (Channel::Wgn, 0, 2048),
        (Channel::Wgn, 30, 2048),
        (Channel::Mpg, 20, 2048),
        (Channel::Mpp, 20, 16384),
    ] {
        let committed = trials
            .iter()
            .find(|t| {
                t.channel == channel && t.snr_db == snr && t.size_bytes == size && t.trial == 0
            })
            .unwrap_or_else(|| panic!("{channel:?} {snr} dB {size} B trial 0 is not committed"));
        let spec = TrialSpec {
            channel,
            snr_db: snr,
            size_bytes: size,
            trial: 0,
            seed: committed.seed,
        };
        let again = run_link_trial(&row, &spec, p, TrialOptions::default()).unwrap();
        assert_eq!(again.to_line(), committed.to_line());
    }
}
