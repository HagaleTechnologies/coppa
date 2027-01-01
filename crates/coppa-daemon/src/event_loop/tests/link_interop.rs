//! COP-273: a library `Link` (`coppa_engine::link`) against this event loop,
//! small enough for every push. The loop is stepped by hand on the paused
//! clock with `run()`'s poll cadences, as `floor_connect::step_stations`
//! does. The slow cases (2,048 bytes each way, negotiated-down features)
//! are in `tests/link_interop.rs`. Failure messages start with the
//! direction that broke, `link to coppad:` or `coppad to link:`.

use super::*;
use coppa_engine::{
    DisconnectReason, EngineConfig, Link, LinkConfig, LinkEvent, LinkState, HF_STANDARD,
};

/// One cable block: 20 ms at 48 kHz.
const BLOCK: usize = 960;
const TICK: Duration = Duration::from_millis(20);

/// coppad (N0GW, listening, HF_STANDARD, zero PTT delays) and a Link
/// (N1LIB, HF_STANDARD, default settings) on one lockstep cable.
struct Rig {
    station: EventLoop,
    air_in: coppa_audio::AudioRingProducer,
    air_out: coppa_audio::AudioRingConsumer,
    host_rx: mpsc::UnboundedReceiver<HostResponse>,
    link: Link,
    link_events: Vec<LinkEvent>,
    link_received: Vec<u8>,
    host_data: Vec<u8>,
    host_status: Vec<String>,
    /// The Link's (tx, rx) waveforms the first time either was the floor.
    floor: Option<(Option<LinkPhyMode>, Option<LinkPhyMode>)>,
    heard: Vec<f32>,
    played: Vec<f32>,
    /// COP-383: from this instant on, a non-silent block whose sender's last
    /// keyed frame is not a floor frame (coppad's `phy_tx`, the Link's
    /// `phy_mode().0`) is replaced with silence. `None` keeps the cable clean.
    erase_from: Option<tokio::time::Instant>,
    /// COP-383: non-silent blocks the eraser silenced, per direction
    /// (coppad to the Link, the Link to coppad).
    erased_ofdm: [usize; 2],
    /// COP-383: non-silent floor blocks the eraser passed, per direction.
    passed_floor: [usize; 2],
    start: tokio::time::Instant,
    next_fast_poll: Duration,
    next_slow_poll: Duration,
}

impl Rig {
    fn new() -> Self {
        Self::with_calls("N0GW", "N1LIB")
    }

    /// COP-383: the same cable with coppad on `coppad` and the Link on
    /// `link`.
    fn with_calls(coppad: &str, link: &str) -> Self {
        let mut config = DaemonConfig::default();
        config.engine.callsign = coppad.into();
        config.engine.profile = "HF_STANDARD".into();
        config.radio.ptt_pre_delay_ms = 0;
        config.radio.ptt_tail_delay_ms = 0;
        let turnaround = Duration::from_millis(config.radio.turnaround_ms);
        let mut station = EventLoop::new(config).unwrap();
        station.listening = true;
        let (out_producer, air_out) = coppa_audio::audio_ring(8_000_000);
        station.set_audio_out(out_producer);
        let (air_in, in_consumer) = coppa_audio::audio_ring(8_000_000);
        station.set_audio_in(in_consumer);
        let (tx, host_rx) = mpsc::unbounded_channel();
        station.set_response_tx(tx);
        let mut link_config = LinkConfig::new(link);
        link_config.engine = EngineConfig::from_profile(&HF_STANDARD);
        assert_eq!(link_config.turnaround, turnaround, "turnarounds must match");
        Rig {
            station,
            air_in,
            air_out,
            host_rx,
            link: Link::new(link_config).unwrap(),
            link_events: Vec::new(),
            link_received: Vec::new(),
            host_data: Vec::new(),
            host_status: Vec::new(),
            floor: None,
            heard: vec![0.0; BLOCK],
            played: vec![0.0; BLOCK],
            erase_from: None,
            erased_ofdm: [0; 2],
            passed_floor: [0; 2],
            start: tokio::time::Instant::now(),
            next_fast_poll: Duration::from_millis(500),
            next_slow_poll: Duration::from_secs(5),
        }
    }

