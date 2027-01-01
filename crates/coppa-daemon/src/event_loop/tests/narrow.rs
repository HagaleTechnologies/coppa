use super::*;

fn station() -> EventLoop {
    let mut config = DaemonConfig::default();
    config.engine.callsign = "N1CALL".into();
    config.engine.profile = "HF_NARROW".into();
    EventLoop::new(config).unwrap()
}

#[test]
fn narrow_floor_and_fade_protection_are_off() {
    let mut event = station();
    assert!(event.manual_speed_level.is_none());
    assert!(!event.floor_enabled());
    event.config.session.fade_protection = crate::config::FadeProtection::Request;
    let caps = event.advertised_link_caps(event.floor_enabled());
    assert!(!caps.robust_floor);
    assert!(!caps.floor_fragments);
    assert!(!caps.outer_code_rx);
    assert!(!caps.outer_code_req);
}

#[test]
fn narrow_rto_covers_data_ack_and_peer_id() {
    let event = station();
    let profile = event.engine.ofdm_profile();
    for level in 1..=4 {
        let cap = if level <= 2 { 1 } else { 2 };
        let data =
            coppa_protocol::modem::airtime::multi_frame_airtime_s(level, cap, profile).unwrap();
        let ack = coppa_protocol::modem::frame_airtime_s(level, profile).unwrap();
        let id = coppa_protocol::modem::frame_airtime_s(1, profile).unwrap();
        let floor = event.narrow_rto_floor(level, cap).as_secs_f64();
        let turn = (event.config.radio.turnaround_ms
            + event.config.radio.ptt_pre_delay_ms
            + event.config.radio.ptt_tail_delay_ms) as f64
            / 1000.0;
        assert!(floor + 1e-6 >= data + ack + 2.0 * turn + id + 1.0);
    }
}

#[tokio::test]
async fn narrow_set_speed_level_refuses_level_5() {
    let mut event = station();
    #[cfg(feature = "websocket")]
    let status = {
        let status = Arc::new(Mutex::new(coppa_host::websocket::WsStatus::default()));
        event.set_ws_status(status.clone());
        status
    };
    event.handle_set_speed_level(Some(5)).await;
    assert_eq!(event.manual_speed_level, None);
    assert_eq!(event.engine.speed_level(), 2);
    assert_eq!(event.engine.available_speed_levels(), [1, 2, 3, 4]);
    #[cfg(feature = "websocket")]
    {
        event.publish_ws_snapshot().await;
        assert_eq!(
            status.lock().await.speed_levels.as_deref(),
            Some(&[1, 2, 3, 4][..])
        );
        assert_eq!(event.engine.occupied_band_edges_hz(), (350.0, 850.0));
    }
}

#[test]
fn narrow_closing_cw_id_is_keyed_at_575_hz() {
    let mut event = station();
    event.cw_id_on = true;
    let samples = event.with_closing_cw_id(Vec::new(), 0);
    let expected = coppa_engine::morse::keyed_tone(
        &coppa_engine::morse::cw_id_text("N1CALL"),
        event.config.station_id.cwid_wpm,
        575.0,
        48_000,
    )
    .unwrap();
    assert_eq!(samples, expected);
    assert!(coppa_channel::spectrum::band_power_fraction(&samples, 48_000, 325.0, 825.0) >= 0.99);
}

#[test]
fn narrow_never_proposes_or_follows_a_cp_change() {
    let mut event = station();
    event.config.engine.cp_gate_enabled = true;
    event.config.engine.cp_negotiation_enabled = true;
    event.engine.set_cp_profile(CpMode::ShortCp);
    assert_eq!(
        event.engine.ofdm_profile(),
        &coppa_codec::ofdm::CoppaProfile::hf_narrow()
    );
    event.check_cp_desync();
}

