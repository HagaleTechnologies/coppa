use super::*;

/// 20 ms at 48 kHz: the virtual cable's block, as coppad's session tests use.
const BLOCK: usize = 960;
const TICK: Duration = Duration::from_millis(20);

/// Two links joined by a lockstep audio cable: each tick both stations get
/// the other's previous block (960 samples = 20 ms at 48 kHz). `drop_a`/
/// `drop_b` list 0-based frame indices (`Link::frames_transmitted()` before
/// the frame keyed) whose samples the cable replaces with silence.
/// `damage_a` lists A's frames, by the same index, of which the cable keeps
/// only the first 30 percent and silences the rest (COP-308).
struct Cable {
    a: Link,
    b: Link,
    /// An optional third station that hears A's audio only.
    observer: Option<Link>,
    t: Duration,
    base: Instant,
    a_out: Vec<f32>,
    b_out: Vec<f32>,
    drop_a: Vec<u64>,
    drop_b: Vec<u64>,
    /// Erase this many of B's next R4 turn frames from their first block.
    drop_b_turns: usize,
    damage_a: Vec<u64>,
    a_dropping: bool,
    b_dropping: bool,
    /// Samples of A's damaged frame still to pass intact, while one plays.
    a_keep: Option<usize>,
    /// Samples each station keyed on the last tick, as `Link::process`
    /// returned them, before any drop or erasure silenced them. Non-zero on
    /// a frame's final block, where `is_transmitting()` is already false.
    a_active: usize,
    b_active: usize,
}

impl Cable {
    fn new(mut a: LinkConfig, mut b: LinkConfig) -> Self {
        // These frozen framing/count/timer regressions exercise the v1-only contract.
        // Floor-enabled pairs run through production audio in tests/floor_session.rs.
        a.robust_floor = false;
        b.robust_floor = false;
        Self {
            a: Link::new(a).expect("station A config"),
            b: Link::new(b).expect("station B config"),
            observer: None,
            t: Duration::ZERO,
            base: Instant::now(),
            a_out: vec![0.0; BLOCK],
            b_out: vec![0.0; BLOCK],
            drop_a: Vec::new(),
            drop_b: Vec::new(),
            drop_b_turns: 0,
            damage_a: Vec::new(),
            a_dropping: false,
            b_dropping: false,
            a_keep: None,
            a_active: 0,
            b_active: 0,
        }
    }

    /// The default pair: B listens, A will call it.
    fn pair() -> Self {
        let mut c = Self::new(LinkConfig::new("N0AAA"), LinkConfig::new("N0BBB"));
        c.b.set_listening(true);
        c
    }

    fn now(&self) -> Instant {
        self.base + self.t
    }

    /// Run one station for one tick, applying its drop list. Returns the
    /// block to play and the samples the station keyed, before the drop.
    fn step(
        link: &mut Link,
        now: Instant,
        rx: &[f32],
        drops: &[u64],
        dropping: &mut bool,
    ) -> (Vec<f32>, usize) {
        let before = link.frames_transmitted();
        let mut out = vec![0.0; BLOCK];
        let active = link.process(now, rx, &mut out);
        if link.frames_transmitted() > before {
            *dropping = drops.contains(&before);
        }
        if *dropping {
            out.fill(0.0);
            if active < BLOCK {
                *dropping = false;
            }
        }
        (out, active)
    }

    fn tick(&mut self) {
        let now = self.now();
        let a_in = std::mem::take(&mut self.b_out);
        let b_in = std::mem::take(&mut self.a_out);
        if let Some(c) = self.observer.as_mut() {
            let mut out = vec![0.0; BLOCK];
            c.process(now, &b_in, &mut out);
        }
        let a_before = self.a.frames_transmitted();
        (self.a_out, self.a_active) =
            Self::step(&mut self.a, now, &a_in, &self.drop_a, &mut self.a_dropping);
        if self.a.frames_transmitted() > a_before && self.damage_a.contains(&a_before) {
            // The frame is longer than one block, so `tx_samples` still holds
            // all of it right after `process`.
            self.a_keep = Some(self.a.tx_samples.len() * 3 / 10);
        }
        if let Some(keep) = self.a_keep {
            if keep >= BLOCK {
                self.a_keep = Some(keep - BLOCK);
            } else {
                self.a_out[keep..].fill(0.0);
                self.a_keep = Some(0);
            }
            if !self.a.is_transmitting() {
                self.a_keep = None;
            }
        }
        let b_turns = self.b.turns;
        (self.b_out, self.b_active) =
            Self::step(&mut self.b, now, &b_in, &self.drop_b, &mut self.b_dropping);
        if self.b.turns > b_turns && self.drop_b_turns > 0 {
            self.drop_b_turns -= 1;
            self.b_dropping = true;
            self.b_out.fill(0.0);
        }
        self.t += TICK;
    }

    /// Advance tick by tick until `done(&a, &b)` or `limit` virtual time;
    /// returns whether done.
    fn run_until(&mut self, limit: Duration, done: impl Fn(&Link, &Link) -> bool) -> bool {
        let end = self.t + limit;
        while self.t < end {
            self.tick();
            if done(&self.a, &self.b) {
                return true;
            }
        }
        false
    }

    /// A calls B and both reach `Connected`.
    fn connect(&mut self) {
        let now = self.now();
        self.a.connect("N0BBB", now).expect("connect");
        assert!(
            self.run_until(Duration::from_secs(60), |a, b| {
                a.state() == LinkState::Connected && b.state() == LinkState::Connected
            }),
            "handshake did not complete"
        );
    }

    fn recv_all(link: &mut Link) -> Vec<u8> {
        let mut buf = vec![0u8; link.received_len()];
        let n = link.recv(&mut buf);
        buf.truncate(n);
        buf
    }
}

fn events(link: &mut Link) -> Vec<LinkEvent> {
    std::iter::from_fn(|| link.poll_event()).collect()
}

fn connected(remote: &str) -> LinkEvent {
    LinkEvent::Connected {
        remote: remote.to_owned(),
    }
}

fn disconnected(remote: &str, reason: DisconnectReason) -> LinkEvent {
    LinkEvent::Disconnected {
        remote: remote.to_owned(),
        reason,
    }
}

/// Send `data` from A and run until B holds it all and A has nothing pending.
fn deliver(c: &mut Cable, data: &[u8], limit: Duration) -> Vec<u8> {
    c.a.send(data).expect("send");
    let len = data.len();
    assert!(
        c.run_until(limit, |a, b| b.received_len() == len
            && a.pending_tx_bytes() == 0),
        "data not delivered: B holds {} of {len}, A pending {}",
        c.b.received_len(),
        c.a.pending_tx_bytes()
    );
    Cable::recv_all(&mut c.b)
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 37 + 11) as u8).collect()
}

#[test]
fn connect_and_send_delivers_bytes() {
    let mut c = Cable::pair();
    c.connect();
    assert_eq!(events(&mut c.a), vec![connected("N0BBB")]);
    assert_eq!(events(&mut c.b), vec![connected("N0AAA")]);
    assert_eq!(c.a.remote(), Some("N0BBB"));
    assert_eq!(c.b.remote(), Some("N0AAA"));

    let data = b"hello from A\x00\xff\xfe binary!!".to_vec();
    assert_eq!(data.len(), 24);
    let got = deliver(&mut c, &data, Duration::from_secs(30));
    assert_eq!(got, data);
    assert_eq!(c.a.pending_tx_bytes(), 0);
    // REQ, CFM, data from A; ACK (handshake), ACK (data) from B.
    assert_eq!(c.a.frames_transmitted(), 3);
    assert_eq!(c.b.frames_transmitted(), 2);
}

#[test]
fn multi_chunk_send_arrives_in_order() {
    let mut c = Cable::pair();
    c.connect();
    let data = payload(100);
    let got = deliver(&mut c, &data, Duration::from_secs(60));
    assert_eq!(got, data);
    // REQ, CFM, then 34 + 34 + 32 bytes in three data frames.
    assert_eq!(c.a.frames_transmitted(), 5);
    assert_eq!(c.b.frames_transmitted(), 4);
}

#[test]
fn lost_data_frame_is_retransmitted() {
    let mut c = Cable::pair();
    c.drop_a = vec![2];
    c.connect();
    let data = payload(20);
    let got = deliver(&mut c, &data, Duration::from_secs(60));
    assert_eq!(got, data);
    // REQ, CFM, data (dropped), then the retransmission: no ACK has arrived
    // yet, so the cached CFM goes first (D9), then the data again.
    assert_eq!(c.a.frames_transmitted(), 5);
    assert_eq!(c.a.state(), LinkState::Connected);
}

#[test]
fn lost_connect_req_is_retried() {
    let mut c = Cable::pair();
    c.drop_a = vec![0];
    c.connect();
    // REQ (dropped), REQ, CFM.
    assert_eq!(c.a.frames_transmitted(), 3);
    assert_eq!(c.b.frames_transmitted(), 1);
    assert_eq!(events(&mut c.a), vec![connected("N0BBB")]);
    assert_eq!(events(&mut c.b), vec![connected("N0AAA")]);
}

#[test]
fn lost_connect_ack_gets_a_fresh_ack() {
    let mut c = Cable::pair();
    c.drop_b = vec![0];
    c.connect();
    // B's first ACK is lost; A's REQ retry finds B accepting and B re-ACKs.
    assert_eq!(c.a.frames_transmitted(), 3);
    assert_eq!(c.b.frames_transmitted(), 2);
    assert_eq!(events(&mut c.b), vec![connected("N0AAA")]);
}

#[test]
fn lost_connect_cfm_is_resent_before_data_retransmit() {
    let mut c = Cable::pair();
    c.drop_a = vec![1];
    let now = c.now();
    c.a.connect("N0BBB", now).expect("connect");
    assert!(c.run_until(Duration::from_secs(30), |a, _| a.state()
        == LinkState::Connected));
    // B never heard the CFM: it is still answering the handshake.
    let data = payload(24);
    c.a.send(&data).expect("send");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| b.received_len() == 24
            && a.pending_tx_bytes() == 0)
    );
    assert_eq!(Cable::recv_all(&mut c.b), data);
    // REQ, CFM (dropped), data (B drops it while accepting), CFM, data.
    assert_eq!(c.a.frames_transmitted(), 5);
    assert_eq!(c.b.state(), LinkState::Connected);
}

#[test]
fn handshake_fails_when_nobody_answers() {
    let mut a_cfg = LinkConfig::new("N0AAA");
    a_cfg.connect_retries = 1;
    a_cfg.initial_rto = Duration::from_secs(4);
    let mut c = Cable::new(a_cfg, LinkConfig::new("N0BBB"));
    c.b.set_listening(false);
    let now = c.now();
    c.a.connect("N0BBB", now).expect("connect");
    assert!(c.run_until(Duration::from_secs(30), |a, _| a.state() == LinkState::Idle));
    assert_eq!(c.a.frames_transmitted(), 2, "1 + connect_retries REQs");
    assert_eq!(
        events(&mut c.a),
        vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)]
    );
    assert_eq!(c.b.frames_transmitted(), 0);
    assert!(events(&mut c.b).is_empty());
}

#[test]
fn retries_exhausted_ends_the_link() {
    let mut a_cfg = LinkConfig::new("N0AAA");
    a_cfg.max_retransmit = 1;
    a_cfg.initial_rto = Duration::from_secs(4);
    let mut c = Cable::new(a_cfg, LinkConfig::new("N0BBB"));
    c.b.set_listening(true);
    // B's handshake ACK gets through; every later frame from B is lost.
    c.drop_b = (1..64).collect();
    c.connect();
    events(&mut c.a);
    events(&mut c.b);
    c.a.send(&payload(10)).expect("send");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| a.state() == LinkState::Idle
            && b.state() == LinkState::Idle)
    );
    assert_eq!(
        events(&mut c.a),
        vec![disconnected("N0BBB", DisconnectReason::RetriesExhausted)]
    );
    assert_eq!(
        events(&mut c.b),
        vec![disconnected("N0AAA", DisconnectReason::Remote)]
    );
    // REQ, CFM, data, CFM + data (the one retransmission), DISCONNECT.
    assert_eq!(c.a.frames_transmitted(), 6);
    assert_eq!(c.a.stats().frames_retransmitted, 1, "max_retransmit is 1");
}

#[test]
fn graceful_disconnect_waits_for_queued_data() {
    let mut c = Cable::pair();
    c.connect();
    events(&mut c.a);
    events(&mut c.b);
    let data = payload(50);
    c.a.send(&data).expect("send");
    let now = c.now();
    c.a.disconnect(now).expect("disconnect");
    assert_eq!(c.a.state(), LinkState::Disconnecting);
    assert!(matches!(
        c.a.send(b"late"),
        Err(LinkError::NotConnected {
            state: LinkState::Disconnecting
        })
    ));
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| a.state() == LinkState::Idle
            && b.state() == LinkState::Idle)
    );
    assert_eq!(Cable::recv_all(&mut c.b), data);
    assert_eq!(
        events(&mut c.a),
        vec![disconnected("N0BBB", DisconnectReason::Local)]
    );
    assert_eq!(
        events(&mut c.b),
        vec![disconnected("N0AAA", DisconnectReason::Remote)]
    );
}

#[test]
fn keepalive_is_sent_when_idle() {
    let mut a_cfg = LinkConfig::new("N0AAA");
    a_cfg.keepalive_interval = Duration::from_secs(3);
    a_cfg.session_timeout = Duration::from_secs(8);
    let mut b_cfg = LinkConfig::new("N0BBB");
    b_cfg.keepalive_interval = Duration::from_secs(3);
    b_cfg.session_timeout = Duration::from_secs(8);
    let mut c = Cable::new(a_cfg, b_cfg);
    c.b.set_listening(true);
    c.connect();
    let (a0, b0) = (c.a.frames_transmitted(), c.b.frames_received());
    let b_tx0 = c.b.frames_transmitted();
    // Run well past the session timeout with no data: the keepalives keep
    // both ends connected. Each end keys its own keepalive: a sent one
    // refreshes the sender's session, and a received one does not reset the
    // receiver's timer (coppad since COP-271, ADR-015 decision 6).
    assert!(!c.run_until(Duration::from_secs(20), |a, b| a.state()
        != LinkState::Connected
        || b.state() != LinkState::Connected));
    assert!(
        c.a.frames_transmitted() >= a0 + 2,
        "A sent no keepalives: {} -> {}",
        a0,
        c.a.frames_transmitted()
    );
    assert!(
        c.b.frames_transmitted() >= b_tx0 + 2,
        "B sent no keepalives: {} -> {}",
        b_tx0,
        c.b.frames_transmitted()
    );
    assert!(c.b.frames_received() > b0, "B heard none of them");
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

#[test]
fn frames_for_other_stations_are_ignored() {
    let mut c = Cable::pair();
    let mut observer = Link::new(LinkConfig::new("N0CCC")).expect("config");
    observer.set_listening(true);
    c.observer = Some(observer);
    c.connect();
    let observer = c.observer.as_mut().expect("observer");
    assert!(observer.frames_received() >= 1, "C decoded nothing");
    assert_eq!(observer.state(), LinkState::Idle);
    assert_eq!(observer.frames_transmitted(), 0);
    assert!(observer.poll_event().is_none());
    assert!(observer.stats().last_frame.is_some(), "C heard A's frames");
}

#[test]
fn stats_idle_link_has_heard_nothing() {
    let mut link = Link::new(LinkConfig::new("N0AAA")).expect("config");
    assert_eq!(link.stats(), LinkStats::default());
    assert!(link.stats().last_frame.is_none());
    assert_eq!(link.stats().frames_retransmitted, 0);
    assert_eq!(link.stats().frames_failed, 0);
    link.connect("N0BBB", Instant::now()).expect("connect");
    assert_eq!(link.stats(), LinkStats::default());
    assert!(link.stats().last_frame.is_none());
}

#[test]
fn stats_report_the_last_decoded_frame() {
    let mut c = Cable::pair();
    c.connect();
    let data = payload(20);
    assert_eq!(deliver(&mut c, &data, Duration::from_secs(60)), data);
    let a = c.a.stats();
    let frame = a.last_frame.expect("A decoded B's frames");
    assert_eq!(frame.speed_level, 1);
    assert!(
        frame.snr_db > 15.0,
        "SNR {} dB on a clean cable",
        frame.snr_db
    );
    assert!(frame.cfo_hz.abs() < 1.0, "offset {} Hz", frame.cfo_hz);
    assert!(c.b.stats().last_frame.is_some(), "B decoded A's frames");
    for s in [a, c.b.stats()] {
        assert_eq!(s.frames_retransmitted, 0);
        assert_eq!(s.frames_failed, 0);
    }
}

#[test]
fn stats_count_one_retransmission_for_a_lost_data_frame() {
    let mut c = Cable::pair();
    c.drop_a = vec![2];
    c.connect();
    let data = payload(20);
    assert_eq!(deliver(&mut c, &data, Duration::from_secs(60)), data);
    assert_eq!(c.a.stats().frames_retransmitted, 1);
    // Silence has no header to fail.
    assert_eq!(c.b.stats().frames_failed, 0);
}

#[test]
fn stats_count_a_damaged_frame_as_failed() {
    let mut c = Cable::pair();
    // A third, idle station hears the same damaged frame.
    c.observer = Some(Link::new(LinkConfig::new("N0CCC")).expect("config"));
    c.damage_a = vec![2];
    c.connect();
    let data = payload(20);
    assert_eq!(deliver(&mut c, &data, Duration::from_secs(60)), data);
    assert_eq!(c.b.stats().frames_failed, 1);
    assert_eq!(c.a.stats().frames_retransmitted, 1);
    let observer = c.observer.as_ref().expect("observer").stats();
    assert!(observer.last_frame.is_some(), "C heard A's frames");
    assert_eq!(observer.frames_failed, 0, "an idle link counts no failures");
}

#[test]
fn stats_counters_restart_with_each_session() {
    let mut c = Cable::pair();
    c.damage_a = vec![2];
    c.connect();
    let data = payload(20);
    assert_eq!(deliver(&mut c, &data, Duration::from_secs(60)), data);
    c.a.disconnect(c.now()).expect("disconnect");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| a.state() == LinkState::Idle
            && b.state() == LinkState::Idle),
        "the session did not end"
    );
    // The counters survive the session's end.
    assert_eq!(c.a.stats().frames_retransmitted, 1);
    assert_eq!(c.b.stats().frames_failed, 1);
    let a_last = c.a.stats().last_frame;
    let b_last = c.b.stats().last_frame;
    assert!(a_last.is_some() && b_last.is_some());

    c.damage_a.clear();
    c.a.connect("N0BBB", c.now()).expect("second connect");
    assert_eq!(c.a.stats().frames_retransmitted, 0);
    assert_eq!(c.a.stats().frames_failed, 0);
    assert_eq!(
        c.a.stats().last_frame,
        a_last,
        "last_frame is never cleared"
    );
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| {
            a.state() == LinkState::Connected && b.state() == LinkState::Connected
        }),
        "second handshake did not complete"
    );
    assert_eq!(c.b.stats().frames_retransmitted, 0);
    assert_eq!(c.b.stats().frames_failed, 0);
    assert!(c.b.stats().last_frame.is_some());
}

#[test]
fn api_state_errors() {
    let now = Instant::now();
    let mut link = Link::new(LinkConfig::new("N0AAA")).expect("config");
    assert_eq!(link.state(), LinkState::Idle);
    let err = link.send(b"x").unwrap_err();
    assert!(matches!(
        err,
        LinkError::NotConnected {
            state: LinkState::Idle
        }
    ));
    assert_eq!(err.to_string(), "link is not connected (state IDLE)");
    assert!(matches!(
        link.disconnect(now),
        Err(LinkError::NotConnected { .. })
    ));
    link.connect("N0BBB", now).expect("connect");
    assert_eq!(link.state(), LinkState::Connecting);
    let err = link.connect("N0BBB", now).unwrap_err();
    assert!(matches!(
        err,
        LinkError::NotIdle {
            state: LinkState::Connecting
        }
    ));
    assert_eq!(err.to_string(), "link is not idle (state CONNECTING)");

    let err = Link::new(LinkConfig::new("N0 CALL")).unwrap_err();
    assert!(matches!(err, LinkError::InvalidCallsign { .. }));
    assert!(
        err.to_string().contains("Invalid callsign character: ' '"),
        "{err}"
    );
    assert_eq!(
        err.to_string(),
        "invalid callsign \"N0 CALL\": Invalid callsign character: ' '"
    );

    let mut idle = Link::new(LinkConfig::new("N0AAA")).expect("config");
    let err = idle.connect("TOOLONGCALL", now).unwrap_err();
    assert!(matches!(err, LinkError::InvalidCallsign { .. }));
    assert!(
        err.to_string()
            .contains("Callsign too long: 11 chars (max 8)"),
        "{err}"
    );
    assert_eq!(idle.state(), LinkState::Idle);

    let mut bad_level = LinkConfig::new("N0AAA");
    bad_level.engine.speed_level = 77;
    assert!(matches!(
        Link::new(bad_level),
        Err(LinkError::Engine(EngineError::InvalidSpeedLevel {
            level: 77
        }))
    ));

    for (state, text) in [
        (LinkState::Idle, "IDLE"),
        (LinkState::Connecting, "CONNECTING"),
        (LinkState::Connected, "CONNECTED"),
        (LinkState::Disconnecting, "DISCONNECTING"),
    ] {
        assert_eq!(state.to_string(), text);
    }
}

#[test]
fn process_writes_signal_as_prefix_and_zero_fills() {
    let base = Instant::now();
    let mut link = Link::new(LinkConfig::new("N0AAA")).expect("config");
    link.connect("N0BBB", base).expect("connect");
    let mut tx = [1.0f32; BLOCK];
    let first = link.process(base, &[], &mut tx);
    assert_eq!(first, BLOCK);
    assert!(tx.iter().any(|&s| s != 0.0), "no signal written");
    assert!(link.is_transmitting());
    let mut total = first;
    let mut tick = 1u64;
    let last = loop {
        let mut tx = [1.0f32; BLOCK];
        let n = link.process(base + TICK * tick as u32, &[], &mut tx);
        total += n;
        tick += 1;
        if n < BLOCK {
            assert!(tx[n..].iter().all(|&s| s == 0.0), "tail not zeroed");
            break n;
        }
    };
    // A level-1 frame is 65,520 samples: 68 full blocks and 240 samples.
    assert_eq!(total, 65_520);
    assert_eq!(last, 65_520 % BLOCK);
    assert!(!link.is_transmitting());
    let mut tx = [1.0f32; BLOCK];
    assert_eq!(link.process(base + TICK * tick as u32, &[], &mut tx), 0);
    assert!(tx.iter().all(|&s| s == 0.0));
}

#[test]
fn rx_is_ignored_while_transmitting() {
    // A frame from B to A, encoded outside any link.
    let peer = CoppaCore::new();
    let pdu = MacPdu::new(
        MacFrameType::Keepalive,
        Callsign::new("N0AAA").expect("callsign"),
        Callsign::new("N0BBB").expect("callsign"),
        0,
        vec![],
    );
    let mut frame = peer.encode_bytes(&pdu.to_bytes()).expect("encode");
    frame.resize(frame.len().div_ceil(BLOCK) * BLOCK + 20 * BLOCK, 0.0);

    let base = Instant::now();
    let mut a = Link::new(LinkConfig::new("N0AAA")).expect("config");
    a.connect("N0BBB", base).expect("connect");
    let mut tx = [0.0f32; BLOCK];
    let mut t = 0u32;
    a.process(base, &[], &mut tx);
    // Feed the whole frame while A is keyed: none of it is decoded.
    for block in frame.chunks(BLOCK) {
        t += 1;
        a.process(base + TICK * t, block, &mut tx);
    }
    assert_eq!(a.frames_received(), 0);
    assert!(!a.is_transmitting());
    // The same frame after A unkeys is decoded.
    for block in frame.chunks(BLOCK) {
        t += 1;
        a.process(base + TICK * t, block, &mut tx);
    }
    assert_eq!(a.frames_received(), 1);
}

#[test]
fn link_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Link>();
}

