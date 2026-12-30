//! COP-305: connected sessions change speed level with the channel.
//!
//! Paired tests drive both stations' audio through `poll_audio_input`, so
//! every data frame and ACK goes through the real decode and dispatch path.
//! The validation tests (AC6) craft MAC `Ack` frames on an established pair,
//! because they test which ACKs reach the controller, not the channel.

use super::*;

const SEED: u64 = 0x3050_1000;
const CLEAN_DB: f32 = 30.0;

fn incompressible(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// Two stations at `snr_db` both ways, each with its own
/// `[session] adaptive_speed_level`, and B's host output captured.
fn pair(
    snr_db: f32,
    adaptive_a: bool,
    adaptive_b: bool,
) -> (
    FloorStation,
    FloorStation,
    mpsc::UnboundedReceiver<HostResponse>,
) {
    let reference_power = floor_reference_power();
    let mut a = FloorStation::with_snr("VK3ABC", SEED, 0, reference_power, snr_db);
    let mut b = FloorStation::with_snr("W1AW", SEED, 1, reference_power, snr_db);
    a.station.config.session.adaptive_speed_level = adaptive_a;
    b.station.config.session.adaptive_speed_level = adaptive_b;
    let (tx, rx) = mpsc::unbounded_channel();
    b.station.set_response_tx(tx);
    (a, b, rx)
}

/// One A key-up while a segment is in flight: a first send or a
/// retransmission of `seq`, with its transmit count and waveform.
#[derive(Debug, Clone, Copy, PartialEq)]
struct KeyUp {
    seq: u8,
    count: u8,
    mode: Option<LinkPhyMode>,
}

impl KeyUp {
    fn level(&self) -> Option<u8> {
        match self.mode {
            Some(LinkPhyMode::Ofdm { level }) => Some(level),
            _ => None,
        }
    }
}

/// A's in-flight segment as `(seq, transmit count)`, the key that changes
/// on every data key-up.
fn in_flight_key(station: &EventLoop) -> Option<(u8, u8)> {
    let link = station.session_link.as_ref()?;
    if link.tx.in_flight() == 0 {
        return None;
    }
    let seq = link.tx.send_base();
    Some((seq, link.tx.transmit_count(seq).unwrap_or(0)))
}

/// Record A's data key-up when its in-flight `(seq, transmit count)` moved.
fn note_key_up(station: &EventLoop, last_key: &mut Option<(u8, u8)>, key_ups: &mut Vec<KeyUp>) {
    let key = in_flight_key(station);
    if let Some((seq, count)) = key {
        if key != *last_key {
            key_ups.push(KeyUp {
                seq,
                count,
                mode: station.phy_tx,
            });
        }
    }
    *last_key = key;
}

struct Transfer {
    payload: Vec<u8>,
    delivered: Vec<u8>,
    key_ups: Vec<KeyUp>,
    connected_at: Duration,
    elapsed: Duration,
    fallback_seen: bool,
    engaged_seen: bool,
    a_established: bool,
    b_established: bool,
}

fn established(station: &EventLoop) -> bool {
    station.session_link.is_some()
        && station.session_mgr.active_sessions().iter().any(|&id| {
            station
                .session_mgr
                .get(id)
                .is_some_and(|s| s.is_established())
        })
}

/// Dial from A, wait for both ends to confirm, then write `payload` from A's
/// host and run until B's host holds every byte or `deadline` passes.
async fn run_transfer(
    a: &mut FloorStation,
    b: &mut FloorStation,
    rx: &mut mpsc::UnboundedReceiver<HostResponse>,
    payload: Vec<u8>,
    deadline: Duration,
) -> Transfer {
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut connected_at = None;
    let mut delivered = Vec::new();
    let mut key_ups = Vec::new();
    let mut last_key = None;
    let mut fallback_seen = false;
    let mut engaged_seen = false;
    let mut done_at = None;
    while start.elapsed() < deadline {
        step_pair(a, b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        drain_host_data(rx, &mut delivered);
        if connected_at.is_none() && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            connected_at = Some(start.elapsed());
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: payload.clone(),
                })
                .await;
        }
        if connected_at.is_some() {
            note_key_up(&a.station, &mut last_key, &mut key_ups);
            if let Some(link) = a.station.session_link.as_ref() {
                fallback_seen |= link.fallback.is_some();
                engaged_seen |= link.rate.is_engaged();
            }
        }
        if done_at.is_none() && delivered.len() >= payload.len() && connected_at.is_some() {
            done_at = Some(start.elapsed());
        }
        // Two more seconds after delivery, so the last ACK reaches A.
        if done_at.is_some_and(|at| start.elapsed() > at + Duration::from_secs(2)) {
            break;
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    let connected_at = connected_at.expect("both ends confirmed");
    Transfer {
        payload,
        delivered,
        key_ups,
        connected_at,
        elapsed: done_at.unwrap_or(deadline) - connected_at,
        fallback_seen,
        engaged_seen,
        a_established: established(&a.station),
        b_established: established(&b.station),
    }
}

fn levels(key_ups: &[KeyUp]) -> Vec<Option<u8>> {
    key_ups.iter().map(KeyUp::level).collect()
}

/// AC1 (scenario 1): a session that starts at level 2 on a clean channel
/// climbs, and finishes sooner than the same transfer at the fixed level.
#[tokio::test(start_paused = true)]
async fn cop305_session_climbs_on_a_clean_channel() {
    let payload = incompressible(20_000, 0x2545_f491);
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, true, true);
    #[cfg(feature = "websocket")]
    let status = {
        let status = Arc::new(Mutex::new(coppa_host::websocket::WsStatus::default()));
        a.station.set_ws_status(status.clone());
        status
    };
    assert_eq!(a.station.engine.speed_level(), 2, "HF_STANDARD default");
    let adaptive = run_transfer(
        &mut a,
        &mut b,
        &mut rx,
        payload.clone(),
        Duration::from_secs(400),
    )
    .await;
    assert_eq!(
        adaptive.delivered, adaptive.payload,
        "B received every byte"
    );
    let first = adaptive.key_ups.first().expect("A keyed data");
    assert_eq!(
        first.level(),
        Some(2),
        "the first data key-up is at level 2"
    );
    assert!(
        adaptive
            .key_ups
            .iter()
            .any(|k| k.level().is_some_and(|l| l > 2)),
        "a later data key-up climbs above level 2: {:?}",
        levels(&adaptive.key_ups)
    );
    assert!(!adaptive.fallback_seen, "no fade hold on a clean channel");
    #[cfg(feature = "websocket")]
    {
        use coppa_host::websocket::SpeedLevelMode;
        let last = adaptive.key_ups.last().and_then(KeyUp::level).unwrap();
        let snap = status.lock().await;
        assert_eq!(
            snap.speed_level,
            Some(last),
            "status reports the level in use"
        );
        assert_eq!(snap.speed_level_mode, Some(SpeedLevelMode::Auto));
        assert!(
            a.station
                .last_pushed_speed_level
                .is_some_and(|(level, manual)| level > 2 && !manual),
            "a speed_level push above 2 in auto mode: {:?}",
            a.station.last_pushed_speed_level
        );
    }

    let (mut a, mut b, mut rx) = pair(CLEAN_DB, false, false);
    let fixed = run_transfer(&mut a, &mut b, &mut rx, payload, Duration::from_secs(400)).await;
    assert_eq!(fixed.delivered, fixed.payload);
    assert!(
        fixed.key_ups.iter().all(|k| k.level() == Some(2)),
        "fixed sessions keep level 2: {:?}",
        levels(&fixed.key_ups)
    );
    println!(
        "COP-305 AC1: 20000 B at {CLEAN_DB} dB; adaptive {:.2} s ({} key-ups, levels {:?}); \
         fixed level 2 {:.2} s ({} key-ups); connected at {:.2} s / {:.2} s",
        adaptive.elapsed.as_secs_f32(),
        adaptive.key_ups.len(),
        levels(&adaptive.key_ups),
        fixed.elapsed.as_secs_f32(),
        fixed.key_ups.len(),
        adaptive.connected_at.as_secs_f32(),
        fixed.connected_at.as_secs_f32(),
    );
    assert!(
        adaptive.elapsed < fixed.elapsed,
        "adaptive ({:?}) beats fixed level 2 ({:?})",
        adaptive.elapsed,
        fixed.elapsed
    );
}

