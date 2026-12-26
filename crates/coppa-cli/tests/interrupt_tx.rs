#![cfg(all(target_os = "linux", feature = "cpal-backend"))]
mod common;
use common::{coppa_command, Scratch};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Rig {
    address: String,
    commands: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Rig {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&commands);
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) != 0 {
                recorded.lock().unwrap().push(line.trim().to_string());
                stream.write_all(b"RPRT 0\n").unwrap();
                line.clear();
            }
        });
        Self {
            address,
            commands,
            thread: Some(thread),
        }
    }
    fn wait_for(&self, command: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if self.commands.lock().unwrap().iter().any(|c| c == command) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("missing {command}: {:?}", self.commands.lock().unwrap());
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn check(args: &[&str]) {
    let rig = Rig::start();
    let scratch = Scratch::new();
    std::fs::write(scratch.0.join(".asoundrc"), "pcm.!default { type null }\n").unwrap();
    let mut command = coppa_command();
    command
        .env("HOME", &scratch.0)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command.args(args).args([
        "--ptt",
        "rigctld",
        "--rigctld",
        &rig.address,
        "--ptt-lead-ms",
        "8000",
    ]);
    let mut child = Process(command.spawn().unwrap());
    rig.wait_for("T 1");
    let status = std::process::Command::new("kill")
        .args(["-HUP", &child.0.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "process did not exit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(!exit.success(), "SIGHUP must exit non-zero");
    rig.wait_for("T 0");
    let commands = rig.commands.lock().unwrap();
    assert!(
        commands.iter().position(|c| c == "T 0").unwrap()
            > commands.iter().position(|c| c == "T 1").unwrap(),
        "{commands:?}"
    );
}
#[test]
fn sighup_during_tx_releases_ptt() {
    check(&["tx", "CQ TEST"]);
}
#[test]
fn sighup_during_tune_releases_ptt() {
    check(&["tune", "--duration", "30"]);
}