#[test]
fn connect_retry_waits_for_slow_turnaround_ack() {
    let mut a = LinkConfig::new("N0AAA");
    a.turnaround = Duration::from_secs(3);
    let mut b = LinkConfig::new("N0BBB");
    b.turnaround = a.turnaround;
    let mut c = Cable::new(a, b);
    c.b.set_listening(true);
    c.connect();
    assert_eq!(c.a.frames_transmitted(), 2, "only REQ and CFM, no retry");
    assert_eq!(c.b.frames_transmitted(), 1, "only CONNECT_ACK");
}

#[test]
fn peer_frames_must_match_session_ssid() {
    let now = Instant::now();
    let mut a = Link::new(LinkConfig::new("N0AAA")).unwrap();
    let mut b = Link::new(LinkConfig::new("N0BBB")).unwrap();
    b.set_listening(true);
    a.connect("N0BBB", now).unwrap();
    let req = MacPdu::from_bytes(&a.queue.pop_front().unwrap().bytes).unwrap();
    b.handle_pdu(req.clone(), now, None);
    let mut foreign_req = req.clone();
    foreign_req.ssid = 1;
    b.handle_pdu(foreign_req, now, None);
    assert_eq!(
        b.session.as_ref().unwrap().ssid,
        0,
        "foreign REQ replaced session"
    );
    // A repeat on the same SSID still gets a fresh ACK.
    b.handle_pdu(req, now, None);
    let ack = MacPdu::from_bytes(&b.queue.pop_front().unwrap().bytes).unwrap();
    a.handle_pdu(ack, now, None);
    let cfm = MacPdu::from_bytes(&a.queue.pop_front().unwrap().bytes).unwrap();
    b.handle_pdu(cfm, now, None);
    assert_eq!(b.state(), LinkState::Connected);

    let data = session_data_frame(a.session.as_ref().unwrap(), 0, b"hello");
    let mut foreign_data = MacPdu::from_bytes(&data).unwrap();
    foreign_data.ssid = 1;
    b.handle_pdu(foreign_data, now, None);
    assert_eq!(b.received_len(), 0, "foreign DATA delivered");
    b.handle_pdu(MacPdu::from_bytes(&data).unwrap(), now, None);
    assert_eq!(Cable::recv_all(&mut b), b"hello");

    // Put the matching segment in flight so a wrong-SSID ACK could discard it.
    a.arq
        .as_mut()
        .unwrap()
        .tx
        .send(b"hello".to_vec(), now)
        .unwrap();
    let ack = session_ack_frame(
        b.session.as_ref().unwrap(),
        &b.arq.as_ref().unwrap().rx,
        None,
    );
    let mut foreign_ack = MacPdu::from_bytes(&ack).unwrap();
    foreign_ack.ssid = 1;
    a.handle_pdu(foreign_ack, now, None);
    assert_eq!(
        a.arq.as_ref().unwrap().tx.in_flight(),
        1,
        "foreign ACK accepted"
    );
    a.handle_pdu(MacPdu::from_bytes(&ack).unwrap(), now, None);
    assert_eq!(a.arq.as_ref().unwrap().tx.in_flight(), 0);

    let mut disconnect = b.session.as_mut().unwrap().disconnect(now).unwrap();
    disconnect.ssid = 1;
    a.handle_pdu(disconnect.clone(), now, None);
    assert_eq!(
        a.state(),
        LinkState::Connected,
        "foreign DISCONNECT accepted"
    );
    disconnect.ssid = 0;
    a.handle_pdu(disconnect, now, None);
    assert_eq!(a.state(), LinkState::Idle);
}

/// Codex P2 on PR #210: with an audio-sized `tx` buffer the DISCONNECT
/// waveform spans many `process` calls, and `Disconnected` must not be
/// reported (nor the link go `Idle`) until its last sample has been returned.
#[test]
fn local_disconnect_is_reported_after_disconnect_frame_finishes() {
    let mut ticks_while_sending_disconnect = 0;
    let mut seen = Vec::new();
    let mut c = Cable::pair();
    c.connect();
    events(&mut c.a);
    events(&mut c.b);
    let now = c.now();
    c.a.disconnect(now).expect("disconnect");
    let end = c.t + Duration::from_secs(60);
    while c.t < end && seen.is_empty() {
        c.tick();
        seen = events(&mut c.a);
        if c.a.is_transmitting() {
            ticks_while_sending_disconnect += 1;
            assert!(seen.is_empty(), "Disconnected reported mid-DISCONNECT");
            assert_eq!(c.a.state(), LinkState::Disconnecting);
        }
    }
    assert_eq!(seen, vec![disconnected("N0BBB", DisconnectReason::Local)]);
    assert!(!c.a.is_transmitting());
    assert_eq!(c.a.state(), LinkState::Idle);
    assert!(
        ticks_while_sending_disconnect > 1,
        "DISCONNECT should span several 20 ms blocks"
    );
    // The peer heard the whole frame.
    assert!(c.run_until(Duration::from_secs(10), |_, b| b.state() == LinkState::Idle));
    assert_eq!(
        events(&mut c.b),
        vec![disconnected("N0AAA", DisconnectReason::Remote)]
    );
}

/// The same hold applies to the best-effort DISCONNECT after retry
/// exhaustion.
#[test]
fn retries_exhausted_is_reported_after_disconnect_frame_finishes() {
    let mut a_cfg = LinkConfig::new("N0AAA");
    a_cfg.max_retransmit = 1;
    a_cfg.initial_rto = Duration::from_secs(4);
    let mut c = Cable::new(a_cfg, LinkConfig::new("N0BBB"));
    c.b.set_listening(true);
    c.drop_b = (1..64).collect();
    c.connect();
    events(&mut c.a);
    c.a.send(&payload(10)).expect("send");
    let mut seen = Vec::new();
    let end = c.t + Duration::from_secs(60);
    while c.t < end && seen.is_empty() {
        c.tick();
        seen = events(&mut c.a);
        if c.a.is_transmitting() {
            assert!(seen.is_empty(), "Disconnected reported mid-frame");
        }
    }
    assert_eq!(
        seen,
        vec![disconnected("N0BBB", DisconnectReason::RetriesExhausted)]
    );
    assert_eq!(c.a.state(), LinkState::Idle);
    assert_eq!(c.a.frames_transmitted(), 6);
}

#[test]
fn floor_two_window_fallback() {
    let mut link = Link::new(LinkConfig::new("N0AAA")).unwrap();
    let base = Instant::now();
    link.connect("N0BBB", base).unwrap();
    let mut out = vec![0.0; 8 * 48_000];
    link.process(base, &[], &mut out);
    assert_eq!(link.frames_transmitted(), 1);
    link.process(base + Duration::from_millis(4999), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 1);
    link.process(base + Duration::from_secs(5), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 2);
    assert!(matches!(link.phy_mode().0, Some(LinkPhyMode::Ofdm { .. })));
    link.process(base + Duration::from_millis(9999), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 2);
    link.process(base + Duration::from_secs(10), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 3);
    assert_eq!(link.phy_mode().0, Some(LinkPhyMode::Floor));
    link.process(base + Duration::from_millis(28999), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 3);
    link.process(base + Duration::from_secs(29), &[], &mut out);
    assert_eq!(link.frames_transmitted(), 4);
}

#[test]
fn floor_rto_covers_configured_turnaround() {
    let mut config = LinkConfig::new("N0AAA");
    config.turnaround = Duration::from_secs(5);
    let mut link = Link::new(config).unwrap();
    let now = Instant::now();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, now);
    session.negotiated = Some(LinkCapabilities {
        robust_floor: true,
        ..Default::default()
    });
    link.session = Some(session);
    link.established();
    assert!(link.arq.as_ref().unwrap().tx.rto() >= Duration::from_secs(29));
    link.floor.received(LinkPhyMode::Floor);
    assert!(link.key(
        QueuedFrame {
            level: None,
            kind: FrameKind::Data,
            bytes: vec![0; 21],
            mode: None,
            retransmit: false,
        },
        now
    ));
    assert!(link.arq.as_ref().unwrap().tx.rto() >= Duration::from_secs(29));
}

#[test]
fn floor_keepalive_precedes_configured_timeout() {
    let mut a = LinkConfig::new("N0AAA");
    a.keepalive_interval = Duration::from_secs(5);
    a.session_timeout = Duration::from_secs(30);
    let mut b = a.clone();
    b.callsign = "N0BBB".to_owned();
    // Unlike Cable::new's frozen v1 fixtures, exercise default floor negotiation.
    let mut c = Cable::new(a.clone(), b.clone());
    c.a = Link::new(a).unwrap();
    c.b = Link::new(b).unwrap();
    c.b.set_listening(true);
    c.connect();
    c.run_until(Duration::from_secs(90), |_, _| false);
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

#[test]
fn floor_answerer_retries_before_handshake_timeout() {
    let mut link = Link::new(LinkConfig::new("N0AAD")).unwrap();
    let base = Instant::now();
    link.connect("N0AAA", base).unwrap();
    let mut out = vec![0.0; 8 * 48_000];
    for seconds in [0, 29, 58] {
        link.process(base + Duration::from_secs(seconds), &[], &mut out);
    }
    assert_eq!(link.frames_transmitted(), 3);
    assert_eq!(link.phy_mode().0, Some(LinkPhyMode::Floor));
    link.process(base + Duration::from_secs(77), &[], &mut out);
    // Stagger discovery, not floor retries: the 19-second floor response
    // window must expire before the 30-second idle handshake timeout.
    assert_eq!(link.frames_transmitted(), 4);
    assert_eq!(link.state(), LinkState::Connecting);
}

#[test]
fn floor_lost_confirmation_recovers_before_accepting_timeout() {
    let a = LinkConfig::new("N0AAA");
    let b = LinkConfig::new("N0BBB");
    let mut c = Cable::new(a.clone(), b.clone());
    c.a = Link::new(a).unwrap();
    c.b = Link::new(b).unwrap();
    c.b.set_listening(true);
    // Erase two OFDM requests and the first floor confirmation.
    c.drop_a = vec![0, 1, 3];
    c.a.connect("N0BBB", c.now()).unwrap();
    assert!(c.run_until(Duration::from_secs(60), |a, _| {
        a.state() == LinkState::Connected
    }));
    c.a.send(b"recover").unwrap();
    assert!(c.run_until(Duration::from_secs(80), |a, b| {
        a.pending_tx_bytes() == 0 && b.received_len() == 7
    }));
    assert_eq!(Cable::recv_all(&mut c.b), b"recover");
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

#[test]
fn floor_stagger_allows_configured_retry_window() {
    for (rto, turnaround, first_retry) in [(10, 500, 39), (6, 500, 31), (5, 1000, 30)] {
        let mut config = LinkConfig::new("N0AAD");
        config.initial_rto = Duration::from_secs(rto);
        config.turnaround = Duration::from_millis(turnaround);
        let mut link = Link::new(config).unwrap();
        let base = Instant::now();
        link.connect("N0AAA", base).unwrap();
        let mut out = vec![0.0; 8 * 48_000];
        for seconds in 0..=2 * first_retry {
            link.process(base + Duration::from_secs(seconds), &[], &mut out);
            assert_eq!(link.state(), LinkState::Connecting, "at {seconds}s");
            assert!(link.poll_event().is_none(), "premature event at {seconds}s");
            let expected_frames = if seconds < first_retry {
                1
            } else if seconds < 2 * first_retry {
                2
            } else {
                3
            };
            assert_eq!(link.frames_transmitted(), expected_frames, "at {seconds}s");
        }
        assert_eq!(link.frames_transmitted(), 3);
        assert_eq!(link.phy_mode().0, Some(LinkPhyMode::Floor));
    }
}

#[test]
fn floor_stagger_exhausts_configured_retries() {
    for (rto, turnaround, first_retry, floor_window) in [(6, 500, 31, 19), (5, 1000, 30, 20)] {
        for retries in [3, 0] {
            let mut config = LinkConfig::new("N0AAD");
            config.initial_rto = Duration::from_secs(rto);
            config.turnaround = Duration::from_millis(turnaround);
            config.connect_retries = retries;
            let mut link = Link::new(config).unwrap();
            let base = Instant::now();
            link.connect("N0AAA", base).unwrap();
            let mut out = vec![0.0; 8 * 48_000];
            let failure_at = if retries == 0 {
                first_retry
            } else {
                2 * first_retry + 2 * floor_window
            };
            let mut observed_events = Vec::new();
            // Keep ticking after failure to catch extra requests or disconnects.
            for seconds in 0..=failure_at + 5 {
                link.process(base + Duration::from_secs(seconds), &[], &mut out);
                observed_events.extend(events(&mut link));
                if seconds < failure_at {
                    assert_eq!(link.state(), LinkState::Connecting, "at {seconds}s");
                    assert!(observed_events.is_empty(), "premature event at {seconds}s");
                    let expected_frames = if seconds < first_retry {
                        1
                    } else if seconds < 2 * first_retry {
                        2
                    } else if seconds < 2 * first_retry + floor_window {
                        3
                    } else {
                        4
                    };
                    assert_eq!(link.frames_transmitted(), expected_frames, "at {seconds}s");
                    let expected_mode = if seconds < 2 * first_retry {
                        LinkPhyMode::Ofdm { level: 1 }
                    } else {
                        LinkPhyMode::Floor
                    };
                    assert_eq!(link.phy_mode().0, Some(expected_mode), "at {seconds}s");
                } else {
                    assert_eq!(link.state(), LinkState::Idle, "at {seconds}s");
                    assert_eq!(link.frames_transmitted(), u64::from(retries) + 1);
                    assert_eq!(
                        observed_events,
                        vec![disconnected("N0AAA", DisconnectReason::HandshakeFailed)]
                    );
                }
            }
        }
    }
}

#[test]
fn floor_chunks_fit_compressed_ofdm_and_recovery_probe() {
    for level in [1, 2] {
        for compression in [false, true] {
            let mut config = LinkConfig::new("N0AAA");
            config.engine.speed_level = level;
            config.engine.compression_enabled = compression;
            let mut link = Link::new(config).unwrap();
            let now = Instant::now();
            let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, now);
            session.negotiated = Some(LinkCapabilities {
                robust_floor: true,
                ..Default::default()
            });
            link.session = Some(session);
            link.established();
            link.backlog.extend(0x80..0x93);
            let take = link.fit_chunk_len(0, link.core.speed_level());
            let chunk: Vec<_> = link.backlog.iter().take(take).copied().collect();
            let frame = session_data_frame(link.session.as_ref().unwrap(), 0, &chunk);
            assert!(frame.len() <= 40);
            assert!(
                link.core.encoded_payload_len(&frame)
                    <= coppa_protocol::modem::max_payload_for_level(1).unwrap(),
                "level {level}, compression {compression}, chunk {take} exceeds probe budget"
            );
            if !compression {
                assert_eq!(take, 19);
            }
            assert!(link.core.encode_bytes_with_level(&frame, level).is_ok());
            link.floor.received(LinkPhyMode::Floor);
            for seq in 0..5 {
                link.floor.acknowledged(seq, LinkPhyMode::Floor);
            }
            link.key_new_chunk(now);
            assert_eq!(link.tx_mode, Some(LinkPhyMode::Ofdm { level: 1 }));
            assert_eq!(link.frames_transmitted(), 1);
        }
    }
}

#[test]
fn floor_capable_high_speed_binary_transfer() {
    let mut cable = Cable::pair();
    for link in [&mut cable.a, &mut cable.b] {
        let mut config = link.config().clone();
        config.engine.speed_level = 8;
        config.robust_floor = true;
        *link = Link::new(config).unwrap();
    }
    cable.b.set_listening(true);
    cable.connect();
    let payload: Vec<u8> = (0..680).map(|i| (i % 251) as u8).collect();
    cable.a.send(&payload).unwrap();
    // Match the Python concurrent-recv fixture's payload and time budget.
    assert!(cable.run_until(Duration::from_secs(600), |a, _| {
        a.pending_tx_bytes() == 0
    }));
    assert_eq!(Cable::recv_all(&mut cable.b), payload);
    assert_eq!(cable.a.phy_mode().0, Some(LinkPhyMode::Ofdm { level: 8 }));
}

#[test]
fn floor_probe_chunk_fits_level_one_after_compression() {
    // Validation finding (COP-195): a floor-sized chunk of incompressible
    // bytes expands past level 1's budget once Huffman+LZ4 framing is added,
    // so the five-ack OFDM probe could not encode it and the session died.
    let mut config = LinkConfig::new("N0AAA");
    config.engine.compression_enabled = true;
    config.engine.speed_level = 4;
    let mut link = Link::new(config).unwrap();
    let now = Instant::now();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, now);
    session.negotiated = Some(LinkCapabilities {
        robust_floor: true,
        ..Default::default()
    });
    link.session = Some(session);
    link.established();
    // Five floor-acknowledged exchanges arm the level-1 OFDM probe.
    link.floor.received(LinkPhyMode::Floor);
    for seq in 0..5 {
        link.floor.prepare_data(seq);
        link.floor.acknowledged(seq, LinkPhyMode::Floor);
    }
    // xorshift bytes: no structure for Huffman or LZ4 to exploit.
    let mut x: u32 = 0x9E37_79B9;
    link.backlog = (0..512)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    let seq = link.arq.as_ref().unwrap().tx.next_seq();
    link.floor.prepare_data(seq);
    assert_eq!(
        link.floor.mode(link.core.speed_level()),
        LinkPhyMode::Ofdm { level: 1 }
    );
    let take = link.fit_chunk_len(seq, link.core.speed_level());
    assert!(take >= 1);
    let chunk: Vec<u8> = link.backlog.iter().take(take).copied().collect();
    let frame = session_data_frame(link.session.as_ref().unwrap(), seq, &chunk);
    // The same bytes must fit the raw floor waveform and every OFDM level
    // a retransmission can use, level 1 included.
    assert!(frame.len() <= 40, "floor frame {} bytes", frame.len());
    let level1 = coppa_protocol::modem::max_payload_for_level(1).unwrap();
    assert!(
        link.core.encoded_payload_len(&frame) <= level1,
        "compressed frame {} bytes over level-1 budget {level1}",
        link.core.encoded_payload_len(&frame)
    );
    assert!(link.key(
        QueuedFrame {
            level: None,
            kind: FrameKind::Data,
            bytes: frame,
            mode: None,
            retransmit: false,
        },
        now
    ));
}

// ── COP-293: full-size segments on a floor session, fragments at fallback ──

/// A floor-capable pair at `level` with compression off; B listens.
fn floor_pair(level: u8, robust_floor: bool) -> Cable {
    let mut cable = Cable::pair();
    for link in [&mut cable.a, &mut cable.b] {
        let mut config = link.config().clone();
        config.engine.speed_level = level;
        config.engine.compression_enabled = false;
        config.robust_floor = robust_floor;
        *link = Link::new(config).unwrap();
    }
    cable.b.set_listening(true);
    cable
}

/// One cable tick that then erases every block a station played while its
/// last keyed frame was not on the floor: OFDM is lost, the floor survives
/// (the rule `pump(.., erase_ofdm: true)` uses in `tests/floor_session.rs`).
fn tick_erasing_ofdm(c: &mut Cable) {
    c.tick();
    if c.a.phy_mode().0 != Some(LinkPhyMode::Floor) {
        c.a_out.fill(0.0);
    }
    if c.b.phy_mode().0 != Some(LinkPhyMode::Floor) {
        c.b_out.fill(0.0);
    }
}

/// Incompressible xorshift bytes.
fn xorshift_bytes(len: usize) -> Vec<u8> {
    let mut x: u32 = 0x9E37_79B9;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// A link at `level` (compression off) with an established session to
/// N0BBB that negotiated `caps`.
fn established_link(level: u8, caps: LinkCapabilities) -> Link {
    let mut config = LinkConfig::new("N0AAA");
    config.engine.speed_level = level;
    config.engine.compression_enabled = false;
    let mut link = Link::new(config).unwrap();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
    session.negotiated = Some(caps);
    link.session = Some(session);
    link.established();
    link
}

fn floor_caps(fragments: bool) -> LinkCapabilities {
    LinkCapabilities {
        robust_floor: true,
        floor_fragments: fragments,
        ..Default::default()
    }
}

/// Run clean until A has cut its whole backlog and one segment is in flight.
fn run_until_in_flight(c: &mut Cable) {
    assert!(
        c.run_until(Duration::from_secs(30), |a, _| {
            a.backlog.is_empty() && a.arq.as_ref().is_some_and(|q| q.tx.in_flight() == 1)
        }),
        "segment never went in flight"
    );
}

#[test]
fn floor_clean_transfer_keeps_full_size_segments() {
    let data = xorshift_bytes(2000);
    let mut runs = Vec::new();
    for robust_floor in [true, false] {
        let mut c = floor_pair(4, robust_floor);
        let start = c.t;
        let mut floor_keyed = false;
        c.a.connect("N0BBB", c.now()).unwrap();
        let limit = c.t + Duration::from_secs(600);
        let mut sent = false;
        loop {
            assert!(c.t < limit, "floor {robust_floor}: transfer did not finish");
            c.tick();
            floor_keyed |= c.a.phy_mode().0 == Some(LinkPhyMode::Floor)
                || c.b.phy_mode().0 == Some(LinkPhyMode::Floor);
            if !sent && c.a.state() == LinkState::Connected && c.b.state() == LinkState::Connected {
                c.a.send(&data).unwrap();
                sent = true;
            }
            if sent && c.b.received_len() == data.len() && c.a.pending_tx_bytes() == 0 {
                break;
            }
        }
        assert_eq!(Cable::recv_all(&mut c.b), data);
        c.a.disconnect(c.now()).unwrap();
        while c.a.state() != LinkState::Idle {
            assert!(
                c.t < limit,
                "floor {robust_floor}: disconnect did not finish"
            );
            c.tick();
            floor_keyed |= c.a.phy_mode().0 == Some(LinkPhyMode::Floor)
                || c.b.phy_mode().0 == Some(LinkPhyMode::Floor);
        }
        let session = c.t - start;
        eprintln!(
            "level 4, floor {robust_floor}: session {:.2} s, frames A {} B {}",
            session.as_secs_f64(),
            c.a.frames_transmitted(),
            c.b.frames_transmitted()
        );
        if robust_floor {
            assert!(
                !floor_keyed,
                "a clean floor-enabled transfer keyed a floor frame"
            );
        }
        runs.push(session.as_secs_f64());
    }
    assert!(
        runs[0] <= 1.25 * runs[1],
        "floor on took {:.2} s against {:.2} s with it off",
        runs[0],
        runs[1]
    );
}

#[test]
fn floor_lost_ofdm_segment_is_delivered_by_fragments() {
    let data = xorshift_bytes(150);
    let mut c = floor_pair(4, true);
    c.connect();
    c.a.send(&data).unwrap();
    run_until_in_flight(&mut c);
    let arq = &c.a.arq.as_ref().unwrap().tx;
    assert_eq!(
        arq.get_segment_data(arq.send_base()).map(<[u8]>::len),
        Some(150),
        "the whole send must travel as one OFDM-sized segment"
    );
    let mut highest = None;
    let end = c.t + Duration::from_secs(400);
    while c.t < end {
        tick_erasing_ofdm(&mut c);
        if let Some(tx) = c.a.fragment_tx.as_ref() {
            highest = highest.max(Some(tx.index));
        }
    }
    assert_eq!(
        highest,
        Some(8),
        "a 157-byte transport PDU takes nine fragments"
    );
    assert_eq!(Cable::recv_all(&mut c.b), data);
    assert_eq!(c.a.pending_tx_bytes(), 0);
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
    assert_eq!(c.b.received_len(), 0, "the segment was delivered twice");
}

#[test]
fn floor_fragment_of_delivered_segment_gets_the_ordinary_ack() {
    let data = xorshift_bytes(150);
    let mut c = floor_pair(4, true);
    c.connect();
    c.a.send(&data).unwrap();
    assert!(c.run_until(Duration::from_secs(30), |_, b| b.received_len() == 150));
    assert_eq!(Cable::recv_all(&mut c.b), data);
    // B's OFDM ACK is still behind its turnaround hold: erase it.
    let mut highest = None;
    let end = c.t + Duration::from_secs(200);
    while c.t < end {
        tick_erasing_ofdm(&mut c);
        if let Some(tx) = c.a.fragment_tx.as_ref() {
            highest = highest.max(Some(tx.index));
        }
    }
    assert_eq!(
        highest,
        Some(0),
        "the first fragment must be answered by the ACK"
    );
    assert_eq!(c.a.pending_tx_bytes(), 0);
    assert_eq!(c.b.received_len(), 0, "the segment was delivered twice");
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
    assert_eq!(
        c.a.stats().frames_retransmitted,
        2,
        "one OFDM retry, then the first fragment"
    );
}

#[test]
fn floor_chunk_cut_follows_controller_and_fragment_capability() {
    let none = LinkCapabilities::default();
    for (caps, on_floor, expected) in [
        (floor_caps(true), false, 156),
        (floor_caps(true), true, 19),
        (floor_caps(false), false, 19),
        (floor_caps(false), true, 19),
        (none, false, 156),
    ] {
        let mut link = established_link(4, caps.clone());
        if on_floor {
            link.floor.received(LinkPhyMode::Floor);
        }
        link.backlog.extend(xorshift_bytes(400));
        assert_eq!(
            link.fit_chunk_len(0, link.core.speed_level()),
            expected,
            "robust_floor {}, floor_fragments {}, on floor {on_floor}",
            caps.robust_floor,
            caps.floor_fragments
        );
    }
}

#[test]
fn floor_oversized_data_without_fragments_keys_ofdm() {
    let mut link = established_link(4, floor_caps(false));
    link.floor.received(LinkPhyMode::Floor);
    let frame = session_data_frame(link.session.as_ref().unwrap(), 0, &[7; 60]);
    assert!(frame.len() > coppa_protocol::modem::floor::MAX_PAYLOAD);
    assert!(link.key(
        QueuedFrame {
            level: None,
            kind: FrameKind::Data,
            bytes: frame,
            mode: None,
            retransmit: false,
        },
        Instant::now()
    ));
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert_eq!(link.state(), LinkState::Connected);
    assert!(link.fragment_tx.is_none());
}

#[test]
fn floor_link_advertises_fragments_with_robust_floor() {
    for robust_floor in [true, false] {
        let mut config = LinkConfig::new("N0AAA");
        config.robust_floor = robust_floor;
        let link = Link::new(config).unwrap();
        let session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
        assert_eq!(session.local_caps.robust_floor, robust_floor);
        assert_eq!(session.local_caps.floor_fragments, robust_floor);
    }
}

#[test]
fn floor_fragment_frames_need_bit7_and_the_peer() {
    for (bit7, source, reply) in [
        (true, "N0BBB", true),
        (false, "N0BBB", false),
        (true, "N0CCC", false),
    ] {
        let mut link = Link::new(LinkConfig::new("N0AAA")).unwrap();
        let now = Instant::now();
        let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, now);
        session.negotiated = Some(floor_caps(bit7));
        link.session = Some(session);
        link.established();
        let transport = TransportPdu::new_reliable(0, 0, 0, vec![3; 40]).to_bytes();
        let id = Identity::new(&transport, 0).unwrap();
        let mut payload = id.header(0);
        payload.extend_from_slice(&transport[..floor_fragments::CHUNK]);
        let frame = MacPdu::new(
            MacFrameType::FloorFragment,
            Callsign::new("N0AAA").unwrap(),
            Callsign::new(source).unwrap(),
            0,
            payload,
        )
        .to_bytes();
        let mut audio = CoppaCore::new().floor().encode(&frame).unwrap();
        audio.extend(std::iter::repeat_n(0.0, 2 * 48_000));
        let mut out = vec![0.0; BLOCK];
        let mut t = now;
        for block in audio.chunks(BLOCK) {
            link.process(t, block, &mut out);
            t += TICK;
        }
        let case = format!("bit 7 {bit7}, from {source}");
        assert_eq!(link.frames_transmitted(), u64::from(reply), "{case}");
        if reply {
            assert_eq!(link.tx_mode, Some(LinkPhyMode::Floor), "{case}");
            assert_eq!(link.rx_mode, Some(LinkPhyMode::Floor), "{case}");
        } else {
            assert_eq!(link.rx_mode, None, "{case}");
        }
        assert_eq!(link.received_len(), 0, "{case}");
    }
}

