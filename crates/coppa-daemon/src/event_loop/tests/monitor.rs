//! COP-275: the channel monitor. Station A is VK3ABC, B is W1AW and C is
//! N0CCC, a listening third station with its own audio-out ring.
//!
//! The ticket's scenarios use a real `WebSocketServer` and client on C. The
//! transmit-path tests read a broadcast receiver passed to
//! `set_ws_broadcast`, which also works under `start_paused`.

use super::chat::{attach_dashboard, next_of, open_client, send_json, transmitted};
use super::*;
use futures_util::StreamExt;
use tokio::sync::broadcast;

/// A lossy-telemetry tap on `station`, as coppad's WebSocket server holds.
fn tap(station: &mut EventLoop) -> broadcast::Receiver<String> {
    let (tx, rx) = broadcast::channel(1024);
    station.set_ws_broadcast(tx);
    rx
}

/// Every `monitor` message on `rx` so far. Panics on a lagged receiver, so
/// no test can pass with frames missing.
fn monitored(rx: &mut broadcast::Receiver<String>) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(json) => {
                let value: serde_json::Value = serde_json::from_str(&json).unwrap();
                if value["type"] == "monitor" {
                    out.push(value);
                }
            }
            Err(broadcast::error::TryRecvError::Lagged(n)) => {
                panic!("the monitor tap lagged by {n} messages")
            }
            Err(_) => return out,
        }
    }
}

fn direction(messages: &[serde_json::Value], dir: &str) -> Vec<serde_json::Value> {
    messages
        .iter()
        .filter(|m| m["direction"] == dir)
        .cloned()
        .collect()
}

fn kinds(messages: &[serde_json::Value]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// N0CCC: listening, no session, zero PTT delays.
fn listener() -> (EventLoop, coppa_audio::AudioRingConsumer) {
    let mut config = DaemonConfig::default();
    config.engine.callsign = "N0CCC".into();
    config.radio.ptt_pre_delay_ms = 0;
    config.radio.ptt_tail_delay_ms = 0;
    let mut c = EventLoop::new(config).unwrap();
    c.listening = true;
    let (producer, consumer) = coppa_audio::audio_ring(4_000_000);
    c.set_audio_out(producer);
    (c, consumer)
}

/// Send `request` on `ws` and wait for its `ack`, asserting that no
/// `monitor` message arrives first.
async fn request_ack(ws: &mut WsClient, request: &str, id: u64) {
    send_json(ws, request).await;
    loop {
        let reply = next_any(ws).await;
        assert_ne!(reply["type"], "monitor", "unexpected monitor: {reply}");
        if reply["type"] == "ack" || reply["type"] == "error" {
            assert_eq!(reply["type"], "ack", "{reply}");
            assert_eq!(reply["id"], id, "{reply}");
            return;
        }
    }
}

async fn next_any(ws: &mut WsClient) -> serde_json::Value {
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("a message within 5 s")
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

/// `a` sends `data` on its session; returns the leg it keyed.
async fn send_on_session(
    a: &mut EventLoop,
    a_out: &mut coppa_audio::AudioRingConsumer,
    data: &[u8],
) -> Vec<f32> {
    a.handle_host_event(HostEvent::DataReceived {
        client_id: 1,
        data: data.to_vec(),
    })
    .await;
    a.handle_ptt_change(false).await;
    take_leg(a_out, "A's data frame")
}

/// RFC 4648 standard base64 with padding; coppa-daemon has no base64
/// dependency of its own.
fn standard_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[test]
fn standard_base64_matches_known_vectors() {
    assert_eq!(standard_base64(&[0x82, 0xC0]), "gsA=");
    let binary: Vec<u8> = (0x80..=0x93).collect();
    assert_eq!(standard_base64(&binary), "gIGCg4SFhoeIiYqLjI2Oj5CRkpM=");
    assert_eq!(standard_base64(b"hi!"), "aGkh");
    assert_eq!(standard_base64(b"h"), "aA==");
}

fn assert_no_content(message: &serde_json::Value) {
    assert!(
        message.get("text").is_none() && message.get("base64").is_none(),
        "{message}"
    );
}

/// Ticket scenario 1 (AC1).
#[tokio::test]
async fn a_third_station_reports_a_session_it_overhears() {
    let (mut a, mut b, mut a_out, mut b_out) = connected_pair(0).await;
    let (mut c, mut c_out) = listener();
    let mut dash = attach_dashboard(&mut c).await;
    request_ack(
        &mut dash.ws,
        r#"{"type":"monitor","enabled":true,"id":1}"#,
        1,
    )
    .await;

    let level = a.engine.speed_level();
    let leg = send_on_session(&mut a, &mut a_out, b"hello").await;
    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&leg).await;
    b.decode_and_dispatch_audio(&leg).await;
    b.handle_ptt_change(false).await;
    let ack = take_leg(&mut b_out, "B's ACK");
    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&ack).await;

    let data = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(data["direction"], "rx", "{data}");
    assert_eq!(data["source"], "VK3ABC");
    assert_eq!(data["destination"], "W1AW");
    assert_eq!(data["kind"], "data");
    assert_eq!(data["waveform"], "ofdm");
    assert!(data["snr_db"].is_i64(), "{data}");
    assert_eq!(data["speed_level"], level);
    assert_eq!(data["payload_bytes"], 5);
    assert_eq!(data["text"], "hello");
    assert!(data.get("base64").is_none());

    let ack = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(ack["direction"], "rx", "{ack}");
    assert_eq!(ack["source"], "W1AW");
    assert_eq!(ack["destination"], "VK3ABC");
    assert_eq!(ack["kind"], "ack");
    assert!(ack["snr_db"].is_i64(), "{ack}");
    assert!(ack["speed_level"].is_u64(), "{ack}");

    assert_eq!(transmitted(&mut c_out), 0, "C transmits nothing");
}