#[tokio::test(start_paused = true)]
async fn narrow_station_id_goes_in_its_own_key_up_when_both_would_exceed_the_limit() {
    let mut event = station();
    event.config.radio.max_tx_duration_s = 10;
    event.running = true;
    let (producer, _consumer) = coppa_audio::audio_ring(1_000_000);
    event.set_audio_out(producer);
    let data = event.engine.encode_bytes(b"short session frame").unwrap();
    assert!(event.id_due());
    let beginning = tokio::time::Instant::now();
    assert_eq!(
        event.transmit_frames_keyed(&data, Vec::new()).await,
        data.len()
    );
    assert_eq!(
        event.tx_generation, 2,
        "ID and data each submitted separately"
    );
    assert!(
        beginning.elapsed() >= Duration::from_secs(7),
        "waited for the ID key-up"
    );
    assert!(
        event.tx_keyed_since.unwrap().elapsed() < Duration::from_secs(1),
        "data has a new key-up deadline"
    );
    event.force_release_ptt().await;
}

#[tokio::test(start_paused = true)]
async fn narrow_split_id_drops_data_on_shutdown() {
    // COP-367: a counted host write, so the dropped payload must leave
    // `BUFFER` too.
    let (mut event, mut vara) = split_id_raw_station();
    let (producer, _consumer) = coppa_audio::audio_ring(1_000_000);
    event.set_audio_out(producer);
    let id_len = event.encode_id_beacon_frame().await.unwrap().0.len();
    let sender = event.event_sender();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sender.send(DaemonEvent::Shutdown).await.unwrap();
    });
    event
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: b"session frame".to_vec(),
        })
        .await;
    assert_eq!(
        event.tx_output().submitted() as usize,
        id_len,
        "the data frame was not submitted"
    );
    assert!(!event.is_transmitting);
    assert_eq!(
        event.buffered_tx_bytes(),
        0,
        "the dropped payload left BUFFER"
    );
    assert_eq!(buffer_counts(&ptt_and_buffer(&mut vara)), [13, 0]);
    // The shutdown is handled only after the ID has finished on air, so that
    // ID counts and is not owed again.
    assert!(
        event.last_id_time.is_some(),
        "the ID that aired is not owed again"
    );
    assert!(matches!(
        event.deferred_events.front(),
        Some(DaemonEvent::Shutdown)
    ));
}

/// COP-367: `station()` sending host data sessionless with ARQ off, its 10 s
/// TX limit forcing a due station ID into its own key-up, with one VARA
/// command-port client on a real response channel.
fn split_id_raw_station() -> (EventLoop, mpsc::Receiver<VaraResponse>) {
    let mut event = station();
    event.config.radio.max_tx_duration_s = 10;
    event.config.host.sessionless_tx_enabled = true;
    event.config.engine.arq_enabled = false;
    event.running = true;
    let (tx, rx) = coppa_host::vara::response_channel();
    event.set_vara_responses(Arc::new(Mutex::new(HashMap::from([(1, tx)]))));
    (event, rx)
}

/// The `PTT` and `BUFFER` lines the VARA client has been sent so far.
fn ptt_and_buffer(rx: &mut mpsc::Receiver<VaraResponse>) -> Vec<VaraResponse> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|r| matches!(r, VaraResponse::Ptt(_) | VaraResponse::Buffer(_)))
        .collect()
}

/// The `BUFFER` values among `lines`, in order.
fn buffer_counts(lines: &[VaraResponse]) -> Vec<usize> {
    lines
        .iter()
        .filter_map(|r| match r {
            VaraResponse::Buffer(bytes) => Some(*bytes),
            _ => None,
        })
        .collect()
}

/// Dispatch events, as `run` would, until the keyed transmission's own
/// completion has been handled. Anything else waits in `deferred_events`.
async fn complete_keyed_tx(event: &mut EventLoop) {
    let keyed = event.tx_generation;
    loop {
        let next = tokio::time::timeout(Duration::from_secs(60), event.event_rx.recv())
            .await
            .expect("the keyed transmission completes")
            .expect("event channel open");
        match next {
            DaemonEvent::TxComplete {
                generation,
                completed,
            } => {
                event.handle_tx_complete(generation, completed).await;
                if generation == keyed {
                    return;
                }
            }
            other => event.deferred_events.push_back(other),
        }
    }
}