#[test]
fn floor_dead_fragment_exchange_ends_with_retries_exhausted() {
    let mut c = floor_pair(4, true);
    c.connect();
    c.a.send(&xorshift_bytes(150)).unwrap();
    run_until_in_flight(&mut c);
    let limit = c.t + Duration::from_secs(300);
    while !c.a.fragment_tx.as_ref().is_some_and(|tx| tx.keyed) {
        assert!(c.t < limit, "A never started a fragment exchange");
        tick_erasing_ofdm(&mut c);
    }
    // From the first fragment key-up on, both stations hear only silence.
    let start = c.t;
    let silence = vec![0.0; BLOCK];
    let mut seen = Vec::new();
    let mut cfm_replayed = false;
    loop {
        assert!(
            c.t - start <= Duration::from_secs(300),
            "the dead exchange did not end the session"
        );
        let now = c.now();
        let before = c.a.frames_transmitted();
        let mut out = vec![0.0; BLOCK];
        c.a.process(now, &silence, &mut out);
        c.b.process(now, &silence, &mut out);
        c.t += TICK;
        if c.a.fragment_tx.is_some() {
            let queued = |kind| {
                c.a.queue
                    .iter()
                    .any(|f| MacPdu::from_bytes(&f.bytes).is_ok_and(|p| p.frame_type == kind))
            };
            assert!(
                !queued(MacFrameType::Keepalive),
                "a keepalive was queued during the exchange"
            );
        }
        if c.a.frames_transmitted() > before && c.a.state() == LinkState::Connected {
            assert_eq!(c.a.phy_mode().0, Some(LinkPhyMode::Floor));
            // A is the caller and its first segment is unacknowledged, so a
            // fragment retry first replays the CONNECT_CFM, as a Data retry
            // does: the frame just keyed went ahead of a queued fragment.
            cfm_replayed |=
                c.a.awaiting_first_ack && c.a.queue.iter().any(|f| f.kind == FrameKind::Fragment);
        }
        seen.extend(events(&mut c.a));
        if seen
            .iter()
            .any(|e| matches!(e, LinkEvent::Disconnected { .. }))
        {
            break;
        }
    }
    assert!(
        seen.contains(&disconnected("N0BBB", DisconnectReason::RetriesExhausted)),
        "{seen:?}"
    );
    assert!(
        cfm_replayed,
        "no CONNECT_CFM replay before a fragment retry"
    );
    assert_eq!(
        c.a.stats().frames_retransmitted,
        u64::from(c.a.config().max_retransmit)
    );
}

#[test]
fn floor_fragment_exchange_follows_the_controller() {
    let mut link = established_link(4, floor_caps(true));
    let data = xorshift_bytes(150);
    link.backlog.extend(data.iter().copied());
    let now = Instant::now();
    link.key_new_chunk(now);
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Ofdm { level: 4 }));
    let seq = link.arq.as_ref().unwrap().tx.send_base();
    let original = TransportPdu::new_reliable(0, seq, 0, data).to_bytes();
    link.tx_samples.clear();
    link.tx_pos = 0;

    // On the floor, the expired slot's retry becomes a fragment exchange.
    link.floor.received(LinkPhyMode::Floor);
    link.run_retransmits(now + Duration::from_secs(21));
    link.key_up(now + Duration::from_secs(21));
    assert!(link.fragment_tx.is_some(), "no exchange on the floor");
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Floor));
    link.tx_samples.clear();
    link.tx_pos = 0;

    // The peer is heard on OFDM: the exchange stops.
    link.floor.received(LinkPhyMode::Ofdm { level: 4 });
    link.run_retransmits(now + Duration::from_secs(22));
    assert!(link.fragment_tx.is_none());
    assert!(!link.queue.iter().any(|f| f.kind == FrameKind::Fragment));

    // A second unanswered window returns to the floor: restart at index 0.
    link.run_retransmits(now + Duration::from_secs(82));
    link.key_up(now + Duration::from_secs(82));
    let tx = link
        .fragment_tx
        .as_ref()
        .expect("no exchange after fallback");
    assert_eq!(tx.index, 0);
    assert_eq!(tx.data, original);
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Floor));
    assert_eq!(link.state(), LinkState::Connected);
}

/// COP-274 AC7: with compression on, an incompressible backlog fills the
/// optimistic chunk (budget - 22) at levels 2, 4 and 6 (44, 79, 44 before).
#[test]
fn cop274_incompressible_backlog_fills_the_optimistic_chunk() {
    for (level, expected) in [(2u8, 95usize), (4, 156), (6, 95)] {
        let mut config = LinkConfig::new("N0AAA");
        config.engine.compression_enabled = true;
        config.engine.speed_level = level;
        let mut link = Link::new(config).unwrap();
        let session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
        link.session = Some(session);
        link.established();
        let mut x: u32 = 0x9E37_79B9;
        link.backlog = (0..2000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let seq = link.arq.as_ref().unwrap().tx.next_seq();
        let budget = coppa_protocol::modem::max_payload_for_level(level).unwrap();
        assert_eq!(
            expected,
            budget - MacPdu::HEADER_SIZE - TRANSPORT_HEADER_SIZE - 1
        );
        assert_eq!(
            link.fit_chunk_len(seq, link.core.speed_level()),
            expected,
            "level {level}"
        );
    }
}

// ── COP-272: restarted peer, lost CONNECT_CFM, silent peer ──

/// The two pairs COP-272 checks: the v1 pair, and the floor-enabled pair
/// with the default config that C and Python use (level 1, compression off).
fn cop272_pairs() -> Vec<(&'static str, Cable)> {
    vec![("v1", Cable::pair()), ("floor", floor_pair(1, true))]
}

/// Destroy the caller without disconnecting and build it again with the
/// same config, as an app that was killed and restarted.
fn restart_caller(c: &mut Cable) {
    c.a = Link::new(c.a.config().clone()).expect("caller config");
    c.a_out.fill(0.0);
    c.a_dropping = false;
}

/// Run until the caller emits an event, recording the virtual time of each
/// frame it decodes into `last_decode`. Returns the time of the event and
/// the events, or `None` after `limit` past the last decode.
fn run_until_caller_event(
    c: &mut Cable,
    last_decode: &mut Duration,
    limit: Duration,
) -> Option<(Duration, Vec<LinkEvent>)> {
    loop {
        let at = c.t;
        let decoded = c.a.frames_received();
        c.tick();
        if c.a.frames_received() > decoded {
            *last_decode = at;
        }
        let got = events(&mut c.a);
        if !got.is_empty() {
            return Some((at, got));
        }
        if at.saturating_sub(*last_decode) > limit {
            return None;
        }
    }
}

/// Call B from A by hand, recording when A last decoded a frame, until both
/// connect. Returns that time.
fn connect_recording_decodes(c: &mut Cable) -> Duration {
    let now = c.now();
    c.a.connect("N0BBB", now).expect("connect");
    let mut last_decode = Duration::ZERO;
    let end = c.t + Duration::from_secs(60);
    while c.t < end {
        let at = c.t;
        let decoded = c.a.frames_received();
        c.tick();
        if c.a.frames_received() > decoded {
            last_decode = at;
        }
        if c.a.state() == LinkState::Connected && c.b.state() == LinkState::Connected {
            return last_decode;
        }
    }
    panic!("handshake did not complete");
}

#[test]
fn cop272_a_restarted_caller_reconnects_after_the_guard() {
    for (name, mut c) in cop272_pairs() {
        c.connect();
        events(&mut c.a);
        events(&mut c.b);
        c.run_until(Duration::from_secs(25), |_, _| false);
        restart_caller(&mut c);
        let now = c.now();
        c.a.connect("N0BBB", now).expect("connect");
        // The new caller is connecting until the ACK, and the listener from
        // the restart until the CFM, so this cannot hold early.
        assert!(
            c.run_until(Duration::from_secs(60), |a, b| {
                a.state() == LinkState::Connected && b.state() == LinkState::Connected
            }),
            "{name}: the restarted caller did not reconnect: A {}, B {}",
            c.a.state(),
            c.b.state()
        );
        assert_eq!(
            events(&mut c.b),
            vec![
                disconnected("N0AAA", DisconnectReason::Remote),
                connected("N0AAA")
            ],
            "{name}"
        );
        assert_eq!(events(&mut c.a), vec![connected("N0BBB")], "{name}");
        assert_eq!(c.b.remote(), Some("N0AAA"), "{name}");
        let data = payload(200);
        assert_eq!(
            deliver(&mut c, &data, Duration::from_secs(60)),
            data,
            "{name}"
        );
    }
}

#[test]
fn cop272_a_restart_inside_the_guard_or_while_not_listening_is_ignored() {
    for (name, listening, wait) in [
        ("inside the guard", true, Duration::ZERO),
        ("not listening", false, Duration::from_secs(25)),
    ] {
        let mut c = Cable::pair();
        c.connect();
        events(&mut c.a);
        events(&mut c.b);
        c.b.set_listening(listening);
        c.run_until(wait, |_, _| false);
        restart_caller(&mut c);
        let now = c.now();
        c.a.connect("N0BBB", now).expect("connect");
        assert!(
            c.run_until(Duration::from_secs(60), |a, _| a.state() == LinkState::Idle),
            "{name}: the new caller is still {}",
            c.a.state()
        );
        assert_eq!(
            events(&mut c.a),
            vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)],
            "{name}"
        );
        assert_eq!(events(&mut c.b), vec![], "{name}");
        assert_eq!(c.b.state(), LinkState::Connected, "{name}");
    }
}

#[test]
fn cop272_a_lost_cfm_with_nothing_to_send_still_connects() {
    for (name, mut c) in cop272_pairs() {
        c.drop_a = vec![1];
        let now = c.now();
        c.a.connect("N0BBB", now).expect("connect");
        c.run_until(Duration::from_secs(60), |_, _| false);
        assert_eq!(c.a.state(), LinkState::Connected, "{name}");
        assert_eq!(c.b.state(), LinkState::Connected, "{name}");
        assert_eq!(events(&mut c.a), vec![connected("N0BBB")], "{name}");
        assert_eq!(events(&mut c.b), vec![connected("N0AAA")], "{name}");
        // REQ, CFM (dropped), up to three CFM replays, one keepalive.
        assert!(
            c.a.frames_transmitted() <= 6,
            "{name}: the caller keyed {} frames",
            c.a.frames_transmitted()
        );
    }
}

#[test]
fn cop272_timed_cfm_replays_are_bounded_and_stop_when_the_answerer_is_heard() {
    // Nobody sends: REQ, CFM and three timed replays, then no more.
    let mut c = Cable::pair();
    c.connect();
    c.run_until(Duration::from_secs(20), |_, _| false);
    assert_eq!(c.a.frames_transmitted(), 5);

    // The answerer sends at once: its data proves it took the CFM, so the
    // caller keys only REQ, CFM and its ACK.
    let mut c = Cable::pair();
    c.connect();
    let data = payload(24);
    c.b.send(&data).expect("send");
    c.run_until(Duration::from_secs(20), |_, _| false);
    assert_eq!(c.a.frames_transmitted(), 3);
    assert_eq!(c.a.received_len(), 24);
    assert_eq!(Cable::recv_all(&mut c.a), data);
}

#[test]
fn cop272_a_silent_peer_ends_the_link_with_timeout() {
    for (name, mut c) in cop272_pairs() {
        let mut last_decode = connect_recording_decodes(&mut c);
        events(&mut c.a);
        events(&mut c.b);
        let k = c.b.frames_transmitted();
        c.drop_b = (k..k + 1_000).collect();
        let (at, got) = run_until_caller_event(&mut c, &mut last_decode, Duration::from_secs(190))
            .unwrap_or_else(|| panic!("{name}: the caller never noticed the silent peer"));
        assert_eq!(
            got,
            vec![disconnected("N0BBB", DisconnectReason::Timeout)],
            "{name}"
        );
        let silent = at - last_decode;
        assert!(
            silent >= Duration::from_secs(180) && silent <= Duration::from_secs(185),
            "{name}: ended {silent:?} after the last decode"
        );
    }
}

#[test]
fn cop272_a_restarted_listener_is_noticed_and_redialled() {
    let mut c = Cable::pair();
    let mut last_decode = connect_recording_decodes(&mut c);
    events(&mut c.a);
    events(&mut c.b);
    let mut b = Link::new(c.b.config().clone()).expect("listener config");
    b.set_listening(true);
    c.b = b;
    c.b_out.fill(0.0);
    let (at, got) = run_until_caller_event(&mut c, &mut last_decode, Duration::from_secs(190))
        .expect("the caller never noticed the restarted listener");
    assert_eq!(got, vec![disconnected("N0BBB", DisconnectReason::Timeout)]);
    let silent = at - last_decode;
    assert!(
        silent >= Duration::from_secs(180) && silent <= Duration::from_secs(185),
        "ended {silent:?} after the last decode"
    );
    let now = c.now();
    c.a.connect("N0BBB", now).expect("redial");
    assert!(c.run_until(Duration::from_secs(30), |a, b| {
        a.state() == LinkState::Connected && b.state() == LinkState::Connected
    }));
}

#[test]
fn cop272_the_idle_rule_waits_180_s_and_375_s_after_peer_data() {
    for (peer_data, hold) in [(false, 180.0), (true, 375.0)] {
        let mut link = established_link(1, LinkCapabilities::default());
        let t0 = Instant::now();
        link.last_peer_frame = Some(t0);
        if peer_data {
            link.last_peer_data = Some(t0);
        }
        let mut tx = vec![0.0; 8 * 48_000];
        let mut at = |link: &mut Link, secs: f64| {
            link.process(t0 + Duration::from_secs_f64(secs), &[], &mut tx);
            link.state()
        };
        if peer_data {
            assert_eq!(at(&mut link, 179.9), LinkState::Connected);
            assert_eq!(at(&mut link, 180.0), LinkState::Connected);
        }
        assert_eq!(at(&mut link, hold - 0.1), LinkState::Connected, "{hold}");
        assert_ne!(at(&mut link, hold), LinkState::Connected, "{hold}");
        assert_eq!(
            events(&mut link),
            vec![
                connected("N0BBB"),
                disconnected("N0BBB", DisconnectReason::Timeout)
            ],
            "{hold}"
        );
    }
}

#[test]
fn cop272_an_idle_pair_keys_keepalives_both_ways_and_stays_connected() {
    for ((name, mut c), least) in cop272_pairs().into_iter().zip([8, 6]) {
        c.connect();
        events(&mut c.a);
        events(&mut c.b);
        let (a0, b0) = (c.a.frames_transmitted(), c.b.frames_transmitted());
        assert!(
            !c.run_until(Duration::from_secs(300), |a, b| {
                a.state() != LinkState::Connected || b.state() != LinkState::Connected
            }),
            "{name}: the idle pair ended: A {}, B {}",
            c.a.state(),
            c.b.state()
        );
        assert_eq!(events(&mut c.a), vec![], "{name}");
        assert_eq!(events(&mut c.b), vec![], "{name}");
        let (a_keyed, b_keyed) = (c.a.frames_transmitted() - a0, c.b.frames_transmitted() - b0);
        assert!(
            a_keyed >= least && b_keyed >= least,
            "{name}: A keyed {a_keyed}, B keyed {b_keyed}, want at least {least} each"
        );
    }
}

/// COP-273: the Link's data and ACK builders against SPEC §21 rows P04 to
/// P07, the literals coppad's `session_builders_emit_spec_21_vectors` pins.
/// VK3ABC sends the data; W1AW (callsigns swapped) ACKs it.
#[test]
fn builders_emit_spec_21_vectors() {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let now = Instant::now();
    let vk = Callsign::new("VK3ABC").unwrap();
    let w1 = Callsign::new("W1AW").unwrap();
    let caller = Session::new(
        0,
        vk.clone(),
        w1.clone(),
        0,
        LinkCapabilities::default(),
        now,
    );
    let callee = Session::new(0, w1, vk, 0, LinkCapabilities::default(), now);
    let mut rx = ArqRx::new(SESSION_ARQ_WINDOW);
    assert_eq!(
        hex(&session_data_frame(&caller, 0, b"HELLO")),
        "105dc05700000058b781083000000100000000000048454c4c4f"
    );
    rx.receive(0, b"HELLO".to_vec());
    assert_eq!(
        hex(&session_ack_frame(&callee, &rx, None)),
        "1158b7810830005dc0570000000002000100000000"
    );
    assert_eq!(
        hex(&session_data_frame(&caller, 1, b"73")),
        "105dc05700000058b78108300000010100000000003733"
    );
    rx.receive(1, b"73".to_vec());
    assert_eq!(
        hex(&session_ack_frame(&callee, &rx, None)),
        "1158b7810830005dc0570000000002000200000000"
    );
}

// ── busy-channel wait (COP-309) ───────────────────────────────────────

/// One level-1 CONNECT_REQ from an unrelated caller (N0XXX to N0ZZZ, floor
/// off): the other station's signal the busy-channel tests put on the air.
fn other_station_frame() -> &'static [f32] {
    static FRAME: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    FRAME.get_or_init(|| {
        let mut config = LinkConfig::new("N0XXX");
        config.robust_floor = false;
        let mut other = Link::new(config).expect("other station");
        let base = Instant::now();
        other.connect("N0ZZZ", base).expect("connect");
        let (mut frame, mut out, mut t) = (Vec::new(), vec![0.0; BLOCK], Duration::ZERO);
        loop {
            let n = other.process(base + t, &[], &mut out);
            frame.extend_from_slice(&out[..n]);
            t += TICK;
            if !other.is_transmitting() {
                break;
            }
        }
        assert!(frame.len() > 20 * BLOCK, "frame is {} samples", frame.len());
        frame
    })
}

/// Samples at 48 kHz in `ms` milliseconds.
fn samples_in(ms: u64) -> usize {
    (ms * 48) as usize
}

/// Receive audio for one station: a seeded quiet noise bed plus copies of
/// [`other_station_frame`] starting at the given sample offsets.
struct Air {
    starts: Vec<usize>,
    pos: usize,
    rng: u32,
}

impl Air {
    /// The bed alone.
    fn quiet() -> Self {
        Self::with_frames(Vec::new())
    }

    fn with_frames(starts: Vec<usize>) -> Self {
        Self {
            starts,
            pos: 0,
            rng: 0x2545_F491,
        }
    }

    /// The frame from `first_ms`, repeated with a 600 ms gap after each copy
    /// for as long as a copy starts before `until_ms`.
    fn repeating(first_ms: u64, until_ms: u64) -> Self {
        let period = other_station_frame().len() + samples_in(600);
        let starts = (samples_in(first_ms)..samples_in(until_ms))
            .step_by(period)
            .collect();
        Self::with_frames(starts)
    }

    /// The next 20 ms block.
    fn block(&mut self) -> Vec<f32> {
        let frame = other_station_frame();
        let mut out: Vec<f32> = (0..BLOCK)
            .map(|_| {
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 17;
                self.rng ^= self.rng << 5;
                // Uniform in [-0.017, 0.017]: rms about 0.01.
                (self.rng as f32 / u32::MAX as f32 - 0.5) * 0.034
            })
            .collect();
        for &start in &self.starts {
            for (i, sample) in out.iter_mut().enumerate() {
                let at = self.pos + i;
                if at >= start && at - start < frame.len() {
                    *sample += frame[at - start];
                }
            }
        }
        self.pos += BLOCK;
        out
    }
}

/// One link fed [`Air`] in lockstep 20 ms ticks; its own audio goes nowhere.
struct Solo {
    link: Link,
    air: Air,
    base: Instant,
    /// Time of the next tick.
    t: Duration,
}

impl Solo {
    fn new(link: Link, air: Air) -> Self {
        Self {
            link,
            air,
            base: Instant::now(),
            t: Duration::ZERO,
        }
    }

    fn now(&self) -> Instant {
        self.base + self.t
    }

    /// Process one block at [`Self::now`]; returns the signal length played.
    fn tick(&mut self) -> usize {
        let rx = self.air.block();
        let mut out = vec![0.0; BLOCK];
        let now = self.now();
        let n = self.link.process(now, &rx, &mut out);
        assert!(out[n..].iter().all(|&s| s == 0.0));
        self.t += TICK;
        n
    }

    /// Tick until the next tick is at `t`; returns the samples played.
    fn run_to(&mut self, t: Duration) -> usize {
        let mut played = 0;
        while self.t < t {
            played += self.tick();
        }
        played
    }
}

