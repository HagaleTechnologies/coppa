//! COP-270: a dashboard-only station answers inbound calls and hears refused
//! dials.
//!
//! Two real `EventLoop`s with real `WebSocketServer`s and `tokio_tungstenite`
//! clients exchange real modem audio, as in `chat.rs`. Station A (VK3ABC)
//! calls station B (W1AW).

use super::chat::*;
use super::*;
use serde_json::json;

/// Feed every `HostEvent` the dashboard's server produced into `station`,
/// as `main.rs` does, until none arrives for 300 ms.
async fn pump(dash: &mut Dashboard, station: &mut EventLoop) {
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), dash.events.recv()).await
    {
        station.handle_host_event(event).await;
    }
}

/// Send `{"type":"listen","enabled":enabled,"id":id}` and return the reply.
async fn request_listen(ws: &mut WsClient, enabled: bool, id: u64) -> serde_json::Value {
    let request = json!({"type": "listen", "enabled": enabled, "id": id});
    send_json(ws, &request.to_string()).await;
    next_of(ws, &["ack", "error"]).await
}

fn listening(state: bool) -> serde_json::Value {
    json!({"type": "listening", "state": state})
}

/// Gherkin (scenario 1): a station controlled only over WebSocket turns
/// listening on, answers A's call, and its client hears the session. Turning
/// listening off afterwards leaves the established session up.
#[tokio::test]
async fn cop270_a_dashboard_station_answers_a_call() {
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(
        0,
        |c| c.host.websocket_enabled = true,
        |c| {
            c.host.websocket_enabled = true;
            c.host.listen_on_start = false;
        },
    );
    assert!(!b.listening, "B starts with listening off");
    let mut dash = attach_dashboard(&mut b).await;
    let mut second = open_client(dash.port).await;
    b.publish_ws_snapshot().await;

    let reply = request_listen(&mut dash.ws, true, 1).await;
    assert_eq!(reply, json!({"type": "ack", "id": 1}));
    pump(&mut dash, &mut b).await;
    assert!(b.listening);
    assert_eq!(next_of(&mut dash.ws, &["listening"]).await, listening(true));
    assert_eq!(next_of(&mut second, &["listening"]).await, listening(true));

    handshake_pair(&mut a, &mut b, &mut a_out, &mut b_out).await;
    assert_eq!(
        next_of(&mut dash.ws, &["session"]).await,
        json!({"type": "session", "state": "connected", "remote_call": "VK3ABC"})
    );

    let reply = request_listen(&mut dash.ws, false, 2).await;
    assert_eq!(reply, json!({"type": "ack", "id": 2}));
    pump(&mut dash, &mut b).await;
    assert!(!b.listening);
    assert_eq!(
        b.established_remote().map(|call| call.to_string()),
        Some("VK3ABC".to_owned()),
        "listening off leaves an established session up"
    );
    assert_eq!(
        next_of(&mut dash.ws, &["listening"]).await,
        listening(false)
    );
    assert_eq!(next_of(&mut second, &["listening"]).await, listening(false));
}

/// AC2: a WebSocket `listen` off ends a pending inbound attempt, silently on
/// air, through the same arm as VARA `LISTEN OFF` (COP-172).
#[tokio::test]
async fn cop270_dashboard_listen_off_ends_a_pending_inbound_attempt() {
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(
        0,
        |c| c.host.websocket_enabled = true,
        |c| c.host.websocket_enabled = true,
    );
    let mut dash = attach_dashboard(&mut b).await;
    b.publish_ws_snapshot().await;

    a.handle_host_event(HostEvent::ConnectRequest {
        client_id: 1,
        source: "VK3ABC".into(),
        destination: "W1AW".into(),
    })
    .await;
    b.decode_and_dispatch_audio(&take_leg(&mut a_out, "CONNECT_REQ"))
        .await;
    let sessions = b.session_mgr.active_sessions();
    assert_eq!(sessions.len(), 1, "B accepts the call");
    assert!(b.host_pending(sessions[0]));
    take_leg(&mut b_out, "CONNECT_ACK");

    let reply = request_listen(&mut dash.ws, false, 2).await;
    assert_eq!(reply, json!({"type": "ack", "id": 2}));
    pump(&mut dash, &mut b).await;
    assert!(b.session_mgr.active_sessions().is_empty());
    assert!(!b.listening);
    assert_eq!(transmitted(&mut b_out), 0, "ending the attempt is silent");
    assert_eq!(
        next_of(&mut dash.ws, &["listening"]).await,
        listening(false)
    );
}

