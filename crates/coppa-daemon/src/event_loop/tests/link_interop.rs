//! COP-273: a library `Link` (`coppa_engine::link`) against this event loop,
//! small enough for every push. The loop is stepped by hand on the paused
//! clock with `run()`'s poll cadences, as `floor_connect::step_stations`
//! does. The slow cases (2,048 bytes each way, negotiated-down features)
//! are in `tests/link_interop.rs`. Failure messages start with the
//! direction that broke, `link to coppad:` or `coppad to link:`.

use super::*;
use coppa_engine::{DisconnectReason, EngineConfig, Link, LinkConfig, LinkEvent, HF_STANDARD};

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
    start: tokio::time::Instant,
    next_fast_poll: Duration,
    next_slow_poll: Duration,
}

impl Rig {
    fn new() -> Self {
        let mut config = DaemonConfig::default();
        config.engine.callsign = "N0GW".into();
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
        let mut link_config = LinkConfig::new("N1LIB");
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
        self.link
            .process(clock_now(), &self.heard, &mut self.played);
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