/// AC8: with the switch off, every data key-up stays at the configured
/// level, while B's ACKs still carry the recommendation (Decision D2).
///
/// The payload is AC1's (`0x2545_f491`), so this run's audio matches AC1's
/// fixed control. With payload seed `0x0bad_cafe` one preamble confirmation
/// landed on a one-sample tie between COP-285's FFT path and its debug
/// reference (frame start 2949384 vs 2949383) on some builds, and the
/// debug comparator in `sync_detector.rs` panicked. Since COP-375 the
/// comparator accepts that one-sample tie; this seed stays to match AC1's audio.
#[tokio::test(start_paused = true)]
async fn cop305_fixed_sessions_keep_their_level() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, false, false);
    let run = run_transfer(
        &mut a,
        &mut b,
        &mut rx,
        incompressible(20_000, 0x2545_f491),
        Duration::from_secs(400),
    )
    .await;
    assert_eq!(run.delivered, run.payload);
    assert!(
        run.key_ups.iter().all(|k| k.level() == Some(2)),
        "{:?}",
        levels(&run.key_ups)
    );
    assert_eq!(a.station.engine.speed_level(), 2, "the engine never moved");
    assert!(!run.fallback_seen);
    assert!(!b.station.session_ack_log.is_empty());
    assert!(
        b.station.session_ack_log.iter().all(Option::is_some),
        "B's ACKs carry the byte with the switch off: {:?}",
        b.station.session_ack_log
    );
}

