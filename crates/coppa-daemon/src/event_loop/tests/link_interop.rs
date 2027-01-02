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
    /// COP-408: while `mute[0]` is set coppad's block never reaches the
    /// Link, and while `mute[1]` is set the Link's block never reaches
    /// coppad. Each sender still keys; only the cable loses the block.
    mute: [bool; 2],
    /// COP-408: non-silent blocks `mute` silenced, per direction.
    muted: [usize; 2],
    /// COP-408: blocks in which both stations played non-silent audio,
    /// counted before the eraser or `mute` touch either block.
    overlap: usize,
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
            mute: [false; 2],
            muted: [0; 2],
            overlap: 0,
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
        let coppad_live = self.heard.iter().any(|&x| x != 0.0);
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
        if self.mute[0] && self.heard.iter().any(|&x| x != 0.0) {
            self.muted[0] += 1;
            self.heard.fill(0.0);
        }
        self.link
            .process(clock_now(), &self.heard, &mut self.played);
        if coppad_live && self.played.iter().any(|&x| x != 0.0) {
            self.overlap += 1;
        }
        if erasing && self.played.iter().any(|&x| x != 0.0) {
            if self.link.phy_mode().0 == Some(LinkPhyMode::Floor) {
                self.passed_floor[1] += 1;
            } else {
                self.erased_ofdm[1] += 1;
                self.played.fill(0.0);
            }
        }
        if self.mute[1] && self.played.iter().any(|&x| x != 0.0) {
            self.muted[1] += 1;
            self.played.fill(0.0);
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

/// COP-307: rebuild the rig's Link at HF_STANDARD level 2 with
/// [`LinkConfig::adaptive_speed_level`] set to `adapt`, and set coppad's
/// session adaptation flag (no manual speed pin) and legacy bare-ACK switch.
fn cop307_rig(link_adapt: bool, coppad_adapt: bool, legacy_acks: bool) -> Rig {
    let mut rig = Rig::new();
    let mut config = rig.link.config().clone();
    config.engine.speed_level = 2;
    config.adaptive_speed_level = link_adapt;
    rig.link = Link::new(config).unwrap();
    rig.station.config.session.adaptive_speed_level = coppad_adapt;
    rig.station.legacy_session_acks = legacy_acks;
    assert_eq!(rig.station.engine.speed_level(), 2);
    assert_eq!(rig.link.tx_speed_level(), 2);
    rig
}

/// COP-307: 2,048 seeded incompressible bytes.
fn cop307_payload(seed: u64) -> Vec<u8> {
    let mut x = seed;
    (0..2048)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

async fn cop307_connect(rig: &mut Rig) {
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
}

/// COP-307: send `data` from the Link and step until coppad's host holds all
/// of it and the Link has nothing pending (300 virtual seconds). Returns the
/// OFDM level of the Link's data frame each time coppad released data (the
/// Link's TX level then names the data frame coppad just decoded; the engine
/// tests prove the getter against the decoded header).
async fn cop307_link_to_coppad(rig: &mut Rig, data: &[u8]) -> Vec<u8> {
    rig.host_data.clear();
    rig.link.send(data).unwrap();
    let mut levels = Vec::new();
    let mut held = 0;
    let start = tokio::time::Instant::now();
    while !(rig.host_data.len() >= data.len() && rig.link.pending_tx_bytes() == 0) {
        assert!(
            rig.floor.is_none(),
            "link to coppad: fell back to the floor"
        );
        assert!(
            !rig.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
            "link to coppad: the session ended early: {:?}",
            rig.link_events
        );
        assert!(
            start.elapsed() <= Duration::from_secs(300),
            "link to coppad: {} of {} bytes in 300 s",
            rig.host_data.len(),
            data.len()
        );
        rig.tick().await;
        if rig.host_data.len() > held {
            held = rig.host_data.len();
            assert!(matches!(
                rig.link.phy_mode().0,
                Some(LinkPhyMode::Ofdm { .. })
            ));
            levels.push(rig.link.tx_speed_level());
        }
    }
    assert_eq!(rig.host_data, data, "link to coppad: the bytes differ");
    levels
}

/// COP-307: queue `data` at coppad's host and step until the Link holds all
/// of it and coppad's buffer is empty (300 virtual seconds). Returns the
/// level the Link decoded each data frame it released at.
async fn cop307_coppad_to_link(rig: &mut Rig, data: &[u8]) -> Vec<u8> {
    rig.link_received.clear();
    rig.station
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: data.to_vec(),
        })
        .await;
    let mut levels = Vec::new();
    let mut held = 0;
    let start = tokio::time::Instant::now();
    while !(rig.link_received.len() >= data.len() && rig.station.buffered_tx_bytes() == 0) {
        assert!(
            rig.floor.is_none(),
            "coppad to link: fell back to the floor"
        );
        assert!(
            !rig.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
            "coppad to link: the session ended early: {:?}",
            rig.link_events
        );
        assert!(
            start.elapsed() <= Duration::from_secs(300),
            "coppad to link: {} of {} bytes in 300 s",
            rig.link_received.len(),
            data.len()
        );
        rig.tick().await;
        if rig.link_received.len() > held {
            held = rig.link_received.len();
            let Some(LinkPhyMode::Ofdm { level }) = rig.link.phy_mode().1 else {
                panic!(
                    "coppad to link: data not on OFDM: {:?}",
                    rig.link.phy_mode()
                );
            };
            levels.push(level);
        }
    }
    assert_eq!(rig.link_received, data, "coppad to link: the bytes differ");
    levels
}