/// AC3: a listening change by any host reaches every WebSocket client once;
/// a repeat of the current value pushes nothing.
#[tokio::test]
async fn cop270_every_host_listen_change_reaches_every_dashboard() {
    let mut station = EventLoop::new(DaemonConfig::default()).unwrap();
    let mut dash = attach_dashboard(&mut station).await;
    let mut second = open_client(dash.port).await;
    station.publish_ws_snapshot().await;

    // VARA LISTEN ON.
    station
        .handle_host_event(HostEvent::VaraCommand {
            client_id: 1,
            command: "LISTEN ON".into(),
        })
        .await;
    assert_eq!(next_of(&mut dash.ws, &["listening"]).await, listening(true));
    assert_eq!(next_of(&mut second, &["listening"]).await, listening(true));
    assert_eq!(ws_status_reply(&mut dash.ws).await["listening"], true);

    // A repeat changes nothing and pushes nothing.
    station
        .handle_host_event(HostEvent::VaraCommand {
            client_id: 1,
            command: "LISTEN ON".into(),
        })
        .await;
    for ws in [&mut dash.ws, &mut second] {
        let messages = drain_ws(ws, 300).await;
        assert!(
            messages.iter().all(|m| m["type"] != "listening"),
            "{messages:?}"
        );
    }

    // ARDOP LISTEN FALSE (VARA LISTEN OFF without the ardop feature).
    #[cfg(feature = "ardop")]
    station.handle_ardop_command(1, "LISTEN FALSE").await;
    #[cfg(not(feature = "ardop"))]
    station
        .handle_host_event(HostEvent::VaraCommand {
            client_id: 1,
            command: "LISTEN OFF".into(),
        })
        .await;
    assert_eq!(
        next_of(&mut dash.ws, &["listening"]).await,
        listening(false)
    );
    assert_eq!(next_of(&mut second, &["listening"]).await, listening(false));
    assert_eq!(ws_status_reply(&mut second).await["listening"], false);

    // The second dashboard turns it back on; both hear it.
    let reply = request_listen(&mut second, true, 4).await;
    assert_eq!(reply, json!({"type": "ack", "id": 4}));
    pump(&mut dash, &mut station).await;
    assert!(station.listening);
    assert_eq!(next_of(&mut dash.ws, &["listening"]).await, listening(true));
    assert_eq!(next_of(&mut second, &["listening"]).await, listening(true));
}

/// Gherkin (scenario 2): with `[host] listen_on_start = true` the station
/// listens from construction, reports it, and answers a call with no host
/// event at all.
#[tokio::test]
async fn cop270_listen_on_start_answers_with_no_host() {
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(
        0,
        |c| c.host.websocket_enabled = true,
        |c| {
            c.host.websocket_enabled = true;
            c.host.listen_on_start = true;
        },
    );
    assert!(b.listening, "listening from construction");
    let mut dash = attach_dashboard(&mut b).await;
    b.publish_ws_snapshot().await;
    assert_eq!(ws_status_reply(&mut dash.ws).await["listening"], true);

    handshake_pair(&mut a, &mut b, &mut a_out, &mut b_out).await;
    assert_eq!(
        next_of(&mut dash.ws, &["session"]).await,
        json!({"type": "session", "state": "connected", "remote_call": "VK3ABC"})
    );
    assert_eq!(
        b.established_remote().map(|call| call.to_string()),
        Some("VK3ABC".to_owned())
    );
}