/// COP-367 AC1, AC2: the station ID's own release leaves the raw payload
/// waiting behind it in `BUFFER`; the payload's release is the one that
/// reports zero, on every host surface.
#[tokio::test(start_paused = true)]
async fn narrow_split_id_keeps_payload_in_buffer_until_completion() {
    let (mut event, mut vara) = split_id_raw_station();
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    #[cfg(feature = "ardop")]
    let mut ardop = {
        use coppa_host::ardop::FIRST_ARDOP_CMD_CLIENT_ID;
        let (tx, rx) = coppa_host::ardop::response_channel();
        event.set_ardop_responses(Arc::new(Mutex::new(HashMap::from([(
            FIRST_ARDOP_CMD_CLIENT_ID,
            tx,
        )]))));
        rx
    };
    #[cfg(feature = "ardop")]
    fn ardop_ptt_and_buffer(rx: &mut mpsc::Receiver<ArdopResponse>) -> Vec<ArdopResponse> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|r| matches!(r, ArdopResponse::Ptt(_) | ArdopResponse::Buffer(_)))
            .collect()
    }
    #[cfg(feature = "websocket")]
    let status = {
        let status = Arc::new(Mutex::new(coppa_host::websocket::WsStatus::default()));
        event.set_ws_status(status.clone());
        status
    };
    assert!(event.id_due());

    event
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: vec![b'B'; 40],
        })
        .await;
    assert_eq!(
        event.tx_generation, 2,
        "the ID keyed alone, then the payload"
    );
    assert!(event.is_transmitting, "the payload is on air");
    assert_eq!(event.buffered_tx_bytes(), 40);
    // AC1: no `BUFFER` line at the ID's release; the count stays 40.
    assert_eq!(
        ptt_and_buffer(&mut vara),
        [
            VaraResponse::Buffer(40),
            VaraResponse::Ptt(true),
            VaraResponse::Ptt(false),
            VaraResponse::Ptt(true),
        ]
    );
    #[cfg(feature = "ardop")]
    assert_eq!(
        ardop_ptt_and_buffer(&mut ardop),
        [
            ArdopResponse::Buffer(40),
            ArdopResponse::Ptt(true),
            ArdopResponse::Ptt(false),
            ArdopResponse::Ptt(true),
        ]
    );
    #[cfg(feature = "websocket")]
    assert_eq!(status.lock().await.buffer, Some(40));

    // AC2: the payload's completion releases PTT, then reports zero.
    complete_keyed_tx(&mut event).await;
    assert!(!event.is_transmitting);
    assert_eq!(event.buffered_tx_bytes(), 0);
    assert_eq!(
        ptt_and_buffer(&mut vara),
        [VaraResponse::Ptt(false), VaraResponse::Buffer(0)]
    );
    #[cfg(feature = "ardop")]
    assert_eq!(
        ardop_ptt_and_buffer(&mut ardop),
        [ArdopResponse::Ptt(false), ArdopResponse::Buffer(0)]
    );
    #[cfg(feature = "websocket")]
    {
        let snap = status.lock().await;
        assert_eq!(snap.buffer, Some(0));
        assert_eq!(snap.ptt, Some(false));
    }
}