/// AC5: B's ACK to an OFDM data frame carries that frame's recommendation,
/// a legal level, whatever B's own switch says.
#[tokio::test(start_paused = true)]
async fn cop305_ack_carries_the_recommendation_of_the_frame_it_answers() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, false, false);
    let run = run_transfer(
        &mut a,
        &mut b,
        &mut rx,
        incompressible(2_000, 0x1234_5678),
        Duration::from_secs(120),
    )
    .await;
    assert_eq!(run.delivered, run.payload);
    let log = &b.station.session_ack_log;
    assert!(!log.is_empty(), "B acknowledged A's data");
    for suggestion in log {
        let level = suggestion.expect("an OFDM frame's ACK carries a recommendation");
        assert!((1..=9).contains(&level), "{level} is a wire level");
    }
    // The decode loop stores the frame's own recommendation before each
    // OFDM dispatch, and floor payloads clear it.
    b.station.rx_suggestion = Some(5);
    b.station.dispatch_floor_payloads(Vec::new()).await;
    assert_eq!(b.station.rx_suggestion, None, "a floor frame's ACK is bare");
}

/// AC3 (scenario 3): a pinned level stays pinned and still disables the
/// floor; unpinning mid-session hands control to the session controller.
#[tokio::test(start_paused = true)]
async fn cop305_pinned_session_stays_pinned() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, true, true);
    a.station.handle_set_speed_level(Some(3)).await;
    assert!(!a.station.floor_enabled(), "a pin disables the floor");
    let run = run_transfer(
        &mut a,
        &mut b,
        &mut rx,
        incompressible(6_000, 0x5151_5151),
        Duration::from_secs(300),
    )
    .await;
    assert_eq!(run.delivered, run.payload);
    assert!(
        !run.key_ups.is_empty()
            && run
                .key_ups
                .iter()
                .all(|k| k.mode == Some(LinkPhyMode::Ofdm { level: 3 })),
        "every A data key-up is at the pinned level: {:?}",
        levels(&run.key_ups)
    );
    let id = a.station.session_link.as_ref().unwrap().session_id;
    let caps = a.station.session_mgr.get(id).unwrap().local_caps.clone();
    assert!(!caps.robust_floor && !caps.floor_fragments);
    assert!(
        b.station
            .session_ack_log
            .iter()
            .any(|s| s.is_some_and(|l| l > 3)),
        "B recommended more than 3: {:?}",
        b.station.session_ack_log
    );
    let learned = a.station.session_link.as_ref().unwrap().rate.level();
    assert!(learned.is_some_and(|l| l > 3), "{learned:?}");
    assert_eq!(a.station.engine.speed_level(), 3);
    #[cfg(feature = "websocket")]
    assert_eq!(a.station.last_pushed_speed_level, Some((3, true)));

    // Unpin mid-session: the session controller's level, not the
    // sessionless level 2.
    a.station.handle_set_speed_level(None).await;
    assert_eq!(a.station.engine.speed_level(), learned.unwrap());
    assert_ne!(a.station.engine.speed_level(), 2);
}

/// AC4 (a) (scenario 4): a peer that sends bare session ACKs, like a
/// coppad built before COP-305, leaves an adaptive sender at its level.
#[tokio::test(start_paused = true)]
async fn cop305_peer_without_suggestions_keeps_the_configured_level() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, true, true);
    b.station.legacy_session_acks = true;
    let run = run_transfer(
        &mut a,
        &mut b,
        &mut rx,
        incompressible(6_000, 0x7777_0001),
        Duration::from_secs(300),
    )
    .await;
    assert_eq!(run.delivered, run.payload);
    assert!(
        run.key_ups.iter().all(|k| k.level() == Some(2)),
        "{:?}",
        levels(&run.key_ups)
    );
    assert!(!run.engaged_seen, "the controller never engaged");
    assert!(!run.fallback_seen);
    assert!(run.a_established && run.b_established, "no disconnect");
    assert!(b.station.session_ack_log.iter().all(Option::is_none));
}

/// Connect a clean pair and leave A's first segment of `bytes` in flight,
/// unanswered (B has not decoded it yet).
async fn established_with_segment_in_flight(adaptive: bool, bytes: usize) -> FloorStation {
    let (mut a, mut b, _rx) = pair(CLEAN_DB, adaptive, adaptive);
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut connected = false;
    while start.elapsed() < Duration::from_secs(60) {
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        if !connected && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            connected = true;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(bytes, 0x0101_0101),
                })
                .await;
        }
        if connected && in_flight_key(&a.station).is_some() {
            return a;
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    panic!("A never put a segment in flight");
}