/// Ticket scenario 2 (AC2).
#[tokio::test]
async fn binary_payload_is_reported_as_base64_without_text() {
    let (mut a, _b, mut a_out, _b_out) = connected_pair(0).await;
    let (mut c, mut c_out) = listener();
    let mut dash = attach_dashboard(&mut c).await;
    request_ack(
        &mut dash.ws,
        r#"{"type":"monitor","enabled":true,"id":1}"#,
        1,
    )
    .await;

    let binary: Vec<u8> = (0x80..=0x93).collect();
    assert!(std::str::from_utf8(&binary).is_err());
    let leg = send_on_session(&mut a, &mut a_out, &binary).await;
    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&leg).await;

    let data = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(data["kind"], "data", "{data}");
    assert_eq!(data["payload_bytes"], 20);
    assert_eq!(data["base64"], "gIGCg4SFhoeIiYqLjI2Oj5CRkpM=");
    assert!(data.get("text").is_none(), "{data}");
    assert_eq!(transmitted(&mut c_out), 0);
}

/// Ticket scenario 3 (AC3).
#[tokio::test]
async fn monitoring_is_opt_in_per_client() {
    let (mut a, mut b, mut a_out, mut b_out) = connected_pair(0).await;
    let (mut c, _c_out) = listener();
    let mut dash = attach_dashboard(&mut c).await;
    let mut y = open_client(dash.port).await;
    request_ack(
        &mut dash.ws,
        r#"{"type":"monitor","enabled":true,"id":1}"#,
        1,
    )
    .await;
    request_ack(&mut y, r#"{"type":"log","enabled":true,"id":2}"#, 2).await;

    let leg = send_on_session(&mut a, &mut a_out, b"hello").await;
    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&leg).await;
    let seen = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(seen["kind"], "data");

    // Y never opted in: everything before its status reply is not `monitor`.
    send_json(&mut y, r#"{"type":"status","id":7}"#).await;
    loop {
        let message = next_any(&mut y).await;
        assert_ne!(message["type"], "monitor", "Y did not opt in: {message}");
        if message["type"] == "status" && message["id"] == 7 {
            break;
        }
    }

    request_ack(&mut y, r#"{"type":"monitor","enabled":true,"id":3}"#, 3).await;
    b.decode_and_dispatch_audio(&leg).await;
    b.handle_ptt_change(false).await;
    let ack = take_leg(&mut b_out, "B's ACK");
    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&ack).await;
    let seen = next_of(&mut y, &["monitor"]).await;
    assert_eq!(seen["kind"], "ack", "{seen}");
    assert_eq!(seen["source"], "W1AW");
}

/// AC8: a fade-protected burst is twelve frames each way, size only.
#[tokio::test]
async fn a_fade_protected_burst_is_twelve_outer_data_frames() {
    use crate::config::FadeProtection;
    let (mut a, _b, mut a_out, _b_out) = connected_pair_configured(
        0,
        |c| c.session.fade_protection = FadeProtection::Request,
        |c| c.session.fade_protection = FadeProtection::Accept,
    )
    .await;
    let mut a_tap = tap(&mut a);
    let (mut c, mut c_out) = listener();
    let mut dash = attach_dashboard(&mut c).await;
    request_ack(
        &mut dash.ws,
        r#"{"type":"monitor","enabled":true,"id":1}"#,
        1,
    )
    .await;

    let level = a.engine.speed_level();
    let leg = send_on_session(&mut a, &mut a_out, b"hello").await;
    let sent = direction(&monitored(&mut a_tap), "tx");
    assert_eq!(kinds(&sent), vec!["outer_data"; 12], "{sent:?}");
    for frame in &sent {
        assert_eq!(frame["source"], "VK3ABC");
        assert_eq!(frame["destination"], "W1AW");
        assert_eq!(frame["speed_level"], level);
        assert_no_content(frame);
    }

    unstick_decoder(&mut c);
    c.decode_and_dispatch_audio(&leg).await;
    for _ in 0..12 {
        let heard = next_of(&mut dash.ws, &["monitor"]).await;
        assert_eq!(heard["direction"], "rx", "{heard}");
        assert_eq!(heard["kind"], "outer_data", "{heard}");
        assert_eq!(heard["source"], "VK3ABC");
        assert_eq!(heard["destination"], "W1AW");
        assert_eq!(heard["payload_bytes"], sent[0]["payload_bytes"]);
        assert_no_content(&heard);
    }
    assert_eq!(transmitted(&mut c_out), 0);
}

/// AC9: a floor frame between two other stations is reported before the
/// floor gate drops it.
#[tokio::test]
async fn a_floor_frame_between_other_stations_is_reported_before_the_gate() {
    let (mut c, mut c_out) = listener();
    let mut dash = attach_dashboard(&mut c).await;
    request_ack(
        &mut dash.ws,
        r#"{"type":"monitor","enabled":true,"id":1}"#,
        1,
    )
    .await;
    let a = Callsign::new("VK3ABC").unwrap();
    let b = Callsign::new("W1AW").unwrap();
    let floor_audio = |c: &EventLoop, pdu: MacPdu| {
        let mut audio = vec![0.0f32; 8_192];
        audio.extend(c.engine.floor().encode(&pdu.to_bytes()).unwrap());
        audio.extend(vec![0.0f32; 96_000]);
        audio
    };

    let segment = TransportPdu::new_reliable(0, 0, 0, b"floor hi".to_vec()).to_bytes();
    let data = MacPdu::new(MacFrameType::Data, b.clone(), a.clone(), 0, segment);
    let audio = floor_audio(&c, data);
    c.decode_and_dispatch_audio(&audio).await;
    let keepalive = MacPdu::new(MacFrameType::Keepalive, b, a, 0, Vec::new());
    let audio = floor_audio(&c, keepalive);
    c.decode_and_dispatch_audio(&audio).await;

    let data = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(data["direction"], "rx", "{data}");
    assert_eq!(data["kind"], "data");
    assert_eq!(data["waveform"], "floor");
    assert_eq!(data["source"], "VK3ABC");
    assert_eq!(data["destination"], "W1AW");
    assert_eq!(data["payload_bytes"], 8);
    assert_eq!(data["text"], "floor hi");
    let keepalive = next_of(&mut dash.ws, &["monitor"]).await;
    assert_eq!(keepalive["kind"], "keepalive", "{keepalive}");
    assert_eq!(keepalive["waveform"], "floor");
    assert_eq!(keepalive["payload_bytes"], 0);
    for message in [&data, &keepalive] {
        assert!(message.get("snr_db").is_none(), "{message}");
        assert!(message.get("speed_level").is_none(), "{message}");
        assert!(message.get("base64").is_none(), "{message}");
    }
    assert!(keepalive.get("text").is_none());
    assert_eq!(transmitted(&mut c_out), 0);
}

/// AC10: this station's own frames, in air order.
#[tokio::test]
async fn own_frames_are_reported_as_tx_in_air_order() {
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(0, |_| {}, |_| {});
    let mut a_tap = tap(&mut a);
    let mut b_tap = tap(&mut b);
    handshake_pair(&mut a, &mut b, &mut a_out, &mut b_out).await;
    let leg = send_on_session(&mut a, &mut a_out, b"hi").await;
    unstick_decoder(&mut b);
    b.decode_and_dispatch_audio(&leg).await;
    b.handle_ptt_change(false).await;
    unstick_decoder(&mut a);
    a.decode_and_dispatch_audio(&take_leg(&mut b_out, "B's ACK"))
        .await;

    let a_messages = monitored(&mut a_tap);
    let a_tx = direction(&a_messages, "tx");
    assert_eq!(
        kinds(&a_tx),
        ["beacon", "connect_req", "connect_cfm", "data"],
        "{a_tx:?}"
    );
    assert_eq!(a_tx[0]["source"], "VK3ABC");
    assert_eq!(a_tx[0]["destination"], "VK3ABC");
    assert_eq!(a_tx[0]["speed_level"], 1);
    assert_eq!(a_tx[1]["destination"], "W1AW");
    assert_eq!(a_tx[3]["text"], "hi");
    let b_tx = direction(&monitored(&mut b_tap), "tx");
    assert_eq!(kinds(&b_tx), ["beacon", "connect_ack", "ack"], "{b_tx:?}");
    for message in a_tx.iter().chain(&b_tx) {
        assert!(message.get("snr_db").is_none(), "{message}");
    }

    let a_rx = direction(&a_messages, "rx");
    let replies: Vec<_> = a_rx
        .iter()
        .filter(|m| m["kind"] == "connect_ack" || m["kind"] == "ack")
        .collect();
    assert_eq!(replies.len(), 2, "{a_rx:?}");
    assert_eq!(replies[0]["kind"], "connect_ack");
    assert_eq!(replies[1]["kind"], "ack");
    for reply in replies {
        assert_eq!(reply["source"], "W1AW");
        assert!(reply["snr_db"].is_i64(), "{reply}");
        assert!(reply["speed_level"].is_u64(), "{reply}");
    }
}

/// AC11: a retransmission is a second frame on the air.
#[tokio::test(start_paused = true)]
async fn retransmitted_data_is_reported_again() {
    let (mut a, _b, mut a_out, _b_out) = connected_pair(0).await;
    let mut a_tap = tap(&mut a);
    fast_session_rto(&mut a);
    send_on_session(&mut a, &mut a_out, b"hi").await;
    advance_past_session_rto(&a).await;
    a.check_session_retransmits().await;
    take_leg(&mut a_out, "the retransmission");
    let sent: Vec<_> = direction(&monitored(&mut a_tap), "tx")
        .into_iter()
        .filter(|m| m["kind"] == "data")
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    for frame in sent {
        assert_eq!(frame["text"], "hi");
    }
}

/// AC11: a keepalive.
#[tokio::test(start_paused = true)]
async fn a_keepalive_is_reported() {
    let (mut a, _b, mut a_out, _b_out) = connected_pair(0).await;
    let mut a_tap = tap(&mut a);
    transmitted(&mut a_out);
    tokio::time::advance(Duration::from_secs(
        coppa_protocol::session::DEFAULT_KEEPALIVE_SECS + 1,
    ))
    .await;
    a.send_due_keepalives().await;
    assert!(transmitted(&mut a_out) > 0, "a keepalive keyed");
    let sent: Vec<_> = direction(&monitored(&mut a_tap), "tx")
        .into_iter()
        .filter(|m| m["kind"] == "keepalive")
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["source"], "VK3ABC");
    assert_eq!(sent[0]["destination"], "W1AW");
    assert_no_content(&sent[0]);
}