/// A floor-off link for N0AAA waiting up to `busy_wait` for a clear channel.
fn waiting_link(busy_wait: Duration) -> Link {
    let mut config = LinkConfig::new("N0AAA");
    config.robust_floor = false;
    config.busy_wait = busy_wait;
    Link::new(config).expect("link")
}

const WAIT: Duration = Duration::from_secs(60);

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[test]
fn busy_channel_reports_receive_transitions() {
    // The reading does not depend on the wait setting.
    for busy_wait in [Duration::ZERO, WAIT] {
        let mut s = Solo::new(
            waiting_link(busy_wait),
            Air::with_frames(vec![samples_in(3000)]),
        );
        assert!(!s.link.channel_busy(), "starts clear");
        let mut transitions = Vec::new();
        let mut busy = false;
        while s.t < ms(8000) {
            let at = s.t;
            assert_eq!(s.tick(), 0, "an idle link keys nothing");
            if s.link.channel_busy() != busy {
                busy = s.link.channel_busy();
                transitions.push((at, busy));
            }
        }
        let frame_end = ms(3000) + ms(other_station_frame().len() as u64 / 48);
        assert_eq!(transitions.len(), 2, "{transitions:?}");
        let (busy_at, became_busy) = transitions[0];
        let (clear_at, became_clear) = transitions[1];
        assert!(became_busy && !became_clear, "{transitions:?}");
        assert!(busy_at > ms(3000) && busy_at < frame_end, "{transitions:?}");
        assert!(
            clear_at > frame_end && clear_at < frame_end + ms(600),
            "{transitions:?}"
        );
        assert_eq!(s.link.state(), LinkState::Idle);
        assert_eq!(s.link.frames_received(), 1, "the frame decoded too");
    }
}

#[test]
fn busy_channel_holds_connect_until_clear() {
    let mut s = Solo::new(waiting_link(WAIT), Air::repeating(3000, 12_000));
    // Inside the other station's second frame.
    assert_eq!(s.run_to(ms(5400)), 0);
    assert!(s.link.channel_busy(), "the other station is on the air");
    let dial = s.now();
    s.link.connect("N0BBB", dial).expect("connect");
    let mut transitions = Vec::new();
    let mut busy = true;
    let mut keyed_at = None;
    while s.t < ms(20_000) {
        let at = s.t;
        let n = s.tick();
        if s.link.channel_busy() != busy {
            busy = s.link.channel_busy();
            transitions.push((at, busy));
        }
        if n > 0 {
            keyed_at = Some(at);
            break;
        }
        assert_eq!(s.link.state(), LinkState::Connecting);
        assert!(events(&mut s.link).is_empty());
    }
    let keyed_at = keyed_at.expect("the request never keyed");
    // A short clear window between the other station's frames, then busy
    // again, before the final clear interval.
    let clear_then_busy = transitions
        .windows(2)
        .any(|w| !w[0].1 && w[1].1 && w[1].0 - w[0].0 < ms(1000));
    assert!(clear_then_busy, "{transitions:?}");
    let &(last_clear, became_busy) = transitions.last().expect("transitions");
    assert!(!became_busy, "{transitions:?}");
    // Keyed on the first tick once clear for turnaround + 500 ms.
    assert_eq!(keyed_at, last_clear + ms(1000), "{transitions:?}");
    assert_eq!(s.link.frames_transmitted(), 1);
    assert_eq!(s.link.req_attempts, 1);
}

#[test]
fn busy_channel_wait_expires_before_turnaround() {
    let mut s = Solo::new(waiting_link(WAIT), Air::repeating(3000, 75_000));
    // Find the other station's frame period by its decodes, then dial so the
    // bound ends about 100 ms after one of them: the turnaround would hold
    // any key-up at expiry.
    let mut decodes = Vec::new();
    while decodes.len() < 2 {
        let at = s.t;
        let before = s.link.frames_received();
        assert_eq!(s.tick(), 0);
        if s.link.frames_received() > before {
            decodes.push(at);
        }
    }
    assert!(decodes[1] - decodes[0] < ms(2100));
    // The exact period of the copies; decodes land on 20 ms ticks.
    let period =
        Duration::from_secs_f64((other_station_frame().len() + samples_in(600)) as f64 / 48_000.0);
    let periods = (WAIT.as_secs_f64() / period.as_secs_f64()) as u32 + 1;
    let target = decodes[1] + period * periods + ms(200) - WAIT;
    s.run_to(target);
    let dial_at = s.t;
    let dial = s.now();
    s.link.connect("N0BBB", dial).expect("connect");
    let mut last_decode = decodes[1];
    while s.t < dial_at + WAIT {
        let at = s.t;
        let before = s.link.frames_received();
        assert_eq!(s.tick(), 0, "keyed at {at:?} while the channel was busy");
        if s.link.frames_received() > before {
            last_decode = at;
        }
        assert_eq!(s.link.state(), LinkState::Connecting, "at {at:?}");
        assert!(events(&mut s.link).is_empty(), "at {at:?}");
    }
    assert!(
        dial_at + WAIT - last_decode < s.link.config().turnaround,
        "the turnaround holds key-up at expiry"
    );
    assert_eq!(s.tick(), 0, "nothing keyed at expiry");
    assert_eq!(s.link.state(), LinkState::Idle);
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::ChannelBusy)]
    );
    assert_eq!(s.run_to(dial_at + WAIT + ms(5000)), 0, "no later key-up");
    assert!(events(&mut s.link).is_empty());
    assert_eq!(s.link.frames_transmitted(), 0);
}

#[test]
fn busy_channel_disabled_keys_on_next_process() {
    assert_eq!(LinkConfig::new("N0AAA").busy_wait, Duration::ZERO);
    let default_off = {
        let mut config = LinkConfig::new("N0AAA");
        config.robust_floor = false;
        Link::new(config).expect("link")
    };
    let explicit_zero = waiting_link(Duration::ZERO);
    let mut set_to_zero = waiting_link(WAIT);
    set_to_zero.set_busy_wait(Duration::ZERO);
    for link in [default_off, explicit_zero, set_to_zero] {
        let mut s = Solo::new(link, Air::with_frames(vec![samples_in(3000)]));
        while !s.link.channel_busy() {
            assert_eq!(s.tick(), 0);
            assert!(s.t < ms(5000), "the frame never read busy");
        }
        // Still inside the frame, before it has decoded: no turnaround.
        assert_eq!(s.link.frames_received(), 0);
        let now = s.now();
        s.link.connect("N0BBB", now).expect("connect");
        assert_eq!(s.tick(), BLOCK, "keyed on the next process call");
        assert!(s.link.channel_busy());
    }
}

#[test]
fn busy_channel_clear_dial_has_no_extra_hold() {
    let mut s = Solo::new(waiting_link(WAIT), Air::quiet());
    assert_eq!(s.run_to(ms(3000)), 0);
    assert!(!s.link.channel_busy());
    let now = s.now();
    s.link.connect("N0BBB", now).expect("connect");
    assert_eq!(s.tick(), BLOCK, "no busy reading: no hold");
}

/// Dial at 4 s on `air` with `busy_wait`, one request and a 30 s RTO, and
/// nobody answering. Returns (first key-up, end) times and the end event.
fn unanswered_call(busy_wait: Duration, air: Air) -> (Duration, Duration, Vec<LinkEvent>) {
    let mut config = LinkConfig::new("N0AAA");
    config.robust_floor = false;
    config.connect_retries = 0;
    config.initial_rto = Duration::from_secs(30);
    config.busy_wait = busy_wait;
    let mut s = Solo::new(Link::new(config).expect("link"), air);
    s.run_to(ms(4000));
    let now = s.now();
    s.link.connect("N0BBB", now).expect("connect");
    let mut keyed_at = None;
    while s.link.state() != LinkState::Idle {
        let at = s.t;
        if s.tick() > 0 && keyed_at.is_none() {
            keyed_at = Some(at);
        }
        assert!(s.t < ms(200_000), "the call never ended");
    }
    let keyed_at = keyed_at.expect("never keyed");
    (keyed_at, s.t - TICK, events(&mut s.link))
}

#[test]
fn busy_channel_handshake_clock_starts_at_first_key() {
    // Control: the same call on a quiet channel keys at once.
    let (control_key, control_end, control_events) = unanswered_call(Duration::ZERO, Air::quiet());
    assert_eq!(control_key, ms(4000));
    assert_eq!(
        control_events,
        vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)]
    );
    // Busy until about 37 s after the dial; the request keys after the
    // 30 s handshake timeout would have run from the dial.
    let (keyed_at, end, got) = unanswered_call(WAIT, Air::repeating(3000, 41_000));
    assert!(
        keyed_at - ms(4000) > Duration::from_secs(30),
        "keyed at {keyed_at:?}"
    );
    assert!(keyed_at < ms(4000) + WAIT);
    assert_eq!(
        got,
        vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)]
    );
    assert_eq!(
        end - keyed_at,
        Duration::from_secs(30),
        "first key-up + 30 s"
    );
    assert_eq!(
        end - keyed_at,
        control_end - control_key,
        "the usual timing from key-up"
    );
}

#[test]
fn busy_channel_retry_uses_original_bound() {
    let bound = Duration::from_secs(12);
    // Quiet at the dial (3 s); the other station starts 2.5 s later, after
    // the first request has played and before its retry is due.
    let mut s = Solo::new(waiting_link(bound), Air::repeating(5500, 40_000));
    s.run_to(ms(3000));
    let dial = s.t;
    let now = s.now();
    s.link.connect("N0BBB", now).expect("connect");
    assert_eq!(
        s.tick(),
        BLOCK,
        "the first request keys on the clear channel"
    );
    while s.link.is_transmitting() {
        s.tick();
    }
    let mut retry_held = false;
    while s.link.state() != LinkState::Idle {
        let at = s.t;
        assert_eq!(s.tick(), 0, "keyed at {at:?}");
        if s.link.state() == LinkState::Idle {
            assert_eq!(at, dial + bound, "ended by the dial's bound");
            break;
        }
        if s.link
            .queue
            .front()
            .is_some_and(|f| f.kind == FrameKind::Req)
        {
            assert!(s.link.channel_busy() || s.link.busy_cleared_at.is_some());
            retry_held = true;
        }
        assert!(at < dial + bound, "bound did not end the call");
    }
    assert!(retry_held, "the retry was queued and held");
    assert_eq!(s.link.frames_transmitted(), 1);
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)]
    );
}

/// A link fed 3 s of the bed and then the start of another station's frame
/// until it reads busy, before that frame can decode.
fn busy_solo(link: Link) -> Solo {
    let mut s = Solo::new(link, Air::with_frames(vec![samples_in(3000)]));
    while !s.link.channel_busy() {
        assert_eq!(s.tick(), 0);
        assert!(s.t < ms(5000), "the frame never read busy");
    }
    assert_eq!(s.link.frames_received(), 0);
    s
}

fn pdu(bytes: &[u8]) -> MacPdu {
    MacPdu::from_bytes(bytes).expect("pdu")
}

#[test]
fn busy_channel_does_not_hold_replies() {
    // CONNECT_ACK: a wait-enabled answerer replies while it reads busy.
    {
        let mut config = LinkConfig::new("N0BBB");
        config.robust_floor = false;
        config.busy_wait = WAIT;
        let mut b = busy_solo(Link::new(config).expect("b"));
        b.link.set_listening(true);
        let mut a = waiting_link(Duration::ZERO);
        a.connect("N0BBB", b.now()).expect("connect");
        let req = a.req_frame.clone().expect("req");
        let now = b.now();
        b.link.handle_pdu(pdu(&req), now, None);
        assert_eq!(b.link.state(), LinkState::Connecting);
        assert_eq!(b.tick(), BLOCK, "CONNECT_ACK keyed at the turnaround");
        assert!(b.link.channel_busy());
    }
    // Data ACK: a wait-enabled caller, connected, acknowledges while busy.
    {
        let mut a = busy_solo(waiting_link(WAIT));
        let mut b = Link::new(LinkConfig {
            robust_floor: false,
            ..LinkConfig::new("N0BBB")
        })
        .expect("b");
        b.set_listening(true);
        let now = a.now();
        a.link.connect("N0BBB", now).expect("connect");
        let req = a.link.req_frame.clone().expect("req");
        b.handle_pdu(pdu(&req), now, None);
        let ack = b.queue.pop_front().expect("CONNECT_ACK").bytes;
        a.link.handle_pdu(pdu(&ack), now, None);
        assert_eq!(a.link.state(), LinkState::Connected);
        assert_eq!(a.tick(), BLOCK, "CONNECT_CFM keyed while busy");
        assert!(a.link.queue.is_empty(), "the CONNECT_CFM left the queue");
        while a.link.is_transmitting() {
            a.tick();
        }
        assert!(a.link.channel_busy(), "kept while transmitting");
        // The answerer's first data frame.
        let seq = b.arq.as_ref().map_or(0, |q| q.tx.next_seq());
        let data = session_data_frame(b.session.as_ref().expect("session"), seq, b"hi");
        let now = a.now();
        a.link.handle_pdu(pdu(&data), now, None);
        assert!(a
            .link
            .queue
            .front()
            .is_some_and(|f| f.kind == FrameKind::Ack));
        assert_eq!(a.tick(), BLOCK, "data ACK keyed while busy");
        assert!(a.link.channel_busy());
    }
    // A late CONNECT_ACK while a retry is held: the retry drops and the
    // CONNECT_CFM keys at the turnaround.
    {
        let mut s = Solo::new(waiting_link(WAIT), Air::repeating(5000, 30_000));
        s.run_to(ms(3000));
        let now = s.now();
        s.link.connect("N0BBB", now).expect("connect");
        assert_eq!(s.tick(), BLOCK);
        while s.link.is_transmitting() {
            s.tick();
        }
        let mut b = Link::new(LinkConfig {
            robust_floor: false,
            ..LinkConfig::new("N0BBB")
        })
        .expect("b");
        b.set_listening(true);
        b.handle_pdu(pdu(&s.link.req_frame.clone().expect("req")), now, None);
        let ack = b.queue.pop_front().expect("CONNECT_ACK").bytes;
        let turnaround = s.link.config().turnaround;
        loop {
            assert_eq!(s.tick(), 0);
            let now = s.now();
            let held = s.link.req_attempts == 1
                && s.link
                    .queue
                    .front()
                    .is_some_and(|f| f.kind == FrameKind::Req);
            let past_turnaround = s
                .link
                .last_decode
                .is_none_or(|d| now.saturating_duration_since(d) >= turnaround);
            if held && s.link.channel_busy() && past_turnaround {
                break;
            }
            assert!(
                s.t < ms(30_000),
                "the retry was never held on a busy channel"
            );
        }
        let now = s.now();
        s.link.handle_pdu(pdu(&ack), now, None);
        assert!(s.link.queue.iter().all(|f| f.kind != FrameKind::Req));
        assert_eq!(s.tick(), BLOCK, "CONNECT_CFM keyed while busy");
        assert!(s.link.channel_busy());
        assert_eq!(s.link.state(), LinkState::Connected);
    }
}

#[test]
fn busy_channel_cancel_allows_redial() {
    let mut s = Solo::new(
        waiting_link(Duration::from_secs(2)),
        Air::repeating(3000, 25_000),
    );
    s.run_to(ms(4000));
    let now = s.now();
    s.link.connect("N0BBB", now).expect("connect");
    s.run_to(ms(4500));
    // The setter changes the next dial only.
    s.link.set_busy_wait(Duration::from_secs(10));
    assert_eq!(s.run_to(ms(6000)), 0);
    assert_eq!(s.link.state(), LinkState::Connecting);
    assert_eq!(s.tick(), 0);
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::ChannelBusy)]
    );
    // Redial, then cancel while held.
    let now = s.now();
    s.link.connect("N0BBB", now).expect("redial");
    assert_eq!(s.run_to(ms(7020)), 0);
    let now = s.now();
    s.link.disconnect(now).expect("cancel");
    assert_eq!(s.link.state(), LinkState::Idle);
    assert!(s.link.queue.is_empty(), "the held request is discarded");
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::Local)]
    );
    // A fresh dial gets a fresh 10 s deadline.
    let redial = s.t;
    let now = s.now();
    s.link.connect("N0BBB", now).expect("fresh dial");
    assert_eq!(s.run_to(redial + Duration::from_secs(10)), 0);
    assert_eq!(s.link.state(), LinkState::Connecting);
    assert!(events(&mut s.link).is_empty());
    assert_eq!(s.tick(), 0);
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::ChannelBusy)]
    );
    assert_eq!(s.link.frames_transmitted(), 0);
}

#[test]
fn busy_channel_turnaround_hold_stays_bounded() {
    // A first request held only by the turnaround (frames decoding without
    // end, the detector reading clear) still ends: the handshake timeout
    // runs from the end of the busy-wait bound.
    let bound = Duration::from_secs(2);
    let mut s = Solo::new(waiting_link(bound), Air::quiet());
    s.run_to(ms(3000));
    let dial = s.t;
    let now = s.now();
    s.link.connect("N0BBB", now).expect("connect");
    while s.link.state() != LinkState::Idle {
        let at = s.t;
        s.link.last_decode = Some(s.now());
        assert_eq!(s.tick(), 0, "the turnaround holds every tick");
        assert!(!s.link.channel_busy());
        assert!(at <= dial + bound + Duration::from_secs(60), "never ended");
    }
    assert_eq!(s.t - TICK, dial + bound + Duration::from_secs(30));
    assert_eq!(
        events(&mut s.link),
        vec![disconnected("N0BBB", DisconnectReason::HandshakeFailed)]
    );
}

// ── COP-300: the negotiated compression bit gates session frames ──

/// COP-300: 2,000 bytes of uppercase ham text.
fn cop300_text() -> Vec<u8> {
    b"CQ CQ CQ DE N0AAA N0AAA PSE K. QTH IS DENVER, RIG RUNS 100 WATTS INTO A DIPOLE. "
        .iter()
        .copied()
        .cycle()
        .take(2000)
        .collect()
}

/// COP-300: an HF_STANDARD engine at level 8, compression as given.
fn cop300_engine(compression: bool) -> EngineConfig {
    EngineConfig {
        speed_level: 8,
        compression_enabled: compression,
        ..EngineConfig::from_profile(&crate::profiles::HF_STANDARD)
    }
}

/// COP-300: connect A (engine `a`) to B (engine `b`), send `data` from A,
/// and return every on-air OFDM payload A keyed after the handshake (raw,
/// before any decompression) and the bytes B's host received.
fn cop300_transfer(a: EngineConfig, b: EngineConfig, data: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let mut a_config = LinkConfig::new("N0AAA");
    a_config.engine = a;
    let mut b_config = LinkConfig::new("N0BBB");
    b_config.engine = b;
    let mut c = Cable::new(a_config, b_config);
    c.b.set_listening(true);
    c.connect();
    // A compression-off tap on A's audio sees the raw on-air payloads.
    let mut tap = CoppaCore::with_config(cop300_engine(false));
    c.a.send(data).expect("send");
    let (mut frames, mut received) = (Vec::new(), Vec::new());
    let end = c.t + Duration::from_secs(900);
    while received.len() < data.len() && c.t < end {
        c.tick();
        for frame in tap.push_samples(&c.a_out) {
            frames.push(frame.payload.expect("the tap decodes A's frames"));
        }
        received.extend(Cable::recv_all(&mut c.b));
    }
    (frames, received)
}

/// COP-300 (AC6): the Link advertises flags bit 0 from its engine config.
#[test]
fn cop300_session_caps_follow_the_engine_compression() {
    for compression in [false, true] {
        let mut config = LinkConfig::new("N0AAA");
        config.engine = cop300_engine(compression);
        let link = Link::new(config).unwrap();
        let session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
        assert_eq!(session.local_caps.compression, compression);
    }
    let link = Link::new(LinkConfig::new("N0AAA")).unwrap();
    let session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
    assert!(
        !session.local_caps.compression,
        "the library default does not compress (P24)"
    );
}

/// COP-300 (AC7): a compressing Link in session with a compression-off
/// peer sends every session frame raw, and the peer's host receives
/// exactly the bytes sent. A matching compressing pair still envelopes.
#[test]
fn cop300_mixed_compression_links_deliver_intact() {
    let data = cop300_text();
    let (frames, received) = cop300_transfer(cop300_engine(true), cop300_engine(false), &data);
    assert_eq!(
        received, data,
        "the compression-off host gets the text intact"
    );
    assert!(!frames.is_empty());
    for (i, frame) in frames.iter().enumerate() {
        assert_ne!(frame.first(), Some(&0xFE), "mixed frame {i} is raw");
    }

    let (frames, received) = cop300_transfer(cop300_engine(true), cop300_engine(true), &data);
    assert_eq!(received, data, "the matching pair delivers the text intact");
    assert!(
        frames.iter().any(|f| f.first() == Some(&0xFE)),
        "a matching compressing pair still sends the envelope"
    );
}

// ── COP-298: two-way floor sessions serialize their directions ──

/// A link at level 4 (compression off) named `local` with an established
/// session to `remote` that negotiated `caps`.
fn cop298_link(local: &str, remote: &str, caps: LinkCapabilities) -> Link {
    let mut config = LinkConfig::new(local);
    config.engine.speed_level = 4;
    config.engine.compression_enabled = false;
    let mut link = Link::new(config).unwrap();
    let mut session = link.new_session(Callsign::new(remote).unwrap(), 0, Instant::now());
    session.negotiated = Some(caps);
    session.state = session::SessionState::Established;
    link.session = Some(session);
    link.established();
    let _ = events(&mut link);
    link
}

/// Put one 20-byte segment in flight, keyed at `t0`.
fn cop298_in_flight(link: &mut Link, t0: Instant) {
    link.arq
        .as_mut()
        .unwrap()
        .tx
        .send(vec![0x5A; 20], t0)
        .unwrap();
    link.data_keyed_at = Some(t0);
}

fn cop298_transmits(link: &Link) -> Option<u8> {
    let tx = &link.arq.as_ref().unwrap().tx;
    tx.transmit_count(tx.send_base())
}

fn cop298_queued(link: &Link, kind: FrameKind) -> usize {
    link.queue.iter().filter(|f| f.kind == kind).count()
}

/// Run two links with 600 distinct bytes queued each way, erasing OFDM from
/// `erase_after` past connect (never when `None`), until both directions are
/// delivered and 120 s more have passed. Asserts no event after `Connected`.
/// Returns the virtual time from connect to the last byte delivered.
fn cop298_two_way(c: &mut Cable, erase_after: Option<Duration>, limit: Duration) -> Duration {
    let a_data = xorshift_bytes(600);
    let b_data: Vec<u8> = xorshift_bytes(600).iter().map(|b| b ^ 0xA5).collect();
    let a_call = c.a.config().callsign.clone();
    let b_call = c.b.config().callsign.clone();
    let now = c.now();
    c.a.connect(&b_call, now).expect("connect");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| {
            a.state() == LinkState::Connected && b.state() == LinkState::Connected
        }),
        "handshake did not complete"
    );
    assert_eq!(events(&mut c.a), [connected(&b_call)]);
    assert_eq!(events(&mut c.b), [connected(&a_call)]);
    let start = c.t;
    c.a.send(&a_data).unwrap();
    c.b.send(&b_data).unwrap();
    let mut at_a = Vec::new();
    let mut at_b = Vec::new();
    let mut done_at = None;
    loop {
        assert!(
            c.t - start < limit,
            "two-way transfer did not finish: B holds {} of 600, A holds {} of 600",
            at_b.len(),
            at_a.len()
        );
        if erase_after.is_some_and(|e| c.t - start >= e) {
            tick_erasing_ofdm(c);
        } else {
            c.tick();
        }
        let secs = (c.t - start).as_secs_f64();
        let ea = events(&mut c.a);
        assert!(ea.is_empty(), "A at {secs:.2}s: {ea:?}");
        let eb = events(&mut c.b);
        assert!(eb.is_empty(), "B at {secs:.2}s: {eb:?}");
        at_a.extend(Cable::recv_all(&mut c.a));
        at_b.extend(Cable::recv_all(&mut c.b));
        assert!(
            at_a.len() <= 600 && at_b.len() <= 600,
            "a byte arrived twice"
        );
        if done_at.is_none() && at_a.len() == 600 && at_b.len() == 600 {
            done_at = Some(c.t - start);
        }
        if done_at.is_some_and(|d| c.t - start >= d + Duration::from_secs(120)) {
            break;
        }
    }
    assert_eq!(at_b, a_data, "B must hold A's bytes, in order, once");
    assert_eq!(at_a, b_data, "A must hold B's bytes, in order, once");
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
    assert_eq!(c.a.received_len(), 0);
    assert_eq!(c.b.received_len(), 0);
    let done = done_at.unwrap();
    eprintln!(
        "{a_call}->{b_call} two-way 600 B, erase {erase_after:?}: both delivered at {:.1} s",
        done.as_secs_f64()
    );
    done
}