/// A session ACK from `src` to `dest` on `ssid`, acknowledging up to
/// `ack_num` and carrying `suggestion`.
fn crafted_ack(src: &str, dest: &str, ssid: u8, ack_num: u8, suggestion: u8) -> MacPdu {
    MacPdu::new(
        MacFrameType::Ack,
        Callsign::new(dest).unwrap(),
        Callsign::new(src).unwrap(),
        ssid,
        TransportPdu::new_ack_with_rate(0, ack_num, 0, suggestion).to_bytes(),
    )
}

/// AC6: only a validated ACK that newly acknowledges the in-flight segment
/// feeds the controller.
#[tokio::test(start_paused = true)]
async fn cop305_only_new_acknowledgements_feed_the_controller() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    let base = a.station.session_link.as_ref().unwrap().tx.send_base();
    let untouched = |a: &FloorStation| {
        let link = a.station.session_link.as_ref().unwrap();
        !link.rate.is_engaged() && link.tx.in_flight() == 1 && a.station.engine.speed_level() == 2
    };
    for (label, ack) in [
        ("duplicate", crafted_ack("W1AW", "VK3ABC", 0, base, 8)),
        (
            "beyond in flight",
            crafted_ack("W1AW", "VK3ABC", 0, base.wrapping_add(2), 8),
        ),
        (
            "not the peer",
            crafted_ack("N0CALL", "VK3ABC", 0, base.wrapping_add(1), 8),
        ),
        (
            "other SSID",
            crafted_ack("W1AW", "VK3ABC", 3, base.wrapping_add(1), 8),
        ),
    ] {
        a.station.handle_session_ack_at_level(ack, 2).await;
        assert!(untouched(&a), "{label} ACK must not feed the controller");
    }
    // A valid ACK engages it; a suggestion of 0 clamps to the bottom.
    a.station
        .handle_session_ack_at_level(crafted_ack("W1AW", "VK3ABC", 0, base.wrapping_add(1), 0), 2)
        .await;
    let link = a.station.session_link.as_ref().unwrap();
    assert!(link.rate.is_engaged());
    assert_eq!(link.rate.level(), Some(1));
    assert_eq!(link.tx.in_flight(), 0);
}

/// AC6: an out-of-range suggestion never takes the level above the
/// ladder's top; 255 climbs one step.
#[tokio::test(start_paused = true)]
async fn cop305_out_of_range_suggestions_clamp() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    let base = a.station.session_link.as_ref().unwrap().tx.send_base();
    a.station
        .handle_session_ack_at_level(
            crafted_ack("W1AW", "VK3ABC", 0, base.wrapping_add(1), 255),
            2,
        )
        .await;
    let top = *a.station.engine.available_speed_levels().last().unwrap();
    let level = a.station.session_link.as_ref().unwrap().rate.level();
    assert_eq!(level, Some(3), "one step up from 2");
    assert!(level.unwrap() <= top);
}

/// AC10: a session's level does not outlive it, and the next session's
/// controller starts from the configured level.
#[tokio::test(start_paused = true)]
async fn cop305_next_session_starts_from_the_configured_level() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    #[cfg(feature = "websocket")]
    a.station.set_ws_status(Arc::new(Mutex::new(
        coppa_host::websocket::WsStatus::default(),
    )));
    let base = a.station.session_link.as_ref().unwrap().tx.send_base();
    a.station
        .handle_session_ack_at_level(crafted_ack("W1AW", "VK3ABC", 0, base.wrapping_add(1), 8), 2)
        .await;
    a.station.apply_session_rate_level().await;
    assert_eq!(a.station.engine.speed_level(), 3, "the session climbed");
    let id = a.station.session_link.as_ref().unwrap().session_id;
    a.station.discard_session_tx(id).await;
    assert_eq!(
        a.station.engine.speed_level(),
        a.station.rate_loop.current_level(),
        "back to the sessionless level"
    );
    assert_eq!(a.station.engine.speed_level(), 2);
    #[cfg(feature = "websocket")]
    assert_eq!(a.station.last_pushed_speed_level, Some((2, false)));
    a.station.ensure_session_link(id);
    let link = a.station.session_link.as_ref().unwrap();
    assert!(!link.rate.is_engaged());
    assert_eq!(link.tx_level, 2);
}