    /// One 20 ms block: `run()`'s timed arms when due, queued self-events,
    /// coppad's decode and playout, then the Link hears coppad's block and
    /// plays its own into coppad's input.
    async fn tick(&mut self) {
        let st = &mut self.station;
        if self.start.elapsed() >= self.next_fast_poll {
            st.enforce_ptt_backstop().await;
            st.check_arq_retransmits().await;
            st.repeat_pending_dial().await;
            st.check_session_retransmits().await;
            st.retry_held_tx_drain().await;
            st.finish_drained_disconnect().await;
            self.next_fast_poll += Duration::from_millis(500);
        }
        if self.start.elapsed() >= self.next_slow_poll {
            st.reap_timed_out_sessions().await;
            st.send_due_keepalives().await;
            self.next_slow_poll += Duration::from_secs(5);
        }
        while let Ok(event) = st.event_rx.try_recv() {
            st.dispatch_event(Some(event)).await;
        }
        st.poll_audio_input().await;
        st.flush_pending_audio_out();
        let n = self.air_out.read(&mut self.heard);
        self.heard[n..].fill(0.0);
        let erasing = self
            .erase_from
            .is_some_and(|from| tokio::time::Instant::now() >= from);
        if erasing && self.heard.iter().any(|&x| x != 0.0) {
            if st.phy_tx == Some(LinkPhyMode::Floor) {
                self.passed_floor[0] += 1;
            } else {
                self.erased_ofdm[0] += 1;
                self.heard.fill(0.0);
            }
        }
        self.link
            .process(clock_now(), &self.heard, &mut self.played);
        if erasing && self.played.iter().any(|&x| x != 0.0) {
            if self.link.phy_mode().0 == Some(LinkPhyMode::Floor) {
                self.passed_floor[1] += 1;
            } else {
                self.erased_ofdm[1] += 1;
                self.played.fill(0.0);
            }
        }
        while let Some(event) = self.link.poll_event() {
            self.link_events.push(event);
        }
        let mut buf = vec![0u8; self.link.received_len()];
        let n = self.link.recv(&mut buf);
        self.link_received.extend_from_slice(&buf[..n]);
        let phy = self.link.phy_mode();
        if self.floor.is_none()
            && (phy.0 == Some(LinkPhyMode::Floor) || phy.1 == Some(LinkPhyMode::Floor))
        {
            self.floor = Some(phy);
        }
        self.air_in.write(&self.played);
        while let Ok(resp) = self.host_rx.try_recv() {
            match resp {
                HostResponse::DataOut { data, .. } => self.host_data.extend_from_slice(&data),
                HostResponse::StatusUpdate { status, .. } => self.host_status.push(status),
            }
        }
        tokio::time::advance(TICK).await;
        tokio::task::yield_now().await;
    }

    /// Step until `done`, failing with `dir` first when the session falls
    /// back to the floor (a clean cable never needs it, and floor fragments
    /// would hide a bad data frame type), ends early, or runs out of time.
    async fn step_until(
        &mut self,
        dir: &str,
        what: &str,
        limit: Duration,
        ending: bool,
        done: impl Fn(&Rig) -> bool,
    ) {
        let start = tokio::time::Instant::now();
        while !done(self) {
            if let Some(phy) = self.floor {
                panic!("{dir}: the session fell back to the floor on a clean cable (link tx/rx {phy:?})");
            }
            let ended = self
                .link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Disconnected { .. }));
            assert!(
                ending || !ended,
                "{dir}: the session ended early; link events {:?}",
                self.link_events
            );
            assert!(
                start.elapsed() <= limit,
                "{dir}: {what} not seen in {limit:?}; coppad's host got {} bytes, the link {}; \
                 host statuses {:?}; link events {:?}",
                self.host_data.len(),
                self.link_received.len(),
                self.host_status,
                self.link_events
            );
            self.tick().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn link_and_coppad_exchange_bytes_both_ways() {
    let mut rig = Rig::new();
    rig.link.connect("N0GW", clock_now()).unwrap();
    rig.step_until(
        "link to coppad",
        "the session",
        Duration::from_secs(60),
        false,
        |r| {
            r.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Connected { .. }))
                && r.host_status.iter().any(|s| s == "CONNECTED N1LIB")
        },
    )
    .await;

    let up: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(37)).collect();
    rig.link.send(&up).unwrap();
    rig.step_until(
        "link to coppad",
        "64 bytes at coppad's host",
        Duration::from_secs(60),
        false,
        |r| r.host_data.len() >= up.len(),
    )
    .await;
    assert_eq!(rig.host_data, up, "link to coppad: the bytes differ");

    let down: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(53) ^ 0x5a).collect();
    rig.station
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: down.clone(),
        })
        .await;
    rig.step_until(
        "coppad to link",
        "48 bytes at the link",
        Duration::from_secs(60),
        false,
        |r| r.link_received.len() >= down.len(),
    )
    .await;
    assert_eq!(rig.link_received, down, "coppad to link: the bytes differ");
    rig.step_until(
        "coppad to link",
        "BUFFER 0",
        Duration::from_secs(30),
        false,
        |r| r.station.buffered_tx_bytes() == 0,
    )
    .await;

    rig.link.disconnect(clock_now()).unwrap();
    rig.step_until(
        "link to coppad",
        "a clean disconnect",
        Duration::from_secs(60),
        true,
        |r| {
            r.link_events.iter().any(|e| {
                matches!(
                    e,
                    LinkEvent::Disconnected {
                        reason: DisconnectReason::Local,
                        ..
                    }
                )
            }) && r.host_status.iter().any(|s| s == "DISCONNECTED")
        },
    )
    .await;
}