/// AC11: a disconnect.
#[tokio::test]
async fn a_disconnect_is_reported() {
    let (mut a, _b, mut a_out, _b_out) = connected_pair(0).await;
    let mut a_tap = tap(&mut a);
    a.handle_host_event(HostEvent::DisconnectRequest { client_id: 1 })
        .await;
    take_leg(&mut a_out, "DISCONNECT");
    let sent: Vec<_> = direction(&monitored(&mut a_tap), "tx")
        .into_iter()
        .filter(|m| m["kind"] == "disconnect")
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["source"], "VK3ABC");
    assert_eq!(sent[0]["destination"], "W1AW");
}

/// AC11: a KISS datagram is a broadcast, reported by both ends.
#[tokio::test]
async fn a_kiss_datagram_is_reported_as_a_broadcast() {
    let (mut a, mut b, mut a_out, _b_out) = unconnected_pair(0, |_| {}, |_| {});
    let mut a_tap = tap(&mut a);
    let mut b_tap = tap(&mut b);
    let bytes: Vec<u8> = [0x82, 0xC0].into_iter().chain(0..38).collect();
    assert_eq!(bytes.len(), 40);
    a.handle_kiss_datagram(bytes.clone()).await;
    let leg = take_leg(&mut a_out, "the datagram");

    let sent: Vec<_> = direction(&monitored(&mut a_tap), "tx")
        .into_iter()
        .filter(|m| m["kind"] == "datagram")
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["destination"], "");
    assert_eq!(sent[0]["source"], "VK3ABC");
    assert_eq!(sent[0]["payload_bytes"], 40);
    assert!(sent[0].get("text").is_none());
    assert_eq!(sent[0]["base64"], standard_base64(&bytes));

    b.decode_and_dispatch_audio(&leg).await;
    let heard: Vec<_> = direction(&monitored(&mut b_tap), "rx")
        .into_iter()
        .filter(|m| m["kind"] == "datagram")
        .collect();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0]["source"], "VK3ABC");
    assert_eq!(heard[0]["destination"], "");
    assert_eq!(heard[0]["base64"], sent[0]["base64"]);
}