/// COP-367 AC3: a write chunked into several frames is counted whole from
/// the start, and each payload release subtracts only the chunk that played.
#[tokio::test(start_paused = true)]
async fn narrow_split_id_counts_every_payload_chunk() {
    const WRITE: usize = 600;
    let (mut event, mut vara) = split_id_raw_station();
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    assert!(event.id_due());
    let queued_bytes =
        |event: &EventLoop| -> usize { event.tx_queue.iter().map(|(_, data)| data.len()).sum() };

    event
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: vec![b'B'; WRITE],
        })
        .await;
    assert_eq!(event.tx_generation, 2, "the ID keyed alone, then chunk one");
    assert!(event.is_transmitting, "chunk one is on air");
    let first = WRITE - queued_bytes(&event);
    assert!(first < WRITE, "the write spans several chunks");
    assert_eq!(event.buffered_tx_bytes(), WRITE);
    let lines = ptt_and_buffer(&mut vara);
    assert_eq!(
        lines[..4],
        [
            VaraResponse::Buffer(first),
            VaraResponse::Ptt(true),
            VaraResponse::Ptt(false),
            VaraResponse::Ptt(true),
        ],
        "got: {lines:?}"
    );
    let counts = buffer_counts(&lines);
    assert_eq!(counts.len(), lines.len() - 3, "got: {lines:?}");
    assert!(
        counts.windows(2).all(|w| w[0] < w[1]),
        "the count only rises as chunks enqueue, got: {lines:?}"
    );
    assert_eq!(counts.last(), Some(&WRITE), "got: {lines:?}");

    let mut expected = WRITE;
    let mut on_air = first;
    let mut releases = 0;
    while event.is_transmitting {
        complete_keyed_tx(&mut event).await;
        releases += 1;
        expected -= on_air;
        assert_eq!(
            event.buffered_tx_bytes(),
            expected,
            "release {releases} subtracts only the chunk that played"
        );
        let lines = ptt_and_buffer(&mut vara);
        assert_eq!(
            lines[..2],
            [VaraResponse::Ptt(false), VaraResponse::Buffer(expected)],
            "release {releases}, got: {lines:?}"
        );
        on_air = expected - queued_bytes(&event);
    }
    assert!(releases > 1, "one release per chunk");
    assert_eq!(
        expected, 0,
        "the last payload release brings BUFFER to zero"
    );
}

#[test]
fn vara_bandwidth_command_does_not_change_the_narrow_profile() {
    let event = station();
    let profile = event.engine.ofdm_profile().clone();
    let reply = vara_reply(&VaraCommand::Bandwidth(2300), event.config.station_id.cwid);
    assert!(matches!(reply, Some(VaraResponse::Ok)));
    assert_eq!(event.engine.ofdm_profile(), &profile);
    assert_eq!(event.engine.reported_bandwidth_hz(), 450);
}

#[test]
fn narrow_disconnect_timeout_outlasts_disconnect_and_ack() {
    let mut event = station();
    let local = Callsign::new("N1CALL").unwrap();
    let remote = Callsign::new("N0CALL").unwrap();
    let caps = event.advertised_link_caps(false);
    let id = event
        .session_mgr
        .create(local, remote, 0, caps, clock_now())
        .unwrap();
    event.apply_narrow_session_timers(id);
    let timeout = event.session_mgr.get(id).unwrap().disconnect_timeout;
    let frame = coppa_protocol::modem::frame_airtime_s(1, event.engine.ofdm_profile()).unwrap();
    assert!(timeout.as_secs_f64() > 3.0 * frame + 1.0);
    event.ensure_session_link(id);
    assert!(event.session_link.as_ref().unwrap().tx.rto() >= event.narrow_rto_floor(2, 1));
}

#[test]
fn wide_profile_timers_are_unchanged() {
    for profile in ["HF_STANDARD", "HF_ROBUST", "VHF_FAST"] {
        let mut config = DaemonConfig::default();
        config.engine.profile = profile.into();
        config.engine.callsign = "N1CALL".into();
        if profile == "VHF_FAST" {
            config.radio.frequency_hz = Some(144_500_000);
        }
        let mut event = EventLoop::new(config).unwrap();
        assert_eq!(
            event.timing_profile(),
            coppa_codec::ofdm::CoppaProfile::hf_standard()
        );
        let local = Callsign::new("N1CALL").unwrap();
        let remote = Callsign::new("N0CALL").unwrap();
        let caps = event.advertised_link_caps(event.floor_enabled());
        let id = event
            .session_mgr
            .create(local, remote, 0, caps, clock_now())
            .unwrap();
        event.apply_narrow_session_timers(id);
        assert_eq!(
            event.session_mgr.get(id).unwrap().disconnect_timeout,
            Duration::from_secs(10)
        );
    }
}

/// One PTT cycle on `event`'s radio settings, in seconds.
fn ptt_cycle_s(event: &EventLoop) -> f64 {
    let radio = &event.config.radio;
    (radio.turnaround_ms + radio.ptt_pre_delay_ms + radio.ptt_tail_delay_ms) as f64 / 1000.0
}