#[test]
fn cop298_two_way_floor_fallback_keeps_the_session() {
    // The ticket's scenario: without the COP-298 rules B ended with
    // RetriesExhausted at 267.34 s and nothing was delivered either way.
    let mut c = floor_pair(4, true);
    cop298_two_way(
        &mut c,
        Some(Duration::from_secs(6)),
        Duration::from_secs(2400),
    );
}

#[test]
fn cop298_two_way_clean_floor_pair_delivers_in_both_callsign_orders() {
    let mut c = floor_pair(4, true);
    cop298_two_way(&mut c, None, Duration::from_secs(300));
    // Swapped: N0BBB (which sorts after its peer) calls N0AAA.
    let mut c = floor_pair(4, true);
    std::mem::swap(&mut c.a, &mut c.b);
    c.a.set_listening(false);
    c.b.set_listening(true);
    cop298_two_way(&mut c, None, Duration::from_secs(300));
}

#[test]
fn cop298_peer_data_holds_own_data_and_pauses_the_slot() {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t0 = Instant::now();
    cop298_in_flight(&mut link, t0);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    // The peer's data is decoded after our RTO is already overdue.
    let heard = t0 + rto + Duration::from_secs(1);
    link.last_peer_data = Some(heard);
    let hold = floor_policy::floor_rto_floor(link.config.turnaround);
    assert_eq!(hold, Duration::from_secs(20));
    link.backlog.extend(xorshift_bytes(100));
    let data = session_data_frame(link.session.as_ref().unwrap(), 0, &[0x5A; 20]);
    link.queue.push_back(QueuedFrame {
        level: None,
        kind: FrameKind::Data,
        mode: None,
        bytes: data,
        retransmit: true,
    });
    let keepalive = link.session.as_mut().unwrap().keepalive(heard).unwrap();
    link.queue.push_back(QueuedFrame {
        level: None,
        kind: FrameKind::Control,
        mode: None,
        bytes: keepalive.to_bytes(),
        retransmit: false,
    });
    link.queue_ack(None);
    assert!(link.peer_data_hold(heard));

    // Only the reply keys, though it is queued behind data and a keepalive.
    let now = heard + Duration::from_secs(1);
    link.key_up(now);
    assert_eq!(link.frames_tx, 1, "the ACK keys");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    assert_eq!(cop298_queued(&link, FrameKind::Data), 1);
    assert_eq!(cop298_queued(&link, FrameKind::Control), 1);
    link.tx_samples.clear();
    link.key_up(now);
    assert_eq!(
        link.frames_tx, 1,
        "no data or keepalive keys during the hold"
    );
    // A queued fragment progress reply or CONNECT_CFM keys too.
    for kind in [FrameKind::FragmentAck, FrameKind::Cfm] {
        link.queue.push_back(QueuedFrame {
            level: None,
            kind,
            mode: None,
            bytes: keepalive.to_bytes(),
            retransmit: false,
        });
        link.tx_samples.clear();
        link.key_up(now);
        assert_eq!(
            cop298_queued(&link, kind),
            0,
            "{kind:?} keys during the hold"
        );
    }
    assert_eq!(link.frames_tx, 3);
    // No new chunk is cut, even with nothing in flight.
    link.queue.clear();
    link.tx_samples.clear();
    let mut idle = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    idle.last_peer_data = Some(heard);
    idle.backlog.extend(xorshift_bytes(100));
    idle.key_up(now);
    assert_eq!(idle.frames_tx, 0, "no new chunk is cut during the hold");
    assert_eq!(idle.backlog.len(), 100);

    // The overdue slot neither fires, backs off nor counts a transmission.
    let before = cop298_transmits(&link);
    for dt in [0, 5, 19] {
        link.run_retransmits(heard + Duration::from_secs(dt));
        assert_eq!(cop298_transmits(&link), before);
        assert_eq!(link.arq.as_ref().unwrap().tx.rto(), rto);
        assert!(link.queue.is_empty(), "a retry was queued during the hold");
    }
    assert_eq!(link.state(), LinkState::Connected);

    // From 20 s after the decode, the overdue retry is queued.
    let end = heard + hold;
    assert!(!link.peer_data_hold(end));
    link.run_retransmits(end);
    assert_eq!(cop298_transmits(&link), before.map(|n| n + 1));
    assert_eq!(cop298_queued(&link, FrameKind::Data), 1);
    assert!(
        link.arq.as_ref().unwrap().tx.rto() > rto,
        "the retry backs off"
    );
}

/// COP-389: the R1 window [`Link::peer_data_window`] sizes after OFDM
/// peer data at `level` on `link`'s own profile selection.
fn cop389_ofdm_window(link: &Link, level: u8) -> Duration {
    let profile =
        CoppaCore::select_ofdm_profile(level, link.core.cp_mode(), link.core.config().ofdm_band);
    floor_policy::ofdm_peer_data_hold(level, 1, level, link.config.turnaround, &profile)
}

#[test]
fn cop389_ofdm_peer_data_hold_is_one_response_window() {
    let ms = Duration::from_millis(1);
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t0 = Instant::now();
    cop298_in_flight(&mut link, t0);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    // The peer's level 2 OFDM data is decoded after our RTO is overdue.
    let heard = t0 + rto + Duration::from_secs(1);
    link.last_peer_data = Some(heard);
    link.last_peer_data_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    let window = cop389_ofdm_window(&link, 2);
    assert_eq!(link.peer_data_window(), window);
    assert_eq!(window.as_millis(), 5730, "{window:?}");
    assert!(window < floor_policy::floor_rto_floor(link.config.turnaround));
    assert!(link.peer_data_hold(heard + window - ms));
    assert!(!link.peer_data_hold(heard + window));

    // The reply keys during the hold; data and a keepalive do not.
    link.backlog.extend(xorshift_bytes(100));
    let data = session_data_frame(link.session.as_ref().unwrap(), 0, &[0x5A; 20]);
    link.queue.push_back(QueuedFrame {
        level: None,
        kind: FrameKind::Data,
        mode: None,
        bytes: data,
        retransmit: true,
    });
    let keepalive = link.session.as_mut().unwrap().keepalive(heard).unwrap();
    link.queue.push_back(QueuedFrame {
        level: None,
        kind: FrameKind::Control,
        mode: None,
        bytes: keepalive.to_bytes(),
        retransmit: false,
    });
    link.queue_ack(None);
    let now = heard + Duration::from_secs(1);
    link.key_up(now);
    assert_eq!(link.frames_tx, 1, "the ACK keys");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    link.tx_samples.clear();
    link.key_up(now);
    assert_eq!(
        link.frames_tx, 1,
        "no data or keepalive keys during the hold"
    );
    assert_eq!(cop298_queued(&link, FrameKind::Data), 1);
    assert_eq!(cop298_queued(&link, FrameKind::Control), 1);
    link.queue.clear();
    link.tx_samples.clear();

    // The overdue slot stays paused to the last millisecond of the window.
    let before = cop298_transmits(&link);
    for at in [heard, heard + window / 2, heard + window - ms] {
        link.run_retransmits(at);
        assert_eq!(cop298_transmits(&link), before);
        assert_eq!(link.arq.as_ref().unwrap().tx.rto(), rto);
        assert!(link.queue.is_empty(), "a retry was queued during the hold");
    }
    // From one OFDM response window after the decode, not 20 s, the retry
    // is queued.
    link.run_retransmits(heard + window);
    assert_eq!(cop298_transmits(&link), before.map(|n| n + 1));
    assert_eq!(cop298_queued(&link, FrameKind::Data), 1);

    // A v1 session keeps its fixed COP-384 window whatever carried the data.
    let mut v1 = cop298_link("N0AAA", "N0BBB", LinkCapabilities::default());
    v1.last_peer_data = Some(heard);
    v1.last_peer_data_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    assert_eq!(v1.peer_data_window(), v1.arq.as_ref().unwrap().hold_window);
}

#[test]
fn cop389_floor_fragment_peer_data_keeps_the_floor_window() {
    let floor_window = floor_policy::floor_rto_floor(Duration::from_millis(500));
    assert_eq!(floor_window, Duration::from_secs(20));
    let heard = Instant::now();
    for mode in [Some(LinkPhyMode::Floor), None] {
        let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
        link.last_peer_data = Some(heard);
        link.last_peer_data_mode = mode;
        assert_eq!(link.peer_data_window(), floor_window, "{mode:?}");
        assert!(
            link.peer_data_hold(heard + Duration::from_secs(19)),
            "{mode:?}"
        );
        assert!(!link.peer_data_hold(heard + floor_window), "{mode:?}");
    }
}

#[test]
fn cop298_yielding_station_waits_on_every_rung_and_the_other_does_not() {
    let ms = Duration::from_millis(1);
    let yielding = cop298_link("N0BBB", "N0AAA", floor_caps(true));
    let hold = Duration::from_secs(8) + yielding.config.turnaround * 2 + Duration::from_secs(1);
    assert_eq!(yielding.yield_hold(), hold);
    assert_eq!(
        hold,
        Duration::from_secs(10),
        "10 s at the default turnaround"
    );
    assert_eq!(
        cop298_link("N0AAA", "N0BBB", floor_caps(true)).yield_hold(),
        Duration::ZERO
    );

    for (local, remote, extra) in [("N0BBB", "N0AAA", hold), ("N0AAA", "N0BBB", Duration::ZERO)] {
        let mut link = cop298_link(local, remote, floor_caps(true));
        let t0 = Instant::now();
        cop298_in_flight(&mut link, t0);
        // First rung: the retry fires `extra` after the RTO.
        let rto = link.arq.as_ref().unwrap().tx.rto();
        let due = t0 + rto + extra;
        link.run_retransmits(due - ms);
        assert_eq!(cop298_transmits(&link), Some(1), "{local}: early retry");
        link.run_retransmits(due);
        assert_eq!(
            cop298_transmits(&link),
            Some(2),
            "{local}: retry at RTO + {extra:?}"
        );
        // A capped rung: a forced 60 s RTO.
        link.queue.clear();
        link.data_keyed_at = Some(due);
        link.arq
            .as_mut()
            .unwrap()
            .tx
            .set_segment_floor(Duration::from_secs(60));
        let rto = link.arq.as_ref().unwrap().tx.rto();
        assert_eq!(rto, Duration::from_secs(60));
        let capped = due + rto + extra;
        link.run_retransmits(capped - ms);
        assert_eq!(
            cop298_transmits(&link),
            Some(2),
            "{local}: early capped retry"
        );
        link.run_retransmits(capped);
        assert_eq!(cop298_transmits(&link), Some(3), "{local}: capped retry");
        // Give-up: the last allowed transmission waits the same extra time.
        link.queue.clear();
        link.data_keyed_at = Some(capped);
        link.arq.as_mut().unwrap().tx.set_max_retransmit(2);
        let rto = link.arq.as_ref().unwrap().tx.rto();
        let give_up = capped + rto + extra;
        link.run_retransmits(give_up - ms);
        assert_eq!(link.state(), LinkState::Connected, "{local}: early give-up");
        link.run_retransmits(give_up);
        assert_eq!(
            link.phase,
            Phase::Closing,
            "{local}: give-up at RTO + {extra:?}"
        );
        assert_eq!(
            events(&mut link),
            [],
            "{local}: the event waits for the DISCONNECT to play"
        );

        // Fragment exchange: the re-key waits `extra` past the deadline.
        let mut link = cop298_link(local, remote, floor_caps(true));
        link.floor.received(LinkPhyMode::Floor);
        link.arq
            .as_mut()
            .unwrap()
            .tx
            .send(vec![0x5A; 60], t0)
            .unwrap();
        let frame = session_data_frame(link.session.as_ref().unwrap(), 0, &[0x5A; 60]);
        assert!(link.start_fragments(&frame, t0).is_some());
        let deadline = t0 + Duration::from_secs(20);
        let tx = link.fragment_tx.as_mut().unwrap();
        tx.keyed = true;
        tx.deadline = deadline;
        link.run_retransmits(deadline + extra - ms);
        assert_eq!(
            cop298_queued(&link, FrameKind::Fragment),
            0,
            "{local}: early re-key"
        );
        link.run_retransmits(deadline + extra);
        assert_eq!(
            cop298_queued(&link, FrameKind::Fragment),
            1,
            "{local}: fragment re-key at deadline + {extra:?}"
        );
    }
}

#[test]
fn cop298_no_keepalive_while_data_is_in_flight_on_a_floor_session() {
    for (caps, floor) in [
        (floor_caps(true), true),
        (LinkCapabilities::default(), false),
    ] {
        // A segment in flight.
        let mut link = cop298_link("N0AAA", "N0BBB", caps.clone());
        let t0 = Instant::now();
        cop298_in_flight(&mut link, t0);
        link.arq
            .as_mut()
            .unwrap()
            .tx
            .set_segment_floor(Duration::from_secs(60));
        link.session.as_mut().unwrap().touch(t0);
        let interval = link.session.as_ref().unwrap().keepalive_interval;
        let late = t0 + interval + Duration::from_secs(1);
        assert!(link.session.as_ref().unwrap().needs_keepalive(late));
        link.run_timers(late);
        assert_eq!(
            cop298_queued(&link, FrameKind::Control),
            usize::from(!floor),
            "floor {floor}: keepalive with a segment in flight"
        );
        if floor {
            // A session timeout no longer than the next retry keeps keepalives.
            let session = link.session.as_mut().unwrap();
            session.session_timeout = Duration::from_secs(60);
            session.keepalive_interval = Duration::from_secs(20);
            link.run_timers(late);
            assert_eq!(
                cop298_queued(&link, FrameKind::Control),
                1,
                "a 60 s session timeout must keep the keepalive"
            );
        }
        // A non-empty backlog with nothing in flight.
        let mut link = cop298_link("N0AAA", "N0BBB", caps);
        link.session.as_mut().unwrap().touch(t0);
        link.backlog.extend(xorshift_bytes(10));
        link.run_timers(late);
        assert_eq!(
            cop298_queued(&link, FrameKind::Control),
            usize::from(!floor),
            "floor {floor}: keepalive with a backlog"
        );
    }
}

#[test]
fn cop298_one_way_fade_is_not_slowed_for_the_precedence_station() {
    let data = xorshift_bytes(600);
    let mut c = floor_pair(4, true);
    c.connect();
    let start = c.t;
    c.a.send(&data).unwrap();
    let mut got = Vec::new();
    while got.len() < data.len() {
        assert!(
            c.t - start < Duration::from_secs(260),
            "B holds {} of 600 after 260 s",
            got.len()
        );
        if c.t - start >= Duration::from_secs(6) {
            tick_erasing_ofdm(&mut c);
        } else {
            c.tick();
        }
        got.extend(Cable::recv_all(&mut c.b));
    }
    eprintln!(
        "one-way 600 B N0AAA->N0BBB in the fade: {:.1} s",
        (c.t - start).as_secs_f64()
    );
    assert_eq!(got, data);
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

#[test]
fn cop298_finished_drain_is_not_held_by_peer_data() {
    // R1 holds own data, but a local `disconnect()` whose drain is done keys
    // its DISCONNECT at once instead of waiting out the peer's backlog.
    let t0 = Instant::now();
    let now = t0 + Duration::from_secs(1);

    // Backlog still queued: the drain's data is held.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    link.backlog.extend(xorshift_bytes(100));
    link.last_peer_data = Some(t0);
    link.disconnect(t0).expect("disconnect");
    assert_eq!(link.state(), LinkState::Disconnecting);
    assert!(link.peer_data_hold(now));
    link.key_up(now);
    assert_eq!(link.frames_tx, 0, "the drain's data waits for the peer");
    assert_eq!(link.backlog.len(), 100);

    // Drain done: the DISCONNECT keys during the hold.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    link.last_peer_data = Some(t0);
    link.disconnect(t0).expect("disconnect");
    assert!(link.peer_data_hold(now));
    link.key_up(now);
    assert_eq!(link.frames_tx, 1, "the DISCONNECT keys");
    assert_eq!(link.phase, Phase::Closing);
}

#[test]
fn cop298_peer_data_hold_does_not_expire_a_short_session_timeout() {
    // A 10 s session timeout is shorter than the 20 s R1 hold one decoded
    // DATA frame starts. The receiver keys nothing but its ACK in the hold,
    // so its keepalive must still key before the session times out.
    let mut c = floor_pair(4, true);
    for link in [&mut c.a, &mut c.b] {
        let mut config = link.config().clone();
        config.session_timeout = Duration::from_secs(10);
        *link = Link::new(config).unwrap();
    }
    c.b.set_listening(true);
    c.connect();
    assert_eq!(events(&mut c.a), [connected("N0BBB")]);
    assert_eq!(events(&mut c.b), [connected("N0AAA")]);
    let data = xorshift_bytes(20);
    c.a.send(&data).unwrap();
    let start = c.t;
    let mut got = Vec::new();
    while c.t - start < Duration::from_secs(60) {
        c.tick();
        let secs = (c.t - start).as_secs_f64();
        let ea = events(&mut c.a);
        assert!(ea.is_empty(), "A at {secs:.2}s: {ea:?}");
        let eb = events(&mut c.b);
        assert!(eb.is_empty(), "B at {secs:.2}s: {eb:?}");
        got.extend(Cable::recv_all(&mut c.b));
    }
    assert_eq!(got, data);
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);

    // The boundary: one second into the hold, with nothing keyed since the
    // peer's data, a queued keepalive keys only while the session would time
    // out within a turnaround of the hold's end (a timeout of 20.5 s or less
    // at the defaults). Own data queued before the hold stays held.
    let heard = Instant::now();
    let now = heard + Duration::from_secs(1);
    for (timeout, keys) in [(10, true), (20, true), (21, false), (120, false)] {
        for kind in [FrameKind::Control, FrameKind::Data] {
            let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
            let session = link.session.as_mut().unwrap();
            session.session_timeout = Duration::from_secs(timeout);
            let bytes = match kind {
                FrameKind::Control => session.keepalive(heard).unwrap().to_bytes(),
                _ => session_data_frame(session, 0, &[0x5A; 20]),
            };
            session.touch(heard);
            link.last_peer_data = Some(heard);
            link.queue.push_back(QueuedFrame {
                level: None,
                kind,
                mode: None,
                bytes,
                retransmit: false,
            });
            assert!(link.peer_data_hold(now));
            link.key_up(now);
            assert_eq!(
                link.frames_tx,
                u64::from(keys && kind == FrameKind::Control),
                "{kind:?} with a {timeout} s session timeout"
            );
        }
    }
}

// ── COP-384: two-way v1 (OFDM-only) sessions serialize their directions ──

/// A v1 (robust_floor off) pair at `level` on the noiseless cable. With
/// `swap`, N0BBB (which sorts after its peer) calls N0AAA; otherwise N0AAA
/// calls N0BBB. The caller is `a`, the listener `b`.
fn cop384_pair(level: u8, swap: bool) -> Cable {
    let mut c = floor_pair(level, false);
    if swap {
        std::mem::swap(&mut c.a, &mut c.b);
    }
    c.a.set_listening(false);
    c.b.set_listening(true);
    c
}

/// Fail on any floor transmit or receive mode.
fn cop384_assert_ofdm(link: &Link, at: &str) {
    let (tx, rx) = link.phy_mode();
    assert!(
        tx != Some(LinkPhyMode::Floor) && rx != Some(LinkPhyMode::Floor),
        "{at}: {} used the floor ({tx:?}, {rx:?})",
        link.config().callsign
    );
}

/// What one [`cop384_two_way`] run measured, from the first tick both links
/// were connected.
struct Cop384Run {
    /// The last byte of either direction was received.
    last_byte: Duration,
    /// Both transmit buffers drained: the final acknowledgment.
    final_ack: Duration,
}

/// Connect `c` (caller `a`) and run `len` distinct bytes each way: `a`
/// writes on the first connected tick, `b` (the called side) `b_delay`
/// later. Fails at once on an extra or wrong byte, an event after
/// `Connected`, a state other than `Connected` or any floor mode. Both
/// payloads must arrive and both transmit buffers drain within `limit` of
/// connection; the run then continues `quiet` past that final ACK.
fn cop384_two_way(
    c: &mut Cable,
    len: usize,
    b_delay: Duration,
    limit: Duration,
    quiet: Duration,
) -> Cop384Run {
    let a_data = xorshift_bytes(len);
    let b_data: Vec<u8> = a_data.iter().map(|b| b ^ 0x3C).collect();
    let a_call = c.a.config().callsign.clone();
    let b_call = c.b.config().callsign.clone();
    let level = c.a.config().engine.speed_level;
    let tag = format!("level {level}, {a_call} calls {b_call}, {len} B, B writes at {b_delay:?}");
    let now = c.now();
    c.a.connect(&b_call, now).expect("connect");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| {
            a.state() == LinkState::Connected && b.state() == LinkState::Connected
        }),
        "{tag}: handshake did not complete"
    );
    assert_eq!(events(&mut c.a), [connected(&b_call)], "{tag}");
    assert_eq!(events(&mut c.b), [connected(&a_call)], "{tag}");
    // COP-389: a pair configured with the floor negotiates it; a v1 pair
    // keeps its short fixed window.
    let floor = c.a.config().robust_floor;
    for link in [&c.a, &c.b] {
        assert_eq!(link.floor_negotiated(), floor, "{tag}: floor negotiation");
        if !floor {
            assert!(
                link.arq.as_ref().unwrap().hold_window < Duration::from_secs(8),
                "{tag}: not the v1 hold window"
            );
        }
        cop384_assert_ofdm(link, &tag);
    }
    let start = c.t;
    c.a.send(&a_data).unwrap();
    let mut b_sent = false;
    if b_delay.is_zero() {
        c.b.send(&b_data).unwrap();
        b_sent = true;
    }
    let mut at_a = Vec::new();
    let mut at_b = Vec::new();
    let mut last_byte = None;
    let mut final_ack = None;
    loop {
        let elapsed = c.t - start;
        let secs = elapsed.as_secs_f64();
        if final_ack.is_none() {
            assert!(
                elapsed < limit,
                "{tag}: not delivered and drained in {limit:?}: B holds {} of {len}, \
                 A holds {} of {len}, pending A {} B {}",
                at_b.len(),
                at_a.len(),
                c.a.pending_tx_bytes(),
                c.b.pending_tx_bytes()
            );
        }
        if !b_sent && elapsed >= b_delay {
            c.b.send(&b_data).unwrap();
            b_sent = true;
        }
        c.tick();
        let ea = events(&mut c.a);
        assert!(ea.is_empty(), "{tag}: A at {secs:.2}s: {ea:?}");
        let eb = events(&mut c.b);
        assert!(eb.is_empty(), "{tag}: B at {secs:.2}s: {eb:?}");
        for link in [&c.a, &c.b] {
            assert_eq!(link.state(), LinkState::Connected, "{tag} at {secs:.2}s");
            cop384_assert_ofdm(link, &tag);
        }
        let got_a = Cable::recv_all(&mut c.a);
        let got_b = Cable::recv_all(&mut c.b);
        if !got_a.is_empty() || !got_b.is_empty() {
            at_a.extend(got_a);
            at_b.extend(got_b);
            assert!(
                b_data.starts_with(&at_a) && a_data.starts_with(&at_b),
                "{tag} at {secs:.2}s: a byte arrived twice, out of order or wrong \
                 (A holds {}, B holds {})",
                at_a.len(),
                at_b.len()
            );
            if at_a.len() == len && at_b.len() == len {
                last_byte = Some(c.t - start);
            }
        }
        if final_ack.is_none()
            && b_sent
            && at_a.len() == len
            && at_b.len() == len
            && c.a.pending_tx_bytes() == 0
            && c.b.pending_tx_bytes() == 0
        {
            final_ack = Some(c.t - start);
        }
        if final_ack.is_some_and(|d| c.t - start >= d + quiet) {
            break;
        }
    }
    assert_eq!(at_b, a_data, "{tag}: B must hold A's bytes, in order, once");
    assert_eq!(at_a, b_data, "{tag}: A must hold B's bytes, in order, once");
    assert_eq!(c.a.pending_tx_bytes(), 0, "{tag}");
    assert_eq!(c.b.pending_tx_bytes(), 0, "{tag}");
    let run = Cop384Run {
        last_byte: last_byte.unwrap(),
        final_ack: final_ack.unwrap(),
    };
    eprintln!(
        "{tag}: last byte at {:.2} s, final ACK at {:.2} s after connection",
        run.last_byte.as_secs_f64(),
        run.final_ack.as_secs_f64()
    );
    run
}