/// AC11: a standalone beacon is one frame, with no second ID.
#[tokio::test]
async fn a_standalone_beacon_is_reported_once() {
    let mut config = DaemonConfig::default();
    config.engine.callsign = "N0CCC".into();
    config.radio.ptt_pre_delay_ms = 0;
    config.radio.ptt_tail_delay_ms = 0;
    config.station_id.beacon_interval_secs = 5;
    let mut c = EventLoop::new(config).unwrap();
    c.last_beacon_time = clock_now() - Duration::from_secs(10);
    let (producer, mut consumer) = coppa_audio::audio_ring(1_000_000);
    c.set_audio_out(producer);
    let mut c_tap = tap(&mut c);
    let id_len = c.build_beacon_mac_pdu().unwrap().payload.len();

    c.maybe_send_beacon().await;
    assert!(transmitted(&mut consumer) > 0, "a beacon keyed");
    let sent = direction(&monitored(&mut c_tap), "tx");
    assert_eq!(kinds(&sent), ["beacon"], "{sent:?}");
    assert_eq!(sent[0]["source"], "N0CCC");
    assert_eq!(sent[0]["destination"], "N0CCC");
    assert_eq!(sent[0]["speed_level"], 1);
    assert_eq!(sent[0]["payload_bytes"], id_len);
    assert_no_content(&sent[0]);
}