/// COP-307 AC7: an opted-in Link and an opted-in coppad climb against each
/// other on the clean cable, one direction at a time.
#[tokio::test(start_paused = true)]
async fn cop307_link_and_coppad_climb_both_ways() {
    let mut rig = cop307_rig(true, true, false);
    cop307_connect(&mut rig).await;
    let up = cop307_payload(0x0307);
    let levels = cop307_link_to_coppad(&mut rig, &up).await;
    assert_eq!(levels.first(), Some(&2), "link to coppad: starts at 2");
    assert!(
        levels.iter().skip(1).any(|&l| l > 2),
        "link to coppad: later data above 2: {levels:?}"
    );
    let down = cop307_payload(0x7030);
    let levels = cop307_coppad_to_link(&mut rig, &down).await;
    assert_eq!(levels.first(), Some(&2), "coppad to link: starts at 2");
    assert!(
        levels.iter().skip(1).any(|&l| l > 2),
        "coppad to link: later data above 2: {levels:?}"
    );
    let link = rig.station.session_link.as_ref().expect("session link");
    assert!(
        link.rate.is_engaged(),
        "coppad engaged on the Link's advice"
    );
    assert!(
        rig.station.session_ack_log.iter().all(Option::is_some),
        "coppad's ACKs carry advice"
    );
}