/// AC10: under the RS(12,6) outer code the controller is inactive.
#[tokio::test(start_paused = true)]
async fn cop305_outer_code_sessions_do_not_adapt() {
    let (mut a, mut b, _rx) = pair(CLEAN_DB, true, true);
    for station in [&mut a.station, &mut b.station] {
        station.config.session.fade_protection = crate::config::FadeProtection::Request;
    }
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    while !both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
        assert!(start.elapsed() < Duration::from_secs(60), "connected");
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(a.station.session_fade_mode(), "rs12-6");
    a.station
        .session_link
        .as_mut()
        .unwrap()
        .rate
        .on_ack(Some(8));
    assert!(!a.station.session_rate_active());
    assert_eq!(a.station.session_rate_level(), None);
    a.station.apply_session_rate_level().await;
    assert_eq!(a.station.engine.speed_level(), 2);

    // An outer-coded send records its block level as the segment's
    // first-send level, replacing whatever an earlier segment left there.
    a.station.session_link.as_mut().unwrap().tx_level = 8;
    a.station
        .handle_host_event(HostEvent::DataReceived {
            client_id: 1,
            data: incompressible(200, 0x0707_0707),
        })
        .await;
    let sent = loop {
        assert!(
            start.elapsed() < Duration::from_secs(180),
            "A sent an outer-coded block"
        );
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        if let Some(outer) = a.station.session_link.as_ref().and_then(|l| l.tx_outer) {
            break outer.level;
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    };
    assert_eq!(a.station.session_link.as_ref().unwrap().tx_level, sent);
}

/// AC11: a drop below the level the link's RTO floor was sized for raises
/// the floor, and an engaged controller budgets the peer's ACK at level 1.
#[tokio::test(start_paused = true)]
async fn cop305_rto_floor_covers_a_lower_level_and_a_slow_peer_ack() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    a.station.apply_speed_level(6).unwrap();
    let base = a.station.session_link.as_ref().unwrap().tx.send_base();
    a.station
        .handle_session_ack_at_level(crafted_ack("W1AW", "VK3ABC", 0, base.wrapping_add(1), 1), 2)
        .await;
    let before = a.station.session_link.as_ref().unwrap().tx.rto();
    a.station.apply_session_rate_level().await;
    assert_eq!(a.station.engine.speed_level(), 1);
    let radio = &a.station.config.radio;
    let turnaround = Duration::from_millis(
        radio.turnaround_ms + radio.ptt_pre_delay_ms + radio.ptt_tail_delay_ms,
    );
    let floor = coppa_protocol::arq::rto_floor(
        SESSION_ARQ_WINDOW,
        1,
        1,
        turnaround,
        &a.station.timing_profile(),
    );
    let after = a.station.session_link.as_ref().unwrap().tx.rto();
    assert!(
        after >= floor && after >= before,
        "{after:?} covers {floor:?}"
    );

    // A two-codeword key-up at level 3: the segment floor budgets the
    // peer's ACK at level 1 while the controller is engaged.
    a.station.apply_speed_level(3).unwrap();
    let frame_len = 96_000;
    a.station
        .set_session_segment_floor(frame_len, frame_len, 2, LinkPhyMode::Ofdm { level: 3 })
        .await;
    let ack_s = coppa_protocol::modem::frame_airtime_s(1, &a.station.timing_profile()).unwrap();
    let data_s = frame_len as f64 / f64::from(a.station.engine.config().sample_rate);
    let rto = a.station.session_link.as_ref().unwrap().tx.rto();
    assert!(
        rto.as_secs_f64() >= data_s + ack_s,
        "{rto:?} budgets a level 1 ACK ({ack_s} s)"
    );
}

/// Replace both directions' channels with constant `snr_db`, keeping the
/// paired tests' SNR axis.
fn set_snr(a: &mut FloorStation, b: &mut FloorStation, snr_db: f32, reference_power: f32) {
    for (station, direction) in [(&mut *a, 0u8), (&mut *b, 1u8)] {
        station.channel = PersistentChannel::new(
            SAMPLE_RATE,
            None,
            Some(SnrProfile::constant(snr_db)),
            reference_power,
            SEED.wrapping_add(7),
            direction,
        );
    }
}

/// What one AC2 run saw after the channel fell.
struct FadeRun {
    key_ups: Vec<KeyUp>,
    delivered: usize,
    expected: usize,
    fallback_seen: bool,
    established: bool,
}

/// AC2's run on a session without the floor: A starts at level 6 (not
/// pinned) on 30 dB, sends a short
/// first segment so the peer's recommendation reaches it, then the channel
/// falls to 15 dB (where level 6 and up fail and levels 2 to 5 decode) and
/// A writes 4,000 bytes. Stops early once fade hold is seen when
/// `stop_on_fallback`.
async fn run_falling_channel(adaptive: bool, stop_on_fallback: bool) -> FadeRun {
    let reference_power = floor_reference_power();
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, adaptive, adaptive);
    a.station.apply_speed_level(6).unwrap();
    assert!(a.station.manual_speed_level.is_none());
    // B pins its own level (2, its default), which keeps the floor out of
    // the session: the floor would otherwise take over at the second
    // unanswered window (Decision D7), and this run is about A's step-down
    // and fade hold.
    b.station.handle_set_speed_level(Some(2)).await;
    let first = incompressible(100, 0x0606_0606);
    let second = incompressible(4_000, 0x1515_1515);
    let expected = first.len() + second.len();
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut delivered = Vec::new();
    let mut phase = 0;
    let mut key_ups = Vec::new();
    let mut last_key = None;
    let mut fallback_seen = false;
    while start.elapsed() < Duration::from_secs(900) {
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        drain_host_data(&mut rx, &mut delivered);
        if phase == 0 && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            phase = 1;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: first.clone(),
                })
                .await;
        }
        if phase == 1
            && delivered.len() >= first.len()
            && in_flight_key(&a.station).is_none()
            && !a.station.is_transmitting
        {
            phase = 2;
            set_snr(&mut a, &mut b, 15.0, reference_power);
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: second.clone(),
                })
                .await;
        }
        if phase == 2 {
            note_key_up(&a.station, &mut last_key, &mut key_ups);
            fallback_seen |= a
                .station
                .session_link
                .as_ref()
                .is_some_and(|l| l.fallback.is_some());
            if fallback_seen && stop_on_fallback {
                break;
            }
            if delivered.len() >= expected {
                break;
            }
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    FadeRun {
        key_ups,
        delivered: delivered.len(),
        expected,
        fallback_seen,
        established: established(&a.station) && established(&b.station),
    }
}