#[test]
fn cop384_v1_two_way_30_bytes() {
    // The ticket's scenario: before COP-384 both links ended with
    // RetriesExhausted about 137 s after connection with nothing delivered.
    for level in [1, 4] {
        for swap in [false, true] {
            let mut c = cop384_pair(level, swap);
            cop384_two_way(
                &mut c,
                30,
                Duration::ZERO,
                Duration::from_secs(150),
                Duration::from_secs(120),
            );
        }
    }
}

#[test]
fn cop384_v1_two_way_multichunk() {
    for level in [1, 4] {
        for swap in [false, true] {
            for b_delay in [Duration::ZERO, Duration::from_secs(15)] {
                let mut c = cop384_pair(level, swap);
                let run = cop384_two_way(
                    &mut c,
                    600,
                    b_delay,
                    Duration::from_secs(180),
                    Duration::from_secs(35),
                );
                assert!(run.final_ack < Duration::from_secs(180));
            }
        }
    }
}

#[test]
fn cop384_v1_clean_one_way_timing() {
    let data = xorshift_bytes(600);
    for (level, bound) in [(1, 66), (4, 9)] {
        for swap in [false, true] {
            let mut c = cop384_pair(level, swap);
            let b_call = c.b.config().callsign.clone();
            let tag = format!("level {level}, {} calls {b_call}", c.a.config().callsign);
            let now = c.now();
            c.a.connect(&b_call, now).expect("connect");
            assert!(
                c.run_until(Duration::from_secs(60), |a, b| {
                    a.state() == LinkState::Connected && b.state() == LinkState::Connected
                }),
                "{tag}: handshake did not complete"
            );
            let start = c.t;
            c.a.send(&data).unwrap();
            let mut got = Vec::new();
            while got.len() < data.len() {
                assert!(
                    c.t - start < Duration::from_secs(bound),
                    "{tag}: B holds {} of 600 after {bound} s",
                    got.len()
                );
                c.tick();
                got.extend(Cable::recv_all(&mut c.b));
            }
            let delivered = c.t - start;
            assert_eq!(got, data, "{tag}");
            assert!(
                c.run_until(Duration::from_secs(30), |a, _| a.pending_tx_bytes() == 0),
                "{tag}: the final ACK never drained the sender"
            );
            eprintln!(
                "{tag}: one-way 600 B last byte at {:.2} s, final ACK at {:.2} s",
                delivered.as_secs_f64(),
                (c.t - start).as_secs_f64()
            );
            assert_eq!(c.a.state(), LinkState::Connected, "{tag}");
            assert_eq!(c.b.state(), LinkState::Connected, "{tag}");
        }
    }
}

/// A v1 link at `level` named `local` with an established session to
/// `remote`, its turnaround set to `turnaround`.
fn cop384_link(local: &str, remote: &str, level: u8, turnaround: Duration) -> Link {
    let mut config = LinkConfig::new(local);
    config.engine.speed_level = level;
    config.engine.compression_enabled = false;
    config.turnaround = turnaround;
    let mut link = Link::new(config).unwrap();
    let mut session = link.new_session(Callsign::new(remote).unwrap(), 0, Instant::now());
    session.negotiated = Some(LinkCapabilities::default());
    session.state = session::SessionState::Established;
    link.session = Some(session);
    link.established();
    let _ = events(&mut link);
    assert!(!link.floor_negotiated());
    link
}

/// The v1 hold window from first principles: two single-codeword frame
/// airtimes, this station's turnaround, a peer turnaround of at least
/// 1.5 s, and 1 s.
fn cop384_expected_window(link: &Link) -> Duration {
    let level = link.core.speed_level();
    let profile =
        CoppaCore::select_ofdm_profile(level, link.core.cp_mode(), link.core.config().ofdm_band);
    let airtime = coppa_protocol::modem::frame_airtime_s(level, &profile).unwrap();
    let ta = link.config.turnaround.as_secs_f64();
    Duration::from_secs_f64(2.0 * airtime + ta + ta.max(1.5)) + Duration::from_secs(1)
}

fn cop384_assert_close(got: Duration, want: Duration, what: &str) {
    let diff = got.abs_diff(want);
    assert!(
        diff <= Duration::from_millis(1),
        "{what}: {got:?} is not {want:?}"
    );
}

#[test]
fn cop384_v1_peer_data_holds_own_data() {
    let ta = Duration::from_millis(500);
    for (level, approx) in [(1u8, 5.73f64), (4, 4.58)] {
        let mut link = cop384_link("N0AAA", "N0BBB", level, ta);
        let window = link.hold_window();
        cop384_assert_close(window, cop384_expected_window(&link), "hold window");
        assert!(
            (window.as_secs_f64() - approx).abs() < 0.05,
            "level {level}: hold window {window:?}, expected about {approx} s"
        );
        // A non-default turnaround moves the window: by the turnaround
        // change while the 1.5 s peer allowance covers it, by twice the
        // change beyond it.
        for (ms, shift) in [(800u64, 300u64), (2000, 2000)] {
            let slow = cop384_link("N0AAA", "N0BBB", level, Duration::from_millis(ms));
            cop384_assert_close(
                slow.hold_window(),
                window + Duration::from_millis(shift),
                "non-default turnaround",
            );
            cop384_assert_close(slow.hold_window(), cop384_expected_window(&slow), "slow");
        }

        // An overdue retry slot: the peer's data is decoded after our RTO.
        let t0 = Instant::now();
        cop298_in_flight(&mut link, t0);
        let rto = link.arq.as_ref().unwrap().tx.rto();
        let heard = t0 + rto + Duration::from_secs(1);
        link.last_peer_data = Some(heard);
        link.last_decode = Some(heard);
        link.backlog.extend(xorshift_bytes(100));
        let data = session_data_frame(link.session.as_ref().unwrap(), 0, &[0x5A; 20]);
        link.queue.push_back(QueuedFrame {
            level: None,
            kind: FrameKind::Data,
            mode: None,
            bytes: data,
            retransmit: true,
        });
        link.queue_ack(None);
        assert!(link.peer_data_hold(heard), "level {level}: no hold");

        // AC4: the ACK keys at the normal turnaround, ahead of local data.
        link.key_up(heard + ta - Duration::from_millis(1));
        assert_eq!(
            link.frames_tx, 0,
            "level {level}: keyed inside the turnaround"
        );
        link.key_up(heard + ta);
        assert_eq!(link.frames_tx, 1, "level {level}: the ACK keys");
        assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
        assert_eq!(
            cop298_queued(&link, FrameKind::Data),
            1,
            "data stays queued"
        );
        link.tx_samples.clear();
        link.tx_pos = 0;
        let late_in_hold = heard + window - Duration::from_millis(1);
        link.key_up(late_in_hold);
        assert_eq!(
            link.frames_tx, 1,
            "level {level}: data keyed during the hold"
        );
        assert_eq!(link.backlog.len(), 100);
        // A link with only backlog cuts no new segment during the hold.
        let mut idle = cop384_link("N0AAA", "N0BBB", level, ta);
        idle.last_peer_data = Some(heard);
        idle.backlog.extend(xorshift_bytes(100));
        idle.key_up(heard + ta);
        idle.key_up(late_in_hold);
        assert_eq!(idle.frames_tx, 0, "level {level}: a new chunk was cut");
        assert_eq!(idle.backlog.len(), 100);
        assert_eq!(idle.arq.as_ref().unwrap().tx.in_flight(), 0);

        // AC5: the overdue slot neither fires, backs off nor counts a
        // transmission until the hold ends.
        link.queue.clear();
        let before = cop298_transmits(&link);
        for at in [heard, heard + ta, late_in_hold] {
            link.run_retransmits(at);
            assert_eq!(cop298_transmits(&link), before, "level {level}");
            assert_eq!(link.arq.as_ref().unwrap().tx.rto(), rto, "level {level}");
            assert!(link.queue.is_empty(), "level {level}: a retry was queued");
        }
        let end = heard + window;
        assert!(!link.peer_data_hold(end));
        link.run_retransmits(end);
        assert_eq!(cop298_transmits(&link), before.map(|n| n + 1));
        assert_eq!(cop298_queued(&link, FrameKind::Data), 1);
        assert!(
            link.arq.as_ref().unwrap().tx.rto() > rto,
            "the retry backs off"
        );
        assert_eq!(link.state(), LinkState::Connected);

        // A hold that ends before the retry deadline: the retry still waits
        // for its own RTO.
        let mut early = cop384_link("N0AAA", "N0BBB", level, ta);
        cop298_in_flight(&mut early, t0);
        early
            .arq
            .as_mut()
            .unwrap()
            .tx
            .set_segment_floor(Duration::from_secs(10));
        let rto = early.arq.as_ref().unwrap().tx.rto();
        let heard = t0 + Duration::from_millis(100);
        early.last_peer_data = Some(heard);
        assert!(
            heard + window < t0 + rto,
            "level {level}: hold outlasts the RTO"
        );
        early.run_retransmits(heard + window);
        assert_eq!(cop298_transmits(&early), Some(1), "retry before its RTO");
        early.run_retransmits(t0 + rto - Duration::from_millis(1));
        assert_eq!(cop298_transmits(&early), Some(1), "retry before its RTO");
        early.run_retransmits(t0 + rto);
        assert_eq!(cop298_transmits(&early), Some(2), "retry at its RTO");
    }
}

#[test]
fn cop384_v1_retry_yield_checks_every_deadline() {
    let ta = Duration::from_millis(500);
    for level in [1u8, 4] {
        for (local, remote, yields) in [("N0BBB", "N0AAA", true), ("N0AAA", "N0BBB", false)] {
            let tag = format!("level {level}, {local}");
            let mut link = cop384_link(local, remote, level, ta);
            let window = link.hold_window();
            let extra = if yields { window } else { Duration::ZERO };
            assert_eq!(link.yield_hold(), extra, "{tag}: yield");
            assert!(link.last_peer_data.is_none(), "no peer-data hold");
            let t0 = Instant::now();
            cop298_in_flight(&mut link, t0);
            // First rung.
            let rto = link.arq.as_ref().unwrap().tx.rto();
            let due = t0 + rto + extra;
            link.run_retransmits(due - TICK);
            assert_eq!(cop298_transmits(&link), Some(1), "{tag}: early retry");
            link.run_retransmits(due);
            assert_eq!(
                cop298_transmits(&link),
                Some(2),
                "{tag}: retry at RTO + {extra:?}"
            );
            // A capped rung: a forced 60 s RTO.
            link.queue.clear();
            link.data_keyed_at = Some(due);
            link.arq
                .as_mut()
                .unwrap()
                .tx
                .set_segment_floor(Duration::from_secs(60));
            let rto = link.arq.as_ref().unwrap().tx.rto();
            assert_eq!(rto, Duration::from_secs(60));
            let capped = due + rto + extra;
            link.run_retransmits(capped - TICK);
            assert_eq!(
                cop298_transmits(&link),
                Some(2),
                "{tag}: early capped retry"
            );
            link.run_retransmits(capped);
            assert_eq!(cop298_transmits(&link), Some(3), "{tag}: capped retry");
            // Give-up: the last allowed transmission waits the same extra time.
            link.queue.clear();
            link.data_keyed_at = Some(capped);
            link.arq.as_mut().unwrap().tx.set_max_retransmit(2);
            let rto = link.arq.as_ref().unwrap().tx.rto();
            let give_up = capped + rto + extra;
            link.run_retransmits(give_up - TICK);
            assert_eq!(link.state(), LinkState::Connected, "{tag}: early give-up");
            link.run_retransmits(give_up);
            assert_eq!(
                link.phase,
                Phase::Closing,
                "{tag}: give-up at RTO + {extra:?}"
            );
            assert_eq!(
                events(&mut link),
                [],
                "{tag}: the event waits for the DISCONNECT to play"
            );
            // The DISCONNECT plays out, then the event is reported.
            let silence = vec![0.0f32; BLOCK];
            let mut out = vec![0.0f32; BLOCK];
            let mut now = give_up;
            let mut seen = Vec::new();
            for _ in 0..1_000 {
                link.process(now, &silence, &mut out);
                seen = events(&mut link);
                if !seen.is_empty() {
                    break;
                }
                now += TICK;
            }
            assert!(link.frames_tx >= 1, "{tag}: the DISCONNECT keyed");
            assert_eq!(
                seen,
                [disconnected(remote, DisconnectReason::RetriesExhausted)],
                "{tag}"
            );
            assert_eq!(link.state(), LinkState::Idle, "{tag}");
        }
    }
}

#[test]
fn cop384_v1_hold_allows_keepalive_before_short_timeout() {
    let ta = Duration::from_millis(500);
    for level in [1u8, 4] {
        let window = cop384_link("N0AAA", "N0BBB", level, ta).hold_window();
        let heard = Instant::now();
        let now = heard + Duration::from_secs(1);
        // The session expires exactly one turnaround after the hold ends, or
        // 1 ms later.
        let boundary = window + ta;
        for (timeout, keys) in [
            (boundary, true),
            (boundary + Duration::from_millis(1), false),
        ] {
            let mut link = cop384_link("N0AAA", "N0BBB", level, ta);
            let session = link.session.as_mut().unwrap();
            session.session_timeout = timeout;
            let data = session_data_frame(session, 0, &[0x5A; 20]);
            let keepalive = session.keepalive(heard).unwrap().to_bytes();
            session.touch(heard);
            link.last_peer_data = Some(heard);
            for (kind, bytes) in [(FrameKind::Data, data), (FrameKind::Control, keepalive)] {
                link.queue.push_back(QueuedFrame {
                    level: None,
                    kind,
                    mode: None,
                    bytes,
                    retransmit: false,
                });
            }
            assert!(link.peer_data_hold(now));
            link.key_up(now);
            assert_eq!(
                link.frames_tx,
                u64::from(keys),
                "level {level}: keepalive with a {timeout:?} session timeout"
            );
            assert_eq!(
                cop298_queued(&link, FrameKind::Control),
                usize::from(!keys),
                "level {level}, {timeout:?}"
            );
            assert_eq!(
                cop298_queued(&link, FrameKind::Data),
                1,
                "level {level}, {timeout:?}: local data still waits"
            );
        }
    }
}

#[test]
fn cop384_v1_finished_drain_keys_disconnect() {
    let ta = Duration::from_millis(500);
    for level in [1u8, 4] {
        let t0 = Instant::now();
        // Backlog still queued: the drain's data is held.
        let mut link = cop384_link("N0AAA", "N0BBB", level, ta);
        link.backlog.extend(xorshift_bytes(100));
        link.last_peer_data = Some(t0);
        link.last_decode = Some(t0);
        link.disconnect(t0).expect("disconnect");
        assert_eq!(link.state(), LinkState::Disconnecting);
        link.key_up(t0 + ta);
        assert!(link.peer_data_hold(t0 + ta));
        assert_eq!(link.frames_tx, 0, "level {level}: the drain's data waits");
        assert_eq!(link.backlog.len(), 100);

        // Drain done: the DISCONNECT keys at the turnaround during the hold.
        let mut link = cop384_link("N0AAA", "N0BBB", level, ta);
        link.last_peer_data = Some(t0);
        link.last_decode = Some(t0);
        link.disconnect(t0).expect("disconnect");
        link.key_up(t0 + ta - Duration::from_millis(1));
        assert_eq!(
            link.frames_tx, 0,
            "level {level}: keyed inside the turnaround"
        );
        assert!(link.peer_data_hold(t0 + ta));
        link.key_up(t0 + ta);
        assert_eq!(link.frames_tx, 1, "level {level}: the DISCONNECT keys");
        assert_eq!(link.phase, Phase::Closing);
    }
}

/// COP-389: a floor-negotiated pair at `level` on the noiseless cable,
/// ordered as [`cop384_pair`] orders its v1 pair.
fn cop389_floor_pair(level: u8, swap: bool) -> Cable {
    let mut c = floor_pair(level, true);
    if swap {
        std::mem::swap(&mut c.a, &mut c.b);
    }
    c.a.set_listening(false);
    c.b.set_listening(true);
    c
}

#[test]
fn cop389_ofdm_hold_keeps_level1_two_way_on_ofdm() {
    // With no R1 hold this case fell back to the floor; with the flat 20 s
    // floor window every turn waited 20 s. One OFDM response window keeps
    // both directions serialized and on OFDM.
    for swap in [false, true] {
        let mut c = cop389_floor_pair(1, swap);
        cop384_two_way(
            &mut c,
            600,
            Duration::ZERO,
            Duration::from_secs(240),
            Duration::from_secs(60),
        );
    }
}

#[test]
fn cop389_floor_pair_asymmetric_turnarounds_stay_connected() {
    // The COP-384 v1 asymmetric case on a floor-negotiated session: the
    // OFDM window's 1.5 s peer-safe turnaround covers a slow peer.
    for level in [1u8, 4] {
        for swap in [false, true] {
            for (ta_a, ta_b) in [(1500u64, 250u64), (250, 1500)] {
                let mut c = cop389_floor_pair(level, swap);
                for (link, ta) in [(&mut c.a, ta_a), (&mut c.b, ta_b)] {
                    let mut config = link.config().clone();
                    config.turnaround = Duration::from_millis(ta);
                    *link = Link::new(config).unwrap();
                }
                c.b.set_listening(true);
                eprintln!("floor pair turnaround: caller {ta_a} ms, called {ta_b} ms");
                cop384_two_way(
                    &mut c,
                    600,
                    Duration::from_secs(15),
                    Duration::from_secs(240),
                    Duration::from_secs(35),
                );
            }
        }
    }
}

#[test]
fn cop405_link_acks_at_the_decoded_level_so_its_window_is_unchanged() {
    // COP-405 gave `ofdm_peer_data_hold` an ACK term for a station that
    // answers at a slower level than it heard. The Link answers on the
    // waveform it received, passes the decoded level as `ack_level`, and so
    // keeps its COP-389 window. This pins that assumption with a real cable
    // run. The HF band is required: under the default `LevelDerived` band
    // level 8 runs `vhf_wide`, the two Links cannot decode each other, and
    // the measured mixed pair connected on the floor after 37.5 to 85.5 s.
    let ta = Duration::from_millis(1500);
    let hf = coppa_codec::ofdm::CoppaProfile::hf_standard();
    for (la, lb) in [(8u8, 1u8), (1, 8)] {
        let mut c = cop389_floor_pair(la, false);
        for (link, level) in [(&mut c.a, la), (&mut c.b, lb)] {
            let mut config = link.config().clone();
            config.engine.speed_level = level;
            config.engine.ofdm_band = crate::OfdmBand::Hf;
            config.turnaround = ta;
            *link = Link::new(config).unwrap();
        }
        c.a.set_listening(false);
        c.b.set_listening(true);
        let now = c.now();
        c.a.connect("N0BBB", now).expect("connect");
        assert!(
            c.run_until(Duration::from_secs(60), |a, b| {
                a.state() == LinkState::Connected && b.state() == LinkState::Connected
            }),
            "A L{la} B L{lb}: handshake did not complete"
        );
        assert!(c.a.floor_negotiated() && c.b.floor_negotiated());
        cop384_assert_ofdm(&c.a, "connected");
        cop384_assert_ofdm(&c.b, "connected");
        c.a.events.clear();
        c.b.events.clear();

        let before = c.b.frames_transmitted();
        c.a.send(&[0x5A; 20]).unwrap();
        assert!(
            c.run_until(Duration::from_secs(10), |_, b| b.frames_transmitted()
                > before),
            "A L{la} B L{lb}: B never answered the data"
        );
        assert_eq!(
            c.b.phy_mode().0,
            Some(LinkPhyMode::Ofdm { level: la }),
            "A L{la} B L{lb}: B answers at the level it heard"
        );
        let airtime = coppa_protocol::modem::airtime::multi_frame_airtime_s(la, 1, &hf).unwrap();
        assert_eq!(
            c.b.tx_samples.len(),
            (airtime * 48_000.0).round() as usize,
            "A L{la} B L{lb}: a one-codeword ACK at level {la}"
        );
        let want = floor_policy::ofdm_peer_data_hold(la, 1, la, ta, &hf);
        assert_eq!(c.b.peer_data_window(), want, "A L{la} B L{lb}");
        let want_ms = if la == 8 { 3787 } else { 5730 };
        assert_eq!(want.as_millis(), want_ms, "A L{la} B L{lb}");
    }
}

#[test]
fn cop384_v1_two_way_asymmetric_turnarounds() {
    // With the window sized from this station's turnaround alone, a 1.5 s
    // caller turnaround against a 250 ms called station dropped the level 1
    // session at 248.84 s: the called station's hold ended before the
    // caller's next data frame arrived.
    for level in [1u8, 4] {
        for swap in [false, true] {
            for (ta_a, ta_b) in [(1500u64, 250u64), (250, 1500)] {
                let mut c = cop384_pair(level, swap);
                for (link, ta) in [(&mut c.a, ta_a), (&mut c.b, ta_b)] {
                    let mut config = link.config().clone();
                    config.turnaround = Duration::from_millis(ta);
                    *link = Link::new(config).unwrap();
                }
                c.b.set_listening(true);
                eprintln!("turnaround: caller {ta_a} ms, called {ta_b} ms");
                cop384_two_way(
                    &mut c,
                    600,
                    Duration::from_secs(15),
                    Duration::from_secs(240),
                    Duration::from_secs(35),
                );
            }
        }
    }
}

// ── session speed adaptation (COP-307) ─────────────────────────────────

/// Two HF_STANDARD links at level 2, compression off, floor off (as
/// [`Cable::new`]); B listens. `adapt` sets each end's
/// [`LinkConfig::adaptive_speed_level`].
fn cop307_pair(a_adapt: bool, b_adapt: bool) -> Cable {
    let mut cable = Cable::new(
        cop307_config("N0AAA", a_adapt),
        cop307_config("N0BBB", b_adapt),
    );
    cable.b.set_listening(true);
    cable
}

fn cop307_config(call: &str, adapt: bool) -> LinkConfig {
    let mut config = LinkConfig::new(call);
    config.engine = EngineConfig::from_profile(&crate::profiles::HF_STANDARD);
    config.engine.speed_level = 2;
    config.engine.compression_enabled = false;
    config.adaptive_speed_level = adapt;
    config
}

/// Seeded incompressible bytes (xorshift, seed `0x0307_beef`).
fn cop307_bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) as u8
        })
        .collect()
}

/// Send `data` from A and run until B holds all of it and A has nothing
/// pending, within `limit`. Returns the PHY level B decoded each delivered
/// data frame at, checking at each delivery that A's
/// [`Link::tx_speed_level`] names the level of the frame B just decoded, and
/// that neither end ever keys the floor.
fn cop307_deliver(c: &mut Cable, data: &[u8], limit: Duration) -> Vec<u8> {
    c.a.send(data).expect("send");
    let end = c.t + limit;
    let mut held = c.b.received_len();
    let mut levels = Vec::new();
    while c.t < end {
        c.tick();
        assert_ne!(
            c.a.phy_mode().0,
            Some(LinkPhyMode::Floor),
            "A keyed the floor"
        );
        assert_ne!(
            c.b.phy_mode().0,
            Some(LinkPhyMode::Floor),
            "B keyed the floor"
        );
        if c.b.received_len() > held {
            held = c.b.received_len();
            let Some(LinkPhyMode::Ofdm { level }) = c.b.phy_mode().1 else {
                panic!("data did not arrive on OFDM: {:?}", c.b.phy_mode());
            };
            assert_eq!(
                c.a.tx_speed_level(),
                level,
                "A's TX level must name the data frame B decoded"
            );
            levels.push(level);
        }
        if held == data.len() && c.a.pending_tx_bytes() == 0 {
            assert_eq!(Cable::recv_all(&mut c.b), data, "the bytes differ");
            return levels;
        }
    }
    panic!(
        "data not delivered: B holds {} of {}, A pending {}",
        c.b.received_len(),
        data.len(),
        c.a.pending_tx_bytes()
    );
}

