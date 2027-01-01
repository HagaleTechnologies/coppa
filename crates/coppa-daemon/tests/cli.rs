//! Drive the real `coppad` binary through its command-line interface.
//!
//! Every informational command (`--help`, `--version`, `--check`,
//! `--print-default-config`, argument errors) must exit on its own. Each child
//! runs under a hard deadline; a timeout is a test failure, never a stand-in
//! for the expected exit. Output goes to temporary files rather than pipes, so
//! a full pipe cannot hide the process finishing.

// COP-142: the std-clock ban in clippy.toml targets event_loop only.
#![allow(clippy::disallowed_methods)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use coppa_daemon::config::DaemonConfig;
// COP-49: the discovery tests drive the Unix search order (HOME,
// XDG_CONFIG_HOME, /etc); Windows searches only the cwd and %APPDATA%.
#[cfg(unix)]
use coppa_daemon::config::{CONFIG_FILE_NAME, SYSTEM_CONFIG_PATH};

/// How long an informational command may take before the test fails.
const DEADLINE: Duration = Duration::from_secs(5);

const CHECK_OK: &str =
    "Configuration syntax and field types OK.\nHardware and runtime settings were not checked.\n";

/// Startup log lines that no informational command may print.
const STARTUP_MARKERS: [&str; 3] = [
    "Coppa Daemon starting",
    "Daemon ready",
    "Event loop started",
];