#[test]
fn narrow_rto_covers_the_slowest_peer_reply_and_a_split_peer_id() {
    // Validation finding: the ACK was budgeted at the sender's level, but the
    // peer answers at its own (possibly level 1) and may key its ID apart.
    let event = station();
    let profile = event.engine.ofdm_profile();
    let slowest_ack = coppa_protocol::modem::frame_airtime_s(1, profile).unwrap();
    let id = coppa_protocol::modem::frame_airtime_s(1, profile).unwrap();
    for level in 1..=4 {
        let cap = if level <= 2 { 1 } else { 2 };
        let data =
            coppa_protocol::modem::airtime::multi_frame_airtime_s(level, cap, profile).unwrap();
        let floor = event.narrow_rto_floor(level, cap).as_secs_f64();
        let needed = data + slowest_ack + id + 3.0 * ptt_cycle_s(&event) + 1.0;
        assert!(floor + 1e-6 >= needed, "level {level}: {floor} < {needed}");
    }
}

#[tokio::test]
async fn narrow_dial_interval_outlasts_the_longest_answer() {
    let mut event = station();
    let profile = event.engine.ofdm_profile().clone();
    let longest_answer = coppa_protocol::modem::frame_airtime_s(1, &profile).unwrap();
    let peer_id = event.station_id_allowance().await.as_secs_f64();
    let radio = event.config.radio.clone();
    let turnaround = radio.turnaround_ms as f64 / 1000.0;
    let pre_tail = (radio.ptt_pre_delay_ms + radio.ptt_tail_delay_ms) as f64 / 1000.0;
    for level in 1..=4 {
        let request = event
            .engine
            .encode_bytes_at_level(&[0x55; 24], level)
            .unwrap();
        let request_s = request.len() as f64 / 48_000.0;
        let interval = event
            .narrow_dial_interval(request.len(), request.len())
            .await
            .as_secs_f64();
        // Request, two turnarounds, our ID and the peer's, the slowest
        // answer, PTT delays, and a separate key-up for the peer's ID.
        let needed = request_s
            + 2.0 * turnaround
            + 2.0 * peer_id
            + longest_answer
            + pre_tail
            + ptt_cycle_s(&event);
        assert!(
            interval + 1e-6 >= needed,
            "level {level}: {interval} < {needed}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn narrow_dial_with_no_repeat_scheduled_waits_out_the_answer_window() {
    // Codex review (PR #382): with no repeat scheduled, the reaper kept the
    // flat 30 s handshake timeout. A level 1 request and answer with both
    // station IDs and a 5 s PTT pre-delay take longer than that. This covers
    // RETRIES 0, a pinned level (whose default is no repeats) and the last
    // repeat of RETRIES 1.
    for case in ["RETRIES 0", "pinned level 1", "last repeat"] {
        let mut event = station();
        event.config.radio.ptt_pre_delay_ms = 5_000;
        event.listening = true;
        let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
        event.set_audio_out(producer);
        match case {
            "pinned level 1" => event.handle_set_speed_level(Some(1)).await,
            "RETRIES 0" => event.vara_clients.entry(1).or_default().connect_retries = Some(0),
            _ => event.vara_clients.entry(1).or_default().connect_retries = Some(1),
        }
        event
            .handle_host_event(HostEvent::ConnectRequest {
                client_id: 1,
                source: "N1CALL".into(),
                destination: "N0CALL".into(),
            })
            .await;
        if case == "last repeat" {
            event.handle_ptt_change(false).await;
            let next = event.pending_dial.as_ref().expect("a repeat").next_at;
            tokio::time::advance(next.saturating_duration_since(clock_now())).await;
            event.repeat_pending_dial().await;
            assert_eq!(
                event.pending_dial.as_ref().map(|d| d.left),
                Some(0),
                "{case}: the last repeat keyed"
            );
        } else {
            assert!(event.pending_dial.is_none(), "{case}: one request");
        }
        let keyed = event.tx_keyed_since.expect("the request keyed");
        let past_flat_timeout = keyed + Duration::from_millis(30_500);
        tokio::time::advance(
            past_flat_timeout.saturating_duration_since(tokio::time::Instant::now()),
        )
        .await;
        event.reap_timed_out_sessions().await;
        assert_eq!(
            event.session_mgr.active_sessions().len(),
            1,
            "{case}: reaped at the flat 30 s, before the answer could arrive"
        );
        tokio::time::advance(Duration::from_secs(60)).await;
        event.reap_timed_out_sessions().await;
        assert!(
            event.session_mgr.active_sessions().is_empty(),
            "{case}: still held 90 s after the key-up"
        );
        event.force_release_ptt().await;
    }
}

#[tokio::test(start_paused = true)]
async fn narrow_responder_waits_out_the_ack_and_cfm() {
    // Codex review (PR #382): the answering side kept the flat 30 s handshake
    // timeout too. A level 1 CONNECT_ACK and CONNECT_CFM with a station ID and
    // 8 s PTT pre-delays take over 37 s.
    let mut event = station();
    event.config.radio.ptt_pre_delay_ms = 8_000;
    event.listening = true;
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    event.handle_set_speed_level(Some(1)).await;
    let mut caller = coppa_protocol::session::Session::new(
        1,
        Callsign::new("N0CALL").unwrap(),
        Callsign::new("N1CALL").unwrap(),
        0,
        LinkCapabilities::default(),
        clock_now(),
    );
    let request = caller.initiate(clock_now()).unwrap();
    event.handle_mac_pdu(request).await;
    let ids = event.session_mgr.active_sessions();
    assert_eq!(ids.len(), 1);
    assert_eq!(
        event.session_mgr.get(ids[0]).map(|s| s.state),
        Some(SessionState::Accepting)
    );
    let keyed = event.tx_keyed_since.expect("the CONNECT_ACK keyed");
    let cfm_can_still_arrive = keyed + Duration::from_secs(40);
    tokio::time::advance(
        cfm_can_still_arrive.saturating_duration_since(tokio::time::Instant::now()),
    )
    .await;
    event.reap_timed_out_sessions().await;
    assert_eq!(
        event.session_mgr.active_sessions(),
        ids,
        "reaped before the CONNECT_CFM could arrive"
    );
    tokio::time::advance(Duration::from_secs(60)).await;
    event.reap_timed_out_sessions().await;
    assert!(
        event.session_mgr.active_sessions().is_empty(),
        "still held 100 s after the key-up"
    );
    event.force_release_ptt().await;
}

#[tokio::test(start_paused = true)]
async fn narrow_responder_holds_the_handshake_at_a_5_s_pre_delay() {
    // COP-359: with a 5 s PTT pre-delay and a station ID due, the answerer's
    // ID and CONNECT_ACK, then the caller's CONNECT_CFM, land 31.3 s after
    // the ACK key-up and 31.8 s after the CONNECT_REQ decoded
    // (`narrow_answerer_waits_for_the_cfm_at_a_5_s_pre_delay`). Both are past
    // the flat 30 s handshake timeout, so the hold must run from the key-up
    // over the narrow answer window.
    let mut event = station();
    event.config.radio.ptt_pre_delay_ms = 5_000;
    event.listening = true;
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    assert!(event.id_due(), "the first transmission identifies (COP-61)");
    let mut caller = coppa_protocol::session::Session::new(
        1,
        Callsign::new("N0CALL").unwrap(),
        Callsign::new("N1CALL").unwrap(),
        0,
        LinkCapabilities::default(),
        clock_now(),
    );
    let request = caller.initiate(clock_now()).unwrap();
    let decoded = clock_now();
    // A decode arms the RX->TX turnaround (COP-60), so the ACK keys after it.
    event.rx_turnaround_until =
        Some(tokio::time::Instant::now() + Duration::from_millis(event.config.radio.turnaround_ms));
    event.handle_mac_pdu(request).await;
    let ids = event.session_mgr.active_sessions();
    assert_eq!(ids.len(), 1);
    assert!(
        event.last_id_time.is_some(),
        "the CONNECT_ACK carried an ID"
    );
    let keyed = event.tx_keyed_since.expect("the CONNECT_ACK keyed");
    assert!(
        keyed.into_std() > decoded,
        "the ACK keyed after the turnaround"
    );
    assert_eq!(
        event.session_mgr.get(ids[0]).map(|s| s.last_activity),
        Some(keyed.into_std()),
        "the hold runs from the CONNECT_ACK key-up"
    );
    let cfm_can_still_arrive = keyed + Duration::from_secs(35);
    tokio::time::advance(
        cfm_can_still_arrive.saturating_duration_since(tokio::time::Instant::now()),
    )
    .await;
    event.reap_timed_out_sessions().await;
    assert_eq!(
        event.session_mgr.get(ids[0]).map(|s| s.state),
        Some(SessionState::Accepting),
        "reaped before the CONNECT_CFM could arrive"
    );
    tokio::time::advance(Duration::from_secs(30)).await;
    event.reap_timed_out_sessions().await;
    assert!(
        event.session_mgr.active_sessions().is_empty(),
        "still held 65 s after the key-up"
    );
    event.force_release_ptt().await;
}

#[test]
fn narrow_disconnect_timeout_covers_split_ids_on_both_sides() {
    let mut event = station();
    let local = Callsign::new("N1CALL").unwrap();
    let remote = Callsign::new("N0CALL").unwrap();
    let caps = event.advertised_link_caps(false);
    let id = event
        .session_mgr
        .create(local, remote, 0, caps, clock_now())
        .unwrap();
    event.apply_narrow_session_timers(id);
    let timeout = event.session_mgr.get(id).unwrap().disconnect_timeout;
    let frame = coppa_protocol::modem::frame_airtime_s(1, event.engine.ofdm_profile()).unwrap();
    // Our ID, the DISCONNECT with any closing CW ID (kept within the key-up
    // limit), the peer's ID and its ACK, each in its own key-up.
    let disconnect = frame.max(event.config.radio.max_tx_duration_s as f64);
    let needed = 3.0 * frame + disconnect + 4.0 * ptt_cycle_s(&event) + 1.0;
    assert!(
        timeout.as_secs_f64() + 1e-6 >= needed,
        "{timeout:?} < {needed}"
    );
}

#[test]
fn narrow_retry_level_keeps_a_two_codeword_segment_within_one_level_1_frame() {
    // Validation finding: a two-codeword level 3 segment retried at level 2
    // took 13.3 s, past a 10 s key-up limit.
    let event = station();
    let profile = event.engine.ofdm_profile().clone();
    let limit = coppa_protocol::modem::frame_airtime_s(1, &profile).unwrap();
    let frame = vec![0xA5; 150];
    for wanted in 1..=4 {
        let level = event.narrow_retry_level(&frame, wanted, 2);
        assert!(level >= wanted, "never slower than asked");
        let airtime =
            coppa_protocol::modem::airtime::multi_frame_airtime_s(level, 2, &profile).unwrap();
        assert!(
            airtime <= limit + 1e-9,
            "wanted {wanted} -> level {level}: {airtime} s"
        );
        let samples = event
            .engine
            .encode_bytes_with_level_and_codewords(&frame, level, 2)
            .unwrap();
        assert!(samples.len() as f64 / 48_000.0 <= limit + 1e-3);
    }
    // A single-codeword segment keeps the asked-for level.
    assert_eq!(event.narrow_retry_level(&[0x11; 20], 1, 1), 1);
    assert_eq!(event.narrow_retry_level(&[0x11; 20], 2, 1), 2);
}

#[tokio::test(start_paused = true)]
async fn narrow_split_id_sends_the_waiting_frame_with_a_short_id_interval() {
    // Validation finding: with `id_interval_secs = 1` the ID became due again
    // during its own key-up, and every pass sent another ID instead of the frame.
    let mut event = station();
    event.config.radio.max_tx_duration_s = 10;
    event.config.station_id.id_interval_secs = 1;
    event.running = true;
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    let data = event.engine.encode_bytes(b"connect request").unwrap();
    let id_len = event.encode_id_beacon_frame().await.unwrap().0.len();
    let keyed = tokio::time::timeout(
        Duration::from_secs(60),
        event.transmit_frames_keyed(&data, Vec::new()),
    )
    .await
    .expect("the waiting frame keys after one ID");
    assert_eq!(keyed, data.len());
    assert_eq!(event.tx_generation, 2, "one ID, then the frame");
    assert_eq!(event.tx_output().submitted() as usize, id_len + data.len());
    event.force_release_ptt().await;
}

/// PTT backend that refuses every release.
struct StuckPtt;

impl PttControl for StuckPtt {
    fn set_ptt(&mut self, state: PttState) -> Result<()> {
        if state == PttState::Rx {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stuck").into());
        }
        Ok(())
    }

    fn get_ptt(&mut self) -> Result<PttState> {
        Ok(PttState::Tx)
    }
}

#[tokio::test(start_paused = true)]
async fn narrow_split_id_does_not_rekey_while_the_id_release_is_pending() {
    // COP-367: a counted host write, so the dropped payload must leave
    // `BUFFER` too.
    let (mut event, mut vara) = split_id_raw_station();
    event.ptt = PttBackend::Other(Box::new(StuckPtt));
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    let id_len = event.encode_id_beacon_frame().await.unwrap().0.len();
    event
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: b"session frame".to_vec(),
        })
        .await;
    assert_eq!(
        event.tx_output().submitted() as usize,
        id_len,
        "the data frame was not keyed over the unreleased ID"
    );
    assert!(
        event.ptt_release_retry_at.is_some(),
        "release still pending"
    );
    assert!(
        event.last_id_time.is_some(),
        "the ID finished on air, so it is not owed again"
    );
    assert!(!event.is_transmitting);
    assert_eq!(
        event.buffered_tx_bytes(),
        0,
        "the dropped payload left BUFFER"
    );
    assert_eq!(buffer_counts(&ptt_and_buffer(&mut vara)), [13, 0]);
}

