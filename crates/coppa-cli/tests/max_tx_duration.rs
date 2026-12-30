//! COP-333: reject unsafe live key-downs before contacting rigctld.
mod common;
use common::{coppa_command, Scratch};
use std::net::TcpListener;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn config(scratch: &Scratch, radio: &str) -> String {
    let path = scratch.0.join("coppad.toml");
    std::fs::write(&path, format!("[radio]\n{radio}")).unwrap();
    path.to_string_lossy().into_owned()
}

fn refused(scratch: &Scratch, global: &[&str], env: &[(&str, &str)], command: &[&str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    std::fs::write(scratch.0.join(".asoundrc"), "pcm.!default { type null }\n").unwrap();
    let mut coppa = coppa_command();
    coppa
        .current_dir(&scratch.0)
        .env("HOME", &scratch.0)
        .envs(env.iter().copied())
        .args(global)
        .args(command)
        .args(["--ptt", "rigctld", "--rigctld", &address])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = coppa.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("coppa did not refuse {command:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{command:?}: {stderr}");
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "connected to rigctld: {stderr}"
    );
    stderr
}

const COMMANDS: [&[&str]; 2] = [&["tx", "CQ TEST"], &["tune", "-d", "1"]];

#[test]
fn a_limit_outside_1_to_3600_is_refused_before_rigctld() {
    for command in COMMANDS {
        for value in [0, 3601] {
            let scratch = Scratch::new();
            let path = config(&scratch, &format!("max_tx_duration_s = {value}\n"));
            let stderr = refused(&scratch, &["--config", &path], &[], command);
            assert!(stderr.contains(&format!("Error: max TX duration of {value} s from [radio] max_tx_duration_s in {path} is outside 1-3600 s, the range coppad accepts")), "{stderr}");
        }
    }
}

#[test]
fn delays_that_fill_the_limit_are_refused_naming_each_source() {
    for command in COMMANDS {
        let scratch = Scratch::new();
        let path = config(
            &scratch,
            "ptt_pre_delay_ms = 5000\nptt_tail_delay_ms = 5000\nmax_tx_duration_s = 10\n",
        );
        let stderr = refused(&scratch, &["--config", &path], &[], command);
        assert!(stderr.contains(&format!("Error: PTT lead 5000 ms ([radio] ptt_pre_delay_ms in {path}) + tail 5000 ms ([radio] ptt_tail_delay_ms in {path}) = 10000 ms must be less than the 10 s max TX duration ([radio] max_tx_duration_s in {path}): coppa would hold PTT with no audio for the whole limit")), "{stderr}");
        let scratch = Scratch::new();
        let path = config(&scratch, "max_tx_duration_s = 10\n");
        let mut args = command.to_vec();
        args.extend(["--ptt-lead-ms", "5000"]);
        let stderr = refused(
            &scratch,
            &["--config", &path],
            &[("COPPA_PTT_TAIL_MS", "5000")],
            &args,
        );
        assert!(stderr.contains(&format!("PTT lead 5000 ms (--ptt-lead-ms) + tail 5000 ms (COPPA_PTT_TAIL_MS) = 10000 ms must be less than the 10 s max TX duration ([radio] max_tx_duration_s in {path})")), "{stderr}");
    }
}

#[test]
fn a_transmission_longer_than_the_limit_is_refused_before_rigctld() {
    for (duration, total) in [
        ("60", "60.25 s (0.05 s lead + 60.00 s audio + 0.20 s tail)"),
        (
            "29.76",
            "30.01 s (0.05 s lead + 29.76 s audio + 0.20 s tail)",
        ),
    ] {
        let scratch = Scratch::new();
        let stderr = refused(&scratch, &[], &[], &["tune", "-d", duration]);
        assert!(stderr.contains(&format!("Error: coppa would key PTT for {total}, more than the 30 s max TX duration (default): raise [radio] max_tx_duration_s or shorten the transmission")), "{stderr}");
    }
    let scratch = Scratch::new();
    let path = config(&scratch, "max_tx_duration_s = 1\n");
    let stderr = refused(&scratch, &["--config", &path], &[], &["tx", "CQ TEST"]);
    assert!(stderr.contains("Error: coppa would key PTT for ") && stderr.contains(&format!("more than the 1 s max TX duration ([radio] max_tx_duration_s in {path}): raise [radio] max_tx_duration_s or shorten the transmission")), "{stderr}");
}

#[test]
fn wav_rendering_ignores_the_limit() {
    for (radio, command) in [
        ("max_tx_duration_s = 0\n", vec!["tx", "hi"]),
        ("", vec!["tune", "-d", "60"]),
    ] {
        let scratch = Scratch::new();
        let path = config(&scratch, radio);
        let wav = scratch.0.join("output.wav");
        let output = coppa_command()
            .args(["--config", &path])
            .args(command)
            .args(["-o", wav.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(std::fs::metadata(wav).unwrap().len() > 44);
    }
}

#[test]
fn verbose_names_the_limit_and_its_source() {
    let scratch = Scratch::new();
    let path = config(&scratch, "max_tx_duration_s = 5\n");
    let stderr = refused(
        &scratch,
        &["-v", "--config", &path],
        &[],
        &["tune", "-d", "1", "--ptt-lead-ms", "45000"],
    );
    assert!(
        stderr.contains(&format!(
            "[verbose] Max TX duration: 5 s ([radio] max_tx_duration_s in {path})"
        )),
        "{stderr}"
    );
    let scratch = Scratch::new();
    let stderr = refused(
        &scratch,
        &["-v"],
        &[],
        &["tune", "-d", "1", "--ptt-lead-ms", "45000"],
    );
    assert!(
        stderr.contains("[verbose] Max TX duration: 30 s (default)"),
        "{stderr}"
    );
}