/// COP-305 AC4 (b): an adaptive coppad and a library `Link`, which sends
/// bare session ACKs and reads only the ACK number and bitmap. The Link
/// tolerates coppad's suggestion byte, and coppad keeps its configured level
/// because no recommendation ever arrives.
#[tokio::test(start_paused = true)]
async fn cop305_adaptive_coppad_and_link_exchange_bytes() {
    let mut rig = Rig::new();
    rig.station.config.session.adaptive_speed_level = true;
    let level = rig.station.engine.speed_level();
    rig.link.connect("N0GW", clock_now()).unwrap();
    rig.step_until(
        "link to coppad",
        "the session",
        Duration::from_secs(60),
        false,
        |r| {
            r.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Connected { .. }))
                && r.host_status.iter().any(|s| s == "CONNECTED N1LIB")
        },
    )
    .await;

    let up: Vec<u8> = (0..1000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    rig.link.send(&up).unwrap();
    rig.step_until(
        "link to coppad",
        "1000 bytes at coppad's host",
        Duration::from_secs(300),
        false,
        |r| r.host_data.len() >= up.len(),
    )
    .await;
    assert_eq!(rig.host_data, up, "link to coppad: the bytes differ");
    assert!(
        !rig.station.session_ack_log.is_empty()
            && rig.station.session_ack_log.iter().all(Option::is_some),
        "link to coppad: coppad's session ACKs carry a suggestion: {:?}",
        rig.station.session_ack_log
    );

    let down: Vec<u8> = (0..1000u32)
        .map(|i| (i.wrapping_mul(40_503) >> 7) as u8 ^ 0x5a)
        .collect();
    rig.station
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: down.clone(),
        })
        .await;
    rig.step_until(
        "coppad to link",
        "1000 bytes at the link",
        Duration::from_secs(300),
        false,
        |r| r.link_received.len() >= down.len(),
    )
    .await;
    assert_eq!(rig.link_received, down, "coppad to link: the bytes differ");
    rig.step_until(
        "coppad to link",
        "BUFFER 0",
        Duration::from_secs(60),
        false,
        |r| r.station.buffered_tx_bytes() == 0,
    )
    .await;
    let link = rig.station.session_link.as_ref().expect("session link");
    assert!(
        !link.rate.is_engaged(),
        "coppad to link: no recommendation, so the controller never engaged"
    );
    assert_eq!(rig.station.engine.speed_level(), level);
    assert_eq!(rig.station.phy_tx, Some(LinkPhyMode::Ofdm { level }));

    rig.link.disconnect(clock_now()).unwrap();
    rig.step_until(
        "link to coppad",
        "a clean disconnect",
        Duration::from_secs(60),
        true,
        |r| {
            r.link_events.iter().any(|e| {
                matches!(
                    e,
                    LinkEvent::Disconnected {
                        reason: DisconnectReason::Local,
                        ..
                    }
                )
            }) && r.host_status.iter().any(|s| s == "DISCONNECTED")
        },
    )
    .await;
    assert!(
        !rig.link_events.iter().any(|e| matches!(
            e,
            LinkEvent::Disconnected { reason, .. } if *reason != DisconnectReason::Local
        )),
        "no error event: {:?}",
        rig.link_events
    );
}

