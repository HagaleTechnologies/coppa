//! COP-31: out-of-process PTT guardian. `coppad` re-spawns itself as
//! `coppad --ptt-guardian <method> --guardian-rigctld-address <addr>
//! [--guardian-ptt-invert]` and writes one byte per PTT transition to the
//! guardian's stdin: `K` before keying, `R` after a successful unkey. When
//! stdin reaches EOF (the daemon exited, however it died) and the last report
//! was `K`, the guardian releases PTT through its own rigctld connection, GPIO
//! pin or CM108 hidraw node. Serial PTT is excluded: `serialport` opens
//! exclusively and Linux asserts DTR and RTS on open, so a reopen would briefly key
//! the rig it means to release.
//!
//! COP-52: the guardian is told `[radio] ptt_invert` (`--guardian-ptt-invert`),
//! because releasing an active-low line means driving it high: a guardian
//! that assumed active-high would "release" an inverted rig by keying it. A
//! CM108 latches its pin until the next report, so closing the device never
//! unkeys it; the guardian must write the RX report.
//!
//! The daemon side ([`PttGuardian`]) is told about PTT only from
//! `EventLoop::set_ptt` (`K`) and `EventLoop::release_ptt_backend` (`R`), the
//! RX path `set_ptt(false)` and the running loop's retries of a refused
//! release share (COP-316), so `R` follows the first release the backend
//! accepts. The exit-only `release_ptt_for_forced_exit` reports too, and a
//! new direct `self.ptt.set_ptt` call elsewhere must as well. What releases
//! PTT in each situation: `docs/OPERATING.md`, "PTT safety when coppad stops".

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use coppa_radio::{PttControl, PttState};

use crate::config::{PttConfig, RadioConfig};

/// Report byte: the daemon is about to key PTT.
pub const KEYED: u8 = b'K';
/// Report byte: the daemon has released PTT successfully.
pub const RELEASED: u8 = b'R';
/// How many times the guardian tries to release PTT before giving up.
pub const RELEASE_ATTEMPTS: u32 = 5;
/// Pause between release attempts.
pub const RELEASE_RETRY: Duration = Duration::from_millis(200);

/// How a guardian's watch ended.
#[derive(Debug)]
pub enum Outcome {
    /// The daemon exited with PTT released (or never keyed): nothing to do.
    ExitedUnkeyed,
    /// The daemon exited keyed and the guardian released PTT.
    Released,
    /// The daemon exited keyed and every release attempt failed.
    ReleaseFailed(anyhow::Error),
}