/// COP-307 AC7: an opted-in Link against a coppad that sends bare session
/// ACKs (built before COP-305) stays at its configured level.
#[tokio::test(start_paused = true)]
async fn cop307_link_with_legacy_coppad_stays_fixed() {
    let mut rig = cop307_rig(true, false, true);
    cop307_connect(&mut rig).await;
    let up = cop307_payload(0x0307);
    let levels = cop307_link_to_coppad(&mut rig, &up).await;
    assert!(
        levels.iter().all(|&l| l == 2),
        "link to coppad: every data frame at 2: {levels:?}"
    );
    assert!(
        !rig.station.session_ack_log.is_empty()
            && rig.station.session_ack_log.iter().all(Option::is_none),
        "legacy coppad sends bare ACKs: {:?}",
        rig.station.session_ack_log
    );
    assert_eq!(rig.link.tx_speed_level(), 2);
    assert_eq!(rig.link.phy_mode().0, Some(LinkPhyMode::Ofdm { level: 2 }));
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
                level,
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

/// COP-385 AC7: coppad's host writes 2,048 bytes at the connection and every
/// 30 s; 60 s after the connection the Link writes 600 bytes. The Link takes
/// R4 turns, so its bytes cross though coppad's backlog never drains. On a
/// v1 session when `floor` is false. At c858833 both variants delivered 0 of
/// 600 bytes in 360 s.
async fn cop385_link_turns_against_streaming_coppad(floor: bool) {
    let mut rig = Rig::new();
    if !floor {
        let mut config = rig.link.config().clone();
        config.robust_floor = false;
        rig.link = Link::new(config).unwrap();
    }
    let dir = format!("link to coppad (floor {floor})");
    rig.link.connect("N0GW", clock_now()).unwrap();
    let dial = tokio::time::Instant::now();
    while !(rig
        .link_events
        .iter()
        .any(|e| matches!(e, LinkEvent::Connected { .. }))
        && rig.host_status.iter().any(|s| s == "CONNECTED N1LIB"))
    {
        assert!(
            dial.elapsed() <= Duration::from_secs(60),
            "{dir}: the session did not come up; link events {:?}",
            rig.link_events
        );
        rig.tick().await;
    }
    let start = tokio::time::Instant::now();
    let data: Vec<u8> = (0..600u32)
        .map(|i| (i.wrapping_mul(37) ^ 0xA5) as u8)
        .collect();
    let mut next_top = Duration::ZERO;
    let mut written: Option<(tokio::time::Instant, u64)> = None;
    while rig.host_data.len() < data.len() && start.elapsed() < Duration::from_secs(180) {
        if start.elapsed() >= next_top {
            let bulk: Vec<u8> = (0..2048u32)
                .map(|i| (i.wrapping_mul(53) ^ 0x5A) as u8)
                .collect();
            rig.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: bulk,
                })
                .await;
            next_top += Duration::from_secs(30);
        }
        if written.is_none() && start.elapsed() >= Duration::from_secs(60) {
            rig.link.send(&data).unwrap();
            written = Some((
                tokio::time::Instant::now(),
                rig.link.stats().frames_retransmitted,
            ));
        }
        rig.tick().await;
        assert!(
            data.starts_with(&rig.host_data),
            "{dir}: bytes out of order or twice"
        );
    }
    let (at, retx) = written.expect("the Link wrote");
    let took = at.elapsed();
    println!(
        "COP-385 Link held by streaming coppad (floor {floor}): {}/600 at coppad's host \
         {took:?} after the write; Link retx {}, link received {} B",
        rig.host_data.len(),
        rig.link.stats().frames_retransmitted - retx,
        rig.link_received.len()
    );
    assert_eq!(rig.host_data, data, "{dir}: the bytes differ");
    assert!(took <= Duration::from_secs(120), "{dir}: took {took:?}");
    assert_eq!(
        rig.link.stats().frames_retransmitted,
        retx,
        "{dir}: the Link retransmitted"
    );
    assert!(
        !rig.link_events
            .iter()
            .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
        "{dir}: no disconnect: {:?}",
        rig.link_events
    );
    assert_eq!(rig.link.state(), LinkState::Connected, "{dir}");
}

#[tokio::test(start_paused = true)]
async fn cop385_link_takes_turns_against_a_streaming_coppad() {
    cop385_link_turns_against_streaming_coppad(true).await;
    cop385_link_turns_against_streaming_coppad(false).await;
}

/// COP-408: `len` bytes of a compressible filler, continuing a stream that
/// already holds `offset` bytes, so the receiver's copy can be checked
/// against the prefix that was sent.
fn cop408_filler(offset: usize, len: usize, mul: u32, xor: u8) -> Vec<u8> {
    (offset..offset + len)
        .map(|i| ((i as u32).wrapping_mul(mul) as u8) ^ xor)
        .collect()
}

/// COP-408: whether coppad's session with the Link is still established.
fn cop408_coppad_established(rig: &Rig) -> bool {
    rig.station
        .session_link
        .as_ref()
        .and_then(|l| rig.station.session_mgr.get(l.session_id))
        .is_some_and(|s| s.is_established())
}

/// COP-408 AC4: which block the cable loses around coppad's first turn.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cop408Mute {
    /// A clean cable.
    Nothing,
    /// coppad's turn frame, until coppad's PTT releases.
    TurnFrame,
    /// The Link's next key-up after coppad's turn frame ends, until the
    /// Link stops transmitting.
    Answer,
}

/// COP-408: what one held-coppad run measured from the host write on.
struct Cop408Run {
    /// Link retransmissions after the write.
    link_retx: u64,
    /// Overlap blocks after the write.
    overlap: usize,
    /// The highest `transmit_count` coppad's in-flight segment reached
    /// after the write.
    max_count: u8,
}