/// AC2 (scenario 2, corrected): on a channel that falls below the level in
/// use, an adaptive sender steps a retransmission down before the segment
/// spends its normal retry budget, never enters fade hold, and completes.
/// The fixed control run enters fade hold, which shows the test can fail.
#[tokio::test(start_paused = true)]
async fn cop305_session_steps_down_before_the_retry_budget_is_spent() {
    let run = run_falling_channel(true, false).await;
    let first = *run.key_ups.first().expect("A keyed data after the fall");
    let sent = first.level().expect("an OFDM first send");
    assert!(sent >= 6, "the first segment after the fall goes at {sent}");
    let stepped = run
        .key_ups
        .iter()
        .find(|k| k.seq == first.seq && k.level().is_some_and(|l| l < sent));
    let stepped = stepped.unwrap_or_else(|| {
        panic!(
            "a retransmission of seq {} goes below level {sent}: {:?}",
            first.seq, run.key_ups
        )
    });
    assert!(
        stepped.count <= DEFAULT_MAX_RETRANSMIT,
        "stepped down at transmission {} of a budget of {DEFAULT_MAX_RETRANSMIT}",
        stepped.count
    );
    assert!(!run.fallback_seen, "fade hold never started");
    assert_eq!(run.delivered, run.expected, "every byte arrived");
    assert!(run.established, "both sessions stay established");

    let control = run_falling_channel(false, true).await;
    assert!(
        control.fallback_seen,
        "a fixed session at level 6 enters fade hold: {:?}",
        control.key_ups
    );
}

/// AC7 (a): on a floor-negotiated adaptive session whose peer stops
/// answering, the first unanswered window retransmits on OFDM below the
/// first-send level, and the second still moves to the floor. While the
/// floor is active the controller takes no timeouts.
#[tokio::test(start_paused = true)]
async fn cop305_floor_still_takes_over_on_the_second_window() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, true, true);
    assert!(a.station.floor_enabled());
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut delivered = Vec::new();
    let mut phase = 0;
    let mut key_ups = Vec::new();
    let mut last_key = None;
    let mut level_at_floor = None;
    while start.elapsed() < Duration::from_secs(400) {
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        drain_host_data(&mut rx, &mut delivered);
        if phase == 0 && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            phase = 1;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x4040_4040),
                })
                .await;
        }
        if phase == 1
            && delivered.len() >= 40
            && in_flight_key(&a.station).is_none()
            && !a.station.is_transmitting
        {
            assert!(a.station.session_link.as_ref().unwrap().rate.is_engaged());
            phase = 2;
            // The peer stops answering on OFDM.
            b.erase_ofdm = true;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x4141_4141),
                })
                .await;
        }
        if phase == 2 {
            note_key_up(&a.station, &mut last_key, &mut key_ups);
            let rate = a.station.session_link.as_ref().unwrap().rate.level();
            if a.station.floor.floor_active() {
                let at = *level_at_floor.get_or_insert(rate);
                assert_eq!(rate, at, "no controller timeouts while the floor is active");
            }
            if key_ups.iter().any(|k| k.mode == Some(LinkPhyMode::Floor)) {
                break;
            }
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    let first = key_ups.first().expect("A keyed the second segment");
    let sent = first.level().expect("first send on OFDM");
    let second = key_ups.get(1).expect("a retransmission");
    assert!(
        second.level().is_some_and(|l| l < sent),
        "the first unanswered window steps down on OFDM: {key_ups:?}"
    );
    assert!(a.station.floor.floor_active(), "the floor took over");
    assert!(
        key_ups.iter().any(|k| k.mode == Some(LinkPhyMode::Floor)),
        "a later key-up is on the floor: {key_ups:?}"
    );
}