/// A uniquely named directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "coppad-cli-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Write `contents` to `name`, which may contain subdirectories.
    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().expect("a parent directory"))
            .expect("create parent directory");
        std::fs::write(&path, contents).expect("write temporary file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `coppad` child whose stdout/stderr go to files in its own capture dir.
struct Daemon {
    child: Child,
    capture: TempDir,
    started: Instant,
    reaped: bool,
}

impl Daemon {
    /// Spawn `coppad` in `cwd`. COP-49: the child's `HOME` is its own empty
    /// capture dir and `XDG_CONFIG_HOME`/`APPDATA` are removed, so the config
    /// search never reaches the real user's files; `envs` override this.
    fn spawn(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Self {
        let capture = TempDir::new("capture");
        let stdout = File::create(capture.0.join("stdout")).expect("create stdout capture");
        let stderr = File::create(capture.0.join("stderr")).expect("create stderr capture");
        let mut command = Command::new(env!("CARGO_BIN_EXE_coppad"));
        command
            .args(args)
            .current_dir(cwd)
            .env_remove("RUST_LOG")
            // Every daemon gets the default colour decision (COP-51).
            .env_remove("NO_COLOR")
            // anyhow appends a backtrace to `main`'s error when either is set.
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .env("HOME", capture.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        for (key, value) in envs {
            command.env(key, value);
        }
        let child = command.spawn().expect("failed to spawn coppad");
        Self {
            child,
            capture,
            started: Instant::now(),
            reaped: false,
        }
    }

    fn stdout(&self) -> String {
        std::fs::read_to_string(self.capture.0.join("stdout")).expect("read stdout capture")
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(self.capture.0.join("stderr")).expect("read stderr capture")
    }

    fn try_exit(&mut self) -> Option<ExitStatus> {
        let status = self.child.try_wait().expect("poll coppad");
        if status.is_some() {
            self.reaped = true;
        }
        status
    }

    /// Kill and reap the child, then return what it printed.
    fn kill(&mut self) -> (String, String) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
        (self.stdout(), self.stderr())
    }

    /// Wait for the child to exit by itself within [`DEADLINE`].
    fn finish(mut self, args: &[&str]) -> Finished {
        loop {
            if let Some(status) = self.try_exit() {
                return Finished {
                    status,
                    stdout: self.stdout(),
                    stderr: self.stderr(),
                };
            }
            if self.started.elapsed() >= DEADLINE {
                let (stdout, stderr) = self.kill();
                panic!(
                    "coppad {args:?} did not exit within {DEADLINE:?}\n\
                     --- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Finished {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Finished {
    fn assert_code(&self, code: i32, args: &[&str]) {
        assert_eq!(
            self.status.code(),
            Some(code),
            "coppad {args:?} exit status\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout,
            self.stderr
        );
    }

    fn assert_no_startup(&self) {
        for marker in STARTUP_MARKERS {
            assert!(
                !self.stdout.contains(marker) && !self.stderr.contains(marker),
                "unexpected startup output {marker:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                self.stdout,
                self.stderr
            );
        }
    }
}

fn run_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Finished {
    Daemon::spawn(cwd, args, envs).finish(args)
}

fn run(cwd: &Path, args: &[&str]) -> Finished {
    run_with_env(cwd, args, &[])
}

/// Run an informational command and require exit 0, empty stderr and no
/// startup output. Returns stdout.
fn run_ok(cwd: &Path, args: &[&str]) -> String {
    let out = run(cwd, args);
    out.assert_code(0, args);
    assert_eq!(out.stderr, "", "coppad {args:?} stderr");
    out.assert_no_startup();
    out.stdout
}

/// Run a command that must fail with exit 1, empty stdout, and an error on
/// stderr. Returns stderr.
fn run_config_error(cwd: &Path, args: &[&str]) -> String {
    run_config_error_with_env(cwd, args, &[])
}

/// [`run_config_error`] with extra environment variables.
fn run_config_error_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    let out = run_with_env(cwd, args, envs);
    out.assert_code(1, args);
    assert_eq!(out.stdout, "", "coppad {args:?} stdout");
    out.assert_no_startup();
    assert!(out.stderr.starts_with("Error: "), "{}", out.stderr);
    out.stderr
}

/// Run a command that clap must reject as a usage error (exit 2).
fn run_usage_error(cwd: &Path, args: &[&str]) -> String {
    let out = run(cwd, args);
    out.assert_code(2, args);
    assert_eq!(out.stdout, "", "coppad {args:?} stdout");
    out.assert_no_startup();
    assert!(out.stderr.starts_with("error: "), "{}", out.stderr);
    assert!(
        out.stderr
            .ends_with("For more information, try '--help'.\n"),
        "{}",
        out.stderr
    );
    out.stderr
}

/// A working directory whose `coppad.toml` would fail to parse, proving a
/// command never read it.
fn dir_with_malformed_default() -> TempDir {
    let dir = TempDir::new("malformed");
    dir.write("coppad.toml", "[audio\nsample_rate = = 1\n");
    dir
}

fn version_line() -> String {
    format!("coppad {}\n", env!("CARGO_PKG_VERSION"))
}

/// COP-49: `HOME`'s config file, `$HOME/.config/coppa/coppad.toml`.
#[cfg(unix)]
fn home_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("coppa").join(CONFIG_FILE_NAME)
}

/// COP-49: `/etc/coppa/coppad.toml` cannot be redirected, so a test that
/// expects the search to find nothing at all runs only when it is provably
/// absent. Prints why when it is not.
#[cfg(unix)]
fn system_config_absent() -> bool {
    match Path::new(SYSTEM_CONFIG_PATH).symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        other => {
            eprintln!("skipping: {SYSTEM_CONFIG_PATH} is present or unreadable here ({other:?})");
            false
        }
    }
}

// --- help and version -------------------------------------------------------

/// COP-49: the help's lines on the implicit config search, per platform.
#[cfg(not(windows))]
const HELP_SEARCH_ORDER: &str = "\
Without CONFIG or --config, use the first file found of ./coppad.toml,
$XDG_CONFIG_HOME/coppa/coppad.toml (default ~/.config/coppa/coppad.toml) and
/etc/coppa/coppad.toml; otherwise use built-in defaults.
";
#[cfg(windows)]
const HELP_SEARCH_ORDER: &str = "\
Without CONFIG or --config, use the first file found of ./coppad.toml and
%APPDATA%\\coppa\\coppad.toml; otherwise use built-in defaults.
";

fn assert_full_help(help: &str) {
    for expected in [
        "Coppa digital modem daemon",
        "Usage: coppad [OPTIONS] [CONFIG]",
        "[CONFIG]  Configuration file; legacy alternative to --config",
        "-c, --config <PATH>",
        "Load configuration from PATH",
        "--check",
        "Check TOML syntax and field types, then exit",
        "--log-level <LEVEL>",
        "Override RUST_LOG [possible values: off, error, warn, info, debug, trace]",
        "--print-default-config",
        "Print built-in configuration as TOML, then exit",
        "--tnc",
        "Run KISS TNC mode with its own defaults; requires kiss-tnc",
        "--instance <NAME>",
        "Name this coppad: prefix its log lines, look for coppad-NAME.toml",
        "With --instance NAME, look for coppad-NAME.toml in the same places.",
        "-h, --help",
        "Print help",
        "-V, --version",
        "Print version",
        HELP_SEARCH_ORDER,
        "Explicit config paths must exist. --check does not verify hardware or runtime settings.",
    ] {
        assert!(help.contains(expected), "help lacks {expected:?}:\n{help}");
    }
}

#[test]
fn help_prints_usage_and_exits_without_reading_config() {
    let dir = dir_with_malformed_default();
    let help = run_ok(dir.path(), &["--help"]);
    assert_full_help(&help);
}

#[test]
fn short_help_prints_the_same_usage() {
    let dir = dir_with_malformed_default();
    assert_eq!(run_ok(dir.path(), &["-h"]), run_ok(dir.path(), &["--help"]));
}

#[test]
fn tnc_help_prints_the_same_usage() {
    let dir = dir_with_malformed_default();
    assert_eq!(
        run_ok(dir.path(), &["--tnc", "--help"]),
        run_ok(dir.path(), &["--help"])
    );
}

#[test]
fn help_does_not_advertise_the_internal_guardian_mode() {
    let dir = dir_with_malformed_default();
    let help = run_ok(dir.path(), &["--help"]);
    assert!(!help.contains("ptt-guardian"), "{help}");
    assert!(!help.contains("guardian-rigctld-address"), "{help}");
}

#[test]
fn version_prints_package_version_and_exits() {
    let dir = dir_with_malformed_default();
    for args in [&["--version"][..], &["-V"], &["--tnc", "--version"]] {
        assert_eq!(run_ok(dir.path(), args), version_line(), "coppad {args:?}");
    }
}

// --- argument errors --------------------------------------------------------

#[test]
fn unknown_option_is_a_usage_error() {
    let dir = TempDir::new("unknown");
    let stderr = run_usage_error(dir.path(), &["--wat"]);
    // Clap's own diagnostic; between these lines it may add a tip about `--`.
    assert!(
        stderr.starts_with("error: unexpected argument '--wat' found\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("\nUsage: coppad [OPTIONS] [CONFIG]\n"),
        "{stderr}"
    );
}

#[test]
fn missing_option_value_is_a_usage_error() {
    let dir = TempDir::new("missing-value");
    run_usage_error(dir.path(), &["--config"]);
    run_usage_error(dir.path(), &["--log-level"]);
}

#[test]
fn extra_positional_argument_is_a_usage_error() {
    let dir = TempDir::new("extra");
    dir.write("a.toml", "");
    dir.write("b.toml", "");
    run_usage_error(dir.path(), &["a.toml", "b.toml", "--check"]);
}

#[test]
fn invalid_log_level_is_a_usage_error() {
    let dir = TempDir::new("bad-level");
    for level in ["loud", "INFO2", "coppa_daemon=debug"] {
        let stderr = run_usage_error(dir.path(), &["--check", "--log-level", level]);
        assert!(stderr.contains("invalid value"), "{stderr}");
    }
}

#[test]
fn conflicting_options_are_usage_errors() {
    let dir = TempDir::new("conflicts");
    dir.write("station.toml", "");
    for args in [
        &["station.toml", "--config", "station.toml"][..],
        &["--check", "--print-default-config"],
        &["--print-default-config", "--config", "station.toml"],
        &["--print-default-config", "station.toml"],
        &["--tnc", "--config", "station.toml"],
        &["--tnc", "station.toml"],
        &["--tnc", "--check"],
        &["--tnc", "--print-default-config"],
    ] {
        let stderr = run_usage_error(dir.path(), args);
        assert!(stderr.contains("cannot be used with"), "{args:?}: {stderr}");
    }
}

// --- --check ----------------------------------------------------------------

#[cfg(unix)]
#[test]
fn check_without_a_config_file_checks_the_defaults() {
    if !system_config_absent() {
        return;
    }
    let dir = TempDir::new("check-defaults");
    let home = TempDir::new("check-defaults-home");
    let home_str = home.path().to_str().expect("UTF-8 temp path");
    let args = ["--check"];
    let out = run_with_env(dir.path(), &args, &[("HOME", home_str)]);
    out.assert_code(0, &args);
    assert_eq!(out.stderr, "");
    assert_eq!(
        out.stdout,
        format!(
            "No configuration file found; checking the built-in defaults (searched: \
             coppad.toml, {}, /etc/coppa/coppad.toml).\n{CHECK_OK}",
            home_config_path(home.path()).display()
        )
    );
}

/// What `--check` prints for an implicit source that found `./coppad.toml`.
fn check_ok_using_the_local_file() -> String {
    format!("Using configuration file coppad.toml\n{CHECK_OK}")
}

#[test]
fn check_loads_the_implicit_default_file() {
    let dir = TempDir::new("check-implicit");
    dir.write("coppad.toml", "[audio]\nsample_rate = 48000\n");
    assert_eq!(
        run_ok(dir.path(), &["--check"]),
        check_ok_using_the_local_file()
    );
}

#[cfg(unix)]
#[test]
fn check_reports_which_discovered_file_it_used() {
    // COP-49: the first line names the file the implicit search chose.
    let home = TempDir::new("discover-home");
    let home_file = home.write(".config/coppa/coppad.toml", "");
    let xdg = TempDir::new("discover-xdg");
    let xdg_file = xdg.write("coppa/coppad.toml", "");
    let home_str = home.path().to_str().expect("UTF-8 temp path");
    let xdg_str = xdg.path().to_str().expect("UTF-8 temp path");

    let empty_cwd = TempDir::new("discover-cwd-empty");
    let local_cwd = TempDir::new("discover-cwd-local");
    local_cwd.write("coppad.toml", "");
    // A relative XDG_CONFIG_HOME is ignored even where it would resolve.
    let relative_cwd = TempDir::new("discover-cwd-relative");
    relative_cwd.write("xdg/coppa/coppad.toml", "");

    for (what, cwd, envs, expected) in [
        (
            "only the HOME file",
            &empty_cwd,
            vec![("HOME", home_str)],
            home_file.display().to_string(),
        ),
        (
            "an absolute XDG_CONFIG_HOME and the HOME file",
            &empty_cwd,
            vec![("HOME", home_str), ("XDG_CONFIG_HOME", xdg_str)],
            xdg_file.display().to_string(),
        ),
        (
            "a local file, XDG_CONFIG_HOME and the HOME file",
            &local_cwd,
            vec![("HOME", home_str), ("XDG_CONFIG_HOME", xdg_str)],
            "coppad.toml".to_string(),
        ),
        (
            "a relative XDG_CONFIG_HOME",
            &relative_cwd,
            vec![("HOME", home_str), ("XDG_CONFIG_HOME", "xdg")],
            home_file.display().to_string(),
        ),
    ] {
        let args = ["--check"];
        let out = run_with_env(cwd.path(), &args, &envs);
        out.assert_code(0, &args);
        assert_eq!(out.stderr, "", "{what}");
        assert_eq!(
            out.stdout,
            format!("Using configuration file {expected}\n{CHECK_OK}"),
            "{what}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_broken_discovered_config_stops_check_and_run_naming_it() {
    // COP-49 with COP-36: a discovered file is parsed as strictly as a local
    // one, so a typo in ~/.config/coppa/coppad.toml stops startup naming it.
    let cwd = TempDir::new("discover-broken-cwd");
    let home = TempDir::new("discover-broken-home");
    let broken = home.write(
        ".config/coppa/coppad.toml",
        "[engine]\ncalsign = \"W5AU\"\n",
    );
    let home_str = home.path().to_str().expect("UTF-8 temp path");
    for args in [&["--check"][..], &[]] {
        let stderr = run_config_error_with_env(cwd.path(), args, &[("HOME", home_str)]);
        assert!(
            stderr.starts_with(&format!(
                "Error: Failed to parse config {}",
                broken.display()
            )),
            "coppad {args:?}: {stderr}"
        );
        assert!(
            stderr.contains("unknown field `calsign`"),
            "coppad {args:?}: {stderr}"
        );
    }
}

#[test]
fn check_accepts_an_empty_file() {
    let dir = TempDir::new("check-empty");
    dir.write("station.toml", "");
    assert_eq!(
        run_ok(dir.path(), &["--config", "station.toml", "--check"]),
        CHECK_OK
    );
}

#[test]
fn check_accepts_every_explicit_config_form_and_order() {
    let dir = dir_with_malformed_default();
    dir.write(
        "station.toml",
        "[engine]\nprofile = \"HF_ROBUST\"\ncallsign = \"VK2ABC\"\n",
    );
    for args in [
        &["--config", "station.toml", "--check"][..],
        &["-c", "station.toml", "--check"],
        &["--config=station.toml", "--check"],
        &["station.toml", "--check"],
        &["--check", "station.toml"],
        &[
            "--check",
            "--config",
            "station.toml",
            "--log-level",
            "debug",
        ],
        &["--log-level", "trace", "station.toml", "--check"],
    ] {
        assert_eq!(run_ok(dir.path(), args), CHECK_OK, "coppad {args:?}");
    }
}

#[test]
fn check_with_log_level_off_ignores_rust_log() {
    let dir = TempDir::new("check-quiet");
    dir.write("coppad.toml", "");
    let args = ["--check", "--log-level", "off"];
    let out = run_with_env(dir.path(), &args, &[("RUST_LOG", "trace")]);
    out.assert_code(0, &args);
    assert_eq!(out.stdout, check_ok_using_the_local_file());
    assert_eq!(out.stderr, "");
}

#[test]
fn check_with_rust_log_trace_prints_no_tracing() {
    let dir = TempDir::new("check-trace");
    dir.write("coppad.toml", "");
    let out = run_with_env(dir.path(), &["--check"], &[("RUST_LOG", "trace")]);
    out.assert_code(0, &["--check"]);
    assert_eq!(out.stdout, check_ok_using_the_local_file());
    assert_eq!(out.stderr, "");
}

#[test]
fn check_rejects_malformed_toml_with_the_path() {
    let dir = TempDir::new("check-malformed");
    dir.write("station.toml", "[audio\nsample_rate = 48000\n");
    let stderr = run_config_error(dir.path(), &["--config", "station.toml", "--check"]);
    assert!(
        stderr.starts_with("Error: Failed to load config station.toml"),
        "{stderr}"
    );
    assert!(stderr.contains("Caused by:"), "{stderr}");
}

#[test]
fn check_rejects_a_wrong_field_type_with_the_path() {
    let dir = TempDir::new("check-type");
    dir.write("station.toml", "[audio]\nsample_rate = \"bad\"\n");
    for args in [
        &["--config", "station.toml", "--check"][..],
        &["station.toml", "--check"],
    ] {
        let stderr = run_config_error(dir.path(), args);
        assert!(
            stderr.starts_with("Error: Failed to load config station.toml"),
            "{stderr}"
        );
        assert!(stderr.contains("sample_rate"), "{stderr}");
    }
}

#[test]
fn explicit_missing_config_fails_in_check_and_run_modes() {
    let dir = TempDir::new("missing");
    for args in [
        &["--config", "missing.toml", "--check"][..],
        &["missing.toml", "--check"],
        &["--config", "missing.toml"],
        &["missing.toml"],
        &["-c", "missing.toml", "--log-level", "info"],
    ] {
        let stderr = run_config_error(dir.path(), args);
        assert!(
            stderr.starts_with("Error: Failed to load config missing.toml"),
            "coppad {args:?}: {stderr}"
        );
        assert!(stderr.contains("Caused by:"), "{stderr}");
    }
}

#[test]
fn explicit_coppad_toml_must_exist_too() {
    // Naming the default file explicitly opts into the strict rule.
    let dir = TempDir::new("explicit-default");
    let stderr = run_config_error(dir.path(), &["--config", "coppad.toml", "--check"]);
    assert!(
        stderr.starts_with("Error: Failed to load config coppad.toml"),
        "{stderr}"
    );
}

#[test]
fn invalid_implicit_config_fails_in_check_and_run_modes() {
    let dir = dir_with_malformed_default();
    for args in [&["--check"][..], &[], &["--log-level", "info"]] {
        let stderr = run_config_error(dir.path(), args);
        assert!(stderr.contains("coppad.toml"), "coppad {args:?}: {stderr}");
    }
}

#[test]
fn explicit_config_is_used_instead_of_the_local_default() {
    // A malformed local coppad.toml is ignored when a path is given...
    let dir = dir_with_malformed_default();
    dir.write("station.toml", "");
    for args in [
        &["--config", "station.toml", "--check"][..],
        &["station.toml", "--check"],
    ] {
        assert_eq!(run_ok(dir.path(), args), CHECK_OK, "coppad {args:?}");
    }

    // ...and a valid local coppad.toml does not mask a bad explicit file.
    let dir = TempDir::new("explicit-bad");
    dir.write("coppad.toml", "");
    dir.write("station.toml", "[audio]\nsample_rate = \"bad\"\n");
    for args in [
        &["--config", "station.toml", "--check"][..],
        &["station.toml", "--check"],
    ] {
        let stderr = run_config_error(dir.path(), args);
        assert!(stderr.contains("station.toml"), "coppad {args:?}: {stderr}");
    }
}

#[test]
fn check_only_deserializes_and_never_touches_hardware_or_listeners() {
    // Every value here would fail or block at runtime: an unreachable
    // rigctld, an unknown PTT method, nonexistent audio devices, an unknown
    // profile and enabled listeners. --check reads and deserializes only.
    let dir = TempDir::new("check-runtime");
    dir.write(
        "station.toml",
        r#"
[audio]
input_device = "no such input device"
output_device = "no such output device"
sample_rate = 44100

[radio]
ptt_method = "definitely-not-a-ptt-backend"
rigctld_address = "127.0.0.1:1"
max_tx_duration_s = 0

[host]
bind_address = "203.0.113.1"
vara_enabled = true
websocket_enabled = true

[engine]
profile = "NOT_A_PROFILE"
"#,
    );
    assert_eq!(
        run_ok(dir.path(), &["--config", "station.toml", "--check"]),
        CHECK_OK
    );
}

#[test]
fn check_rejects_unknown_keys_naming_them() {
    // COP-36: a misspelled or unknown key or table is a parse error, not a
    // silently ignored line.
    let dir = TempDir::new("check-unknown");
    dir.write(
        "station.toml",
        "top_level_extra = 1\n[engine]\nnot_a_real_key = true\n[mystery]\nvalue = 2\n",
    );
    let stderr = run_config_error(dir.path(), &["station.toml", "--check"]);
    assert!(stderr.contains("station.toml"), "{stderr}");
    assert!(stderr.contains("unknown field `"), "{stderr}");
}

#[test]
fn a_misspelled_key_stops_check_and_run_modes_naming_it() {
    // COP-36's scenario: `calsign` for `callsign` fails to start, naming the
    // bad key, in --check, in run mode, and through the implicit ./coppad.toml.
    let dir = TempDir::new("typo-key");
    dir.write("station.toml", "[engine]\ncalsign = \"W5AU\"\n");
    for args in [
        &["--config", "station.toml", "--check"][..],
        &["station.toml", "--check"],
        &["--config", "station.toml"],
        &["station.toml"],
    ] {
        let stderr = run_config_error(dir.path(), args);
        assert!(
            stderr.starts_with("Error: Failed to load config station.toml"),
            "coppad {args:?}: {stderr}"
        );
        assert!(
            stderr.contains("unknown field `calsign`"),
            "coppad {args:?}: {stderr}"
        );
    }

    let implicit = TempDir::new("typo-key-implicit");
    implicit.write("coppad.toml", "[engine]\ncalsign = \"W5AU\"\n");
    for args in [&["--check"][..], &[]] {
        let stderr = run_config_error(implicit.path(), args);
        assert!(
            stderr.starts_with("Error: Failed to parse config coppad.toml"),
            "coppad {args:?}: {stderr}"
        );
        assert!(
            stderr.contains("unknown field `calsign`"),
            "coppad {args:?}: {stderr}"
        );
    }
}

// --- --print-default-config ---------------------------------------------------

#[test]
fn print_default_config_prints_only_the_default_toml() {
    let dir = dir_with_malformed_default();
    let args = ["--print-default-config"];
    let out = run_with_env(dir.path(), &args, &[("RUST_LOG", "trace")]);
    out.assert_code(0, &args);
    assert_eq!(out.stderr, "");
    out.assert_no_startup();
    let printed = out.stdout;

    assert!(printed.ends_with("\n") && !printed.ends_with("\n\n"));
    for section in [
        "[audio]",
        "[radio]",
        "[host]",
        "[engine]",
        "[station_id]",
        "[recording]",
    ] {
        assert!(printed.contains(section), "missing {section}:\n{printed}");
    }
    for line in [
        "vara_enabled = false",
        "websocket_enabled = false",
        "websocket_allowed_origins = []",
        "mdns_enabled = false",
        "rate_loop_probe_interval = 0",
        "cp_gate_enabled = false",
        "cp_negotiation_enabled = false",
        "id_interval_secs = 540",
        "ptt_guardian = true",
        "fade_protection = \"accept\"",
        "max_file_minutes = 10",
    ] {
        assert!(printed.contains(line), "missing {line:?}:\n{printed}");
    }
    assert!(!printed.contains("grid"), "{printed}");
    // COP-53: an unset token is omitted, never printed as a placeholder.
    assert!(!printed.contains("websocket_token"), "{printed}");

    let parsed: DaemonConfig = toml::from_str(&printed).expect("printed TOML parses");
    assert_eq!(
        toml::to_string_pretty(&parsed).unwrap(),
        toml::to_string_pretty(&DaemonConfig::default()).unwrap()
    );
}

#[test]
fn printed_default_config_passes_check() {
    let dir = TempDir::new("print-roundtrip");
    let printed = run_ok(
        dir.path(),
        &["--print-default-config", "--log-level", "debug"],
    );
    dir.write("station.toml", &printed);
    assert_eq!(
        run_ok(dir.path(), &["--config", "station.toml", "--check"]),
        CHECK_OK
    );
}

// --- --tnc --------------------------------------------------------------------

#[cfg(not(feature = "kiss-tnc"))]
#[test]
fn tnc_without_the_feature_fails_without_a_banner() {
    let dir = TempDir::new("tnc");
    for args in [&["--tnc"][..], &["--tnc", "--log-level", "debug"]] {
        let out = run(dir.path(), args);
        out.assert_code(1, args);
        assert_eq!(out.stdout, "");
        assert_eq!(
            out.stderr,
            "Error: TNC mode requires the kiss-tnc feature\n"
        );
    }
}

// --- normal startup ---------------------------------------------------------
//
// These deliberately start the long-running daemon, so they only run in the
// default build, where it opens no audio hardware. The daemon is killed as
// cleanup once it has proven its state.

/// Start the daemon and wait until it logs `Daemon ready`. Returns the child
/// and the time readiness took.
#[cfg(any(not(feature = "cpal-backend"), target_os = "linux"))]
fn start_until_ready(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> (Daemon, Duration) {
    start_until(cwd, args, envs, "Daemon ready")
}

/// Start the daemon and wait until its stdout contains `marker`. Returns the
/// child and the time that took.
#[cfg(any(not(feature = "cpal-backend"), target_os = "linux"))]
fn start_until(
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    marker: &str,
) -> (Daemon, Duration) {
    let mut daemon = Daemon::spawn(cwd, args, envs);
    loop {
        if daemon.stdout().contains(marker) {
            let elapsed = daemon.started.elapsed();
            return (daemon, elapsed);
        }
        if let Some(status) = daemon.try_exit() {
            panic!(
                "coppad {args:?} exited with {status} before logging {marker:?}\n\
                 --- stdout ---\n{}\n--- stderr ---\n{}",
                daemon.stdout(),
                daemon.stderr()
            );
        }
        if daemon.started.elapsed() >= DEADLINE {
            let (stdout, stderr) = daemon.kill();
            panic!(
                "coppad {args:?} did not log {marker:?} within {DEADLINE:?}\n\
                 --- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn explicit_config_starts_the_daemon() {
    let dir = TempDir::new("run-explicit");
    dir.write("station.toml", "[engine]\ncallsign = \"VK2ABC\"\n");
    for args in [&["--config", "station.toml"][..], &["station.toml"]] {
        let (mut daemon, _) = start_until_ready(dir.path(), args, &[]);
        let (stdout, _) = daemon.kill();
        assert!(stdout.contains("Coppa Daemon starting"), "{stdout}");
        // The file was used: its callsign silences the missing-callsign warning.
        assert!(!stdout.contains("No callsign configured"), "{stdout}");
    }
}

#[cfg(all(unix, not(feature = "cpal-backend")))]
#[test]
fn a_config_in_the_user_config_dir_is_used_without_arguments() {
    // COP-49's scenario: ~/.config/coppa/coppad.toml is loaded by a bare
    // `coppad` started from an unrelated working directory.
    let cwd = TempDir::new("run-discover-cwd");
    let home = TempDir::new("run-discover-home");
    let config = home.write(
        ".config/coppa/coppad.toml",
        "[engine]\ncallsign = \"W5AU\"\n",
    );
    let home_str = home.path().to_str().expect("UTF-8 temp path");
    let (mut daemon, _) = start_until_ready(cwd.path(), &[], &[("HOME", home_str)]);
    let (stdout, _) = daemon.kill();
    // The file was used: its callsign silences the missing-callsign warning.
    assert!(!stdout.contains("No callsign configured"), "{stdout}");
    let line = stdout
        .lines()
        .find(|l| l.contains("Using configuration file"))
        .unwrap_or_else(|| panic!("no \"Using configuration file\" line\n{stdout}"));
    assert!(line.contains("INFO"), "{line}");
    assert!(
        line.contains(&config.display().to_string()),
        "{line} does not name {}",
        config.display()
    );
}

#[cfg(all(unix, not(feature = "cpal-backend")))]
#[test]
fn with_no_config_anywhere_the_daemon_warns_listing_the_search() {
    if !system_config_absent() {
        return;
    }
    let cwd = TempDir::new("run-no-config-cwd");
    let home = TempDir::new("run-no-config-home");
    let home_str = home.path().to_str().expect("UTF-8 temp path");
    let (mut daemon, _) = start_until_ready(cwd.path(), &[], &[("HOME", home_str)]);
    let (stdout, _) = daemon.kill();
    let line = stdout
        .lines()
        .find(|l| l.contains("No configuration file found"))
        .unwrap_or_else(|| panic!("no \"No configuration file found\" line\n{stdout}"));
    assert!(line.contains("WARN"), "{line}");
    assert!(
        line.contains(&format!(
            "using built-in defaults (searched: coppad.toml, {}, {SYSTEM_CONFIG_PATH})",
            home_config_path(home.path()).display()
        )),
        "{line}"
    );
    assert!(line.contains("coppad.toml.example"), "{line}");
    assert!(!stdout.contains("Using configuration file"), "{stdout}");
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn log_level_overrides_rust_log_on_a_running_daemon() {
    let dir = TempDir::new("run-level");
    // A local config file, so the run does not depend on this machine's
    // /etc/coppa/coppad.toml.
    dir.write("coppad.toml", "");

    // --log-level info wins over RUST_LOG=off: the daemon logs readiness.
    let (mut loud, ready_after) =
        start_until_ready(dir.path(), &["--log-level", "info"], &[("RUST_LOG", "off")]);
    let (stdout, _) = loud.kill();
    assert!(stdout.contains("Coppa Daemon starting"), "{stdout}");

    // --log-level off wins over RUST_LOG=info: the same daemon runs silently.
    // Give it well past the time the loud run needed to become ready, then
    // require it to still be running and to have printed nothing.
    let mut quiet = Daemon::spawn(dir.path(), &["--log-level", "off"], &[("RUST_LOG", "info")]);
    let settle = (ready_after * 3).max(Duration::from_millis(1500));
    while quiet.started.elapsed() < settle {
        if let Some(status) = quiet.try_exit() {
            panic!(
                "silent daemon exited with {status}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                quiet.stdout(),
                quiet.stderr()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (stdout, stderr) = quiet.kill();
    assert_eq!(stdout, "", "--log-level off must silence tracing");
    assert_eq!(stderr, "");
}

// --- log output on a non-TTY (COP-51) ---------------------------------------
//
// The captures are files, as a log file or the journal would be: no colour
// codes, and library messages arrive as levelled tracing lines on stdout.

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_daemon_logging_to_a_file_writes_no_colour_codes() {
    let dir = TempDir::new("no-colour");
    let (mut daemon, _) = start_until_ready(dir.path(), &[], &[]);
    let (stdout, stderr) = daemon.kill();
    assert!(stdout.contains("Coppa Daemon starting"), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}'),
        "ANSI escape on stdout:\n{stdout}"
    );
    assert!(
        !stderr.contains('\u{1b}'),
        "ANSI escape on stderr:\n{stderr}"
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_library_message_is_a_tracing_line_not_a_bare_print() {
    use std::io::Write;

    let dir = TempDir::new("library-message");
    dir.write(
        "station.toml",
        "[host]\nvara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n",
    );
    let (mut daemon, _) = start_until(
        dir.path(),
        &["station.toml"],
        &[],
        "VARA TCP server listening",
    );
    let stdout = daemon.stdout();
    let addr = stdout
        .split_whitespace()
        .find_map(|field| field.strip_prefix("command_addr="))
        .unwrap_or_else(|| panic!("no command_addr field:\n{stdout}"))
        .to_string();

    // One byte past the command port's 4096-byte line limit, no newline.
    let mut client = std::net::TcpStream::connect(&addr).expect("connect to the command port");
    client
        .write_all(&[b'A'; 4097])
        .expect("write the over-long line");
    while !daemon.stdout().contains("over-long line") {
        if daemon.started.elapsed() >= DEADLINE {
            let (stdout, stderr) = daemon.kill();
            panic!("no over-long line warning\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(client);
    let (stdout, stderr) = daemon.kill();
    assert_eq!(stderr, "", "library messages must not bypass tracing");
    let line = stdout
        .lines()
        .find(|line| line.contains("over-long line"))
        .expect("the warning line");
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("coppa_host::vara::command"), "{line}");
    assert!(
        !stdout.contains('\u{1b}'),
        "ANSI escape on stdout:\n{stdout}"
    );
}

// --- startup failures (COP-32) ----------------------------------------------
//
// A condition that stops the daemon doing its job is an ERROR, never
// `Daemon ready`. Config and bind failures also exit 1 with `Error: ...` on
// stderr. Each fails before any audio device opens, so these run in every
// build that compiles them.

/// Run the daemon on `toml` and require a fatal startup error: exit 1, an
/// ERROR log line, no readiness, and `Error: <stderr_prefix>` on stderr.
/// Returns (stdout, stderr).
fn run_startup_error(toml: &str, stderr_prefix: &str) -> (String, String) {
    run_startup_error_with_env(toml, stderr_prefix, &[])
}

/// [`run_startup_error`] with extra environment variables for the daemon.
fn run_startup_error_with_env(
    toml: &str,
    stderr_prefix: &str,
    envs: &[(&str, &str)],
) -> (String, String) {
    let dir = TempDir::new("startup-error");
    dir.write("station.toml", toml);
    let args = ["--config", "station.toml"];
    let out = run_with_env(dir.path(), &args, envs);
    out.assert_code(1, &args);
    assert!(out.stdout.contains("ERROR"), "{}", out.stdout);
    assert!(
        !out.stdout.contains("Daemon ready") && !out.stdout.contains("Event loop started"),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.starts_with(&format!("Error: {stderr_prefix}")),
        "{}",
        out.stderr
    );
    (out.stdout, out.stderr)
}

#[test]
fn an_unknown_ptt_method_logs_an_error_and_exits_1() {
    run_startup_error(
        "[radio]\nptt_method = \"carrier-pigeon\"\n",
        "failed to start daemon event loop: invalid [radio] ptt_method",
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_positive_preferred_hardware_rate_does_not_change_daemon_readiness() {
    let dir = TempDir::new("preferred-rate");
    dir.write("station.toml", "[audio]\nsample_rate = 44100\n");
    let (mut daemon, _) = start_until_ready(dir.path(), &["--config", "station.toml"], &[]);
    let (stdout, _) = daemon.kill();
    assert!(stdout.contains("Daemon ready"), "{stdout}");
}

#[test]
fn an_unknown_profile_name_is_a_startup_error() {
    // COP-36: run mode rejects the name instead of building a level-derived
    // engine from it. --check still accepts it (see
    // check_only_deserializes_and_never_touches_hardware_or_listeners).
    let (stdout, _) = run_startup_error(
        "[engine]\nprofile = \"HF_STANDRD\"\n",
        "[engine] profile = \"HF_STANDRD\" is not a known profile",
    );
    assert!(
        stdout.contains("HF_ROBUST, HF_STANDARD, VHF_FAST, EMERGENCY, HF_NARROW"),
        "{stdout}"
    );
}

#[test]
fn a_zero_buffer_size_is_a_startup_error() {
    let (stdout, _) = run_startup_error(
        "[audio]\nbuffer_size = 0\n",
        "[audio] buffer_size = 0 is not supported",
    );
    assert!(stdout.contains("set buffer_size = 8192"), "{stdout}");
}

#[test]
fn a_zero_max_tx_duration_is_a_startup_error() {
    // COP-321: a zero key-down limit cancels every transmission the moment
    // PTT is keyed. --check still accepts it (see
    // check_only_deserializes_and_never_touches_hardware_or_listeners).
    run_startup_error(
        "[radio]\nmax_tx_duration_s = 0\n",
        "[radio] max_tx_duration_s = 0 is outside 1-3600",
    );
}

#[test]
fn ptt_delays_that_fill_the_key_down_limit_are_a_startup_error() {
    // COP-321: a pre-delay past the limit keys a silent carrier while the
    // event loop cannot run the PTT backstop.
    run_startup_error(
        "[radio]\nptt_pre_delay_ms = 45000\nmax_tx_duration_s = 30\n",
        "[radio] ptt_pre_delay_ms (45000) + ptt_tail_delay_ms (200) = 45200 ms must be \
         less than [radio] max_tx_duration_s (30 s = 30000 ms)",
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_named_audio_device_without_the_cpal_backend_is_a_startup_error() {
    run_startup_error(
        "[audio]\ninput_device = \"USB Audio CODEC\"\n",
        "[audio] input_device = \"USB Audio CODEC\" is set, but this coppad was built \
         without the cpal-backend feature",
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn an_audio_device_id_without_the_cpal_backend_is_a_startup_error() {
    run_startup_error(
        "[audio]\ninput_device_id = \"alsa:missing\"\n",
        "[audio] input_device_id = \"alsa:missing\" is set, but this coppad was built without the cpal-backend feature",
    );
}

#[test]
fn a_name_and_id_for_one_audio_direction_is_a_startup_error() {
    run_startup_error(
        "[audio]\ninput_device = \"USB\"\ninput_device_id = \"alsa:radio\"\n",
        "[audio] input_device and input_device_id cannot both be set",
    );
}

#[test]
fn a_zero_preferred_hardware_rate_is_a_startup_error() {
    run_startup_error(
        "[audio]\nsample_rate = 0\n",
        "[audio] sample_rate = 0 is not supported",
    );
}

#[test]
fn a_taken_vara_command_port_is_a_startup_error() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let port = taken.local_addr().unwrap().port();
    run_startup_error(
        &format!("[host]\nvara_enabled = true\nvara_command_port = {port}\nvara_data_port = 0\n"),
        &format!("failed to bind the VARA command port to 127.0.0.1:{port}"),
    );
}

#[test]
fn a_taken_vara_data_port_is_a_startup_error() {
    // Port 0 lets the OS pick a free command port, so only the data port can fail.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let port = taken.local_addr().unwrap().port();
    run_startup_error(
        &format!("[host]\nvara_enabled = true\nvara_command_port = 0\nvara_data_port = {port}\n"),
        &format!("failed to bind the VARA data port to 127.0.0.1:{port}"),
    );
}

/// COP-32, and COP-303 (AC10): the bind error names the `[host]` key the
/// WebSocket address came from, inherited or overridden, and the port key.
#[cfg(feature = "websocket")]
#[test]
fn a_taken_websocket_port_is_a_startup_error() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let port = taken.local_addr().unwrap().port();
    run_startup_error(
        &format!(
            "[host]\nwebsocket_enabled = true\nwebsocket_port = {port}\n\
             websocket_token = \"{WS_TOKEN}\"\n"
        ),
        &format!(
            "failed to bind the WebSocket port to 127.0.0.1:{port} \
             ([host] bind_address, websocket_port)"
        ),
    );
    // A loopback override under a wildcard shared address binds (and
    // fails on) the override alone.
    run_startup_error(
        &format!(
            "[host]\nbind_address = \"0.0.0.0\"\nwebsocket_bind_address = \"127.0.0.1\"\n\
             websocket_enabled = true\nwebsocket_port = {port}\n\
             websocket_token = \"{WS_TOKEN}\"\n"
        ),
        &format!(
            "failed to bind the WebSocket port to 127.0.0.1:{port} \
             ([host] websocket_bind_address, websocket_port)"
        ),
    );
    drop(taken);
}

// --- WebSocket access (COP-53) ----------------------------------------------

/// A valid `[host] websocket_token` for the tests below.
const WS_TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn websocket_without_a_token_is_a_startup_error() {
    // COP-53: refused in every build, before any socket is bound. --check
    // still accepts the same config (see
    // check_only_deserializes_and_never_touches_hardware_or_listeners).
    let (stdout, _) = run_startup_error(
        "[host]\nwebsocket_enabled = true\n",
        "[host] websocket_enabled = true requires [host] websocket_token",
    );
    assert!(!stdout.contains("WebSocket server listening"), "{stdout}");
}

#[test]
fn a_short_websocket_token_is_a_startup_error() {
    run_startup_error(
        "[host]\nwebsocket_enabled = true\nwebsocket_token = \"short\"\n",
        "[host] websocket_token is 5 characters long",
    );
}

#[test]
fn an_invalid_websocket_origin_is_a_startup_error() {
    run_startup_error(
        &format!(
            "[host]\nwebsocket_enabled = true\nwebsocket_token = \"{WS_TOKEN}\"\n\
             websocket_allowed_origins = [\"*\"]\n"
        ),
        "[host] websocket_allowed_origins entry \"*\"",
    );
}

/// Send one WebSocket upgrade request for `target` over TCP to `addr`, with
/// `Host: {host}` and the given extra header lines, and return the
/// response's status line. COP-303: the connect address and the HTTP Host
/// are separate, so a test can reach a discovered IP as `coppad.local`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
fn upgrade_status(
    addr: impl std::net::ToSocketAddrs,
    host: &str,
    target: &str,
    headers: &[String],
) -> String {
    use std::io::{BufRead, BufReader, Write};

    let mut stream = std::net::TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(DEADLINE))
        .expect("set read timeout");
    let mut request = format!(
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).expect("send upgrade");
    let mut status = String::new();
    BufReader::new(stream)
        .read_line(&mut status)
        .expect("read status line");
    status
}

/// COP-53, end to end through the real binary: the configured token and
/// origin allowlist reach the WebSocket server. A wiring bug shows up either
/// as the valid cases failing (fail closed) or the evil origin passing (fail
/// open).
///
/// CI's full suite builds with `cpal-backend`, which compiles this test out
/// (like every `start_until` test), so it runs only under
/// `cargo test -p coppa-daemon --features websocket --test cli`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn websocket_handshake_requires_an_allowed_origin_and_the_token() {
    let dir = TempDir::new("ws-auth");
    dir.write(
        "station.toml",
        &format!(
            "[host]\nwebsocket_enabled = true\nwebsocket_port = 0\n\
             websocket_token = \"{WS_TOKEN}\"\n\
             websocket_allowed_origins = [\"http://localhost:3000\"]\n"
        ),
    );
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon ready");
    let port = websocket_port(&daemon.stdout());

    let evil = "Origin: https://evil.example".to_string();
    let bearer = format!("Authorization: Bearer {WS_TOKEN}");
    let cases: [(String, Vec<String>, &str); 6] = [
        ("/".to_string(), vec![evil.clone()], "HTTP/1.1 403"),
        ("/".to_string(), vec![evil, bearer.clone()], "HTTP/1.1 403"),
        ("/".to_string(), vec![], "HTTP/1.1 401"),
        ("/".to_string(), vec![bearer.clone()], "HTTP/1.1 101"),
        // COP-79: the page's canonical upgrade path.
        ("/ws".to_string(), vec![bearer], "HTTP/1.1 101"),
        (
            format!("/?token={WS_TOKEN}"),
            vec!["Origin: http://localhost:3000".to_string()],
            "HTTP/1.1 101",
        ),
    ];
    for (target, headers, expected) in &cases {
        let status = upgrade_status(
            ("127.0.0.1", port),
            &format!("127.0.0.1:{port}"),
            target,
            headers,
        );
        assert!(
            status.starts_with(expected),
            "{headers:?}: expected {expected}, got {status:?}"
        );
    }

    // Give the event loop time to log the three accepted clients.
    let deadline = Instant::now() + DEADLINE;
    let connected = |stdout: &str| {
        stdout
            .lines()
            .filter(|line| line.contains("event_loop") && line.contains("Client connected"))
            .count()
    };
    while connected(&daemon.stdout()) < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    let (stdout, stderr) = daemon.kill();
    assert!(
        !stdout.contains(WS_TOKEN),
        "token leaked to stdout:\n{stdout}"
    );
    assert!(
        !stderr.contains(WS_TOKEN),
        "token leaked to stderr:\n{stderr}"
    );
    assert_eq!(
        connected(&stdout),
        3,
        "only the three authorized handshakes may reach the event loop:\n{stdout}"
    );
}

/// COP-176 (AC1), end to end through the real binary: with
/// `[host] websocket_allow_address_origin = true`, the page opened by the
/// address the connection reached (`http://127.0.0.1:<port>`) may upgrade
/// with the token, a host name for the same address may not, and without the
/// key the address origin is refused as before.
///
/// Like the test above, CI's `cpal-backend` build compiles this out; run it
/// with `cargo test -p coppa-daemon --features websocket --test cli`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn websocket_address_origin_admits_the_page_opened_by_ip() {
    let bearer = format!("Authorization: Bearer {WS_TOKEN}");

    let dir = TempDir::new("ws-address-origin");
    dir.write(
        "station.toml",
        &format!(
            "[host]\nwebsocket_enabled = true\nwebsocket_port = 0\n\
             websocket_token = \"{WS_TOKEN}\"\n\
             websocket_allowed_origins = []\n\
             websocket_allow_address_origin = true\n"
        ),
    );
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon ready");
    let stdout = daemon.stdout();
    let port = websocket_port(&stdout);
    let listening = stdout
        .lines()
        .find(|line| line.contains("WebSocket server listening"))
        .expect("listening line");
    assert!(
        listening.contains("allow_address_origin=true"),
        "{listening}"
    );
    let cases = [
        (format!("Origin: http://127.0.0.1:{port}"), "HTTP/1.1 101"),
        (format!("Origin: http://localhost:{port}"), "HTTP/1.1 403"),
    ];
    for (origin, expected) in &cases {
        let status = upgrade_status(
            ("127.0.0.1", port),
            &format!("127.0.0.1:{port}"),
            "/ws",
            &[origin.clone(), bearer.clone()],
        );
        assert!(
            status.starts_with(expected),
            "{origin}: expected {expected}, got {status:?}"
        );
    }
    // Without the token the address origin is still refused.
    let status = upgrade_status(
        ("127.0.0.1", port),
        &format!("127.0.0.1:{port}"),
        "/ws",
        &[format!("Origin: http://127.0.0.1:{port}")],
    );
    assert!(status.starts_with("HTTP/1.1 401"), "{status:?}");
    let (stdout, stderr) = daemon.kill();
    assert!(!stdout.contains(WS_TOKEN), "token leaked:\n{stdout}");
    assert!(!stderr.contains(WS_TOKEN), "token leaked:\n{stderr}");

    // The key absent: the same request is refused, as before COP-176.
    let dir = TempDir::new("ws-address-origin-off");
    dir.write(
        "station.toml",
        &format!(
            "[host]\nwebsocket_enabled = true\nwebsocket_port = 0\n\
             websocket_token = \"{WS_TOKEN}\"\n\
             websocket_allowed_origins = []\n"
        ),
    );
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon ready");
    let stdout = daemon.stdout();
    let port = websocket_port(&stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.contains("WebSocket server listening")
                && line.contains("allow_address_origin=false")),
        "{stdout}"
    );
    let status = upgrade_status(
        ("127.0.0.1", port),
        &format!("127.0.0.1:{port}"),
        "/ws",
        &[format!("Origin: http://127.0.0.1:{port}"), bearer],
    );
    assert!(status.starts_with("HTTP/1.1 403"), "{status:?}");
    daemon.kill();
}

/// The port number from coppad's `WebSocket server listening` line: the
/// digits after the first `:` that precedes one in its `addr` field, so it
/// reads `127.0.0.1:N`, `0.0.0.0:N` and `[::]:N` alike.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
fn websocket_port(stdout: &str) -> u16 {
    let line = stdout
        .lines()
        .find(|line| line.contains("WebSocket server listening"))
        .unwrap_or_else(|| panic!("no listening line:\n{stdout}"));
    let addr = &line[line.find("addr").expect("listen address")..];
    let colon = addr
        .char_indices()
        .find(|&(i, c)| c == ':' && addr[i + 1..].starts_with(|next: char| next.is_ascii_digit()))
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("no port in {line:?}"));
    addr[colon + 1..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .expect("listen port")
}

/// Send `request` over plain TCP to `addr` and split everything coppad
/// writes before it closes the connection into head and body.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
fn raw_http(addr: impl std::net::ToSocketAddrs, request: &str) -> (String, String) {
    use std::io::{Read, Write};

    let mut stream = std::net::TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(DEADLINE))
        .expect("set read timeout");
    stream.write_all(request.as_bytes()).expect("send request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the whole response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("no header terminator:\n{response}"));
    (head.to_string(), body.to_string())
}

/// A WebSocket-enabled `[host]` section on an OS-assigned port; `extra`
/// lines are appended to it.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
fn ws_host_toml(extra: &str) -> String {
    format!(
        "[host]\nwebsocket_enabled = true\nwebsocket_port = 0\n\
         websocket_token = \"{WS_TOKEN}\"\n\
         websocket_allowed_origins = [\"http://localhost:3000\"]\n{extra}"
    )
}

/// Shared event-loop modules must use the library tracing target on both sinks.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[tokio::test]
async fn shared_event_loop_log_targets() {
    use futures_util::{SinkExt, StreamExt};
    use std::io::Write;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;

    let dir = TempDir::new("shared-log-targets");
    dir.write(
        "station.toml",
        &ws_host_toml("vara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n"),
    );
    let (mut daemon, _) = start_until(
        dir.path(),
        &["--config", "station.toml"],
        &[("RUST_LOG", "info,coppad=debug,coppa_daemon=debug")],
        "Daemon ready",
    );
    let stdout = daemon.stdout();
    let port = websocket_port(&stdout);
    let command_addr = stdout
        .split_whitespace()
        .find_map(|field| field.strip_prefix("command_addr="))
        .expect("VARA command address")
        .to_string();
    let mut request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .expect("WebSocket request");
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {WS_TOKEN}").parse().expect("bearer header"),
    );
    let (mut socket, _) = timeout(DEADLINE, tokio_tungstenite::connect_async(request))
        .await
        .expect("WebSocket connect deadline")
        .expect("WebSocket connect");
    timeout(
        DEADLINE,
        socket.send(Message::text(r#"{"type":"log","enabled":true,"id":1}"#)),
    )
    .await
    .expect("log subscription deadline")
    .expect("subscribe to logs");
    let ack = timeout(DEADLINE, async {
        loop {
            let frame = socket
                .next()
                .await
                .expect("log acknowledgement frame")
                .expect("read log acknowledgement");
            let value: serde_json::Value =
                serde_json::from_str(frame.to_text().expect("ack text")).expect("ack JSON");
            if value["type"] == "ack" {
                break value;
            }
        }
    })
    .await
    .expect("log acknowledgement deadline");
    assert_eq!(ack, serde_json::json!({"type":"ack","id":1}));

    let mut command = std::net::TcpStream::connect(command_addr).expect("VARA command connect");
    command.write_all(b"LISTEN ON\r").expect("send LISTEN ON");
    let message = timeout(DEADLINE, async {
        loop {
            let frame = socket
                .next()
                .await
                .expect("log frame")
                .expect("read log frame");
            let value: serde_json::Value =
                serde_json::from_str(frame.to_text().expect("log text")).expect("log JSON");
            if value["type"] == "log"
                && value["message"]
                    .as_str()
                    .is_some_and(|text| text.contains("Listening for incoming connections"))
            {
                break value;
            }
        }
    })
    .await
    .expect("event-loop log deadline");
    assert_eq!(message["level"], "info");
    assert!(
        message["message"]
            .as_str()
            .expect("log message")
            .starts_with("coppa_daemon::event_loop:"),
        "{message}"
    );
    let deadline = Instant::now() + DEADLINE;
    while !daemon.stdout().contains("VARA command received") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let (stdout, stderr) = daemon.kill();
    assert!(
        stdout
            .lines()
            .any(|line| line.contains("DEBUG coppa_daemon::event_loop:")
                && line.contains("VARA command received")
                && line.contains("command=LISTEN ON")),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// COP-270: an authenticated WebSocket client on coppad's port, past its
/// `hello`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
async fn cop270_client(
    port: u16,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let mut request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .expect("WebSocket request");
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {WS_TOKEN}").parse().expect("bearer header"),
    );
    let (mut socket, _) = timeout(DEADLINE, tokio_tungstenite::connect_async(request))
        .await
        .expect("WebSocket connect deadline")
        .expect("WebSocket connect");
    assert_eq!(cop270_next(&mut socket, "hello").await["type"], "hello");
    socket
}

/// COP-270: the next message of type `kind` on `socket`, skipping others.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
async fn cop270_next(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    kind: &str,
) -> serde_json::Value {
    use futures_util::StreamExt;
    tokio::time::timeout(DEADLINE, async {
        loop {
            let frame = socket
                .next()
                .await
                .expect("a WebSocket frame")
                .expect("read a WebSocket frame");
            let Ok(text) = frame.to_text() else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(text).expect("JSON");
            if value["type"] == kind {
                break value;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind:?} message within {DEADLINE:?}"))
}

/// COP-270: the `status` reply coppad sends `socket`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
async fn cop270_status(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> serde_json::Value {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    socket
        .send(Message::text(r#"{"type":"status","id":2}"#))
        .await
        .expect("send status");
    cop270_next(socket, "status").await
}

/// COP-270 (scenario 2), through the real binary: `[host] listen_on_start =
/// true` with a callsign starts coppad listening with no host connected, and
/// a WebSocket `status` says so.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[tokio::test]
async fn listen_on_start_reports_listening_in_status() {
    let dir = TempDir::new("listen-on-start");
    dir.write(
        "station.toml",
        &format!(
            "{}\n[engine]\ncallsign = \"N0CALL\"\n",
            ws_host_toml("listen_on_start = true\n")
        ),
    );
    let (mut daemon, _) = start_until(
        dir.path(),
        &["--config", "station.toml"],
        &[],
        "Listening for incoming connections ([host] listen_on_start)",
    );
    let deadline = Instant::now() + DEADLINE;
    while !daemon.stdout().contains("WebSocket server listening") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let port = websocket_port(&daemon.stdout());
    let mut socket = cop270_client(port).await;
    let status = cop270_status(&mut socket).await;
    let (stdout, _) = daemon.kill();
    assert_eq!(status["listening"], true, "{status}");
    assert!(
        !stdout.contains("listen_on_start is on but no callsign is set"),
        "{stdout}"
    );
}

/// COP-270 (scenario 3), through the real binary: with the built-in
/// defaults a WebSocket `status` reports `"listening":false`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[tokio::test]
async fn websocket_status_reports_listening_off_by_default() {
    let dir = TempDir::new("listen-default-off");
    dir.write("station.toml", &ws_host_toml(""));
    let (mut daemon, _) = start_until_ready(dir.path(), &["--config", "station.toml"], &[]);
    let port = websocket_port(&daemon.stdout());
    let mut socket = cop270_client(port).await;
    let status = cop270_status(&mut socket).await;
    let (stdout, _) = daemon.kill();
    assert_eq!(status["listening"], false, "{status}");
    assert!(
        !stdout.contains("[host] listen_on_start"),
        "no listen_on_start log line by default:\n{stdout}"
    );
}

/// COP-270 (AC3), through the real binary: VARA `LISTEN ON` on the command
/// port reaches every WebSocket client as a `listening` push.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[tokio::test]
async fn websocket_clients_hear_a_vara_listen_change() {
    use std::io::Write;

    let dir = TempDir::new("listen-vara-push");
    dir.write(
        "station.toml",
        &ws_host_toml("vara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n"),
    );
    let (mut daemon, _) = start_until_ready(dir.path(), &["--config", "station.toml"], &[]);
    let stdout = daemon.stdout();
    let port = websocket_port(&stdout);
    let command_addr = stdout
        .split_whitespace()
        .find_map(|field| field.strip_prefix("command_addr="))
        .expect("VARA command address")
        .to_string();
    let mut first = cop270_client(port).await;
    let mut second = cop270_client(port).await;
    assert_eq!(cop270_status(&mut first).await["listening"], false);

    let mut command = std::net::TcpStream::connect(command_addr).expect("VARA command connect");
    command.write_all(b"LISTEN ON\r").expect("send LISTEN ON");
    let expected = serde_json::json!({"type":"listening","state":true});
    assert_eq!(cop270_next(&mut first, "listening").await, expected);
    assert_eq!(cop270_next(&mut second, "listening").await, expected);
    assert_eq!(cop270_status(&mut second).await["listening"], true);
    daemon.kill();
}

/// Kill `daemon` and assert the WebSocket token never reached its output.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
fn kill_without_leaking_the_token(daemon: &mut Daemon) {
    let (stdout, stderr) = daemon.kill();
    assert!(
        !stdout.contains(WS_TOKEN),
        "token leaked to stdout:\n{stdout}"
    );
    assert!(
        !stderr.contains(WS_TOKEN),
        "token leaked to stderr:\n{stderr}"
    );
}

/// COP-79, end to end through the real binary: a browser's plain `GET /` on
/// the WebSocket port gets the embedded operator page, with no token, and the
/// page carries no token. Compiled out under `cpal-backend` like the
/// handshake test above, so it runs under
/// `cargo test -p coppa-daemon --features websocket --test cli`.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn plain_get_root_serves_the_embedded_page() {
    let dir = TempDir::new("ws-page");
    dir.write("station.toml", &ws_host_toml(""));
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon ready");
    let port = websocket_port(&daemon.stdout());

    let (head, body) = raw_http(
        ("127.0.0.1", port),
        &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/html\r\n\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.contains("\r\nContent-Type: text/html; charset=utf-8"),
        "{head}"
    );
    assert!(
        body.contains("<title>Coppa operator dashboard</title>"),
        "{body}"
    );
    assert!(body.contains("/ws?token="), "the page upgrades at /ws");
    assert!(
        !body.contains(WS_TOKEN),
        "the page must never embed the token"
    );

    kill_without_leaking_the_token(&mut daemon);
}

/// COP-140, scenario "A monitor reads health", through the real binary: a
/// daemon that logged `Daemon ready` answers `GET /health` with 200 and
/// `{"status":"ok"}`, and `HEAD /health` with the same head and no body.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn a_ready_daemon_reports_ok_health() {
    let dir = TempDir::new("ws-health");
    dir.write("station.toml", &ws_host_toml(""));
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon ready");
    let port = websocket_port(&daemon.stdout());

    let (head, body) = raw_http(
        ("127.0.0.1", port),
        &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.contains("\r\nContent-Type: application/json\r\n"),
        "{head}"
    );
    assert!(head.contains("\r\nCache-Control: no-store\r\n"), "{head}");
    assert_eq!(body, "{\"status\":\"ok\"}\n");

    let (head_only, no_body) = raw_http(
        ("127.0.0.1", port),
        &format!("HEAD /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(head_only, head, "HEAD gets the GET head");
    assert_eq!(no_body, "", "HEAD gets no body");

    kill_without_leaking_the_token(&mut daemon);
}

/// COP-140: a daemon that logged `Daemon running degraded` (rigctld
/// unreachable) still answers 200, with `{"status":"degraded"}` and nothing
/// of the problem text.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn a_degraded_daemon_reports_degraded_health() {
    let dir = TempDir::new("ws-health-degraded");
    dir.write(
        "station.toml",
        &format!(
            "{}[radio]\nptt_method = \"rigctld\"\nrigctld_address = \"127.0.0.1:1\"\n",
            ws_host_toml("")
        ),
    );
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon running degraded");
    let port = websocket_port(&daemon.stdout());

    let (head, body) = raw_http(
        ("127.0.0.1", port),
        &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, "{\"status\":\"degraded\"}\n");
    assert!(!body.contains("rigctld") && !body.contains("127.0.0.1:1"));

    kill_without_leaking_the_token(&mut daemon);
}

/// A running daemon updates health when its PTT backend refuses key-down and
/// restores the startup verdict once key-down works again.
#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[test]
fn cop322_health_reports_keying_fault_and_recovers() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let rig_addr = listener.local_addr().unwrap();
    let refusing = Arc::new(AtomicBool::new(true));
    let stop = Arc::new(AtomicBool::new(false));
    let refusal = Arc::clone(&refusing);
    let shutdown = Arc::clone(&stop);
    let fake = std::thread::spawn(move || {
        while !shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .unwrap();
                    let mut writer = stream.try_clone().unwrap();
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                let answer =
                                    if line.trim() == "T 1" && refusal.load(Ordering::Relaxed) {
                                        "RPRT -1"
                                    } else {
                                        "RPRT 0"
                                    };
                                if writeln!(writer, "{answer}").is_err() {
                                    break;
                                }
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut =>
                            {
                                if shutdown.load(Ordering::Relaxed) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("fake rigctld accept: {e}"),
            }
        }
    });
    let dir = TempDir::new("cop322-health");
    dir.write("station.toml", &format!(
        "{}[engine]\ncallsign = \"N0CALL\"\n[radio]\nptt_method = \"rigctld\"\nrigctld_address = \"{rig_addr}\"\nptt_guardian = false\n",
        ws_host_toml("vara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n")
    ));
    let (mut daemon, _) = start_until(
        dir.path(),
        &["--config", "station.toml"],
        &[],
        "Daemon ready",
    );
    let stdout = daemon.stdout();
    let health_port = websocket_port(&stdout);
    let command_addr = stdout
        .split_whitespace()
        .find_map(|word| word.strip_prefix("command_addr="))
        .unwrap();
    let command = std::net::TcpStream::connect(command_addr).unwrap();
    command.set_read_timeout(Some(DEADLINE)).unwrap();
    let mut command = BufReader::new(command);
    let mut greeting = Vec::new();
    command.read_until(b'\r', &mut greeting).unwrap();
    let health = || {
        raw_http(
            ("127.0.0.1", health_port),
            &format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{health_port}\r\n\r\n"),
        )
        .1
    };
    assert_eq!(health(), "{\"status\":\"ok\"}\n");
    for attempt in 1..=4 {
        if attempt == 4 {
            refusing.store(false, Ordering::Relaxed);
        }
        command.get_mut().write_all(b"TUNE 0.2\rVERSION\r").unwrap();
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            command.read_until(b'\r', &mut line).unwrap();
            assert!(!line.is_empty(), "command port closed");
            let line = String::from_utf8_lossy(&line).trim().to_string();
            let is_version = line.starts_with("VERSION ");
            lines.push(line);
            if is_version {
                break;
            }
        }
        assert!(lines.iter().any(|line| line == "OK"), "{lines:?}");
        if attempt < 4 {
            assert!(!lines.iter().any(|line| line == "PTT ON"), "{lines:?}");
        } else {
            assert!(lines.iter().any(|line| line == "PTT ON"), "{lines:?}");
        }
        assert_eq!(
            health(),
            if attempt == 3 {
                "{\"status\":\"degraded\",\"fault\":\"ptt\"}\n"
            } else {
                "{\"status\":\"ok\"}\n"
            }
        );
    }
    kill_without_leaking_the_token(&mut daemon);
    stop.store(true, Ordering::Relaxed);
    fake.join().unwrap();
}

/// The value of `key=` in a startup summary line, up to the next space.
#[cfg(not(feature = "cpal-backend"))]
fn summary_field<'a>(line: &'a str, key: &str) -> &'a str {
    let marker = format!(" {key}=");
    let at = line
        .find(&marker)
        .unwrap_or_else(|| panic!("no {key} in {line:?}"));
    line[at + marker.len()..]
        .split_whitespace()
        .next()
        .unwrap_or_default()
}

/// The port of a `127.0.0.1:N` summary field, after checking it is loopback.
#[cfg(all(feature = "mdns", not(feature = "cpal-backend")))]
fn loopback_port(line: &str, key: &str) -> u16 {
    let value = summary_field(line, key);
    value
        .strip_prefix("127.0.0.1:")
        .unwrap_or_else(|| panic!("{key} is not on loopback: {line}"))
        .parse()
        .unwrap_or_else(|_| panic!("{key} has no port: {line}"))
}

/// COP-140, scenario "The daemon can be found", through the real binary: a
/// client on the network browses for `_coppa._tcp`, resolves `coppad.local`
/// to an address other hosts can use, and reads `/health` there. The client
/// is `mdns-sd` itself, because glibc resolves `.local` only with nss-mdns.
///
/// COP-303: this is the phone recipe. `websocket_bind_address = "0.0.0.0"`
/// puts the dashboard on the LAN while `bind_address` keeps the VARA-style
/// ports (and ARDOP and OFDM KISS, when built) on loopback. At the discovered
/// address the page loads and its `/ws` upgrade needs the token, while both
/// VARA ports refuse TCP there and still accept it through loopback.
#[cfg(all(feature = "mdns", not(feature = "cpal-backend")))]
#[test]
fn the_daemon_can_be_found_as_coppad_local() {
    use mdns_sd::{HostnameResolutionEvent, ServiceDaemon, ServiceEvent};

    // The page's origin as a phone's address bar shows it. Fixed, because
    // the allowlist is written before the OS assigns the port.
    const PHONE_ORIGIN: &str = "http://coppad.local:8400";
    let ardop = cfg!(feature = "ardop");
    let kiss = cfg!(feature = "kiss-tnc");
    let mut host = format!(
        "[engine]\ncallsign = \"N1CALL\"\n\
         [host]\nbind_address = \"127.0.0.1\"\n\
         vara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n\
         websocket_enabled = true\nwebsocket_bind_address = \"0.0.0.0\"\nwebsocket_port = 0\n\
         websocket_token = \"{WS_TOKEN}\"\n\
         websocket_allowed_origins = [\"{PHONE_ORIGIN}\"]\n\
         mdns_enabled = true\n"
    );
    if ardop {
        host.push_str("ardop_enabled = true\nardop_command_port = 0\nardop_data_port = 0\n");
    }
    if kiss {
        host.push_str("kiss_enabled = true\nkiss_port = 0\n");
    }
    let dir = TempDir::new("mdns");
    dir.write("station.toml", &host);
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[("NO_COLOR", "1")], "Daemon ready");
    let stdout = daemon.stdout();
    let port = websocket_port(&stdout);

    // The summary shows the split: WebSocket on the wildcard, everything
    // unauthenticated on loopback.
    let (_, listeners) = line_with(&stdout, "Host listeners");
    assert_eq!(summary_field(listeners, "bind_address"), "127.0.0.1");
    assert_eq!(
        summary_field(listeners, "websocket"),
        format!("0.0.0.0:{port}")
    );
    let vara_command = loopback_port(listeners, "vara_command");
    let vara_data = loopback_port(listeners, "vara_data");
    if ardop {
        loopback_port(listeners, "ardop_command");
        loopback_port(listeners, "ardop_data");
    } else {
        assert_eq!(summary_field(listeners, "ardop_command"), "not-built");
    }
    if kiss {
        loopback_port(listeners, "kiss");
    } else {
        assert_eq!(summary_field(listeners, "kiss"), "not-built");
    }
    // The LAN-facing WebSocket is still worth one exposure warning.
    let warnings: Vec<&str> = stdout
        .lines()
        .filter(|l| l.contains("accept connections from other hosts"))
        .collect();
    assert_eq!(warnings.len(), 1, "{stdout}");
    assert!(warnings[0].contains(" WARN "), "{}", warnings[0]);
    assert!(
        warnings[0].contains("for local host programs"),
        "{}",
        warnings[0]
    );

    let line = stdout
        .lines()
        .find(|l| l.contains("mDNS advertisement"))
        .unwrap_or_else(|| panic!("no mDNS advertisement line\n{stdout}"));
    assert!(line.contains("host=coppad.local."), "{line}");
    assert!(line.contains(&format!("port={port}")), "{line}");

    let client = ServiceDaemon::new().expect("start the mDNS client");
    let deadline = Instant::now() + Duration::from_secs(10);
    let browse = client.browse("_coppa._tcp.local.").expect("browse");
    let service = loop {
        match browse.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(ServiceEvent::ServiceResolved(service)) if service.get_port() == port => {
                break service;
            }
            Ok(_) => {}
            Err(e) => panic!("no _coppa._tcp service on port {port} resolved: {e}"),
        }
    };
    assert_eq!(service.get_fullname(), "coppad._coppa._tcp.local.");
    assert_eq!(service.get_hostname(), "coppad.local.");
    assert_eq!(service.get_property_val_str("health"), Some("/health"));
    let _ = client.stop_browse("_coppa._tcp.local.");

    let lookup = client
        .resolve_hostname("coppad.local.", Some(5000))
        .expect("resolve coppad.local.");
    let ip = loop {
        match lookup.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(HostnameResolutionEvent::AddressesFound(_, found)) => {
                if let Some(ip) = found
                    .iter()
                    .map(|a| a.to_ip_addr())
                    .find(|ip| ip.is_ipv4() && !ip.is_loopback())
                {
                    break ip;
                }
            }
            Ok(HostnameResolutionEvent::SearchTimeout(name)) => {
                panic!("{name} resolved to no non-loopback IPv4 address")
            }
            Ok(_) => {}
            Err(e) => panic!("coppad.local. did not resolve: {e}"),
        }
    };
    let _ = client.shutdown();

    let (head, body) = raw_http(
        (ip, port),
        &format!("GET /health HTTP/1.1\r\nHost: coppad.local:{port}\r\n\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, "{\"status\":\"ok\"}\n");

    // The phone's browser loads the dashboard...
    let (head, body) = raw_http(
        (ip, port),
        "GET / HTTP/1.1\r\nHost: coppad.local:8400\r\nAccept: text/html\r\n\r\n",
    );
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        body.contains("<title>Coppa operator dashboard</title>"),
        "{body}"
    );
    assert!(
        !body.contains(WS_TOKEN),
        "the page must never embed the token"
    );
    // ...and its /ws upgrade from that origin needs the token.
    let origin = format!("Origin: {PHONE_ORIGIN}");
    let bearer = format!("Authorization: Bearer {WS_TOKEN}");
    for (headers, expected) in [
        (vec![origin.clone(), bearer], "HTTP/1.1 101"),
        (vec![origin], "HTTP/1.1 401"),
    ] {
        let status = upgrade_status((ip, port), "coppad.local:8400", "/ws", &headers);
        assert!(
            status.starts_with(expected),
            "{headers:?}: expected {expected}, got {status:?}"
        );
    }

    // The host-program ports answer on loopback and refuse the LAN address.
    for (name, vara_port) in [("command", vara_command), ("data", vara_data)] {
        std::net::TcpStream::connect(("127.0.0.1", vara_port))
            .unwrap_or_else(|e| panic!("VARA {name} port refused loopback: {e}"));
        let lan = std::net::SocketAddr::new(ip, vara_port);
        match std::net::TcpStream::connect_timeout(&lan, DEADLINE) {
            Ok(_) => panic!("VARA {name} port accepted a connection at {lan}"),
            Err(e) => assert_eq!(
                e.kind(),
                std::io::ErrorKind::ConnectionRefused,
                "VARA {name} port at {lan}: {e}"
            ),
        }
    }

    kill_without_leaking_the_token(&mut daemon);
}

/// COP-140: `localhost` is a host name, so check_mdns cannot judge it; the
/// address it binds to is loopback, and startup stops there.
///
/// COP-303 (AC9): the message names the key WebSocket took its address from,
/// inherited `bind_address` or an explicit `websocket_bind_address`, with the
/// IP the host name bound to.
#[cfg(all(feature = "mdns", not(feature = "cpal-backend")))]
#[test]
fn a_localhost_bind_address_is_refused_after_binding() {
    for (extra, key) in [
        ("bind_address = \"localhost\"\n", "bind_address"),
        (
            "bind_address = \"0.0.0.0\"\nwebsocket_bind_address = \"localhost\"\n",
            "websocket_bind_address",
        ),
    ] {
        let (_, stderr) = run_startup_error(
            &ws_host_toml(&format!("{extra}mdns_enabled = true\n")),
            &format!(
                "[host] mdns_enabled = true needs a WebSocket bind address other hosts can \
                 reach, but {key} = \""
            ),
        );
        assert!(
            stderr.contains(&format!("{key} = \"127.0.0.1\""))
                || stderr.contains(&format!("{key} = \"::1\"")),
            "the message names the bound loopback address: {stderr}"
        );
        assert!(
            stderr.contains("Set websocket_bind_address = \"0.0.0.0\""),
            "{stderr}"
        );
    }
}

#[cfg(feature = "cpal-backend")]
#[test]
fn a_missing_named_input_device_is_a_startup_error() {
    run_startup_error(
        "[audio]\ninput_device = \"COP-32 no such input device\"\n",
        "audio input device \"COP-32 no such input device\" not found",
    );
}

#[cfg(feature = "cpal-backend")]
#[test]
fn a_missing_named_output_device_is_a_startup_error() {
    // No input name: the output name must be checked before the default
    // input device is opened, or a host without audio would report that
    // failure instead.
    run_startup_error(
        "[audio]\noutput_device = \"COP-32 no such output device\"\n",
        "audio output device \"COP-32 no such output device\" not found",
    );
}

#[cfg(feature = "cpal-backend")]
#[test]
fn a_missing_explicit_input_id_is_a_startup_error_before_ready() {
    let (stdout, stderr) = run_startup_error(
        "[audio]\ninput_device_id = \"alsa:cop-64-missing\"\n",
        "audio input device selection failed",
    );
    assert!(stdout.contains("input_device_id") || stderr.contains("input_device_id"));
    assert!(stdout.contains("alsa:cop-64-missing") || stderr.contains("alsa:cop-64-missing"));
    assert!(!stdout.contains("Daemon ready"));
}

/// An unreachable rigctld leaves the daemon running without PTT: it logs
/// ERROR and reports itself degraded instead of ready, and keeps running.
#[cfg(not(feature = "cpal-backend"))]
#[test]
fn an_unreachable_rigctld_is_reported_degraded_not_ready() {
    let dir = TempDir::new("run-rigctld");
    dir.write(
        "station.toml",
        "[radio]\nptt_method = \"rigctld\"\nrigctld_address = \"127.0.0.1:1\"\n",
    );
    let args = ["--config", "station.toml"];
    let (mut daemon, _) = start_until(dir.path(), &args, &[], "Daemon running degraded");
    assert!(
        daemon.try_exit().is_none(),
        "a degraded daemon keeps running"
    );
    let (stdout, _) = daemon.kill();
    assert!(!stdout.contains("Daemon ready"), "{stdout}");
    for marker in [
        "Failed to connect to rigctld",
        "Daemon running degraded",
        "no PTT: rigctld at 127.0.0.1:1 is unreachable",
    ] {
        let line = stdout
            .lines()
            .find(|l| l.contains(marker))
            .unwrap_or_else(|| panic!("no {marker:?} line\n{stdout}"));
        assert!(line.contains("ERROR"), "{line}");
    }
}

// --- startup summary (COP-50) ------------------------------------------------
//
// Just before `Daemon ready` (or `Daemon running degraded`), coppad states its
// host listeners, audio devices and PTT; its first line names the build.
// `NO_COLOR=1` keeps each field's key next to its `=`.

/// The first stdout line containing `marker`, and its index.
#[cfg(any(not(feature = "cpal-backend"), target_os = "linux"))]
fn line_with<'a>(stdout: &'a str, marker: &str) -> (usize, &'a str) {
    stdout
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains(marker))
        .unwrap_or_else(|| panic!("no {marker:?} line\n{stdout}"))
}

/// COP-50: the first line names the build, even when startup then fails.
#[test]
fn startup_line_states_version_git_sha_and_features() {
    let (stdout, _) = run_startup_error_with_env(
        "[audio]\nbuffer_size = 0\n",
        "[audio] buffer_size = 0 is not supported",
        &[("NO_COLOR", "1")],
    );
    let starting = stdout
        .lines()
        .find(|l| l.contains("Coppa Daemon starting"))
        .unwrap_or_else(|| panic!("no starting line\n{stdout}"));
    assert!(
        starting.contains(&format!("version=\"{}\"", env!("CARGO_PKG_VERSION"))),
        "{starting}"
    );
    assert!(
        starting.contains(&format!("git_sha=\"{}\"", env!("COPPA_GIT_SHA"))),
        "{starting}"
    );
    let mut built = Vec::new();
    for (name, on) in [
        ("ardop", cfg!(feature = "ardop")),
        ("cpal-backend", cfg!(feature = "cpal-backend")),
        ("gpio-ptt", cfg!(feature = "gpio-ptt")),
        ("kiss-tnc", cfg!(feature = "kiss-tnc")),
        ("mdns", cfg!(feature = "mdns")),
        ("serial-ptt", cfg!(feature = "serial-ptt")),
        ("tci", cfg!(feature = "tci")),
        ("websocket", cfg!(feature = "websocket")),
    ] {
        if on {
            built.push(name);
        }
    }
    let features = if built.is_empty() {
        "none".to_string()
    } else {
        built.join(",")
    };
    assert!(
        starting.contains(&format!("features={features}")),
        "{starting}"
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn startup_states_build_listeners_audio_and_ptt_before_ready() {
    let dir = TempDir::new("summary");
    dir.write(
        "station.toml",
        "[engine]\ncallsign = \"VK2ABC\"\n\
         [host]\nvara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n",
    );
    let (mut daemon, _) = start_until_ready(
        dir.path(),
        &["--config", "station.toml"],
        &[("NO_COLOR", "1")],
    );
    let (stdout, _) = daemon.kill();

    let (_, vara) = line_with(&stdout, "VARA TCP server listening");
    let command_addr = vara
        .split_whitespace()
        .find_map(|kv| kv.strip_prefix("command_addr="))
        .unwrap();
    let (host_at, host) = line_with(&stdout, "Host listeners");
    assert!(host.contains(" INFO "), "{host}");
    assert!(host.contains("bind_address=127.0.0.1"), "{host}");
    assert!(
        host.contains(&format!("vara_command={command_addr}")),
        "{host}"
    );
    let websocket = if cfg!(feature = "websocket") {
        "websocket=disabled"
    } else {
        "websocket=not-built"
    };
    assert!(host.contains(websocket), "{host}");
    assert!(
        !stdout.contains("accept connections from other hosts"),
        "{stdout}"
    );

    let (audio_at, audio) = line_with(&stdout, "Audio devices");
    assert!(
        audio.contains(" WARN ") && audio.contains("cpal-backend"),
        "{audio}"
    );

    let (ptt_at, ptt) = line_with(&stdout, "PTT method=");
    assert!(ptt.contains(" INFO "), "{ptt}");
    assert!(
        ptt.contains("method=\"none\" active=none state=\"not controlled\" guardian=\"not used\""),
        "{ptt}"
    );

    let (ready_at, _) = line_with(&stdout, "Daemon ready");
    assert!(
        host_at < audio_at && audio_at < ptt_at && ptt_at < ready_at,
        "{stdout}"
    );
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn the_default_config_states_that_nothing_is_listening() {
    let dir = TempDir::new("summary-default");
    let (mut daemon, _) = start_until_ready(dir.path(), &[], &[("NO_COLOR", "1")]);
    let (stdout, _) = daemon.kill();
    let (_, host) = line_with(&stdout, "Host listeners");
    assert!(
        host.contains("vara_command=disabled vara_data=disabled"),
        "{host}"
    );
    assert!(
        host.contains(if cfg!(feature = "kiss-tnc") {
            "kiss=disabled"
        } else {
            "kiss=not-built"
        }),
        "{host}"
    );
}

/// COP-50, and COP-303 (AC6, AC7): a legacy config whose only bind setting
/// is `bind_address = "0.0.0.0"` binds every enabled listener there,
/// WebSocket included, and logs the exposure warning once.
#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_non_loopback_bind_address_is_warned_about() {
    let mut toml = String::from(
        "[engine]\ncallsign = \"N1CALL\"\n\
         [host]\nbind_address = \"0.0.0.0\"\nvara_enabled = true\n\
         vara_command_port = 0\nvara_data_port = 0\n",
    );
    let mut enabled = vec!["vara_command", "vara_data"];
    if cfg!(feature = "ardop") {
        toml.push_str("ardop_enabled = true\nardop_command_port = 0\nardop_data_port = 0\n");
        enabled.extend(["ardop_command", "ardop_data"]);
    }
    if cfg!(feature = "kiss-tnc") {
        toml.push_str("kiss_enabled = true\nkiss_port = 0\n");
        enabled.push("kiss");
    }
    if cfg!(feature = "websocket") {
        toml.push_str(&format!(
            "websocket_enabled = true\nwebsocket_port = 0\nwebsocket_token = \"{WS_TOKEN}\"\n"
        ));
        enabled.push("websocket");
    }
    let dir = TempDir::new("summary-exposed");
    dir.write("station.toml", &toml);
    let (mut daemon, _) = start_until_ready(
        dir.path(),
        &["--config", "station.toml"],
        &[("NO_COLOR", "1")],
    );
    let (stdout, _) = daemon.kill();
    let (_, host) = line_with(&stdout, "Host listeners");
    assert_eq!(summary_field(host, "bind_address"), "0.0.0.0", "{host}");
    for key in enabled {
        assert!(
            summary_field(host, key).starts_with("0.0.0.0:"),
            "{key} is not on the shared wildcard: {host}"
        );
    }
    let warnings: Vec<&str> = stdout
        .lines()
        .filter(|l| l.contains("accept connections from other hosts"))
        .collect();
    assert_eq!(warnings.len(), 1, "{stdout}");
    assert!(warnings[0].contains(" WARN "), "{}", warnings[0]);
    assert!(
        warnings[0].contains("bind_address=0.0.0.0"),
        "{}",
        warnings[0]
    );
}

#[cfg(not(feature = "websocket"))]
#[test]
fn websocket_enabled_without_the_websocket_feature_is_a_startup_error() {
    run_startup_error(
        &format!("[host]\nwebsocket_enabled = true\nwebsocket_token = \"{WS_TOKEN}\"\n"),
        "[host] websocket_enabled = true is set, but this coppad was built without the \
         websocket feature",
    );
}

/// A fake rigctld that accepts connections and answers every command
/// `RPRT -1`, like a rig that refuses CAT PTT.
#[cfg(not(feature = "cpal-backend"))]
fn refusing_rigctld() -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake rigctld");
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            std::thread::spawn(move || {
                let mut writer = stream.try_clone().unwrap();
                for line in BufReader::new(stream).lines() {
                    if line.is_err() || writeln!(writer, "RPRT -1").is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

#[cfg(not(feature = "cpal-backend"))]
#[test]
fn a_rigctld_that_refuses_ptt_is_reported_degraded_not_ready() {
    let dir = TempDir::new("summary-refused");
    dir.write(
        "station.toml",
        &format!(
            "[radio]\nptt_method = \"rigctld\"\nrigctld_address = \"{}\"\nptt_guardian = false\n",
            refusing_rigctld()
        ),
    );
    let (mut daemon, _) = start_until(
        dir.path(),
        &["--config", "station.toml"],
        &[("NO_COLOR", "1")],
        "Daemon running degraded",
    );
    let (stdout, _) = daemon.kill();
    assert!(!stdout.contains("Daemon ready"), "{stdout}");
    let (_, degraded) = line_with(&stdout, "Daemon running degraded");
    assert!(
        degraded.contains("PTT release at startup failed: rigctld set_ptt failed: RPRT -1"),
        "{degraded}"
    );
    let (_, ptt) = line_with(&stdout, "PTT method=");
    assert!(ptt.contains(" WARN "), "{ptt}");
    assert!(ptt.contains("active=rigctld"), "{ptt}");
    assert!(
        ptt.contains("state=\"release failed: rigctld set_ptt failed: RPRT -1\""),
        "{ptt}"
    );
    assert!(
        ptt.contains("guardian=\"off ([radio] ptt_guardian = false)\""),
        "{ptt}"
    );
}

/// A cpal build reaches readiness on Linux with ALSA pointed at its `null`
/// PCM, so this test runs where CI's full suite runs (`cpal-backend`).
#[cfg(all(feature = "cpal-backend", target_os = "linux"))]
#[test]
fn startup_names_the_audio_devices_it_opened() {
    let dir = TempDir::new("summary-cpal");
    let conf = dir.write(
        "asound.conf",
        "pcm.!default { type null }\n\
         pcm.null { type null hint { show on description \"Discard all samples\" } }\n",
    );
    dir.write("station.toml", "[audio]\ninput_device = \"discard\"\n");
    let (mut daemon, _) = start_until_ready(
        dir.path(),
        &["--config", "station.toml"],
        &[
            ("NO_COLOR", "1"),
            ("ALSA_CONFIG_PATH", conf.to_str().unwrap()),
        ],
    );
    let (stdout, _) = daemon.kill();
    let (_, audio) = line_with(&stdout, "Audio devices");
    assert!(audio.contains(" INFO "), "{audio}");
    assert!(
        audio.contains("input=\"Discard all samples (alsa:null)\""),
        "{audio}"
    );
    assert!(
        audio.contains("output=\"Default Audio Device (alsa:default)\""),
        "{audio}"
    );
    assert!(audio.contains("input_hardware_rate="), "{audio}");
    assert!(audio.contains("output_hardware_rate="), "{audio}");
    assert!(audio.contains("engine_rate=48000"), "{audio}");
    let (_, input) = line_with(&stdout, "Audio input started");
    assert!(input.contains("Discard all samples (alsa:null)"), "{input}");
    assert!(
        input.contains("hardware_rate=") && input.contains("engine_rate=48000"),
        "{input}"
    );
}

// ── COP-85: instance names ──────────────────────────────────────────────

/// Two instances started from one directory each find their own
/// `coppad-NAME.toml` and prefix every line they log with `[NAME] `.
#[cfg(not(feature = "cpal-backend"))]
#[test]
fn two_instances_find_their_own_files_and_prefix_their_logs() {
    let dir = TempDir::new("instances");
    for (name, call) in [("a", "N1AAA"), ("b", "N1BBB")] {
        dir.write(
            &format!("coppad-{name}.toml"),
            &format!(
                "[host]\nvara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\n\
                 [engine]\ncallsign = \"{call}\"\n"
            ),
        );
    }
    let env = [("NO_COLOR", "1")];
    let (mut a, _) = start_until_ready(dir.path(), &["--instance", "a"], &env);
    let (mut b, _) = start_until_ready(dir.path(), &["--instance", "b"], &env);
    for (daemon, name) in [(&mut a, "a"), (&mut b, "b")] {
        let (stdout, stderr) = daemon.kill();
        assert!(
            stdout.contains(&format!("Using configuration file path=coppad-{name}.toml")),
            "{stdout}\n{stderr}"
        );
        assert!(stdout.contains("Daemon ready"), "{stdout}");
        let prefix = format!("[{name}] ");
        for line in stdout.lines().filter(|line| !line.is_empty()) {
            assert!(
                line.starts_with(&prefix),
                "{line:?} lacks {prefix:?}\n{stdout}"
            );
        }
    }
}

#[test]
fn check_with_an_instance_checks_that_instances_file() {
    let dir = dir_with_malformed_default();
    dir.write("coppad-a.toml", "[engine]\ncallsign = \"N1AAA\"\n");
    let stdout = run_ok(dir.path(), &["--instance", "a", "--check"]);
    assert!(
        stdout.starts_with("Using configuration file coppad-a.toml\n"),
        "{stdout}"
    );
}

#[test]
fn an_invalid_instance_name_exits_2() {
    let dir = dir_with_malformed_default();
    let stderr = run_usage_error(dir.path(), &["--instance", "hf_1"]);
    assert!(
        stderr.contains(
            "invalid value 'hf_1' for '--instance <NAME>': use 1 to 32 letters, digits and \
             hyphens, not starting or ending with a hyphen"
        ),
        "{stderr}"
    );
}

// ── COP-138: KISS datagram interface ───────────────────────────────────

#[cfg(not(feature = "kiss-tnc"))]
#[test]
fn kiss_enabled_without_the_kiss_tnc_feature_is_a_startup_error() {
    run_startup_error(
        "[host]\nkiss_enabled = true\n",
        "[host] kiss_enabled = true is set, but this coppad was built without the kiss-tnc feature",
    );
}

#[cfg(all(feature = "kiss-tnc", not(feature = "cpal-backend")))]
#[test]
fn the_kiss_listener_is_reported_at_startup() {
    let dir = TempDir::new("kiss-summary");
    dir.write(
        "station.toml",
        "[engine]\ncallsign = \"N1CALL\"\n[host]\nkiss_enabled = true\nkiss_port = 0\n",
    );
    let (mut daemon, _) = start_until_ready(
        dir.path(),
        &["--config", "station.toml"],
        &[("NO_COLOR", "1")],
    );
    let (stdout, _) = daemon.kill();
    let (kiss_at, _) = line_with(&stdout, "KISS datagram interface listening");
    let (_, host) = line_with(&stdout, "Host listeners");
    let (ready_at, _) = line_with(&stdout, "Daemon ready");
    assert!(host.contains("kiss=127.0.0.1:"), "{host}");
    assert!(kiss_at < ready_at);
}

#[cfg(feature = "kiss-tnc")]
#[test]
fn a_taken_kiss_datagram_port_is_a_startup_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    run_startup_error(
        &format!(
            "[host]\nkiss_enabled = true\nkiss_port = {}\n",
            listener.local_addr().unwrap().port()
        ),
        "failed to bind the KISS datagram port to 127.0.0.1:",
    );
}

#[test]
fn an_overlong_narrow_key_up_is_a_startup_error() {
    let (_, stderr) = run_startup_error(
        "[engine]\nprofile = \"HF_NARROW\"\n[radio]\nptt_pre_delay_ms = 3000\nmax_tx_duration_s = 10\n",
        "[engine] profile = \"HF_NARROW\": its shortest speed level 1 frame keys the transmitter for 10.13 s",
    );
    assert!(stderr.contains("[radio] max_tx_duration_s = 10"));
}

#[cfg(all(feature = "websocket", not(feature = "cpal-backend")))]
#[tokio::test]
async fn cop357_daemon_status_uses_configured_profile() {
    for (profile, expected) in [("HF_NARROW", 575), ("HF_STANDARD", 1500)] {
        let dir = TempDir::new("cop357-status");
        dir.write(
            "station.toml",
            &format!("[engine]\nprofile = \"{profile}\"\n{}", ws_host_toml("")),
        );
        let (mut daemon, _) = start_until_ready(dir.path(), &["--config", "station.toml"], &[]);
        let port = websocket_port(&daemon.stdout());
        let mut socket = cop270_client(port).await;
        assert_eq!(cop270_status(&mut socket).await["tune_single_hz"], expected);
        daemon.kill();
    }
}