/// AC11: a floor fragment, set up as
/// `cop222_fragment_keyups_keep_session_alive_until_fade_hold_expires`.
#[tokio::test(start_paused = true)]
async fn a_floor_fragment_is_reported() {
    let (mut a, _, mut audio, _) = connected_pair(0).await;
    a.handle_host_event(HostEvent::DataReceived {
        client_id: 1,
        data: vec![7; 300],
    })
    .await;
    take_leg(&mut audio, "the original data frame");
    a.handle_ptt_change(false).await;
    let started = clock_now();
    let link = a.session_link.as_mut().unwrap();
    let session_id = link.session_id;
    let seq = link.tx.send_base();
    let data = TransportPdu::new_reliable(
        link.tx_stream,
        seq,
        0,
        link.tx.get_segment_data(seq).unwrap().to_vec(),
    )
    .to_bytes();
    link.fragment_tx = Some(session_fragments::Tx {
        id: Identity::new(&data, seq).unwrap(),
        data,
        index: 0,
        deadline: started,
        keyed: false,
        failed_exchanges: 0,
    });
    link.fallback = Some(SessionFallback {
        level: 1,
        no_evidence: SESSION_FALLBACK_NO_EVIDENCE,
        entered_at: started,
    });
    a.session_mgr.get_mut(session_id).unwrap().touch(started);
    a.floor.received(LinkPhyMode::Floor);
    let mut a_tap = tap(&mut a);

    a.check_session_retransmits().await;
    take_leg(&mut audio, "the initial floor fragment");
    let sent: Vec<_> = direction(&monitored(&mut a_tap), "tx")
        .into_iter()
        .filter(|m| m["kind"] == "floor_fragment")
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["waveform"], "floor");
    assert_eq!(sent[0]["source"], "VK3ABC");
    assert_eq!(sent[0]["destination"], "W1AW");
    assert!(sent[0].get("speed_level").is_none(), "{:?}", sent[0]);
}