/// COP-383 AC2 and AC3: coppad and a library Link on a noiseless cable, the
/// Link dialing. On the tick both ends are established each side queues 600
/// incompressible bytes for the other; from connection plus 6 s on, every
/// non-floor block is silenced in both directions. Both sides must receive
/// the other's bytes exactly once and in order within 2,400 s of the
/// connection, both send queues must empty (the final ACKs arrived), and the
/// original sessions must stay established, with no further event,
/// notification or byte, for 120 s more with the eraser still on.
async fn cop383_mixed_pair(coppad: &str, link: &str) {
    let mut rig = Rig::with_calls(coppad, link);
    let to_coppad = cop383_payload(0x0383_1111_2222_3333);
    let to_link = cop383_payload(0x0383_4444_5555_6666);
    assert_ne!(to_coppad, to_link);
    let connected_line = format!("CONNECTED {link}");
    rig.link.connect(coppad, clock_now()).unwrap();
    let start = tokio::time::Instant::now();
    let session = loop {
        assert!(
            start.elapsed() <= Duration::from_secs(60),
            "not connected within 60 s; host statuses {:?}; link events {:?}",
            rig.host_status,
            rig.link_events
        );
        rig.tick().await;
        let coppad_session = rig
            .station
            .session_link
            .as_ref()
            .filter(|l| l.remote.as_str() == link)
            .map(|l| l.session_id)
            .filter(|&id| {
                rig.station
                    .session_mgr
                    .get(id)
                    .is_some_and(|s| s.is_established())
            });
        if let Some(id) = coppad_session.filter(|_| {
            rig.link.state() == LinkState::Connected
                && rig.host_status.iter().any(|s| s == &connected_line)
        }) {
            break id;
        }
    };
    let connected_at = start.elapsed();
    let caps = rig
        .station
        .session_mgr
        .get(session)
        .and_then(|s| s.negotiated.clone())
        .expect("negotiated capabilities");
    assert!(
        caps.robust_floor && caps.floor_fragments,
        "both ends negotiated the floor and its fragments: {caps:?}"
    );
    // The same tick, before either direction moves more audio.
    rig.link.send(&to_coppad).unwrap();
    rig.station
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: to_link.clone(),
        })
        .await;
    assert_eq!(
        (rig.link.pending_tx_bytes(), rig.station.buffered_tx_bytes()),
        (to_coppad.len(), to_link.len()),
        "both writes are pending"
    );
    let cutoff = tokio::time::Instant::now() + Duration::from_secs(6);
    rig.erase_from = Some(cutoff);
    let mut at_cutoff = None;
    let mut floor_rx = (false, false);
    let mut acked_at: Option<Duration> = None;
    loop {
        let now = start.elapsed();
        if at_cutoff.is_none() && tokio::time::Instant::now() >= cutoff {
            at_cutoff = Some((rig.host_data.len(), rig.link_received.len()));
        }
        let (coppad_had, link_had) = (rig.host_data.len(), rig.link_received.len());
        rig.tick().await;
        if at_cutoff.is_some() {
            floor_rx.0 |=
                rig.host_data.len() > coppad_had && rig.station.phy_rx == Some(LinkPhyMode::Floor);
            floor_rx.1 |= rig.link_received.len() > link_had
                && rig.link.phy_mode().1 == Some(LinkPhyMode::Floor);
        }
        // Checked every tick, independent of host notices and Link events.
        assert!(
            rig.station
                .session_link
                .as_ref()
                .is_some_and(|l| l.session_id == session && l.remote.as_str() == link)
                && rig
                    .station
                    .session_mgr
                    .get(session)
                    .is_some_and(|s| s.is_established())
                && rig.link.state() == LinkState::Connected
                && rig.link.remote() == Some(coppad),
            "the original sessions stay established at {:?}; coppad has {} B, the link {} B; \
             host statuses {:?}; link events {:?}",
            start.elapsed(),
            rig.host_data.len(),
            rig.link_received.len(),
            rig.host_status,
            rig.link_events
        );
        assert!(
            now <= connected_at + Duration::from_secs(2_400),
            "both writes not delivered within 2,400 s of connection at {connected_at:?}: \
             coppad has {} / {} B, the link {} / {} B, pending (coppad {}, link {}); \
             erased {:?}, passed floor {:?}; host statuses {:?}; link events {:?}",
            rig.host_data.len(),
            to_coppad.len(),
            rig.link_received.len(),
            to_link.len(),
            rig.station.buffered_tx_bytes(),
            rig.link.pending_tx_bytes(),
            rig.erased_ofdm,
            rig.passed_floor,
            rig.host_status,
            rig.link_events
        );
        if acked_at.is_none()
            && rig.host_data.len() >= to_coppad.len()
            && rig.link_received.len() >= to_link.len()
            && rig.station.buffered_tx_bytes() == 0
            && rig.link.pending_tx_bytes() == 0
        {
            acked_at = Some(now);
        }
        if acked_at.is_some_and(|t| now >= t + Duration::from_secs(120)) {
            break;
        }
    }
    let acked_at = acked_at.unwrap();
    println!(
        "COP-383 coppad {coppad} and link {link}: connected at {connected_at:?}, acked at \
         {acked_at:?} ({:?} after connection), elapsed {:?}; coppad received {} B, the link \
         {} B; bytes at cutoff {at_cutoff:?}; floor rx {floor_rx:?}; erased {:?}, passed \
         floor {:?}",
        acked_at - connected_at,
        start.elapsed(),
        rig.host_data.len(),
        rig.link_received.len(),
        rig.erased_ofdm,
        rig.passed_floor
    );
    assert_eq!(
        rig.host_data, to_coppad,
        "link to coppad: the bytes arrived exactly once, in order"
    );
    assert_eq!(
        rig.link_received, to_link,
        "coppad to link: the bytes arrived exactly once, in order"
    );
    assert_eq!(
        rig.host_status
            .iter()
            .filter(|s| s.starts_with("CONNECTED "))
            .count(),
        1,
        "coppad: one CONNECTED and no reconnect: {:?}",
        rig.host_status
    );
    assert!(
        !rig.host_status
            .iter()
            .any(|s| s.starts_with("DISCONNECTED") || s == "CANCELPENDING"),
        "coppad: no disconnect notice: {:?}",
        rig.host_status
    );
    assert!(
        matches!(rig.link_events.as_slice(), [LinkEvent::Connected { remote }] if remote == coppad),
        "link: one Connected and nothing else: {:?}",
        rig.link_events
    );
    let (coppad_cut, link_cut) = at_cutoff.expect("the eraser started");
    assert!(
        coppad_cut < to_coppad.len() && link_cut < to_link.len(),
        "delivery finished after the cutoff: {at_cutoff:?}"
    );
    assert!(
        rig.erased_ofdm.iter().all(|&n| n > 0),
        "the eraser removed OFDM in both directions: {:?}",
        rig.erased_ofdm
    );
    assert!(
        rig.passed_floor.iter().all(|&n| n > 0),
        "the eraser passed floor audio in both directions: {:?}",
        rig.passed_floor
    );
    assert_eq!(
        floor_rx,
        (true, true),
        "both ends took bytes off the floor after the cutoff"
    );
}

