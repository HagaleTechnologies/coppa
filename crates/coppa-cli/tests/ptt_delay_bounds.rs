//! COP-334: `coppa tx` and `coppa tune` refuse a PTT lead or tail above
//! 5000 ms, whether it comes from coppad.toml, a `COPPA_*` variable or a
//! flag, before they contact rigctld or key. `-o` rendering emits no RF and
//! ignores both delays.
mod common;

use common::{coppa_command, Scratch};
use std::net::TcpListener;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Where one delay of 45000 ms comes from in a run.
struct Delay {
    /// Global arguments, before the subcommand (`--config PATH`).
    global: Vec<String>,
    env: Vec<(&'static str, String)>,
    /// Subcommand arguments (`--ptt-lead-ms 45000`).
    args: Vec<String>,
    /// The name the refusal prints for this source.
    name: String,
}

/// The lead (`lead`) or the tail set to `value` from `source` (`"file"`,
/// `"env"` or `"flag"`). A file source writes `SCRATCH/coppad.toml`.
fn delay(scratch: &Scratch, lead: bool, source: &str, value: u64) -> Delay {
    let (key, var, flag) = if lead {
        ("ptt_pre_delay_ms", "COPPA_PTT_LEAD_MS", "--ptt-lead-ms")
    } else {
        ("ptt_tail_delay_ms", "COPPA_PTT_TAIL_MS", "--ptt-tail-ms")
    };
    let mut delay = Delay {
        global: Vec::new(),
        env: Vec::new(),
        args: Vec::new(),
        name: String::new(),
    };
    match source {
        "file" => {
            let path = scratch.0.join("coppad.toml");
            std::fs::write(&path, format!("[radio]\n{key} = {value}\n")).unwrap();
            let path = path.to_str().unwrap().to_owned();
            delay.name = format!("[radio] {key} in {path}");
            delay.global = vec!["--config".into(), path];
        }
        "env" => {
            delay.env = vec![(var, value.to_string())];
            delay.name = var.into();
        }
        "flag" => {
            delay.args = vec![flag.into(), value.to_string()];
            delay.name = flag.into();
        }
        _ => unreachable!("{source}"),
    }
    delay
}

fn refusal_line(lead: bool, value: u64, name: &str) -> String {
    let which = if lead { "lead" } else { "tail" };
    format!(
        "Error: PTT {which} of {value} ms from {name} is outside 0-5000 ms: coppa would hold PTT with no audio for the whole {which}"
    )
}

/// Runs `coppa GLOBAL COMMAND... --ptt rigctld --rigctld ADDR` live, with a
/// loopback listener standing in for rigctld, asserts that it exited 1
/// without ever connecting, and returns its stderr.
fn refused(scratch: &Scratch, delay: &Delay, command: &[&str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    // A regression in a cpal-backend build must not reach a real sound card.
    std::fs::write(scratch.0.join(".asoundrc"), "pcm.!default { type null }\n").unwrap();
    let mut coppa = coppa_command();
    coppa
        .current_dir(&scratch.0)
        .env("HOME", &scratch.0)
        .envs(delay.env.clone())
        .args(&delay.global)
        .args(command)
        .args(&delay.args)
        .args(["--ptt", "rigctld", "--rigctld", &address])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = coppa.spawn().expect("spawn coppa");
    // A regression keys and sits in a 45 s lead: turn that hang into a
    // failure instead of waiting it out.
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("coppa did not refuse {command:?} with {}", delay.name);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{command:?}: {stderr}");
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "{command:?} with {} connected to rigctld: {stderr}",
        delay.name
    );
    stderr
}

const COMMANDS: [&[&str]; 2] = [&["tx", "CQ TEST"], &["tune", "-d", "1"]];

#[test]
fn a_file_lead_over_the_ceiling_is_refused_before_rigctld() {
    for command in COMMANDS {
        let scratch = Scratch::new();
        let delay = delay(&scratch, true, "file", 45_000);
        let stderr = refused(&scratch, &delay, command);
        let line = refusal_line(true, 45_000, &delay.name);
        assert!(stderr.contains(&line), "{command:?}: {stderr}");
    }
}

#[test]
fn a_flag_or_environment_lead_over_the_ceiling_is_refused_by_name() {
    for command in COMMANDS {
        for (source, name) in [("env", "COPPA_PTT_LEAD_MS"), ("flag", "--ptt-lead-ms")] {
            let scratch = Scratch::new();
            let delay = delay(&scratch, true, source, 45_000);
            let stderr = refused(&scratch, &delay, command);
            let line = refusal_line(true, 45_000, name);
            assert!(stderr.contains(&line), "{command:?}: {stderr}");
        }
    }
}

#[test]
fn a_tail_over_the_ceiling_is_refused_before_rigctld() {
    for command in COMMANDS {
        for source in ["file", "env", "flag"] {
            let scratch = Scratch::new();
            let delay = delay(&scratch, false, source, 45_000);
            let stderr = refused(&scratch, &delay, command);
            let line = refusal_line(false, 45_000, &delay.name);
            assert!(stderr.contains(&line), "{command:?}: {stderr}");
        }
    }
}

#[test]
fn wav_rendering_ignores_the_ptt_delays() {
    for (command, wav) in [
        (&["tx", "hi", "-o", "x.wav"][..], "x.wav"),
        (&["tune", "-d", "1", "-o", "t.wav"], "t.wav"),
    ] {
        for lead in [true, false] {
            for source in ["file", "env", "flag"] {
                let scratch = Scratch::new();
                let delay = delay(&scratch, lead, source, 45_000);
                let output = coppa_command()
                    .current_dir(&scratch.0)
                    .envs(delay.env.clone())
                    .args(&delay.global)
                    .args(command)
                    .args(&delay.args)
                    .output()
                    .expect("run coppa");
                assert!(
                    output.status.success(),
                    "{command:?} with {}: {}",
                    delay.name,
                    String::from_utf8_lossy(&output.stderr)
                );
                let written = std::fs::metadata(scratch.0.join(wav)).expect("WAV written");
                assert!(written.len() > 0, "{command:?} with {}", delay.name);
            }
        }
    }
}