/// COP-408 AC1 and AC4: the Link dials coppad on the floor-negotiated Rig
/// and keeps its backlog at 4,096 bytes or more from the connection on.
/// `write_at` after the connection coppad's host writes 600 bytes. The run
/// stops when they reach the Link, and fails 360 s after the connection.
/// The bytes must arrive in order and once, within `bound` of the write,
/// while the Link's backlog still holds bytes, with both sides still
/// connected and coppad having taken a turn.
async fn cop408_held_coppad(write_at: Duration, mute: Cop408Mute, bound: Duration) -> Cop408Run {
    let mut rig = Rig::new();
    let dir = format!(
        "coppad to link (write at +{} s, mute {mute:?})",
        write_at.as_secs()
    );
    cop307_connect(&mut rig).await;
    let start = tokio::time::Instant::now();
    let data: Vec<u8> = (0..600u32)
        .map(|i| (i.wrapping_mul(37) ^ 0xA5) as u8)
        .collect();
    let mut link_sent: Vec<u8> = Vec::new();
    let mut written: Option<(tokio::time::Instant, u64, usize)> = None;
    let mut max_count = 0u8;
    // AC4: 0 waits for the first turn, 1 waits for the muted span to start
    // or end, 2 is done.
    let mut stage = 0;
    while rig.link_received.len() < data.len() {
        assert!(
            start.elapsed() <= Duration::from_secs(360),
            "{dir}: {} of 600 bytes in 360 s; coppad turns {:?}; link events {:?}",
            rig.link_received.len(),
            rig.station.session_link.as_ref().map(|l| l.turns),
            rig.link_events
        );
        if rig.link.pending_tx_bytes() < 4096 {
            let more = cop408_filler(link_sent.len(), 4096, 29, 0x3C);
            rig.link.send(&more).unwrap();
            link_sent.extend_from_slice(&more);
        }
        if written.is_none() && start.elapsed() >= write_at {
            rig.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: data.clone(),
                })
                .await;
            written = Some((
                tokio::time::Instant::now(),
                rig.link.stats().frames_retransmitted,
                rig.overlap,
            ));
        }
        rig.tick().await;
        assert!(
            data.starts_with(&rig.link_received),
            "{dir}: bytes out of order or twice"
        );
        assert!(
            link_sent.starts_with(&rig.host_data),
            "link to coppad: the Link's bytes out of order or twice ({dir})"
        );
        assert!(
            !rig.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
            "{dir}: the session ended: {:?}",
            rig.link_events
        );
        let Some(link) = rig.station.session_link.as_ref() else {
            panic!("{dir}: coppad dropped its session link");
        };
        if written.is_some() && link.tx.in_flight() > 0 {
            let count = link.tx.transmit_count(link.tx.send_base()).unwrap_or(0);
            max_count = max_count.max(count);
        }
        let turned = link.turns >= 1;
        match (mute, stage) {
            (Cop408Mute::TurnFrame, 0) if turned => {
                assert!(
                    rig.station.is_transmitting,
                    "{dir}: the turn frame is keying"
                );
                rig.mute[0] = true;
                stage = 1;
            }
            (Cop408Mute::TurnFrame, 1) if !rig.station.is_transmitting => {
                rig.mute[0] = false;
                stage = 2;
            }
            (Cop408Mute::Answer, 0) if turned && !rig.station.is_transmitting => {
                rig.mute[1] = true;
                stage = 1;
            }
            (Cop408Mute::Answer, 1) if rig.muted[1] > 0 && !rig.link.is_transmitting() => {
                rig.mute[1] = false;
                stage = 2;
            }
            _ => {}
        }
    }
    let (at, retx, overlap) = written.expect("coppad's host wrote");
    let took = at.elapsed();
    let turns = rig.station.session_link.as_ref().map_or(0, |l| l.turns);
    let run = Cop408Run {
        link_retx: rig.link.stats().frames_retransmitted - retx,
        overlap: rig.overlap - overlap,
        max_count,
    };
    println!(
        "COP-408 coppad held by a streaming Link (write at +{} s, mute {mute:?}): \
         600/600 at the Link {took:?} after the write; coppad turns {turns}, \
         max transmit_count {max_count}; Link retx {}, Link backlog {} B; \
         overlap blocks after the write {}; muted blocks {:?}; coppad's host got {} B",
        write_at.as_secs(),
        run.link_retx,
        rig.link.pending_tx_bytes(),
        run.overlap,
        rig.muted,
        rig.host_data.len()
    );
    if mute != Cop408Mute::Nothing {
        assert_eq!(stage, 2, "{dir}: the muted span ended");
    }
    assert_eq!(rig.link_received, data, "{dir}: the bytes differ");
    assert!(took <= bound, "{dir}: took {took:?}, bound {bound:?}");
    assert!(
        rig.link.pending_tx_bytes() > 0,
        "{dir}: the Link's backlog drained first"
    );
    assert_eq!(rig.link.state(), LinkState::Connected, "{dir}");
    assert!(
        cop408_coppad_established(&rig),
        "{dir}: coppad's session is established"
    );
    assert!(turns >= 1, "{dir}: coppad took a turn");
    run
}