#[tokio::test(start_paused = true)]
async fn narrow_split_id_refusal_keeps_the_session_backlog() {
    // Validation finding: the ID alone advanced `tx_generation`, so the
    // session drain took the refused frame's bytes into ARQ as if sent.
    let mut event = station();
    event.config.radio.max_tx_duration_s = 10;
    event.running = true;
    let (producer, _consumer) = coppa_audio::audio_ring(10_000_000);
    event.set_audio_out(producer);
    let local = Callsign::new("N1CALL").unwrap();
    let remote = Callsign::new("N0CALL").unwrap();
    let caps = event.advertised_link_caps(false);
    let id = event
        .session_mgr
        .create(local, remote, 0, caps, clock_now())
        .unwrap();
    event.ensure_session_link(id);
    event
        .session_link
        .as_mut()
        .unwrap()
        .stream_backlog_mut(HOST_STREAM)
        .extend([0x42; 40]);
    let sender = event.event_sender();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sender.send(DaemonEvent::Shutdown).await.unwrap();
    });
    let generation = event.tx_generation;
    event.drain_session_link().await;
    assert!(event.tx_generation > generation, "the ID keyed");
    let link = event.session_link.as_ref().unwrap();
    assert_eq!(
        link.stream_backlog(HOST_STREAM).len(),
        40,
        "nothing consumed"
    );
    assert_eq!(link.tx.in_flight(), 0, "no ARQ segment for unsent bytes");
}

/// COP-305 AC10 (D9): on HF_NARROW the session controller stays inactive,
/// even with the switch on and an engaged controller; frames keep the
/// engine level and the narrow retry rule.
#[tokio::test(start_paused = true)]
async fn cop305_narrow_sessions_do_not_adapt() {
    let mut event = station();
    event.config.session.adaptive_speed_level = true;
    let local = Callsign::new("N1CALL").unwrap();
    let remote = Callsign::new("N0CALL").unwrap();
    let caps = event.advertised_link_caps(false);
    let id = event
        .session_mgr
        .create(local, remote, 0, caps, clock_now())
        .unwrap();
    event.ensure_session_link(id);
    let level = event.engine.speed_level();
    event.session_link.as_mut().unwrap().rate.on_ack(Some(4));
    assert!(event.session_link.as_ref().unwrap().rate.is_engaged());
    assert!(!event.session_rate_active());
    assert_eq!(event.session_rate_level(), None);
    event.apply_session_rate_level().await;
    assert_eq!(event.engine.speed_level(), level);
}