/// The decoded advice byte on a queued ACK frame, `None` for a bare ACK.
fn ack_advice(frame: &QueuedFrame) -> Option<u8> {
    let mac = MacPdu::from_bytes(&frame.bytes).expect("ACK MAC");
    assert_eq!(mac.frame_type, MacFrameType::Ack);
    let t = TransportPdu::from_bytes(&mac.payload).expect("ACK transport");
    assert_eq!(t.transport_type, TransportType::Ack);
    assert!(
        t.payload.len() <= 1,
        "an ACK carries at most one advice byte"
    );
    t.suggested_rate()
}

/// AC1/AC2: two opt-in links at level 2 on a clean cable climb.
#[test]
fn cop307_link_climbs_on_clean_cable() {
    let mut c = cop307_pair(true, true);
    assert_eq!(c.a.tx_speed_level(), 2);
    c.connect();
    assert_eq!(c.a.tx_speed_level(), 2, "handshake frames are not data");
    let data = cop307_bytes(20_000, 0x0307_beef);
    let levels = cop307_deliver(&mut c, &data, Duration::from_secs(1200));
    assert_eq!(
        levels.first(),
        Some(&2),
        "the first data frame is at level 2"
    );
    assert!(
        levels.iter().skip(1).any(|&l| l > 2),
        "later data frames climb above level 2: {levels:?}"
    );
    assert!(c.a.tx_speed_level() > 2);
    assert_eq!(
        c.a.stats().frames_retransmitted,
        0,
        "a clean cable retries nothing"
    );
    // B only ACKs: its TX level stays at the configured level.
    assert_eq!(c.b.tx_speed_level(), 2);
    let max = *levels.iter().max().unwrap();
    assert!(max <= 8, "HF ladder tops out at 8");
}

/// AC3: a fixed sender keeps every OFDM data frame, retries included, at its
/// configured level although its adaptive peer sends higher advice.
#[test]
fn cop307_disabled_link_pins_ofdm_data() {
    for explicit in [false, true] {
        let mut a = if explicit {
            cop307_config("N0AAA", false)
        } else {
            let mut a = cop307_config("N0AAA", true);
            a.adaptive_speed_level = LinkConfig::new("N0AAA").adaptive_speed_level;
            a
        };
        a.engine.speed_level = 2;
        let mut c = Cable::new(a, cop307_config("N0BBB", true));
        c.b.set_listening(true);
        // Frame 2 is A's first data frame: lose it, so a retry keys.
        c.drop_a = vec![2];
        c.connect();
        assert!(c.a.arq.as_ref().unwrap().rate.is_none());
        let mut advised = Vec::new();
        let data = cop307_bytes(3000, 0x1234_5678);
        c.a.send(&data).unwrap();
        let end = c.t + Duration::from_secs(400);
        let mut held = 0;
        let mut levels = Vec::new();
        while c.t < end && !(held == data.len() && c.a.pending_tx_bytes() == 0) {
            c.tick();
            advised.extend(
                c.b.queue
                    .iter()
                    .filter(|f| f.kind == FrameKind::Ack)
                    .map(ack_advice),
            );
            if c.b.received_len() > held {
                held = c.b.received_len();
                levels.push(c.b.phy_mode().1);
            }
        }
        assert_eq!(Cable::recv_all(&mut c.b), data);
        assert!(c.a.stats().frames_retransmitted >= 1, "a retry keyed");
        assert!(
            levels
                .iter()
                .all(|m| *m == Some(LinkPhyMode::Ofdm { level: 2 })),
            "every data frame at level 2: {levels:?}"
        );
        assert!(
            advised.iter().any(|a| a.is_some_and(|l| l > 2)),
            "B advised a higher level: {advised:?}"
        );
        assert_eq!(c.a.tx_speed_level(), 2);
    }
}

/// AC4: an ACK to an OFDM data frame carries that frame's decoded
/// recommendation, even with local adaptation off; a newer ACK replaces a
/// pending one with its own frame's advice.
#[test]
fn cop307_ack_carries_its_ofdm_frame_recommendation() {
    // Through `receive`: an independent decoder of A's audio names the
    // recommendation B must echo.
    let mut c = cop307_pair(false, false);
    c.connect();
    let mut probe = CoppaCore::with_config(c.b.config().engine.clone());
    c.a.send(&cop307_bytes(200, 7)).unwrap();
    let mut decoded = Vec::new();
    let mut echoed = Vec::new();
    let end = c.t + Duration::from_secs(120);
    while c.t < end && !(c.b.received_len() == 200 && c.a.pending_tx_bytes() == 0) {
        let heard = c.a_out.clone();
        let before = c.b.frames_received();
        c.tick();
        for f in probe.push_samples(&heard) {
            if f.payload.is_ok() {
                decoded.push(f.recommended_level);
            }
        }
        if c.b.frames_received() > before {
            if let Some(ack) = c.b.queue.iter().find(|f| f.kind == FrameKind::Ack) {
                assert!(matches!(ack.mode, Some(LinkPhyMode::Ofdm { .. })));
                echoed.push(ack_advice(ack).expect("an OFDM ACK carries advice"));
            }
        }
    }
    assert!(!echoed.is_empty(), "B queued ACKs");
    assert_eq!(
        echoed[..],
        decoded[decoded.len() - echoed.len()..],
        "each ACK echoes its own frame's recommendation"
    );

    // Per frame: a newer ACK replaces a pending one with its own advice.
    let mut link = cop307_established(false, LinkCapabilities::default());
    let now = Instant::now();
    let data = |seq: u8| {
        let s = link_peer_session();
        MacPdu::from_bytes(&session_data_frame(&s, seq, b"x")).unwrap()
    };
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    link.handle_pdu(data(0), now, Some(7));
    let acks: Vec<_> = link
        .queue
        .iter()
        .filter(|f| f.kind == FrameKind::Ack)
        .collect();
    assert_eq!(acks.len(), 1);
    assert_eq!(ack_advice(acks[0]), Some(7));
    link.handle_pdu(data(1), now, Some(3));
    let acks: Vec<_> = link
        .queue
        .iter()
        .filter(|f| f.kind == FrameKind::Ack)
        .collect();
    assert_eq!(acks.len(), 1, "one ACK covers everything received");
    assert_eq!(ack_advice(acks[0]), Some(3), "no stale advice");
    let mac = MacPdu::from_bytes(&acks[0].bytes).unwrap();
    let t = TransportPdu::from_bytes(&mac.payload).unwrap();
    assert_eq!((t.ack_num, t.payload.len()), (2, 1));
}

/// N0BBB's side of the session `cop307_established` opens, to build the
/// peer's frames.
fn link_peer_session() -> Session {
    Session::new(
        0,
        Callsign::new("N0BBB").unwrap(),
        Callsign::new("N0AAA").unwrap(),
        0,
        LinkCapabilities::default(),
        Instant::now(),
    )
}

/// An HF_STANDARD link N0AAA at level 2 (compression off) with an
/// established session to N0BBB that negotiated `caps`.
fn cop307_established(adapt: bool, caps: LinkCapabilities) -> Link {
    let mut link = Link::new(cop307_config("N0AAA", adapt)).unwrap();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
    session.negotiated = Some(caps);
    link.session = Some(session);
    link.established();
    link
}

/// AC4: floor data and fragment completion get the bare ACK; the legacy
/// 7-byte transport ACK vector stays valid (`builders_emit_spec_21_vectors`).
#[test]
fn cop307_floor_data_and_fragment_acks_are_bare() {
    let mut link = cop307_established(true, floor_caps(true));
    let s = link_peer_session();
    link.rx_mode = Some(LinkPhyMode::Floor);
    link.handle_pdu(
        MacPdu::from_bytes(&session_data_frame(&s, 0, b"hi")).unwrap(),
        Instant::now(),
        None,
    );
    let ack = link
        .queue
        .iter()
        .find(|f| f.kind == FrameKind::Ack)
        .unwrap();
    assert_eq!(ack_advice(ack), None);
    let mac = MacPdu::from_bytes(&ack.bytes).unwrap();
    assert_eq!(
        mac.payload.len(),
        TRANSPORT_HEADER_SIZE,
        "the 7-byte bare ACK"
    );

    // A repeated final fragment of the delivered segment is re-ACKed bare.
    let data = xorshift_bytes(150);
    let mut c = floor_pair(4, true);
    c.connect();
    c.a.send(&data).unwrap();
    assert!(c.run_until(Duration::from_secs(30), |_, b| b.received_len() == 150));
    let mut floor_acks = 0;
    let end = c.t + Duration::from_secs(200);
    while c.t < end {
        tick_erasing_ofdm(&mut c);
        for f in c.b.queue.iter().filter(|f| f.kind == FrameKind::Ack) {
            if f.mode == Some(LinkPhyMode::Floor) {
                assert_eq!(ack_advice(f), None, "a floor ACK carries no advice");
                floor_acks += 1;
            }
        }
    }
    assert!(floor_acks > 0, "B re-ACKed the fragment on the floor");
    assert_eq!(c.a.pending_tx_bytes(), 0);
}

/// A peer ACK PDU to `cop307_established`'s link.
fn peer_ack(ack_num: u8, advice: Option<u8>) -> MacPdu {
    let s = link_peer_session();
    let t = match advice {
        Some(l) => TransportPdu::new_ack_with_rate(0, ack_num, 0, l),
        None => TransportPdu::new_ack(0, ack_num, 0),
    };
    MacPdu::new(
        MacFrameType::Ack,
        s.remote.clone(),
        s.local.clone(),
        0,
        t.to_bytes(),
    )
}

fn rate_of(link: &Link) -> &SessionRateControl {
    link.arq.as_ref().unwrap().rate.as_ref().unwrap()
}

/// AC5: only an in-window ACK from the peer that newly acknowledges the
/// in-flight segment drives the controller.
#[test]
fn cop307_only_new_valid_ack_changes_rate() {
    let mut link = cop307_established(true, LinkCapabilities::default());
    let now = Instant::now();
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    // No flight: an ACK changes nothing.
    link.handle_pdu(peer_ack(0, Some(8)), now, None);
    assert!(!rate_of(&link).is_engaged(), "no flight");
    link.backlog.extend(b"hello".iter().copied());
    link.key_new_chunk(now);
    assert_eq!(link.arq.as_ref().unwrap().tx.in_flight(), 1);
    // Wrong callsign.
    let mut foreign = peer_ack(1, Some(8));
    foreign.src = Callsign::new("N0XXX").unwrap();
    link.handle_pdu(foreign, now, None);
    // Wrong SSID.
    let mut ssid = peer_ack(1, Some(8));
    ssid.ssid = 3;
    link.handle_pdu(ssid, now, None);
    // Not an ACK transport.
    let s = link_peer_session();
    let mut wrong = MacPdu::from_bytes(&session_data_frame(&s, 0, b"x")).unwrap();
    wrong.frame_type = MacFrameType::Ack;
    link.handle_pdu(wrong, now, None);
    // Malformed transport.
    let mut malformed = peer_ack(1, Some(8));
    malformed.payload.truncate(3);
    link.handle_pdu(malformed, now, None);
    // Beyond the window, and stale (acknowledges nothing new).
    link.handle_pdu(peer_ack(2, Some(8)), now, None);
    link.handle_pdu(peer_ack(0, Some(8)), now, None);
    assert!(!rate_of(&link).is_engaged(), "no valid new ACK yet");
    assert_eq!(link.arq.as_ref().unwrap().tx.in_flight(), 1);
    // The real ACK engages and raises one step.
    link.handle_pdu(peer_ack(1, Some(8)), now, None);
    assert_eq!(rate_of(&link).level(), Some(3));
    // A duplicate after it changes nothing.
    link.handle_pdu(peer_ack(1, Some(8)), now, None);
    assert_eq!(rate_of(&link).level(), Some(3));
    assert_eq!(link.data_level(), 3);
}

/// AC5: bare ACKs and unanswered windows before engagement leave the rate
/// fixed on an opted-in link.
#[test]
fn cop307_legacy_ack_keeps_rate_fixed() {
    let mut link = cop307_established(true, LinkCapabilities::default());
    let base = Instant::now();
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    let mut out = vec![0.0; 8 * 48_000];
    for i in 0..3u8 {
        link.backlog.extend(b"hello".iter().copied());
        let t = base + Duration::from_secs(u64::from(i) * 100);
        link.key_new_chunk(t);
        // An unanswered window first: the retry is queued.
        link.run_retransmits(t + Duration::from_secs(30));
        link.process(t + Duration::from_secs(30), &[], &mut out);
        link.handle_pdu(peer_ack(i.wrapping_add(1), None), t, None);
        assert_eq!(link.arq.as_ref().unwrap().tx.in_flight(), 0);
    }
    assert!(!rate_of(&link).is_engaged());
    assert_eq!(rate_of(&link).level(), None);
    assert_eq!(link.data_level(), 2);
    assert_eq!(link.tx_speed_level(), 2);
}

/// AC2/AC5: the getter follows keyed data and restarts with each session,
/// as does the controller.
#[test]
fn cop307_tx_level_tracks_data_and_resets() {
    let mut c = cop307_pair(true, true);
    c.connect();
    let levels = cop307_deliver(&mut c, &cop307_bytes(3000, 11), Duration::from_secs(400));
    assert!(
        levels.iter().any(|&l| l > 2),
        "the session climbed: {levels:?}"
    );
    assert!(c.a.tx_speed_level() > 2);
    c.a.disconnect(c.now()).unwrap();
    assert!(c.run_until(Duration::from_secs(60), |a, b| {
        a.state() == LinkState::Idle && b.state() == LinkState::Idle
    }));
    assert_eq!(c.a.tx_speed_level(), 2, "no session: the configured level");
    let _ = events(&mut c.a);
    let _ = events(&mut c.b);
    c.connect();
    assert!(
        !rate_of(&c.a).is_engaged(),
        "a fresh session starts unengaged"
    );
    assert_eq!(c.a.tx_speed_level(), 2);
    let levels = cop307_deliver(&mut c, &cop307_bytes(300, 12), Duration::from_secs(200));
    assert_eq!(
        levels.first(),
        Some(&2),
        "the new session starts at level 2"
    );
}

/// AC5: the ladder stays on the OFDM profile the session started on.
#[test]
fn cop307_ladder_stays_on_session_profile() {
    let ladder = |band: crate::OfdmBand, level: u8| {
        let mut config = cop307_config("N0AAA", true);
        config.engine.ofdm_band = band;
        config.engine.speed_level = level;
        Link::new(config).unwrap().rate_ladder()
    };
    assert_eq!(ladder(crate::OfdmBand::Hf, 2), (1..=8).collect::<Vec<_>>());
    assert_eq!(ladder(crate::OfdmBand::Vhf, 2), (1..=9).collect::<Vec<_>>());
    assert_eq!(
        ladder(crate::OfdmBand::LevelDerived, 2),
        (1..=4).collect::<Vec<_>>()
    );
    assert_eq!(
        ladder(crate::OfdmBand::LevelDerived, 6),
        (5..=9).collect::<Vec<_>>()
    );
    // Out-of-range advice clamps into the HF ladder.
    let mut link = cop307_established(true, LinkCapabilities::default());
    let now = Instant::now();
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    for i in 0..12u8 {
        link.backlog.extend(b"x".iter().copied());
        link.key_new_chunk(now);
        link.handle_pdu(peer_ack(i.wrapping_add(1), Some(255)), now, None);
    }
    assert_eq!(link.data_level(), 8);
    link.backlog.extend(b"x".iter().copied());
    link.key_new_chunk(now);
    link.handle_pdu(peer_ack(13, Some(0)), now, None);
    assert_eq!(link.data_level(), 1);
}

/// AC6: a retry keeps its bytes and one codeword; it steps down only to a
/// level whose budget still holds the frame, and its RTO covers the attempt.
#[test]
fn cop307_retry_steps_down_only_when_frame_fits() {
    for compress in [false, true] {
        let mut link = cop307_established(true, LinkCapabilities::default());
        if compress {
            if let Some(n) = link.session.as_mut().and_then(|s| s.negotiated.as_mut()) {
                n.compression = true;
            }
        }
        let now = Instant::now();
        link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
        // Engage at 5 (raise one step per ACK from 2), then drop to 1.
        for i in 0..3u8 {
            link.backlog.extend(b"x".iter().copied());
            link.key_new_chunk(now);
            link.handle_pdu(peer_ack(i.wrapping_add(1), Some(8)), now, None);
        }
        assert_eq!(link.data_level(), 5);
        // A full level-5 segment, then advice to drop.
        link.backlog.extend(cop307_bytes(2000, 99));
        link.key_new_chunk(now);
        let full = link.arq.as_ref().unwrap().tx.unacked_bytes();
        let seq = link.arq.as_ref().unwrap().tx.send_base();
        let frame = session_data_frame(
            link.session.as_ref().unwrap(),
            seq,
            link.arq.as_ref().unwrap().tx.get_segment_data(seq).unwrap(),
        );
        link.arq
            .as_mut()
            .unwrap()
            .rate
            .as_mut()
            .unwrap()
            .on_ack(Some(1));
        // The most robust level whose one-codeword budget holds the frame as
        // `key` sends it; levels sharing a code rate share a budget.
        let len = if compress {
            link.core.encoded_payload_len(&frame)
        } else {
            frame.len()
        };
        let budget = |l: u8| coppa_protocol::modem::max_payload_for_level(l).unwrap();
        let fit = (1..5).find(|&l| budget(l) >= len).unwrap_or(5);
        assert!(
            fit > 1 && budget(fit - 1) < len,
            "a full segment cannot fit level 1"
        );
        assert!(full > 0);
        assert_eq!(
            link.retry_level(&frame),
            fit,
            "steps down only where it fits"
        );
        // A small segment steps all the way down.
        let small = session_data_frame(link.session.as_ref().unwrap(), seq, b"tiny");
        assert_eq!(link.retry_level(&small), 1);
        // A timeout queues the retry; its bytes are unchanged.
        link.run_retransmits(now + Duration::from_secs(60));
        let retry = link
            .queue
            .iter()
            .find(|f| f.kind == FrameKind::Data)
            .unwrap();
        assert_eq!(retry.bytes, frame);
        assert_eq!(retry.level, Some(fit));
        // Its RTO covers its airtime, a level-1 ACK and both turnarounds.
        let profile = crate::engine::CoppaCore::select_ofdm_profile(
            2,
            link.core.cp_mode(),
            link.core.config().ofdm_band,
        );
        let mut out = vec![0.0; 8 * 48_000];
        link.last_decode = None;
        link.tx_samples.clear();
        link.tx_pos = 0;
        link.process(now + Duration::from_secs(60), &[], &mut out);
        assert_eq!(link.tx_mode, Some(LinkPhyMode::Ofdm { level: fit }));
        assert_eq!(link.tx_speed_level(), fit);
        assert!(
            link.arq.as_ref().unwrap().tx.rto()
                >= arq::rto_floor(1, fit, 1, link.config.turnaround, &profile)
        );
    }
}

/// AC6: the floor and its recovery probe own the level; a floor timeout does
/// not step the controller, and floor data leaves the TX level alone.
#[test]
fn cop307_floor_and_probe_take_precedence() {
    let mut link = cop307_established(true, floor_caps(true));
    let now = Instant::now();
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    for i in 0..3u8 {
        link.backlog.extend(b"x".iter().copied());
        link.key_new_chunk(now);
        link.handle_pdu(peer_ack(i.wrapping_add(1), Some(8)), now, None);
    }
    assert_eq!(link.data_level(), 5);
    assert_eq!(link.tx_speed_level(), 4, "the last data frame keyed at 4");
    // Two unanswered windows hand the level to the floor.
    link.floor.timeout(true);
    link.floor.timeout(true);
    assert!(link.floor.floor_active());
    link.backlog.extend(b"floor".iter().copied());
    link.key_new_chunk(now);
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Floor));
    assert!(!link.arq.as_ref().unwrap().ordinary_attempt);
    assert_eq!(link.tx_speed_level(), 4, "floor data leaves the reading");
    // The floor attempt times out: the controller does not step.
    link.run_retransmits(now + Duration::from_secs(120));
    assert_eq!(link.data_level(), 5);
    // An ordinary OFDM attempt that goes unanswered steps it down once.
    let mut ofdm = cop307_established(true, LinkCapabilities::default());
    ofdm.rx_mode = Some(LinkPhyMode::Ofdm { level: 2 });
    for i in 0..3u8 {
        ofdm.backlog.extend(b"x".iter().copied());
        ofdm.key_new_chunk(now);
        ofdm.handle_pdu(peer_ack(i.wrapping_add(1), Some(8)), now, None);
    }
    ofdm.backlog.extend(b"x".iter().copied());
    ofdm.key_new_chunk(now);
    assert!(ofdm.arq.as_ref().unwrap().ordinary_attempt);
    ofdm.run_retransmits(now + Duration::from_secs(60));
    assert_eq!(ofdm.data_level(), 4, "one window, one rung");
    // The queued retry is not a new attempt.
    ofdm.run_retransmits(now + Duration::from_secs(200));
    assert_eq!(ofdm.data_level(), 4);
}

/// COP-307 review: a fixed link whose adaptive peer drops below the fixed
/// link's starting level holds for the peer's slower frames.
#[test]
fn cop307_hold_covers_a_peer_below_the_start_level() {
    let mut config = cop307_config("N0AAA", false);
    config.engine.speed_level = 4;
    let mut link = Link::new(config).unwrap();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
    session.negotiated = Some(LinkCapabilities::default());
    link.session = Some(session);
    link.established();
    let start_hold = link.hold_window();
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 4 });
    let s = link_peer_session();
    let now = Instant::now();
    link.handle_pdu(
        MacPdu::from_bytes(&session_data_frame(&s, 0, b"a")).unwrap(),
        now,
        Some(4),
    );
    assert_eq!(
        link.hold_window(),
        start_hold,
        "a peer at the start level keeps the v1 hold"
    );
    link.rx_mode = Some(LinkPhyMode::Ofdm { level: 1 });
    link.handle_pdu(
        MacPdu::from_bytes(&session_data_frame(&s, 1, b"b")).unwrap(),
        now,
        Some(1),
    );
    assert!(
        link.hold_window() > start_hold,
        "level-1 peer data lengthens the hold: {:?} vs {start_hold:?}",
        link.hold_window()
    );
}

// ── COP-385: a held link takes one-frame turns (rule R4) ──

/// The level `level` pair of `floor_pair`, with the streamer in `a`: N0AAA
/// calls and streams when `lower_streams`, N0BBB otherwise. `b` listens.
fn cop385_pair(level: u8, robust_floor: bool, lower_streams: bool) -> Cable {
    let mut c = if lower_streams {
        Cable::pair()
    } else {
        Cable::new(LinkConfig::new("N0BBB"), LinkConfig::new("N0AAA"))
    };
    for link in [&mut c.a, &mut c.b] {
        let mut config = link.config().clone();
        config.engine.speed_level = level;
        config.engine.compression_enabled = false;
        config.robust_floor = robust_floor;
        *link = Link::new(config).unwrap();
    }
    c.b.set_listening(true);
    c
}

/// `a` calls `b`; both reach `Connected` and their `Connected` events are
/// drained.
fn cop385_connect(c: &mut Cable) {
    let a_call = c.a.config().callsign.clone();
    let b_call = c.b.config().callsign.clone();
    let now = c.now();
    c.a.connect(&b_call, now).expect("connect");
    assert!(
        c.run_until(Duration::from_secs(60), |a, b| {
            a.state() == LinkState::Connected && b.state() == LinkState::Connected
        }),
        "handshake did not complete"
    );
    assert_eq!(events(&mut c.a), [connected(&b_call)]);
    assert_eq!(events(&mut c.b), [connected(&a_call)]);
}

