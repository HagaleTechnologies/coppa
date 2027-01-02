//! COP-282: exercise the real coppad binary against an independent loopback TCI server.
#![allow(clippy::disallowed_methods)]
use coppa_engine::{CoppaCore, EngineConfig, HF_STANDARD};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
mod support;
use support::fake_tci::{Event, FakeTci, Record};
use support::{connect, stays_false, wait_until, Daemon, TempDir};

fn config(fake: &FakeTci, extra_radio: &str) -> String {
    format!("[audio]\nbackend = \"tci\"\n[radio]\nptt_method = \"tci\"\ntci_address = \"{}\"\nturnaround_ms = 0\n{}\n[host]\nvara_enabled = true\nvara_command_port = 0\nvara_data_port = 0\nsessionless_tx_enabled = true\n[engine]\ncallsign = \"N0CALL\"\n[station_id]\nid_interval_secs = 0\n", fake.address(), extra_radio)
}
fn reply(stream: &mut TcpStream, command: &str, prefix: &str) -> String {
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    stream.write_all(format!("{command}\r").as_bytes()).unwrap();
    let start = Instant::now();
    let mut bytes = Vec::new();
    let mut buf = [0; 512];
    while start.elapsed() < Duration::from_secs(5) {
        if let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..n]);
            if let Some(line) = String::from_utf8_lossy(&bytes)
                .split('\r')
                .find(|l| l.starts_with(prefix))
            {
                return line.to_string();
            }
        }
    }
    panic!(
        "no {prefix:?} reply to {command}: {}",
        String::from_utf8_lossy(&bytes)
    );
}
fn text_events(fake: &FakeTci) -> Vec<String> {
    fake.events()
        .into_iter()
        .filter_map(|r| match r.event {
            Event::Text(t) => Some(t),
            _ => None,
        })
        .collect()
}
/// One line per record without TX samples, for failure messages.
fn summary(events: &[Record]) -> String {
    events
        .iter()
        .filter(|r| !matches!(r.event, Event::TxBlock(..) | Event::ChronoSent(_)))
        .map(|r| format!("#{} {:?}", r.connection, r.event))
        .collect::<Vec<_>>()
        .join("; ")
}
#[test]
fn an_unreachable_tci_server_stops_coppad_at_startup() {
    let dir = TempDir::new("tci-unreachable");
    let path = dir.path().join("coppad.toml");
    std::fs::write(&path, "[audio]\nbackend = \"tci\"\n[radio]\nptt_method = \"tci\"\ntci_address = \"127.0.0.1:1\"\n").unwrap();
    let started = Instant::now();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_coppad"))
        .args(["--config", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "coppad took {:?} to give up",
        started.elapsed()
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        log.contains(
            "failed to connect to the TCI server at ws://127.0.0.1:1 ([radio] tci_address)"
        ),
        "{log}"
    );
    assert!(!log.contains("Daemon ready"));
}
#[test]
fn freq_reads_the_dial_frequency_over_tci() {
    let fake = FakeTci::start();
    let daemon = Daemon::start("tci-freq", &config(&fake, ""), Duration::from_secs(30));
    let mut cmd = connect(daemon.vara_ports().0);
    assert_eq!(reply(&mut cmd, "FREQ", "FREQ "), "FREQ 14105000");
    fake.set_vfo(7_074_000);
    assert_eq!(reply(&mut cmd, "FREQ", "FREQ "), "FREQ 7074000");
    assert_eq!(reply(&mut cmd, "FREQ 7074000", "WRONG"), "WRONG");
    assert!(
        text_events(&fake)
            .iter()
            .filter(|t| t.as_str() == "vfo:0,0")
            .count()
            >= 2
    );
}
#[test]
fn rx_audio_over_tci_is_decoded_and_delivered_to_the_data_port() {
    let fake = FakeTci::start();
    let payload = [vec![0xff], b"TCI-RX-0001".to_vec()].concat();
    let mut samples = vec![0.0; 8192];
    samples.extend(
        CoppaCore::from_profile(&HF_STANDARD)
            .encode_bytes(&payload)
            .unwrap(),
    );
    samples.extend(vec![0.0; 16384]);
    fake.set_rx_audio(samples);
    let daemon = Daemon::start("tci-rx", &config(&fake, ""), Duration::from_secs(30));
    let mut data = connect(daemon.vara_ports().1);
    data.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    fake.start_rx();
    let mut received = Vec::new();
    let mut buf = [0; 512];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) && received.len() < payload.len() {
        if let Ok(n) = data.read(&mut buf) {
            if n > 0 {
                received.extend_from_slice(&buf[..n]);
            }
        }
    }
    assert_eq!(received, payload, "{}", daemon.output());
    let events = text_events(&fake);
    let at = |name: &str| {
        events
            .iter()
            .position(|e| e == name)
            .unwrap_or_else(|| panic!("missing {name}: {events:?}"))
    };
    assert!(at("audio_samplerate:48000") < at("audio_start:0"));
    assert!(at("audio_stream_sample_type:float32") < at("audio_start:0"));
    assert!(at("audio_stream_channels:1") < at("audio_start:0"));
}
#[test]
fn host_data_keys_tci_sends_the_frame_audio_and_unkeys_in_order() {
    let fake = FakeTci::start();
    let daemon = Daemon::start(
        "tci-tx",
        &config(&fake, "ptt_pre_delay_ms = 300\nptt_tail_delay_ms = 400"),
        Duration::from_secs(30),
    );
    let mut command = connect(daemon.vara_ports().0);
    command
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut data = connect(daemon.vara_ports().1);
    let payload = [0xff, b'T', b'C', b'I', b'-', b'T', b'X', b'1'];
    data.write_all(&payload).unwrap();
    assert!(
        wait_until(Duration::from_secs(20), || {
            let events = text_events(&fake);
            events
                .iter()
                .position(|t| t == "trx:0,true,tci")
                .is_some_and(|on| events[on + 1..].iter().any(|t| t == "trx:0,false"))
        }),
        "{}",
        daemon.output()
    );
    let events = fake.events();
    let keyed = events
        .iter()
        .position(|r| matches!(&r.event, Event::Text(t) if t == "trx:0,true,tci"))
        .unwrap();
    let released = events
        .iter()
        .rposition(|r| matches!(&r.event, Event::Text(t) if t == "trx:0,false"))
        .unwrap();
    let nonzero: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(&r.event, Event::TxBlock(_, s) if s.iter().any(|x| *x != 0.0)))
        .collect();
    assert!(!nonzero.is_empty(), "{}", daemon.output());
    assert!(nonzero.iter().all(|(i, _)| keyed < *i && *i < released));
    assert!(nonzero[0].1.at.duration_since(events[keyed].at) >= Duration::from_millis(290));
    assert!(
        events[released]
            .at
            .duration_since(nonzero.last().unwrap().1.at)
            >= Duration::from_millis(390)
    );
    let chrono = events
        .iter()
        .filter(|r| matches!(r.event, Event::ChronoSent(_)))
        .count();
    let blocks = events
        .iter()
        .filter(|r| matches!(r.event, Event::TxBlock(_, _)))
        .count();
    assert!(blocks <= chrono, "blocks {blocks} chrono {chrono}");
    let mut last_count = None;
    for event in &events {
        if let Event::TxBlock(h, samples) = &event.event {
            assert_eq!(
                (h.rate, h.format, h.kind, h.channels, h.length as usize),
                (48_000, 3, 2, 1, samples.len())
            );
            assert_eq!(samples.len(), 2048);
            if let Some(previous) = last_count {
                assert_eq!(h.count, previous + 1);
            }
            last_count = Some(h.count);
        }
    }
    let audio: Vec<f32> = events
        .iter()
        .filter_map(|r| match &r.event {
            Event::TxBlock(_, s) => Some(s.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let mut core = CoppaCore::with_config(EngineConfig::from_profile(&HF_STANDARD));
    let mut frames = Vec::new();
    for chunk in audio.chunks(4096) {
        frames.extend(core.push_samples(chunk));
    }
    frames.extend(core.push_samples(&[0.0; 8192]));
    assert_eq!(frames.len(), 1, "{}", daemon.output());
    assert_eq!(frames.remove(0).payload.unwrap(), payload);
    let mut reports = Vec::new();
    let mut buf = [0; 512];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5)
        && !String::from_utf8_lossy(&reports).contains("PTT OFF")
    {
        if let Ok(n) = command.read(&mut buf) {
            if n > 0 {
                reports.extend_from_slice(&buf[..n]);
            }
        }
    }
    let reports = String::from_utf8_lossy(&reports);
    let on = reports
        .find("PTT ON")
        .unwrap_or_else(|| panic!("no PTT ON: {reports}"));
    let off = reports
        .find("PTT OFF")
        .unwrap_or_else(|| panic!("no PTT OFF: {reports}"));
    assert!(on < off, "{reports}");
}
#[test]
fn a_slow_tci_server_cannot_hold_the_radio_keyed_past_max_tx_duration() {
    let fake = FakeTci::start();
    fake.set_chrono_period(Duration::from_millis(85));
    let daemon = Daemon::start(
        "tci-cap",
        &config(&fake, "max_tx_duration_s = 2"),
        Duration::from_secs(30),
    );
    let mut data = connect(daemon.vara_ports().1);
    data.write_all(&[0xff, b'T', b'C', b'I', b'-', b'T', b'X', b'1'])
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let t = text_events(&fake);
            t.iter().any(|x| x == "trx:0,true,tci")
                && t.iter().filter(|x| *x == "trx:0,false").count() >= 2
        }),
        "{}",
        daemon.output()
    );
    let events = fake.events();
    let on = events
        .iter()
        .position(|r| matches!(&r.event, Event::Text(t) if t == "trx:0,true,tci"))
        .unwrap();
    let off = events
        .iter()
        .rposition(|r| matches!(&r.event, Event::Text(t) if t == "trx:0,false"))
        .unwrap();
    let elapsed = events[off].at.duration_since(events[on].at);
    assert!(
        elapsed >= Duration::from_millis(1900) && elapsed <= Duration::from_millis(2600),
        "{elapsed:?}\n{}",
        daemon.output()
    );
    assert!(daemon
        .output()
        .contains("Transmission cancelled before it finished playing"));
}
#[test]
fn a_dropped_tci_connection_fails_the_transmission_and_unkeys_first_on_reconnect() {
    let fake = FakeTci::start();
    fake.drop_after_tx_blocks(5);
    let mut daemon = Daemon::start("tci-loss", &config(&fake, ""), Duration::from_secs(30));
    let mut cmd = connect(daemon.vara_ports().0);
    cmd.write_all(b"TUNE 20\r").unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || fake
            .events()
            .iter()
            .any(|r| matches!(r.event, Event::Dropped))),
        "{}",
        daemon.output()
    );
    assert!(
        wait_until(Duration::from_secs(10), || fake
            .events()
            .iter()
            .any(|r| r.connection == 2)),
        "{}",
        daemon.output()
    );
    let second: Vec<_> = fake
        .events()
        .into_iter()
        .filter(|r| r.connection == 2)
        .collect();
    assert!(
        matches!(&second[0].event, Event::Text(t) if t == "trx:0,false"),
        "{second:?}"
    );
    assert!(
        wait_until(Duration::from_secs(5), || daemon.output().contains(
            "Radio connection lost during a transmission; failing it"
        )),
        "{}",
        daemon.output()
    );
    let output = daemon.output();
    let lost = output
        .lines()
        .find(|l| l.contains("TCI connection lost; reconnecting"))
        .unwrap_or_else(|| panic!("no TCI connection lost line:\n{output}"));
    assert!(
        lost.contains(&format!("address=ws://{}", fake.address())),
        "{lost}"
    );
    assert!(
        wait_until(Duration::from_secs(5), || daemon.output().contains(
            "Transmission cancelled before it finished playing; releasing PTT"
        )),
        "{}",
        daemon.output()
    );
    assert!(
        stays_false(Duration::from_secs(2), || {
            fake.events().iter().any(|r| {
                r.connection == 2
                    && match &r.event {
                        Event::Text(t) => t.starts_with("trx:0,true"),
                        Event::TxBlock(_, samples) => samples.iter().any(|x| *x != 0.0),
                        _ => false,
                    }
            })
        }),
        "unexpected re-key: {:?}",
        fake.events()
    );
    cmd.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut reports = Vec::new();
    let mut buf = [0; 512];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5)
        && !String::from_utf8_lossy(&reports).contains("PTT OFF")
    {
        if let Ok(n) = cmd.read(&mut buf) {
            if n > 0 {
                reports.extend_from_slice(&buf[..n]);
            }
        }
    }
    let reports = String::from_utf8_lossy(&reports);
    assert!(
        reports.contains("PTT ON") && reports.contains("PTT OFF"),
        "{reports}"
    );
    assert!(reply(&mut cmd, "VERSION", "VERSION ").starts_with("VERSION "));
    assert!(daemon.try_exit().is_none(), "{}", daemon.output());
    assert!(
        !daemon.output().contains("Audio device lost"),
        "{}",
        daemon.output()
    );
}
/// COP-395: SIGTERM while the TCI link is down after a keyed loss. coppad
/// makes one final connection that only unkeys, stays alive through its
/// unkey and Close, then exits 0. Before the fix it exited at once and the
/// radio stayed keyed.
#[cfg(unix)]
#[test]
fn sigterm_during_keyed_tci_backoff_waits_for_the_unkey() {
    use support::send_signal;
    let fake = FakeTci::start();
    fake.drop_after_tx_blocks(5);
    let mut daemon = Daemon::start("tci-stop", &config(&fake, ""), Duration::from_secs(30));
    // Every reconnect after the loss fails before its upgrade.
    fake.refuse_connections(true);
    let mut cmd = connect(daemon.vara_ports().0);
    cmd.write_all(b"TUNE 20\r").unwrap();
    let count = |fake: &FakeTci, kind: fn(&Event) -> bool| {
        fake.events().iter().filter(|r| kind(&r.event)).count()
    };
    assert!(
        wait_until(Duration::from_secs(15), || count(&fake, |e| matches!(
            e,
            Event::Dropped
        )) == 1),
        "{}",
        daemon.output()
    );
    assert!(
        text_events(&fake).iter().any(|t| t == "trx:0,true,tci"),
        "the radio was never keyed: {}",
        summary(&fake.events())
    );
    // Three refused reconnects leave the client in its 2 s backoff.
    assert!(
        wait_until(Duration::from_secs(10), || count(&fake, |e| matches!(
            e,
            Event::Refused
        )) >= 3),
        "{}\n{}",
        summary(&fake.events()),
        daemon.output()
    );
    fake.hold_upgrades();
    fake.refuse_connections(false);
    send_signal("-TERM", &daemon.pid().to_string());
    assert!(
        wait_until(Duration::from_secs(5), || count(&fake, |e| matches!(
            e,
            Event::Accepted
        )) >= 1),
        "no final connection after SIGTERM: {}\n{}",
        summary(&fake.events()),
        daemon.output()
    );
    assert!(
        daemon.try_exit().is_none(),
        "coppad exited before its final unkey: {}\n{}",
        summary(&fake.events()),
        daemon.output()
    );
    fake.release_upgrades();
    let status = daemon.wait_exit(Duration::from_secs(15));
    let events = fake.events();
    assert!(
        status.success(),
        "{status:?}\n{}\n{}",
        summary(&events),
        daemon.output()
    );
    let accepted: Vec<_> = events
        .iter()
        .filter(|r| matches!(r.event, Event::Accepted))
        .collect();
    assert_eq!(
        accepted.len(),
        1,
        "{}\n{}",
        summary(&events),
        daemon.output()
    );
    let last: Vec<_> = events
        .iter()
        .filter(|r| r.connection == accepted[0].connection)
        .map(|r| &r.event)
        .collect();
    let texts: Vec<_> = last
        .iter()
        .filter_map(|e| match e {
            Event::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !texts.is_empty() && texts.iter().all(|t| *t == "trx:0,false"),
        "the final connection sent more than an unkey: {last:?}\n{}",
        daemon.output()
    );
    assert!(
        last.iter().any(|e| matches!(e, Event::Closed)),
        "the final connection ended without a Close: {last:?}\n{}",
        daemon.output()
    );
    assert!(
        daemon
            .output()
            .contains("sent transmit off on a final connection"),
        "{}",
        daemon.output()
    );
}
/// COP-356: a server that confirms 24 kHz and refuses transmit
/// (`TX_ENABLE:0,false`) must not stop coppad. Before the fix the refused key
/// left the TCI queue full and pushing back, so the resampled tail flush of a
/// 2 s `TUNE` stalled for 5 s and coppad exited with status 1. Since COP-322
/// the refused key-down drops the tone before any audio is played, so the
/// test waits for that refusal instead of a cancelled playout.
#[test]
fn a_refused_tci_key_on_a_24_khz_stream_does_not_stop_coppad() {
    let fake = FakeTci::start();
    fake.set_audio_rate(24_000);
    fake.set_tx_enable(false);
    let mut daemon = Daemon::start("tci-refused", &config(&fake, ""), Duration::from_secs(30));
    let mut cmd = connect(daemon.vara_ports().0);
    cmd.write_all(b"TUNE 2\r").unwrap();
    daemon.wait_for_log("TX_ENABLE:0,false", Duration::from_secs(5));
    daemon.wait_for_log(
        "PTT key-down failed. Frame dropped without playback",
        Duration::from_secs(10),
    );
    std::thread::sleep(Duration::from_secs(1));
    assert!(daemon.try_exit().is_none(), "{}", daemon.output());
    let output = daemon.output();
    assert!(
        !output.contains("stalled while finalizing resampled tail"),
        "{output}"
    );
    assert!(!output.contains("Audio device lost"), "{output}");
    let keyed: Vec<_> = text_events(&fake)
        .into_iter()
        .filter(|t| t.starts_with("trx:0,true"))
        .collect();
    assert!(keyed.is_empty(), "the radio was keyed: {keyed:?}");
    assert!(reply(&mut cmd, "VERSION", "VERSION ").starts_with("VERSION "));
}