/// COP-408 AC1 (ticket scenario 1): a coppad held by a library Link that
/// keeps its backlog full gets its 600 bytes through by taking R4 turns,
/// whether its host writes at the connection or 60 s after it. At 7a5f3c6
/// both runs delivered 0 of 600 bytes in 360 s.
#[tokio::test(start_paused = true)]
async fn cop408_coppad_gets_its_data_through_a_streaming_link() {
    let bound = Duration::from_secs(90);
    // D9: the +0 run has a start-up collision (both stations key their
    // first frame at once) that predates COP-408, so overlap is not
    // asserted there.
    cop408_held_coppad(Duration::ZERO, Cop408Mute::Nothing, bound).await;
    let run = cop408_held_coppad(Duration::from_secs(60), Cop408Mute::Nothing, bound).await;
    assert_eq!(run.link_retx, 0, "the Link retransmitted after the write");
    assert_eq!(run.overlap, 0, "overlap blocks after the write");
}

/// COP-408 AC4: losing coppad's turn frame, or the Link's answer to it,
/// costs one coppad retransmission and nothing else: the deferred ACK keys
/// at its deadline, the Link never retransmits and nothing overlaps.
#[tokio::test(start_paused = true)]
async fn cop408_lost_turn_frame_or_answer_is_retried() {
    for mute in [Cop408Mute::TurnFrame, Cop408Mute::Answer] {
        let run = cop408_held_coppad(Duration::from_secs(60), mute, Duration::from_secs(120)).await;
        assert_eq!(
            run.max_count, 2,
            "{mute:?}: coppad retransmitted exactly once"
        );
        assert_eq!(run.link_retx, 0, "{mute:?}: the Link retransmitted");
        assert_eq!(run.overlap, 0, "{mute:?}: overlap blocks after the write");
    }
}

/// COP-408 AC5: coppad and the Link both keep their backlogs at 4,096 bytes
/// or more for 300 s on a floor-negotiated session. Turns share the channel:
/// each direction delivers at least 2,000 bytes. At 7a5f3c6 coppad's
/// direction got nothing.
#[tokio::test(start_paused = true)]
async fn cop408_full_backlogs_both_ways_share_a_floor_session() {
    let mut rig = Rig::new();
    cop307_connect(&mut rig).await;
    let start = tokio::time::Instant::now();
    let mut link_sent: Vec<u8> = Vec::new();
    let mut coppad_sent: Vec<u8> = Vec::new();
    while start.elapsed() < Duration::from_secs(300) {
        if rig.link.pending_tx_bytes() < 4096 {
            let more = cop408_filler(link_sent.len(), 4096, 29, 0x3C);
            rig.link.send(&more).unwrap();
            link_sent.extend_from_slice(&more);
        }
        if rig.station.buffered_tx_bytes() < 4096 {
            let more = cop408_filler(coppad_sent.len(), 4096, 53, 0x5A);
            rig.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: more.clone(),
                })
                .await;
            coppad_sent.extend_from_slice(&more);
        }
        rig.tick().await;
        assert!(
            coppad_sent.starts_with(&rig.link_received),
            "coppad to link: bytes out of order or twice"
        );
        assert!(
            link_sent.starts_with(&rig.host_data),
            "link to coppad: bytes out of order or twice"
        );
        assert!(
            !rig.link_events
                .iter()
                .any(|e| matches!(e, LinkEvent::Disconnected { .. })),
            "the session ended: {:?}",
            rig.link_events
        );
    }
    let turns = rig.station.session_link.as_ref().map_or(0, |l| l.turns);
    println!(
        "COP-408 both backlogs full for 300 s: coppad to Link {} B, Link to coppad {} B; \
         coppad turns {turns}; Link retx {}; overlap blocks {}",
        rig.link_received.len(),
        rig.host_data.len(),
        rig.link.stats().frames_retransmitted,
        rig.overlap
    );
    assert!(
        rig.link_received.len() >= 2000,
        "coppad to link: {} B in 300 s",
        rig.link_received.len()
    );
    assert!(
        rig.host_data.len() >= 2000,
        "link to coppad: {} B in 300 s",
        rig.host_data.len()
    );
    assert!(turns >= 20, "coppad took {turns} turns");
    assert_eq!(rig.link.state(), LinkState::Connected);
}