/// AC7 (b): fade hold still owns the level. With the peer silent past the
/// retry budget, fade hold starts at `fittest_level_with_codewords` of the
/// first-send level, the controller takes no timeouts while it holds, and
/// its retransmissions use fade hold's level.
#[tokio::test(start_paused = true)]
async fn cop305_fade_hold_still_owns_the_level() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, true, true);
    // No floor in this session (B's pin), so fade hold is what owns the
    // level once the budget is spent.
    b.station.handle_set_speed_level(Some(2)).await;
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut delivered = Vec::new();
    let mut phase = 0;
    let mut held = None;
    let mut entry_count = None;
    let mut held_key_up = None;
    let mut muted = false;
    while start.elapsed() < Duration::from_secs(900) {
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, muted).await;
        drain_host_data(&mut rx, &mut delivered);
        if phase == 0 && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            phase = 1;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x5050_5050),
                })
                .await;
        }
        if phase == 1
            && delivered.len() >= 40
            && in_flight_key(&a.station).is_none()
            && !a.station.is_transmitting
        {
            phase = 2;
            muted = true;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x5151_5151),
                })
                .await;
        }
        if phase == 2 {
            let link = a.station.session_link.as_ref().expect("link held");
            if let Some(fallback) = link.fallback.as_ref() {
                let (level, rate) = *held.get_or_insert((fallback.level, link.rate.level()));
                assert_eq!(fallback.level, level);
                assert_eq!(
                    link.rate.level(),
                    rate,
                    "no controller timeouts while fade hold is active"
                );
                let count = link.tx.transmit_count(link.tx.send_base()).unwrap_or(0);
                let entry = *entry_count.get_or_insert(count);
                if count > entry {
                    held_key_up = Some((a.station.phy_tx, level));
                    break;
                }
            }
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    let (level, _) = held.expect("fade hold started once the budget was spent");
    let (mode, _) = held_key_up.expect("a retransmission during fade hold");
    assert_eq!(
        mode,
        Some(LinkPhyMode::Ofdm { level }),
        "fade hold's retransmission uses its own level"
    );
    let link = a.station.session_link.as_ref().unwrap();
    let seq = link.tx.send_base();
    let frame = session_stream_frame(
        link,
        link.tx_stream,
        seq,
        link.tx.get_segment_data(seq).unwrap(),
    );
    assert_eq!(
        level,
        fittest_level_with_codewords(
            a.station.engine.encoded_payload_len(&frame),
            link.tx_level,
            link.tx_codewords
        ),
        "fade hold's entry level is unchanged by COP-305"
    );
}

/// Code review (D3, D12): before the controller engages, a retransmission
/// follows the engine level as it did before COP-305, even when an unpin
/// moved the engine below the in-flight segment's first-send level.
#[tokio::test(start_paused = true)]
async fn cop305_unengaged_retry_follows_the_engine_after_an_unpin() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    // The segment went out at a pinned level 6; the host then unpinned and
    // the engine returned to the sessionless level 2.
    a.station.session_link.as_mut().unwrap().tx_level = 6;
    assert_eq!(a.station.engine.speed_level(), 2);
    assert!(a.station.session_rate_active());
    assert!(!a.station.session_link.as_ref().unwrap().rate.is_engaged());
    assert_eq!(
        a.station.session_retry_level(&[0u8; 20], 1),
        None,
        "an unengaged retry keys the engine level, not the old level 6"
    );
}

/// Code review (D7): while the floor owns the session, an OFDM retry of a
/// slot the floor cannot carry uses the engine level, not the controller's.
#[tokio::test(start_paused = true)]
async fn cop305_floor_owns_the_retry_level() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    a.station.apply_speed_level(6).unwrap();
    {
        let link = a.station.session_link.as_mut().unwrap();
        link.tx_level = 6;
        link.rate.on_ack(Some(1));
        assert_eq!(link.rate.level(), Some(1));
    }
    let frame = [0u8; 20];
    assert!(
        a.station
            .session_retry_level(&frame, 1)
            .is_some_and(|l| l < 6),
        "without the floor the retry steps down"
    );
    a.station.floor.timeout(true);
    a.station.floor.timeout(true);
    assert!(a.station.floor.floor_active());
    assert_eq!(
        a.station.session_retry_level(&frame, 1),
        None,
        "the floor owns the level"
    );
}