/// AC12: a transmission the gate refuses reports nothing.
#[tokio::test]
async fn a_refused_transmission_reports_nothing() {
    let (mut a, _b, mut a_out, _b_out) = connected_pair(0).await;
    let mut a_tap = tap(&mut a);
    transmitted(&mut a_out);
    a.session_link.as_mut().unwrap().rx_ack_pair_until =
        Some(clock_now() + Duration::from_secs(10));
    a.handle_host_event(HostEvent::DataReceived {
        client_id: 1,
        data: b"hi".to_vec(),
    })
    .await;
    assert_eq!(transmitted(&mut a_out), 0, "the gate refused the key-up");
    let data_frames = |messages: Vec<serde_json::Value>| -> Vec<serde_json::Value> {
        direction(&messages, "tx")
            .into_iter()
            .filter(|m| m["kind"] == "data")
            .collect()
    };
    assert!(data_frames(monitored(&mut a_tap)).is_empty());

    a.session_link.as_mut().unwrap().rx_ack_pair_until = None;
    a.drain_session_link().await;
    assert!(transmitted(&mut a_out) > 0);
    let sent = data_frames(monitored(&mut a_tap));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["text"], "hi");
}

/// AC13: every MAC transmit function hands its frames to the monitor.
#[test]
fn mac_transmit_paths_hand_their_frames_to_the_monitor() {
    let source = include_str!("../../event_loop.rs");
    for name in [
        "send_due_keepalives",
        "try_drain_kiss_datagrams",
        "try_send_outer_block",
        "flush_block_ack",
        "drain_session_link",
        "repeat_pending_dial",
        "check_session_retransmits",
        "send_session_fragment",
        "send_floor_fragment_reply",
        "end_session",
        "end_local_disconnect",
        "handle_host_event",
        "handle_ardop_command",
        "maybe_send_beacon",
        "handle_incoming_connect",
        "handle_connect_ack_rx",
        "handle_session_data",
    ] {
        let start = source
            .find(&format!("    async fn {name}("))
            .unwrap_or_else(|| panic!("{name} not found"));
        let end = start
            + source[start..]
                .find("\n    }\n")
                .unwrap_or_else(|| panic!("{name} has no end"));
        let body = &source[start..end];
        assert!(body.contains("transmit_frames"), "{name} keys no frames");
        assert!(
            !body.contains("transmit_samples(") && !body.contains("transmit_samples_keyed("),
            "{name} keys samples past the monitor"
        );
    }
}

/// AC14: a station with no WebSocket host builds no frame record.
#[test]
fn no_monitor_frames_without_a_websocket_host() {
    let (mut c, _out) = listener();
    let bytes = MacPdu::new(
        MacFrameType::Data,
        Callsign::new("W1AW").unwrap(),
        Callsign::new("N0CCC").unwrap(),
        0,
        TransportPdu::new_reliable(0, 0, 0, b"hi".to_vec()).to_bytes(),
    )
    .to_bytes();
    let phy = LinkPhyMode::Ofdm { level: 2 };
    assert!(c.monitor_tx(&bytes, phy).is_empty());
    let a = Callsign::new("VK3ABC").unwrap();
    assert!(c.monitor_tx_burst(&a, &a, 0, 2).is_empty());
    let _tap = tap(&mut c);
    assert_eq!(
        c.monitor_tx(&bytes, phy).len(),
        1,
        "with a host, one record"
    );
}
