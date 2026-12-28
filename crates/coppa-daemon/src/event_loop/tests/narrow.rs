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
    let mut event = station();
    event.config.radio.max_tx_duration_s = 10;
    event.running = true;
    let (producer, _consumer) = coppa_audio::audio_ring(1_000_000);
    event.set_audio_out(producer);
    let data = event.engine.encode_bytes(b"session frame").unwrap();
    let id_len = event.encode_id_beacon_frame().await.unwrap().0.len();
    let sender = event.event_sender();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        sender.send(DaemonEvent::Shutdown).await.unwrap();
    });
    assert_eq!(event.transmit_frames_keyed(&data, Vec::new()).await, 0);
    assert_eq!(
        event.tx_output().submitted() as usize,
        id_len,
        "the data frame was not submitted"
    );
    assert!(event.last_id_time.is_none(), "the aborted ID remains due");
    assert!(matches!(
        event.deferred_events.front(),
        Some(DaemonEvent::Shutdown)
    ));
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