/// Code review (D12): fade hold's level holds the in-flight segment even
/// when an unpin moved the engine below the segment's first-send level.
#[test]
fn cop305_fade_hold_fits_the_in_flight_segment_after_an_unpin() {
    // One codeword that level 4 holds and levels 1 to 3 do not.
    let len = max_multi_payload_for_level(3, 1).unwrap() + 1;
    assert!(len <= max_multi_payload_for_level(4, 1).unwrap());
    assert!(len > max_multi_payload_for_level(2, 1).unwrap());
    // Sized only up to the new engine level 2, nothing fits.
    assert_eq!(fittest_level_with_codewords(len, 2, 1), 2);
    let level = session_fade_level(len, Some(4), 2, 1);
    assert!(
        max_multi_payload_for_level(level, 1).is_some_and(|budget| budget >= len),
        "level {level} holds the segment"
    );
    assert_eq!(level, 4);
    // Whenever a level at or below the engine's fits, nothing changes.
    let small = max_multi_payload_for_level(1, 1).unwrap();
    assert_eq!(
        session_fade_level(small, Some(6), 2, 1),
        fittest_level_with_codewords(small, 2, 1)
    );
    assert_eq!(
        session_fade_level(len, Some(2), 6, 1),
        fittest_level_with_codewords(len, 6, 1)
    );
    // Without the controller owning the level, today's search (COP-38 D7).
    assert_eq!(session_fade_level(len, None, 2, 1), 2);
}

/// Code review (D11): an engaged controller budgets the peer's ACK at
/// level 1 on a single-codeword key-up with no station ID too, beyond
/// whatever the estimator's own timeout already was.
#[tokio::test(start_paused = true)]
async fn cop305_single_codeword_floor_budgets_a_slow_peer_ack() {
    let mut a = established_with_segment_in_flight(true, 60).await;
    a.station
        .session_link
        .as_mut()
        .unwrap()
        .rate
        .on_ack(Some(2));
    // A key-up far longer than any timeout the estimator holds, so the
    // check cannot pass on the estimator's timing alone.
    let frame_len = 20 * a.station.engine.config().sample_rate as usize;
    let data_s = frame_len as f64 / f64::from(a.station.engine.config().sample_rate);
    let before = a.station.session_link.as_ref().unwrap().tx.rto();
    assert!(before.as_secs_f64() < data_s, "{before:?}");
    a.station
        .set_session_segment_floor(frame_len, frame_len, 1, LinkPhyMode::Ofdm { level: 2 })
        .await;
    let ack_s = coppa_protocol::modem::frame_airtime_s(1, &a.station.timing_profile()).unwrap();
    let radio = &a.station.config.radio;
    let turnaround_s =
        (radio.turnaround_ms + radio.ptt_pre_delay_ms + radio.ptt_tail_delay_ms) as f64 / 1000.0;
    let rto = a.station.session_link.as_ref().unwrap().tx.rto();
    assert!(
        rto.as_secs_f64() >= data_s + 2.0 * turnaround_s + ack_s,
        "{rto:?} budgets a level 1 ACK ({ack_s} s) after {data_s} s of data"
    );
}

/// AC5: through the real decode path, B's ACK to an OFDM data frame carries
/// a recommendation and B's ACK to a floor data frame carries none. B stops
/// hearing A's OFDM after the first segment, so A's floor takes over and
/// every later ACK B sends answers a floor frame.
#[tokio::test(start_paused = true)]
async fn cop305_floor_frames_get_a_bare_ack() {
    let (mut a, mut b, mut rx) = pair(CLEAN_DB, false, true);
    assert!(a.station.floor_enabled());
    dial(&mut a.station).await;
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut delivered = Vec::new();
    let mut phase = 0;
    let mut ofdm_acks = 0;
    let mut floor_keyed = false;
    let mut done_at = None;
    while start.elapsed() < Duration::from_secs(400) {
        step_pair(&mut a, &mut b, &mut clock, &mut tx_a, &mut tx_b, false).await;
        drain_host_data(&mut rx, &mut delivered);
        if phase == 0 && both_confirmed(&a.station, &b.station, "W1AW", "VK3ABC") {
            phase = 1;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x5050_5050),
                })
                .await;
        }
        if phase == 1
            && delivered.len() >= 40
            && in_flight_key(&a.station).is_none()
            && !a.station.is_transmitting
        {
            phase = 2;
            ofdm_acks = b.station.session_ack_log.len();
            // A's OFDM key-ups stop reaching B; its floor key-ups still do.
            a.erase_ofdm = true;
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: incompressible(40, 0x5151_5151),
                })
                .await;
        }
        if phase == 2 {
            floor_keyed |= a.station.phy_tx == Some(LinkPhyMode::Floor);
            if done_at.is_none() && delivered.len() >= 80 {
                done_at = Some(start.elapsed());
            }
            if done_at.is_some_and(|at| start.elapsed() > at + Duration::from_secs(2)) {
                break;
            }
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(delivered.len(), 80, "B received both segments");
    assert!(floor_keyed, "A's second segment went out on the floor");
    let log = &b.station.session_ack_log;
    assert!(ofdm_acks > 0, "B acknowledged the OFDM segment");
    assert!(
        log[..ofdm_acks].iter().all(Option::is_some),
        "ACKs to OFDM frames carry a recommendation: {log:?}"
    );
    assert!(log.len() > ofdm_acks, "B acknowledged the floor segment");
    assert!(
        log[ofdm_acks..].iter().all(Option::is_none),
        "ACKs to floor frames are bare: {log:?}"
    );
}