/// COP-383: a deterministic, incompressible 600-byte write (an xorshift
/// stream), different for each `seed`.
fn cop383_payload(seed: u64) -> Vec<u8> {
    let mut x = seed;
    (0..600)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// COP-383 AC2, coppad as the lower callsign.
#[tokio::test(start_paused = true)]
async fn cop383_daemon_and_link_deliver_once_through_ofdm_loss_coppad_lower() {
    cop383_mixed_pair("N0GW", "N1LIB").await;
}

/// COP-383 AC2, coppad as the higher callsign.
#[tokio::test(start_paused = true)]
async fn cop383_daemon_and_link_deliver_once_through_ofdm_loss_coppad_higher() {
    cop383_mixed_pair("W1AW", "N1LIB").await;
}

/// COP-389 (AC6): coppad on `coppad` and a library Link on `link`, the Link
/// dialing, on a clean floor-negotiated session that stays on OFDM. The
/// Link writes a 30-byte request on the tick both ends are established;
/// each side writes its 30-byte answer on the tick the other's message
/// reaches it, for three turns (three answers: coppad, the Link, coppad).
/// Each turn, from the message's arrival to its answer's arrival, must fit
/// the answering side's R1 window plus the 500 ms held-drain poll, one
/// block and one answer on the air (a level 2 frame and a turnaround, under
/// 2.5 s), and the exchange must finish within 30 s, as AC1 bounds two
/// coppads. With the flat 20 s hold each turn took about 21.5 s.
async fn cop389_mixed_ping_pong(coppad: &str, link: &str) {
    const TURNS: usize = 3;
    let mut rig = Rig::with_calls(coppad, link);
    let connected_line = format!("CONNECTED {link}");
    rig.link.connect(coppad, clock_now()).unwrap();
    rig.step_until(link, "the session", Duration::from_secs(60), false, |r| {
        r.link.state() == LinkState::Connected && r.host_status.iter().any(|s| s == &connected_line)
    })
    .await;
    let caps = rig
        .station
        .session_link
        .as_ref()
        .and_then(|l| rig.station.session_mgr.get(l.session_id))
        .and_then(|s| s.negotiated.clone())
        .expect("negotiated capabilities");
    assert!(caps.robust_floor, "the floor is negotiated: {caps:?}");
    // Message `i` (0..=TURNS): even ones from the Link, odd ones from coppad.
    let message = |i: usize| cop383_payload(0x0389_7777_0000_0000 + i as u64)[..30].to_vec();
    let turnaround = rig.station.turnaround();
    let start = tokio::time::Instant::now();
    rig.link.send(&message(0)).unwrap();
    let mut arrived: Vec<Duration> = Vec::new();
    let mut windows: Vec<Duration> = Vec::new();
    for i in 0..=TURNS {
        let from_link = i % 2 == 0;
        let expected: Vec<u8> = (0..=i)
            .filter(|j| j % 2 == i % 2)
            .flat_map(message)
            .collect();
        let dir = if from_link {
            "link to coppad"
        } else {
            "coppad to link"
        };
        rig.step_until(dir, "the message", Duration::from_secs(30), false, |r| {
            let got = if from_link {
                &r.host_data
            } else {
                &r.link_received
            };
            assert!(
                expected.starts_with(got),
                "{dir}: bytes out of order or twice"
            );
            *got == expected
        })
        .await;
        arrived.push(start.elapsed());
        if i == TURNS {
            break;
        }
        // Answer on the arrival tick, sizing the answering side's window.
        if from_link {
            let mode = rig
                .station
                .session_link
                .as_ref()
                .unwrap()
                .last_peer_data_mode;
            assert!(
                matches!(mode, Some((LinkPhyMode::Ofdm { .. }, 1))),
                "coppad decoded the request on OFDM as one codeword: {mode:?}"
            );
            windows.push(rig.station.peer_data_window(mode));
            rig.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: message(i + 1),
                })
                .await;
        } else {
            let Some(LinkPhyMode::Ofdm { level }) = rig.link.phy_mode().1 else {
                panic!(
                    "the Link decoded the answer on OFDM: {:?}",
                    rig.link.phy_mode()
                );
            };
            windows.push(floor_policy::ofdm_peer_data_hold(
                level,
                1,
                turnaround,
                &coppa_codec::ofdm::CoppaProfile::hf_standard(),
            ));
            rig.link.send(&message(i + 1)).unwrap();
        }
    }
    let turns: Vec<Duration> = arrived.windows(2).map(|w| w[1] - w[0]).collect();
    println!(
        "COP-389 mixed ping-pong ({coppad} coppad, {link} Link): arrivals {arrived:?}; \
         turns {turns:?}; windows {windows:?}"
    );
    for (k, (turn, window)) in turns.iter().zip(&windows).enumerate() {
        assert!(
            *window < Duration::from_secs(8),
            "turn {k}: an OFDM window, not the floor's: {window:?}"
        );
        assert!(
            *turn <= *window + Duration::from_millis(520) + Duration::from_millis(2_500),
            "turn {k} took {turn:?}, past its {window:?} window"
        );
    }
    let total = arrived[TURNS];
    assert!(
        total <= Duration::from_secs(30),
        "three turns took {total:?}, not within 30 s"
    );
    assert!(
        !rig.link_events
            .iter()
            .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
        "no disconnect: {:?}",
        rig.link_events
    );
}

/// COP-389 AC6, both callsign orders.
#[tokio::test(start_paused = true)]
async fn cop389_mixed_pair_ping_pong_turn_time() {
    cop389_mixed_ping_pong("N0GW", "N1LIB").await;
    cop389_mixed_ping_pong("W1AW", "N1LIB").await;
}