/// One cable tick (OFDM erased when `erase_ofdm`) that asserts neither link
/// raised an event.
fn cop385_tick(c: &mut Cable, erase_ofdm: bool, start: Duration) {
    if erase_ofdm {
        tick_erasing_ofdm(c);
    } else {
        c.tick();
    }
    let secs = (c.t - start).as_secs_f64();
    let ea = events(&mut c.a);
    assert!(ea.is_empty(), "A at {secs:.2}s: {ea:?}");
    let eb = events(&mut c.b);
    assert!(eb.is_empty(), "B at {secs:.2}s: {eb:?}");
}

/// B's 600 incompressible bytes.
fn cop385_b_data() -> Vec<u8> {
    xorshift_bytes(600).iter().map(|b| b ^ 0xA5).collect()
}

struct Cop385Run {
    /// B's bytes delivered at A.
    at_a: Vec<u8>,
    /// From B's write to its last byte at A, once all 600 arrived.
    took: Option<Duration>,
    /// Each side's `frames_retransmitted` rise since B's write.
    a_retx: u64,
    b_retx: u64,
    /// A's `pending_tx_bytes()` at the end.
    a_pending: usize,
}

/// A connects, writes 8,192 bytes at once and 8,192 more every 30 s; B
/// writes its 600 bytes `b_at` after the connection. Ticks (erasing OFDM
/// from the first tick after the connection when `erase_ofdm`) until all
/// of B's bytes are at A or `limit` after the connection passes.
fn cop385_streaming_peer(
    c: &mut Cable,
    erase_ofdm: bool,
    b_at: Duration,
    limit: Duration,
) -> Cop385Run {
    cop385_connect(c);
    let start = c.t;
    let b_data = cop385_b_data();
    let mut a_next = start;
    let mut written: Option<(Duration, u64, u64)> = None;
    let mut at_a = Vec::new();
    let mut at_b = 0usize;
    let mut took = None;
    while c.t - start < limit {
        if c.t >= a_next {
            c.a.send(&xorshift_bytes(8192)).unwrap();
            a_next += Duration::from_secs(30);
        }
        if written.is_none() && c.t - start >= b_at {
            c.b.send(&b_data).unwrap();
            written = Some((
                c.t,
                c.a.stats().frames_retransmitted,
                c.b.stats().frames_retransmitted,
            ));
        }
        cop385_tick(c, erase_ofdm, start);
        at_a.extend(Cable::recv_all(&mut c.a));
        at_b += Cable::recv_all(&mut c.b).len();
        assert!(at_a.len() <= 600, "a byte of B's arrived twice");
        if at_a.len() == 600 {
            took = written.map(|(w, _, _)| c.t - w);
            break;
        }
    }
    let (_, a0, b0) = written.expect("B never wrote");
    let name = c.a.config().callsign.clone();
    eprintln!(
        "COP-385 {name} streams, B at {:?}, erase {erase_ofdm}: B's bytes at A {}/600 \
         after {took:?}; A's bytes at B {at_b}; turns A {} B {}",
        b_at,
        at_a.len(),
        c.a.turns,
        c.b.turns
    );
    Cop385Run {
        at_a,
        took,
        a_retx: c.a.stats().frames_retransmitted - a0,
        b_retx: c.b.stats().frames_retransmitted - b0,
        a_pending: c.a.pending_tx_bytes(),
    }
}

#[test]
fn cop385_held_link_gets_its_data_through_a_full_peer_backlog() {
    // At c858833 (before R4) the held station delivered 0 of 600 bytes in
    // 30 minutes with the same traffic.
    for robust_floor in [true, false] {
        for lower_streams in [true, false] {
            for b_at in [Duration::ZERO, Duration::from_secs(120)] {
                let case =
                    format!("floor {robust_floor}, N0AAA streams {lower_streams}, B at {b_at:?}");
                let mut c = cop385_pair(4, robust_floor, lower_streams);
                let run =
                    cop385_streaming_peer(&mut c, false, b_at, b_at + Duration::from_secs(90));
                assert_eq!(run.at_a, cop385_b_data(), "{case}: B's bytes at A");
                let took = run.took.expect("B's bytes arrived");
                assert!(took <= Duration::from_secs(90), "{case}: took {took:?}");
                assert!(run.a_pending > 0, "{case}: A's backlog drained first");
                assert_eq!(c.a.state(), LinkState::Connected, "{case}");
                assert_eq!(c.b.state(), LinkState::Connected, "{case}");
                if b_at > Duration::ZERO {
                    assert_eq!(run.a_retx, 0, "{case}: A retransmitted");
                    assert_eq!(run.b_retx, 0, "{case}: B retransmitted");
                    assert!(c.b.turns >= 1, "{case}: B took no turn");
                }
            }
        }
    }
}

/// Both links write 4,096 bytes at the connection and every 30 s for
/// 600 s; returns the bytes delivered A to B and B to A.
fn cop385_both_full(c: &mut Cable) -> (usize, usize) {
    cop385_connect(c);
    let start = c.t;
    let mut next = start;
    let (mut a_to_b, mut b_to_a) = (0usize, 0usize);
    while c.t - start < Duration::from_secs(600) {
        if c.t >= next {
            c.a.send(&xorshift_bytes(4096)).unwrap();
            c.b.send(&xorshift_bytes(4096)).unwrap();
            next += Duration::from_secs(30);
        }
        cop385_tick(c, false, start);
        a_to_b += Cable::recv_all(&mut c.b).len();
        b_to_a += Cable::recv_all(&mut c.a).len();
    }
    (a_to_b, b_to_a)
}

#[test]
fn cop385_full_backlogs_both_ways_share_the_channel() {
    // At c858833 the B-to-A direction delivered 0 bytes in 600 s on both
    // pairs.
    for robust_floor in [true, false] {
        let mut c = floor_pair(4, robust_floor);
        let (a_to_b, b_to_a) = cop385_both_full(&mut c);
        eprintln!(
            "COP-385 both full, floor {robust_floor}: A->B {:.1} B/s, B->A {:.1} B/s, \
             turns A {} B {}, retx A {} B {}",
            a_to_b as f64 / 600.0,
            b_to_a as f64 / 600.0,
            c.a.turns,
            c.b.turns,
            c.a.stats().frames_retransmitted,
            c.b.stats().frames_retransmitted
        );
        let total = a_to_b + b_to_a;
        for (dir, bytes) in [("A->B", a_to_b), ("B->A", b_to_a)] {
            assert!(bytes >= 9000, "floor {robust_floor}: {dir} {bytes} B");
            assert!(
                bytes * 10 >= total * 4,
                "floor {robust_floor}: {dir} {bytes} of {total} B"
            );
        }
        assert!(
            c.a.turns.max(c.b.turns) >= 20,
            "floor {robust_floor}: turns A {} B {}",
            c.a.turns,
            c.b.turns
        );
        assert_eq!(c.a.state(), LinkState::Connected);
        assert_eq!(c.b.state(), LinkState::Connected);
    }
}

#[test]
fn cop385_floor_carried_peer_data_takes_no_turn() {
    let mut c = floor_pair(4, true);
    let run = cop385_streaming_peer(
        &mut c,
        true,
        Duration::from_secs(120),
        Duration::from_secs(400),
    );
    assert_eq!(c.a.turns, 0, "A took a turn after floor-carried data");
    assert_eq!(c.b.turns, 0, "B took a turn after floor-carried data");
    assert_eq!(c.b.last_peer_data_mode, Some(LinkPhyMode::Floor));
    let b_data = cop385_b_data();
    assert!(
        b_data.starts_with(&run.at_a),
        "B's bytes at A are not a prefix of B's data"
    );
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

/// N0AAA streams 8,192 bytes; once N0BBB keys an ACK after N0AAA's tenth
/// frame, N0BBB writes 600 bytes and the cable drops its turn frame
/// (`lose_turn`) or N0AAA's answer to it.
fn cop385_lose(robust_floor: bool, lose_turn: bool) {
    let case = format!("floor {robust_floor}, lose turn {lose_turn}");
    let mut c = floor_pair(4, robust_floor);
    cop385_connect(&mut c);
    let start = c.t;
    c.a.send(&xorshift_bytes(8192)).unwrap();
    assert!(
        c.run_until(Duration::from_secs(120), |a, _| a.frames_transmitted()
            >= 10),
        "{case}: A did not key 10 frames"
    );
    let f = c.b.frames_transmitted();
    assert!(
        c.run_until(Duration::from_secs(60), |_, b| b.frames_transmitted() > f),
        "{case}: B did not answer"
    );
    let b_data = cop385_b_data();
    c.b.send(&b_data).unwrap();
    let written = c.t;
    let b0 = c.b.stats().frames_retransmitted;
    if lose_turn {
        c.drop_b = vec![c.b.frames_transmitted()];
    }
    let mut answer_armed = lose_turn;
    let mut at_a = Vec::new();
    while at_a.len() < 600 && c.t - written < Duration::from_secs(300) {
        if c.t - start >= Duration::from_secs(200) && c.a.pending_tx_bytes() < 4096 {
            c.a.send(&xorshift_bytes(4096)).unwrap();
        }
        cop385_tick(&mut c, false, start);
        if !answer_armed
            && c.b.is_transmitting()
            && c.b.arq.as_ref().is_some_and(|q| q.tx.in_flight() > 0)
        {
            c.drop_a = vec![c.a.frames_transmitted()];
            answer_armed = true;
        }
        at_a.extend(Cable::recv_all(&mut c.a));
        let _ = Cable::recv_all(&mut c.b);
        assert!(at_a.len() <= 600, "{case}: a byte of B's arrived twice");
    }
    let took = c.t - written;
    let b_retx = c.b.stats().frames_retransmitted - b0;
    eprintln!(
        "COP-385 {case}: B's bytes at A {}/600 after {took:?}, B retx {b_retx}",
        at_a.len()
    );
    assert_eq!(at_a, b_data, "{case}: B's bytes at A");
    assert!(took <= Duration::from_secs(120), "{case}: took {took:?}");
    assert!(
        (1..=2).contains(&b_retx),
        "{case}: B retransmitted {b_retx}"
    );
    assert_eq!(c.a.state(), LinkState::Connected, "{case}");
    assert_eq!(c.b.state(), LinkState::Connected, "{case}");
}

#[test]
fn cop385_lost_turn_frame_or_answer_is_retried() {
    for robust_floor in [true, false] {
        for lose_turn in [true, false] {
            cop385_lose(robust_floor, lose_turn);
        }
    }
}

/// The R4 reply deadline after a level 4 OFDM turn frame on `link`'s own
/// profile selection.
fn cop385_deadline(link: &Link) -> Duration {
    let profile =
        CoppaCore::select_ofdm_profile(4, link.core.cp_mode(), link.core.config().ofdm_band);
    floor_policy::ofdm_peer_data_hold(4, 1, 1, link.config.turnaround, &profile)
}

/// A `cop298_link` with 100 bytes waiting that decoded OFDM peer data at
/// `t`, queued its ACK and keyed its turn at `t + 1 s`.
fn cop385_turned(t: Instant) -> Link {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    assert!(!link.floor.floor_active());
    link.backlog.extend(xorshift_bytes(100));
    link.note_peer_data(t, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert!(link.turn_due);
    link.queue_ack(None);
    link.key_up(t + Duration::from_secs(1));
    link.tx_samples.clear();
    link
}

#[test]
fn cop385_turn_keys_own_data_in_the_reply_slot() {
    let t = Instant::now();
    let link = cop385_turned(t);
    assert_eq!(link.frames_tx, 1, "one frame keys");
    assert_eq!(
        link.arq.as_ref().unwrap().tx.in_flight(),
        1,
        "a new segment"
    );
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 1, "the ACK waits");
    assert!(!link.turn_due);
    let deadline = cop385_deadline(&link);
    assert_eq!(
        link.turn_reply_deadline,
        Some(t + Duration::from_secs(1) + deadline)
    );
    assert_eq!(link.turns, 1);
}

#[test]
fn cop385_turn_waits_for_the_peer_or_the_deadline() {
    let t = Instant::now();
    let mut link = cop385_turned(t);
    let deadline = t + Duration::from_secs(1) + cop385_deadline(&link);
    link.key_up(deadline - Duration::from_millis(1));
    assert_eq!(link.frames_tx, 1, "nothing keys before the deadline");
    link.key_up(deadline);
    assert_eq!(link.frames_tx, 2, "the deferred ACK keys at the deadline");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    assert_eq!(link.turn_reply_deadline, None);
    assert_eq!(link.turn_released_at, Some(deadline));
    let window = link.peer_data_window();
    assert!(link.peer_data_hold(deadline + window - Duration::from_millis(1)));
    assert!(!link.peer_data_hold(deadline + window));
}

#[test]
fn cop385_peer_frame_releases_the_deferred_reply() {
    let t = Instant::now();
    let mut link = cop385_turned(t);
    let t2 = t + Duration::from_secs(3);
    link.on_peer_frame(t2);
    link.last_decode = Some(t2);
    assert_eq!(link.turn_reply_deadline, None);
    assert_eq!(link.turn_released_at, Some(t2));
    link.key_up(t2 + link.config.turnaround);
    assert_eq!(link.frames_tx, 2, "the deferred ACK keys");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    let window = link.peer_data_window();
    assert!(link.peer_data_hold(t2 + window - Duration::from_millis(1)));
    assert!(!link.peer_data_hold(t2 + window));
}

#[test]
fn cop385_no_turn_without_waiting_data() {
    let ofdm = Some(LinkPhyMode::Ofdm { level: 4 });
    let check = |mut link: Link, at: Instant, case: &str| {
        link.queue_ack(None);
        link.key_up(at);
        assert_eq!(link.frames_tx, 1, "{case}: one frame keys");
        assert_eq!(cop298_queued(&link, FrameKind::Ack), 0, "{case}: the ACK");
        assert_eq!(link.turns, 0, "{case}: no turn");
        assert!(!link.turn_due, "{case}: no turn stays due");
    };
    let t0 = Instant::now();
    let later = t0 + Duration::from_secs(2);

    // Nothing in flight and an empty backlog.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    link.note_peer_data(t0, ofdm);
    assert!(!link.turn_due);
    check(link, later, "empty backlog");

    // A segment in flight whose retry is not yet due.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    cop298_in_flight(&mut link, t0);
    link.backlog.extend(xorshift_bytes(100));
    link.note_peer_data(t0 + Duration::from_secs(1), ofdm);
    assert!(!link.turn_due);
    check(link, later, "retry not due");

    // OFDM peer data, then floor-carried peer data.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    link.backlog.extend(xorshift_bytes(100));
    link.note_peer_data(t0, ofdm);
    assert!(link.turn_due);
    link.note_peer_data(t0 + Duration::from_secs(1), Some(LinkPhyMode::Floor));
    assert!(!link.turn_due);
    check(link, later, "floor data");

    // A turn due while this station's floor controller is on the floor.
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    link.backlog.extend(xorshift_bytes(100));
    link.note_peer_data(t0, ofdm);
    assert!(link.turn_due);
    link.floor.received(LinkPhyMode::Floor);
    assert!(link.floor.floor_active());
    check(link, later, "floor active");
}

#[test]
fn cop385_overdue_retry_keys_as_the_turn() {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t0 = Instant::now();
    cop298_in_flight(&mut link, t0);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    let heard = t0 + rto + link.yield_hold() + Duration::from_secs(1);
    link.note_peer_data(heard, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert!(link.turn_due, "an overdue retry waits");
    assert!(link.peer_data_hold(heard));
    let before = cop298_transmits(&link);
    link.run_retransmits(heard);
    assert_eq!(cop298_transmits(&link), before, "R1 still pauses the timer");
    assert_eq!(cop298_queued(&link, FrameKind::Data), 0);
    link.queue_ack(None);
    link.key_up(heard + Duration::from_secs(1));
    assert_eq!(link.frames_tx, 1);
    assert_eq!(
        cop298_transmits(&link),
        before.map(|n| n + 1),
        "the turn charges the retry it keys"
    );
    assert_eq!(cop298_queued(&link, FrameKind::Data), 0, "the retry keys");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 1, "the ACK waits");
    assert_eq!(link.turns, 1);
}

/// A turn declined in its reply slot (here the floor controller is on the
/// floor) spends no retry and backs off nothing. `process` runs the timers
/// before `key_up`, so this drives both through it.
#[test]
fn cop385_declined_turn_spends_no_retry() {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t0 = Instant::now();
    cop298_in_flight(&mut link, t0);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    let heard = t0 + rto + link.yield_hold() + Duration::from_secs(1);
    link.note_peer_data(heard, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert!(link.turn_due, "an overdue retry waits");
    link.floor.received(LinkPhyMode::Floor);
    assert!(link.floor.floor_active());
    link.queue_ack(None);
    let before = cop298_transmits(&link);
    let mut tx = [0.0f32; BLOCK];
    link.process(heard + Duration::from_secs(1), &[], &mut tx);
    assert_eq!(link.frames_tx, 1, "one frame keys");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0, "the ACK keys");
    assert_eq!(cop298_transmits(&link), before, "no retry is charged");
    assert_eq!(
        link.arq.as_ref().unwrap().tx.rto(),
        rto,
        "nothing backs off"
    );
    assert_eq!(cop298_queued(&link, FrameKind::Data), 0);
    assert_eq!(link.turns, 0);
    assert!(!link.turn_due);
}

<<<<<<< HEAD
#[test]
fn cop409_turn_declines_floor_retry() {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t0 = Instant::now();
    cop298_in_flight(&mut link, t0);
    link.floor.timeout(true);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    let heard = t0 + rto + link.yield_hold() + Duration::from_secs(1);
    link.note_peer_data(heard, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert!(link.turn_due);
    let before = cop298_transmits(&link);
    link.queue_ack(None);
    let mut tx = [0.0f32; BLOCK];
    link.process(heard + Duration::from_secs(1), &[], &mut tx);
    assert_eq!(link.frames_tx, 1, "the OFDM ACK keys");
    assert_eq!(link.tx_mode, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    assert_eq!(cop298_queued(&link, FrameKind::Data), 0);
    assert_eq!(cop298_transmits(&link), before);
    assert_eq!(link.arq.as_ref().unwrap().tx.rto(), rto);
    assert!(!link.floor.floor_active());
    assert!(link.floor.would_timeout_select_floor(true));
    assert_eq!(link.turns, 0);
    assert!(!link.turn_due);
    assert!(link.turn_reply_deadline.is_none());
    assert!(link.fragment_tx.is_none());
}

/// The overlap count in `cop409_two_lost_turns_stay_half_duplex` reads the
/// cable's keyed-sample counts. They report a frame's final block, after
/// which `is_transmitting()` is already false, and a frame the cable drops.
#[test]
fn cop409_cable_counts_a_dropped_frames_final_block() {
    let mut c = Cable::pair();
    c.drop_a = vec![0];
    let now = c.now();
    c.a.connect("N0BBB", now).expect("connect");
    let mut blocks = 0;
    let mut last = None;
    for _ in 0..500 {
        c.tick();
        if c.a.frames_transmitted() == 0 {
            assert_eq!(c.a_active, 0);
            continue;
        }
        assert!(c.a_out.iter().all(|&x| x == 0.0), "the cable drops frame 0");
        blocks += 1;
        if !c.a.is_transmitting() {
            last = Some(c.a_active);
            break;
        }
        assert_eq!(c.a_active, BLOCK);
    }
    assert!(blocks > 1, "the request spans more than one block");
    let last = last.expect("the request ended");
    assert!(
        (1..=BLOCK).contains(&last),
        "the final block reports {last} keyed samples"
    );
}

#[test]
fn cop409_two_lost_turns_stay_half_duplex() {
    let mut c = floor_pair(4, true);
    cop385_connect(&mut c);
    let start = c.t;
    c.a.send(&xorshift_bytes(8192)).unwrap();
    assert!(
        c.run_until(Duration::from_secs(120), |a, _| a.frames_transmitted()
            >= 10)
    );
    let f = c.b.frames_transmitted();
    assert!(c.run_until(Duration::from_secs(60), |_, b| b.frames_transmitted() > f));
    let b_data = cop385_b_data();
    c.b.send(&b_data).unwrap();
    let written = c.t;
    c.drop_b_turns = 2;
    let mut at_a = Vec::new();
    let mut overlap = 0;
    let mut floor_turns = 0;
    let mut delivered_at = None;
    while c.t - written < Duration::from_secs(400) && at_a.len() < b_data.len() {
        if c.t - start >= Duration::from_secs(200) && c.a.pending_tx_bytes() < 4096 {
            c.a.send(&xorshift_bytes(4096)).unwrap();
        }
        let turns = c.a.turns + c.b.turns;
        cop385_tick(&mut c, false, start);
        // Count keyed samples, not `is_transmitting()`: that reads false
        // after a frame's final block, so a tick where either station ends
        // a frame would go uncounted. An erased turn frame still counts.
        if c.a_active > 0 && c.b_active > 0 {
            overlap += 1;
        }
        if c.a.turns + c.b.turns > turns
            && (c.a.tx_mode == Some(LinkPhyMode::Floor) || c.b.tx_mode == Some(LinkPhyMode::Floor))
        {
            floor_turns += 1;
        }
        at_a.extend(Cable::recv_all(&mut c.a));
        let _ = Cable::recv_all(&mut c.b);
        assert!(at_a.len() <= b_data.len());
        if at_a.len() == b_data.len() {
            delivered_at = Some(c.t - written);
        }
    }
    eprintln!("COP-409 two losses: delivered at {delivered_at:?}, overlap {overlap}, floor turns {floor_turns}");
    assert_eq!(at_a, b_data);
    assert_eq!(c.drop_b_turns, 0, "both R4 turn frames were erased");
    assert_eq!(overlap, 0);
    assert_eq!(floor_turns, 0);
    assert_eq!(c.a.state(), LinkState::Connected);
    assert_eq!(c.b.state(), LinkState::Connected);
}

=======
>>>>>>> c574510110bd14f5f83f2b79d1d2e6af3694d8cf
/// A lost answer to a turn ends nothing before the R4 reply deadline, even
/// when the ARQ timeout expires first: here the lower callsign on v1 at
/// level 4 with no retries allowed, driven through `process`.
#[test]
fn cop385_lost_answer_waits_out_the_reply_deadline() {
    let mut config = LinkConfig::new("N0AAA");
    config.engine.speed_level = 4;
    config.engine.compression_enabled = false;
    config.max_retransmit = 0;
    let mut link = Link::new(config).unwrap();
    let mut session = link.new_session(Callsign::new("N0BBB").unwrap(), 0, Instant::now());
    session.negotiated = Some(LinkCapabilities::default());
    session.state = session::SessionState::Established;
    link.session = Some(session);
    link.established();
    let _ = events(&mut link);
    assert_eq!(link.yield_hold(), Duration::ZERO);
    link.backlog.extend(xorshift_bytes(100));
    let t = Instant::now();
    link.note_peer_data(t, Some(LinkPhyMode::Ofdm { level: 4 }));
    assert!(link.turn_due);
    link.queue_ack(None);
    let mut tx = [0.0f32; BLOCK];
    let keyed = t + Duration::from_secs(1);
    link.process(keyed, &[], &mut tx);
    assert_eq!(link.turns, 1, "the turn keys a new segment");
    let deadline = keyed + cop385_deadline(&link);
    let rto = link.arq.as_ref().unwrap().tx.rto();
    assert!(keyed + rto < deadline, "the ARQ timeout expires first");
    let mut now = keyed;
    while now + TICK < deadline {
        now += TICK;
        link.process(now, &[], &mut tx);
        assert_eq!(link.state(), LinkState::Connected, "at {:?}", now - keyed);
        assert_eq!(link.frames_tx, 1, "nothing keys at {:?}", now - keyed);
    }
    link.process(deadline, &[], &mut tx);
    assert_eq!(link.state(), LinkState::Connected);
    assert_eq!(link.frames_tx, 2, "the deferred ACK keys at the deadline");
    assert_eq!(cop298_queued(&link, FrameKind::Ack), 0);
    assert_eq!(link.turn_released_at, Some(deadline));
}

#[test]
fn cop385_session_reset_clears_turn_state() {
    let mut link = cop298_link("N0AAA", "N0BBB", floor_caps(true));
    let t = Instant::now();
    link.turn_due = true;
    link.turn_reply_deadline = Some(t);
    link.turn_released_at = Some(t);
    link.turns = 3;
    link.reset_session_state();
    assert!(!link.turn_due);
    assert_eq!(link.turn_reply_deadline, None);
    assert_eq!(link.turn_released_at, None);
    assert_eq!(link.turns, 0);
}