/// Gherkin (scenario 3): with listening off, as by default, `status` says so
/// and an inbound call gets no answer.
#[tokio::test]
async fn cop270_default_station_reports_not_listening_and_ignores_a_call() {
    assert!(!DaemonConfig::default().host.listen_on_start);
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(
        0,
        |c| c.host.websocket_enabled = true,
        |c| {
            c.host.websocket_enabled = true;
            c.host.listen_on_start = false;
        },
    );
    let mut dash = attach_dashboard(&mut b).await;
    b.publish_ws_snapshot().await;
    assert_eq!(ws_status_reply(&mut dash.ws).await["listening"], false);

    a.handle_host_event(HostEvent::ConnectRequest {
        client_id: 1,
        source: "VK3ABC".into(),
        destination: "W1AW".into(),
    })
    .await;
    b.decode_and_dispatch_audio(&take_leg(&mut a_out, "CONNECT_REQ"))
        .await;
    assert_eq!(transmitted(&mut b_out), 0, "no answer keyed");
    assert!(b.session_mgr.active_sessions().is_empty());
}

/// Gherkin (scenario 4): a dial while a session holds the link gets one
/// `error` with the request's id, naming the holder, and never reaches the
/// daemon. The session stays up on both stations.
#[tokio::test]
async fn cop270_a_refused_dial_is_reported_with_its_id() {
    let mut p = connected_chat_pair().await;
    drain_ws(&mut p.a_dash.ws, 300).await;

    send_json(
        &mut p.a_dash.ws,
        r#"{"type":"connect","source":"VK3ABC","destination":"N0XYZ","id":7}"#,
    )
    .await;
    let reply = next_of(&mut p.a_dash.ws, &["ack", "error"]).await;
    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["id"], 7, "{reply}");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("busy"), "{message}");
    assert!(message.contains("W1AW"), "{message}");
    let later = drain_ws(&mut p.a_dash.ws, 300).await;
    assert!(later.iter().all(|m| m["id"] != 7), "{later:?}");

    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), p.a_dash.events.recv()).await
    {
        assert!(
            !matches!(event, HostEvent::ConnectRequest { .. }),
            "a refused dial must not reach the daemon"
        );
    }
    assert_eq!(
        p.a.established_remote().map(|call| call.to_string()),
        Some("W1AW".to_owned())
    );
    assert_eq!(
        p.b.established_remote().map(|call| call.to_string()),
        Some("VK3ABC".to_owned())
    );
}

/// AC9: a dial the WS task acked on a stale snapshot is refused by the
/// daemon, and only the dialling client hears it, without an id.
#[tokio::test]
async fn cop270_a_dial_the_daemon_refuses_reaches_only_its_client() {
    let mut p = connected_chat_pair().await;
    let mut second = open_client(p.a_dash.port).await;
    drain_ws(&mut p.a_dash.ws, 300).await;
    p.a.ws_status.as_ref().unwrap().lock().await.link_holder = None;

    send_json(
        &mut p.a_dash.ws,
        r#"{"type":"connect","source":"VK3ABC","destination":"N0XYZ","id":8}"#,
    )
    .await;
    let reply = next_of(&mut p.a_dash.ws, &["ack", "error"]).await;
    assert_eq!(reply, json!({"type": "ack", "id": 8}));
    pump(&mut p.a_dash, &mut p.a).await;

    let refusal = next_of(&mut p.a_dash.ws, &["error"]).await;
    assert_eq!(
        refusal,
        json!({
            "type": "error",
            "message": coppa_host::websocket::link_busy_message("W1AW"),
        })
    );
    let others = drain_ws(&mut second, 300).await;
    assert!(others.iter().all(|m| m["type"] != "error"), "{others:?}");
    assert_eq!(
        p.a.established_remote().map(|call| call.to_string()),
        Some("W1AW".to_owned())
    );
}