/// Guardian side: read reports until EOF or a read error (either means the
/// daemon is gone), then, if the last known state was keyed, call `release`
/// up to [`RELEASE_ATTEMPTS`] times, `retry` apart. Unknown bytes are
/// ignored. `release` is never called when the daemon exited unkeyed.
pub fn watch(
    mut input: impl Read,
    retry: Duration,
    mut release: impl FnMut() -> anyhow::Result<()>,
) -> Outcome {
    let mut keyed = false;
    let mut buf = [0u8; 64];
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &byte in &buf[..n] {
                    match byte {
                        KEYED => keyed = true,
                        RELEASED => keyed = false,
                        _ => {}
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if !keyed {
        return Outcome::ExitedUnkeyed;
    }
    let mut last_err = None;
    for attempt in 1..=RELEASE_ATTEMPTS {
        match release() {
            Ok(()) => return Outcome::Released,
            Err(e) => {
                tracing::debug!(attempt, error = %e, "PTT release attempt failed");
                last_err = Some(e);
                if attempt < RELEASE_ATTEMPTS {
                    std::thread::sleep(retry);
                }
            }
        }
    }
    Outcome::ReleaseFailed(last_err.unwrap_or_else(|| anyhow::anyhow!("no release attempted")))
}

/// Open a fresh backend for `ptt` and send RX. `inverted` is
/// `[radio] ptt_invert`, so a GPIO or CM108 release drives the line to its
/// real RX level.
///
/// Deliberately separate from `EventLoop::create_ptt`: that one falls back
/// to `NullPtt` when rigctld is unreachable, while the guardian must see
/// that as a failure and retry.
pub fn release_once(ptt: &PttConfig, rigctld_address: &str, inverted: bool) -> anyhow::Result<()> {
    match ptt {
        PttConfig::Rigctld => {
            // Bound TCP establishment per resolved address, as reconnect does.
            // Hostname resolution itself still uses the system resolver.
            let mut client = coppa_radio::rigctld::RigctldClient::connect_timeout(
                rigctld_address,
                Duration::from_secs(2),
            )?;
            PttControl::set_ptt(&mut client, PttState::Rx)
        }
        PttConfig::Gpio { line } => {
            #[cfg(all(feature = "gpio-ptt", target_os = "linux"))]
            {
                // COP-85: the guardian's own consumer label, so `gpioinfo`
                // tells it apart from the daemon.
                let mut gpio = crate::event_loop::open_gpio_ptt(line, inverted, "coppad-guardian")?;
                gpio.set_ptt(PttState::Rx)
            }
            #[cfg(not(all(feature = "gpio-ptt", target_os = "linux")))]
            {
                let _ = inverted;
                anyhow::bail!(
                    "GPIO line {line}: PTT method 'gpio' requires coppad to be built with \
                     --features gpio-ptt, on Linux"
                )
            }
        }
        PttConfig::Cm108 { device, gpio } => {
            #[cfg(target_os = "linux")]
            {
                let mut cm108 = coppa_radio::ptt_cm108::Cm108Ptt::open(device, *gpio, inverted)?;
                cm108.set_ptt(PttState::Rx)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (gpio, inverted);
                anyhow::bail!(
                    "CM108 device {device}: PTT method 'cm108' is only available on Linux"
                )
            }
        }
        other => anyhow::bail!("the PTT guardian does not handle PTT method {other:?}"),
    }
}

/// Whether the daemon should run a guardian: `[radio] ptt_guardian` is set
/// and the backend is a connected rigctld client, a GPIO pin or a CM108
/// hidraw node. A rigctld that was unreachable at startup left `NullPtt`,
/// which has nothing to guard; serial and TCI are excluded (see the module docs).
pub fn ptt_guardian_eligible(radio: &RadioConfig, backend_is_rigctld: bool) -> bool {
    if !radio.ptt_guardian {
        return false;
    }
    match radio.ptt_config() {
        Ok(PttConfig::Rigctld) => backend_is_rigctld,
        Ok(PttConfig::Gpio { .. } | PttConfig::Cm108 { .. }) => true,
        _ => false,
    }
}

/// COP-85: Windows `CREATE_NEW_PROCESS_GROUP` process creation flag. A new
/// process group does not receive the console's Ctrl-C, the Windows
/// counterpart of Unix's `process_group(0)`.
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// COP-85: the guardian's command line after the program name: the method,
/// the rigctld address, `--guardian-ptt-invert` when `[radio] ptt_invert` is
/// set (COP-52), and the instance name.
pub fn guardian_args(radio: &RadioConfig, instance: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "--ptt-guardian".to_string(),
        radio.ptt_method.clone(),
        "--guardian-rigctld-address".to_string(),
        radio.rigctld_address.clone(),
    ];
    if radio.ptt_invert {
        args.push("--guardian-ptt-invert".to_string());
    }
    if let Some(name) = instance {
        args.extend(["--instance".to_string(), name.to_string()]);
    }
    args
}

/// Daemon side of the guardian: the pipe to its stdin, and the child itself.
pub struct PttGuardian {
    link: Option<Box<dyn Write + Send>>,
    child: Option<Child>,
}

impl PttGuardian {
    /// Start `coppad --ptt-guardian …` for `radio`, in its own process
    /// group, so a signal to the daemon's group (Unix) or a console Ctrl-C to
    /// the daemon (Windows, COP-85) does not reach it. Its stdout and stderr
    /// are inherited, so its log lines land with the daemon's.
    ///
    /// COP-85: for `coppad --instance NAME`, the guardian gets the same
    /// `--instance`, so its log lines carry the same prefix.
    pub fn spawn(radio: &RadioConfig, instance: Option<&str>) -> io::Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(guardian_args(radio, instance))
            .stdin(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NEW_PROCESS_GROUP);
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("guardian stdin was not piped"))?;
        Ok(Self {
            link: Some(Box::new(stdin)),
            child: Some(child),
        })
    }

    /// A guardian reporting into `writer`, with no child process.
    #[cfg(test)]
    pub fn from_writer(writer: Box<dyn Write + Send>) -> Self {
        Self {
            link: Some(writer),
            child: None,
        }
    }

    /// The guardian's process id, if it is a real child process.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Report a PTT transition: `K` when `keyed`, `R` otherwise. A failed
    /// write means the guardian is gone; it is logged once and reporting
    /// stops (no respawn).
    pub fn report(&mut self, keyed: bool) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let byte = if keyed { KEYED } else { RELEASED };
        if let Err(e) = link.write_all(&[byte]).and_then(|()| link.flush()) {
            tracing::error!(
                error = %e,
                "PTT guardian is no longer running; if coppad is killed while transmitting, \
                 PTT may stay keyed"
            );
            self.link = None;
            if let Some(child) = self.child.as_mut() {
                let _ = child.try_wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn run(input: &[u8], fail_first: u32) -> (Outcome, u32) {
        let mut calls = 0;
        let outcome = watch(input, Duration::ZERO, || {
            calls += 1;
            if calls <= fail_first {
                anyhow::bail!("not yet")
            }
            Ok(())
        });
        (outcome, calls)
    }

    #[test]
    fn eof_after_keyed_releases_once() {
        let (outcome, calls) = run(b"K", 0);
        assert!(matches!(outcome, Outcome::Released));
        assert_eq!(calls, 1);
    }

    #[test]
    fn repeated_keyed_reports_release_once() {
        let (outcome, calls) = run(b"KKK", 0);
        assert!(matches!(outcome, Outcome::Released));
        assert_eq!(calls, 1);
    }

    #[test]
    fn eof_after_released_does_nothing() {
        let (outcome, calls) = run(b"KR", 0);
        assert!(matches!(outcome, Outcome::ExitedUnkeyed));
        assert_eq!(calls, 0);
    }

    #[test]
    fn eof_with_no_reports_does_nothing() {
        let (outcome, calls) = run(b"", 0);
        assert!(matches!(outcome, Outcome::ExitedUnkeyed));
        assert_eq!(calls, 0);
    }

    #[test]
    fn unknown_bytes_are_ignored() {
        let (outcome, calls) = run(b"KxR", 0);
        assert!(matches!(outcome, Outcome::ExitedUnkeyed));
        assert_eq!(calls, 0);
        let (outcome, calls) = run(b"RxK", 0);
        assert!(matches!(outcome, Outcome::Released));
        assert_eq!(calls, 1);
    }

    /// Yields `K`, then a read error.
    struct KeyedThenError {
        sent: bool,
    }

    impl Read for KeyedThenError {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.sent {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"));
            }
            self.sent = true;
            buf[0] = KEYED;
            Ok(1)
        }
    }

    #[test]
    fn a_read_error_counts_as_the_daemon_being_gone() {
        let mut calls = 0;
        let outcome = watch(KeyedThenError { sent: false }, Duration::ZERO, || {
            calls += 1;
            Ok(())
        });
        assert!(matches!(outcome, Outcome::Released));
        assert_eq!(calls, 1);
    }

    #[test]
    fn release_is_retried_until_it_succeeds() {
        let (outcome, calls) = run(b"K", 2);
        assert!(matches!(outcome, Outcome::Released));
        assert_eq!(calls, 3);
    }

    #[test]
    fn release_gives_up_after_bounded_attempts() {
        let (outcome, calls) = run(b"K", u32::MAX);
        assert!(matches!(outcome, Outcome::ReleaseFailed(_)));
        assert_eq!(calls, RELEASE_ATTEMPTS);
    }

    /// A writer appending into a shared buffer, optionally failing.
    #[derive(Clone, Default)]
    struct Shared {
        bytes: Arc<Mutex<Vec<u8>>>,
        fail: Arc<Mutex<bool>>,
    }

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if *self.fail.lock().unwrap() {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"));
            }
            self.bytes.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn reports_are_single_bytes() {
        let shared = Shared::default();
        let mut guardian = PttGuardian::from_writer(Box::new(shared.clone()));
        assert_eq!(guardian.pid(), None);
        guardian.report(true);
        assert_eq!(*shared.bytes.lock().unwrap(), b"K");
        guardian.report(false);
        assert_eq!(*shared.bytes.lock().unwrap(), b"KR");
    }

    #[test]
    fn a_broken_link_stops_reporting_without_panicking() {
        let shared = Shared::default();
        let mut guardian = PttGuardian::from_writer(Box::new(shared.clone()));
        *shared.fail.lock().unwrap() = true;
        guardian.report(true);
        assert!(guardian.link.is_none(), "reporting stops after a failure");
        *shared.fail.lock().unwrap() = false;
        guardian.report(false);
        assert!(shared.bytes.lock().unwrap().is_empty());
    }

    #[test]
    fn eligibility_matrix() {
        let radio = |method: &str, guardian: bool| RadioConfig {
            ptt_method: method.to_string(),
            ptt_guardian: guardian,
            ..RadioConfig::default()
        };
        assert!(ptt_guardian_eligible(&radio("rigctld", true), true));
        assert!(
            !ptt_guardian_eligible(&radio("rigctld", true), false),
            "an unreachable rigctld fell back to NullPtt: nothing to guard"
        );
        assert!(ptt_guardian_eligible(&radio("gpio:17", true), false));
        assert!(ptt_guardian_eligible(
            &radio("cm108:/dev/hidraw0", true),
            false
        ));
        for method in ["none", "vox", "serial:/dev/ttyUSB0:dtr"] {
            assert!(
                !ptt_guardian_eligible(&radio(method, true), false),
                "{method}"
            );
        }
        assert!(!ptt_guardian_eligible(&radio("rigctld", false), true));
        assert!(!ptt_guardian_eligible(&radio("gpio:17", false), false));
        assert!(!ptt_guardian_eligible(
            &radio("cm108:/dev/hidraw0", false),
            false
        ));
    }

    #[test]
    fn guardian_args_carry_the_polarity() {
        let mut radio = RadioConfig {
            ptt_method: "gpio:17".to_string(),
            ..RadioConfig::default()
        };
        assert_eq!(
            guardian_args(&radio, None),
            [
                "--ptt-guardian",
                "gpio:17",
                "--guardian-rigctld-address",
                "127.0.0.1:4532"
            ]
        );
        radio.ptt_invert = true;
        assert_eq!(
            guardian_args(&radio, None),
            [
                "--ptt-guardian",
                "gpio:17",
                "--guardian-rigctld-address",
                "127.0.0.1:4532",
                "--guardian-ptt-invert"
            ]
        );
    }

    #[cfg(all(feature = "gpio-ptt", target_os = "linux"))]
    #[test]
    fn release_once_opens_the_chardev_form() {
        let ptt = PttConfig::parse("gpio:coppa-test-no-such-chip:3").unwrap();
        let msg = release_once(&ptt, "127.0.0.1:1", false)
            .unwrap_err()
            .to_string();
        assert!(
            msg.starts_with(
                "failed to open GPIO PTT line coppa-test-no-such-chip:3: no GPIO chip matches"
            ),
            "{msg}"
        );
    }

    #[test]
    fn release_once_refuses_methods_it_does_not_guard() {
        assert!(release_once(&PttConfig::None, "127.0.0.1:1", false).is_err());
        let serial = PttConfig::parse("serial:/dev/ttyUSB0:dtr").unwrap();
        assert!(release_once(&serial, "127.0.0.1:1", false).is_err());
    }

    /// A regular file standing in for `/dev/hidrawN`, holding `contents`.
    #[cfg(target_os = "linux")]
    fn cm108_stand_in(name: &str, contents: [u8; 5]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "coppa-guardian-cm108-{}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn release_once_writes_the_cm108_rx_report() {
        for (inverted, keyed, released) in [
            (false, [0, 0, 4, 4, 0], [0, 0, 0, 4, 0]),
            (true, [0, 0, 0, 4, 0], [0, 0, 4, 4, 0]),
        ] {
            let path = cm108_stand_in(&format!("release-{inverted}"), keyed);
            let ptt = PttConfig::Cm108 {
                device: path.to_str().unwrap().to_string(),
                gpio: 3,
            };
            release_once(&ptt, "", inverted).unwrap();
            assert_eq!(
                std::fs::read(&path).unwrap(),
                released,
                "inverted = {inverted}"
            );
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn release_once_fails_for_a_missing_cm108_device() {
        let path = std::env::temp_dir().join(format!(
            "coppa-guardian-cm108-{}-missing",
            std::process::id()
        ));
        let ptt = PttConfig::Cm108 {
            device: path.to_str().unwrap().to_string(),
            gpio: 3,
        };
        assert!(release_once(&ptt, "", false).is_err());
        assert!(!path.exists(), "the guardian never creates the node");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rigctld_release_bounds_connection_establishment() {
        use std::net::{TcpListener, TcpStream};
        use std::sync::mpsc;

        // A full Linux accept queue drops new SYNs, exercising a stalled
        // connect without relying on an external host or firewall rules.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut pending = Vec::new();
        let mut saturated = false;
        for _ in 0..1024 {
            match TcpStream::connect_timeout(&addr, Duration::from_millis(50)) {
                Ok(stream) => pending.push(stream),
                Err(e) => {
                    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                    saturated = true;
                    break;
                }
            }
        }
        assert!(saturated, "failed to fill the listener's accept queue");

        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(release_once(&PttConfig::Rigctld, &addr.to_string(), false))
                .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_secs(3));
        // Unblock even the old, unbounded connect before joining the worker.
        drop(listener);
        drop(pending);
        worker.join().unwrap();
        assert!(
            result
                .expect("guardian connect exceeded its two-second timeout")
                .is_err(),
            "a saturated listener cannot accept the release connection"
        );
    }

    #[test]
    fn guardian_args_carry_the_instance() {
        let radio = RadioConfig {
            ptt_method: "rigctld".to_string(),
            rigctld_address: "127.0.0.1:4532".to_string(),
            ..Default::default()
        };
        assert_eq!(
            guardian_args(&radio, None),
            [
                "--ptt-guardian",
                "rigctld",
                "--guardian-rigctld-address",
                "127.0.0.1:4532"
            ]
        );
        assert_eq!(
            guardian_args(&radio, Some("hf")),
            [
                "--ptt-guardian",
                "rigctld",
                "--guardian-rigctld-address",
                "127.0.0.1:4532",
                "--instance",
                "hf"
            ]
        );
    }
}

#[cfg(test)]
mod cop282_tci_tests {
    use super::*;
    #[test]
    fn tci_ptt_is_not_guardian_eligible() {
        let radio = RadioConfig {
            ptt_method: "tci".into(),
            ..Default::default()
        };
        assert!(!ptt_guardian_eligible(&radio, false));
        assert!(!ptt_guardian_eligible(&radio, true));
    }
}
