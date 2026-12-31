//! COP-280: one-file transfers over a session (SPEC §23.9, ADR-016).
//!
//! Two real `EventLoop`s with real WebSocket servers exchange real modem
//! audio, as the chat tests do. Refusal tests inject records instead of
//! relaying audio, to stay fast.

use super::*;
use crate::session_files::{IncomingPhase, OutgoingFile};
use coppa_protocol::app_file::{
    self, file_reason, CancelReason, DeclineReason, FileRecord, FileRole, IncomingFile,
};

/// Pseudo-random bytes that do not compress.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut seed = seed;
    (0..len)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as u8
        })
        .collect()
}

/// Standard base64, for the test side of `file_offer`.
fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn sha_hex(bytes: &[u8]) -> String {
    app_file::sha256_hex(&app_file::sha256(bytes))
}

/// COP-383: a chat pair whose session negotiated no floor (both speed
/// levels pinned before the handshake, as `connected_ofdm_pair` does). On a
/// floor-negotiated session the R1 peer-data hold (SPEC §23) delays each
/// answer to the peer's data by about 20 s, and these tests run the file
/// protocol's turns on the real clock with 5 s waits. The hold itself is
/// tested by the `cop383_*` tests in `event_loop.rs`.
async fn connected_ofdm_chat_pair() -> ChatPair {
    let (mut a, mut b, mut a_out, mut b_out) = unconnected_pair(
        0,
        |c| c.host.websocket_enabled = true,
        |c| c.host.websocket_enabled = true,
    );
    for station in [&mut a, &mut b] {
        station.manual_speed_level = Some(station.engine.speed_level());
    }
    let a_dash = attach_dashboard(&mut a).await;
    let b_dash = attach_dashboard(&mut b).await;
    handshake_pair(&mut a, &mut b, &mut a_out, &mut b_out).await;
    assert!(!a.session_floor_negotiated() && !b.session_floor_negotiated());
    ChatPair {
        a,
        b,
        a_out,
        b_out,
        a_dash,
        b_dash,
        to_a: VecDeque::new(),
        to_b: VecDeque::new(),
    }
}

/// Offer `data` as `name` from `dash`'s client to `station`'s peer.
async fn offer(
    dash: &mut Dashboard,
    station: &mut EventLoop,
    name: &str,
    data: &[u8],
    id: u64,
) -> serde_json::Value {
    request_and_forward(
        dash,
        station,
        serde_json::json!({"type": "file_offer", "name": name, "data": b64(data), "id": id}),
        |e| matches!(e, HostEvent::FileOffer { .. }),
    )
    .await
}

/// Answer offer `transfer_id` with `kind` (`file_accept`, `file_decline` or
/// `file_cancel`).
async fn answer(
    dash: &mut Dashboard,
    station: &mut EventLoop,
    kind: &str,
    transfer_id: u64,
    id: u64,
) -> serde_json::Value {
    request_and_forward(
        dash,
        station,
        serde_json::json!({"type": kind, "transfer_id": transfer_id, "id": id}),
        |e| {
            matches!(
                e,
                HostEvent::FileAccept { .. }
                    | HostEvent::FileDecline { .. }
                    | HostEvent::FileCancel { .. }
            )
        },
    )
    .await
}

fn of_type<'a>(messages: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    messages.iter().filter(|m| m["type"] == kind).collect()
}

fn record(r: FileRecord) -> Vec<u8> {
    r.to_record().unwrap()
}

/// An accepted transfer set straight onto both links, skipping the
/// handshake, for scheduling tests.
fn accepted_on_both(p: &mut ChatPair, data: &[u8]) {
    p.a.session_link.as_mut().unwrap().file_out =
        Some(OutgoingFile::accepted(1, 1, data.to_vec(), "W1AW"));
    let sha256 = app_file::sha256(data);
    p.b.session_link.as_mut().unwrap().file_in = Some(IncomingFileState {
        local_id: 1,
        wire_id: 1,
        name: "test.bin".into(),
        size: data.len() as u32,
        sha256,
        remote: "VK3ABC".into(),
        phase: IncomingPhase::Receiving(IncomingFile::new(data.len() as u32, sha256)),
    });
}

fn cancels(link: &SessionLink) -> Vec<(FileRole, CancelReason)> {
    queued_file_records(link)
        .into_iter()
        .filter_map(|r| match r {
            FileRecord::Cancel { role, reason, .. } => Some((role, reason)),
            _ => None,
        })
        .collect()
}

/// Offer `data` from A and relay the OFFER; returns A's and B's ids.
async fn offered(p: &mut ChatPair, data: &[u8]) -> (u64, u64) {
    let reply = offer(&mut p.a_dash, &mut p.a, "report.txt", data, 20).await;
    assert_eq!(reply["type"], "ack", "{reply}");
    let out = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
    assert_eq!(out["direction"], "out");
    assert_eq!(out["state"], "offered");
    assert!(relay_round(p).await, "the OFFER is in flight");
    let incoming = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
    assert_eq!(incoming["direction"], "in");
    assert_eq!(incoming["state"], "offered");
    (
        out["transfer_id"].as_u64().unwrap(),
        incoming["transfer_id"].as_u64().unwrap(),
    )
}

/// Gherkin scenario 1: a file is accepted and arrives whole.
#[tokio::test]
async fn a_file_is_accepted_and_arrives_whole() {
    let mut p = connected_ofdm_chat_pair().await;
    let mut observer = open_client(p.a_dash.port).await;
    let data = noise(3_000, 0xC0_28_00_01);
    let reply = offer(&mut p.a_dash, &mut p.a, "report.txt", &data, 20).await;
    assert_eq!(reply["type"], "ack", "{reply}");
    let out = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
    assert_eq!(out["direction"], "out");
    assert_eq!(out["request_id"], reply["id"]);
    assert_eq!(out["request_id"], 20);
    let observed = next_of(&mut observer, &["file_offer"]).await;
    assert_eq!(observed["transfer_id"], out["transfer_id"]);
    assert!(observed.get("request_id").is_none());
    assert_eq!(out["size"], 3000);
    assert_eq!(out["remote_call"], "W1AW");
    assert_eq!(p.a.buffered_tx_bytes(), 0);
    assert!(relay_round(&mut p).await);
    let incoming = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
    assert_eq!(incoming["direction"], "in");
    assert!(incoming.get("request_id").is_none());
    assert_eq!(incoming["state"], "offered");
    assert_eq!(incoming["size"], 3000);
    assert_eq!(incoming["name"], "report.txt");
    assert_eq!(incoming["sha256"], sha_hex(&data));
    let b_id = incoming["transfer_id"].as_u64().unwrap();

    let reply = answer(&mut p.b_dash, &mut p.b, "file_accept", b_id, 5).await;
    assert_eq!(reply["type"], "ack", "{reply}");
    for _ in 0..80 {
        assert_eq!(p.a.buffered_tx_bytes(), 0, "file bytes stay out of BUFFER");
        if pump_until_idle(&mut p, 1).await == 0 {
            break;
        }
    }
    assert_eq!(p.a.session_link.as_ref().unwrap().tx.in_flight(), 0);

    let b_msgs = drain_ws(&mut p.b_dash.ws, 300).await;
    let complete = of_type(&b_msgs, "file_complete");
    assert_eq!(complete.len(), 1, "{b_msgs:?}");
    let decoded =
        coppa_host::websocket::decode_file_offer(complete[0]["data"].as_str().unwrap()).unwrap();
    assert_eq!(decoded, data);
    assert_eq!(complete[0]["sha256"], sha_hex(&data));
    assert_eq!(complete[0]["encoding"], "base64");
    let complete_at = b_msgs
        .iter()
        .position(|m| m["type"] == "file_complete")
        .unwrap();
    let state_at = b_msgs
        .iter()
        .position(|m| m["type"] == "file_state" && m["state"] == "complete")
        .expect("B's client sees complete");
    assert!(state_at > complete_at);

    let a_msgs = drain_ws(&mut p.a_dash.ws, 300).await;
    let progress = of_type(&a_msgs, "file_progress");
    assert!(progress.len() >= 2, "{a_msgs:?}");
    let bytes: Vec<u64> = progress
        .iter()
        .map(|m| m["bytes"].as_u64().unwrap())
        .collect();
    assert!(bytes.windows(2).all(|w| w[0] <= w[1]), "{bytes:?}");
    let last = progress.last().unwrap();
    assert_eq!(last["bytes"], 3000);
    assert_eq!(last["size"], 3000);
    let delivered_at = a_msgs
        .iter()
        .position(|m| m["type"] == "file_state" && m["state"] == "delivered")
        .expect("A's client sees delivered");
    let last_progress_at = a_msgs
        .iter()
        .rposition(|m| m["type"] == "file_progress")
        .unwrap();
    assert!(delivered_at > last_progress_at);
}

/// Gherkin scenario 2: a declined file sends no data.
#[tokio::test]
async fn a_declined_file_sends_no_data() {
    let mut p = connected_ofdm_chat_pair().await;
    let data = noise(3_000, 2);
    let (_, b_id) = offered(&mut p, &data).await;
    let reply = answer(&mut p.b_dash, &mut p.b, "file_decline", b_id, 6).await;
    assert_eq!(reply["type"], "ack", "{reply}");
    let here = next_of(&mut p.b_dash.ws, &["file_state"]).await;
    assert_eq!(here["state"], "declined");
    assert_eq!(here["reason"], file_reason::DECLINED_HERE);

    assert!(!queued_file_records(p.a.session_link.as_ref().unwrap())
        .iter()
        .any(|r| matches!(r, FileRecord::Data { .. })));
    let frame = take_leg(&mut p.b_out, "B's DECLINE");
    p.b.handle_ptt_change(false).await;
    unstick_decoder(&mut p.a);
    p.a.decode_and_dispatch_audio(&frame).await;
    let ack = take_leg(&mut p.a_out, "A's ACK");
    p.a.handle_ptt_change(false).await;
    unstick_decoder(&mut p.b);
    p.b.decode_and_dispatch_audio(&ack).await;

    let there = next_of(&mut p.a_dash.ws, &["file_state"]).await;
    assert_eq!(there["state"], "declined");
    assert_eq!(there["reason"], file_reason::PEER_DECLINED);
    let link = p.a.session_link.as_ref().unwrap();
    assert_eq!(link.tx.in_flight(), 0);
    assert!(link.app_backlog.is_empty());
    assert!(link.file_out.is_none());
    p.a.drain_session_link().await;
    assert_eq!(transmitted(&mut p.a_out), 0, "no DATA leaves A");
}

/// Gherkin scenario 3: an older peer that does not answer times out, and
/// chat still works both ways. The clock is paused only around the 120 s
/// advance: a paused clock auto-advances while the WebSocket client waits
/// on real TCP, which would fire `next_of`'s 5 s timeout early.
#[tokio::test]
async fn an_older_peer_that_does_not_answer_times_out() {
    let mut p = connected_ofdm_chat_pair().await;
    p.b.legacy_app_records = true;
    let reply = offer(&mut p.a_dash, &mut p.a, "report.txt", &noise(100, 3), 20).await;
    assert_eq!(reply["type"], "ack", "{reply}");
    let _ = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
    assert!(relay_round(&mut p).await);
    assert!(of_type(&drain_ws(&mut p.b_dash.ws, 50).await, "file_offer").is_empty());

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(119)).await;
    p.a.check_file_timeouts().await;
    let early = p.a.session_link.as_ref().unwrap().file_out.is_some();
    tokio::time::advance(Duration::from_secs(1)).await;
    p.a.check_file_timeouts().await;
    tokio::time::resume();
    assert!(early, "no timeout at 119 s");
    let state = next_of(&mut p.a_dash.ws, &["file_state"]).await;
    assert_eq!(state["state"], "unanswered");
    assert_eq!(state["reason"], file_reason::SENDER_UNANSWERED);

    let reply = request_chat(&mut p.a_dash, &mut p.a, "still there?", 30).await;
    assert_eq!(reply["type"], "ack");
    pump_until_idle(&mut p, 20).await;
    let got = next_of(&mut p.b_dash.ws, &["chat"]).await;
    assert_eq!(got["direction"], "in");
    assert_eq!(got["text"], "still there?");
    let receipt = next_of(&mut p.a_dash.ws, &["chat_receipt"]).await;
    assert_eq!(receipt["state"], "delivered");

    let reply = request_chat(&mut p.b_dash, &mut p.b, "yes", 31).await;
    assert_eq!(reply["type"], "ack");
    pump_until_idle(&mut p, 20).await;
    let got = next_of(&mut p.a_dash.ws, &["chat"]).await;
    assert_eq!(got["direction"], "in");
    assert_eq!(got["text"], "yes");
    let receipt = next_of(&mut p.b_dash.ws, &["chat_receipt"]).await;
    assert_eq!(receipt["state"], "delivered");
}

/// Gherkin scenario 4: a hostile file name is harmless (vector A11).
#[tokio::test]
async fn a_hostile_file_name_is_harmless() {
    let mut p = connected_chat_pair().await;
    let a11 = record(FileRecord::Offer {
        transfer_id: 2,
        size: 3,
        sha256: app_file::sha256(b"abc"),
        name: b"../../etc/passwd\x07".to_vec(),
    });
    inject_records(&p.a, &mut p.b, &a11).await;
    let shown = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
    let name = shown["name"].as_str().unwrap();
    assert_eq!(name, "passwd");
    assert!(!name.contains('/') && !name.contains('\\'));
    assert!(!name.chars().any(char::is_control));
    p.b.publish_ws_snapshot().await;
    send_json(&mut p.b_dash.ws, r#"{"type":"status","id":9}"#).await;
    let status = next_of(&mut p.b_dash.ws, &["status"]).await;
    assert_eq!(status["files"][0]["name"], "passwd", "{status}");
}

/// AC4: no code on the file path touches the file system.
#[test]
fn file_transfer_code_has_no_filesystem_calls() {
    for (path, source) in [
        ("event_loop/files.rs", include_str!("../../files.rs")),
        (
            "session_files.rs",
            include_str!("../../../session_files.rs"),
        ),
    ] {
        for needle in [
            "std::fs",
            "fs::",
            "File::create",
            "OpenOptions",
            "tokio::fs",
        ] {
            assert!(!source.contains(needle), "{path} contains {needle}");
        }
    }
}

/// AC5: a session that ends mid-transfer fails on both stations with the
/// same reason.
#[tokio::test]
async fn a_session_that_ends_mid_transfer_fails_on_both_stations() {
    let mut p = connected_ofdm_chat_pair().await;
    let data = noise(3_000, 5);
    let (_, b_id) = offered(&mut p, &data).await;
    let reply = answer(&mut p.b_dash, &mut p.b, "file_accept", b_id, 5).await;
    assert_eq!(reply["type"], "ack");
    // Until A has seen some, but not all, bytes acknowledged.
    let mut partial = false;
    for _ in 0..20 {
        pump_until_idle(&mut p, 1).await;
        let acked =
            p.a.session_link
                .as_ref()
                .unwrap()
                .file_out
                .as_ref()
                .map(|f| f.acked);
        if acked.is_some_and(|a| a > 0 && a < 3000) {
            partial = true;
            break;
        }
    }
    assert!(partial, "A saw a partial acknowledgement");
    let a_progress = of_type(&drain_ws(&mut p.a_dash.ws, 100).await, "file_progress")
        .iter()
        .map(|m| m["bytes"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert!(a_progress.iter().any(|&b| b < 3000), "{a_progress:?}");

    p.b.handle_host_event(HostEvent::DisconnectRequest { client_id: 1 })
        .await;
    let b_msgs = drain_ws(&mut p.b_dash.ws, 200).await;
    let failed = b_msgs
        .iter()
        .find(|m| m["type"] == "file_state" && m["state"] == "failed")
        .expect("B's client is told at once");
    assert_eq!(failed["reason"], file_reason::SESSION_ENDED);
    pump_until_idle(&mut p, 20).await;
    let a_msgs = drain_ws(&mut p.a_dash.ws, 300).await;
    let failed = a_msgs
        .iter()
        .find(|m| m["type"] == "file_state" && m["state"] == "failed")
        .expect("A's client is told when the session ends");
    assert_eq!(failed["reason"], file_reason::SESSION_ENDED);
    let b_rest = drain_ws(&mut p.b_dash.ws, 100).await;
    assert!(of_type(&b_msgs, "file_complete").is_empty());
    assert!(of_type(&b_rest, "file_complete").is_empty());
    for (station, dash) in [(&mut p.a, &mut p.a_dash), (&mut p.b, &mut p.b_dash)] {
        station.publish_ws_snapshot().await;
        send_json(&mut dash.ws, r#"{"type":"status","id":40}"#).await;
        let status = next_of(&mut dash.ws, &["status"]).await;
        assert!(status.get("files").is_none(), "{status}");
    }
}

/// AC6: DATA out of order or beyond the offered size fails the transfer and
/// sends exactly one CANCEL.
#[tokio::test]
async fn file_data_out_of_order_or_beyond_the_offer_is_refused() {
    for (offset, len) in [(256u32, 100usize), (0, 601)] {
        let mut p = connected_chat_pair().await;
        let data = noise(600, 6);
        let offer = record(FileRecord::Offer {
            transfer_id: 1,
            size: 600,
            sha256: app_file::sha256(&data),
            name: b"a.bin".to_vec(),
        });
        inject_records(&p.a, &mut p.b, &offer).await;
        let shown = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
        let b_id = shown["transfer_id"].as_u64().unwrap();
        p.b.handle_host_event(HostEvent::FileAccept {
            client_id: 1,
            transfer_id: b_id,
        })
        .await;
        let bad = record(FileRecord::Data {
            transfer_id: 1,
            offset,
            data: noise(len, 7),
        });
        inject_records(&p.a, &mut p.b, &bad).await;
        let failed = next_of(&mut p.b_dash.ws, &["file_state"]).await;
        let failed = if failed["state"] == "accepted" {
            next_of(&mut p.b_dash.ws, &["file_state"]).await
        } else {
            failed
        };
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["reason"], file_reason::BAD_DATA);
        let link = p.b.session_link.as_ref().unwrap();
        assert_eq!(
            cancels(link),
            vec![(FileRole::Receiver, CancelReason::DataRefused)]
        );
        inject_records(&p.a, &mut p.b, &bad).await;
        assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 1);
    }
}

/// AC6: DATA nobody accepted is refused once, and a CANCEL is never
/// answered with a CANCEL.
#[tokio::test]
async fn file_data_that_was_not_accepted_is_refused_once() {
    let mut p = connected_chat_pair().await;
    let offer = record(FileRecord::Offer {
        transfer_id: 3,
        size: 10,
        sha256: [0; 32],
        name: b"x".to_vec(),
    });
    inject_records(&p.a, &mut p.b, &offer).await;
    let _ = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
    let early = record(FileRecord::Data {
        transfer_id: 3,
        offset: 0,
        data: vec![1; 10],
    });
    inject_records(&p.a, &mut p.b, &early).await;
    let failed = next_of(&mut p.b_dash.ws, &["file_state"]).await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["reason"], file_reason::BAD_DATA);
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 1);

    let unknown = record(FileRecord::Data {
        transfer_id: 7,
        offset: 0,
        data: vec![1; 4],
    });
    inject_records(&p.a, &mut p.b, &unknown).await;
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 2);
    inject_records(&p.a, &mut p.b, &unknown).await;
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 2);
    let another_unknown = record(FileRecord::Data {
        transfer_id: 8,
        offset: 0,
        data: vec![1; 4],
    });
    inject_records(&p.a, &mut p.b, &another_unknown).await;
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 3);
    inject_records(&p.a, &mut p.b, &unknown).await;
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 3);
    let cancel = record(FileRecord::Cancel {
        transfer_id: 9,
        role: FileRole::Sender,
        reason: CancelReason::Cancelled,
    });
    inject_records(&p.a, &mut p.b, &cancel).await;
    assert_eq!(cancels(p.b.session_link.as_ref().unwrap()).len(), 3);
}

/// AC6: the receiver's CANCEL stops the sender.
#[tokio::test]
async fn a_cancel_from_the_receiver_stops_the_sender() {
    let mut p = connected_chat_pair().await;
    p.a.session_link.as_mut().unwrap().file_out =
        Some(OutgoingFile::accepted(1, 5, noise(3_000, 8), "W1AW"));
    let cancel = record(FileRecord::Cancel {
        transfer_id: 5,
        role: FileRole::Receiver,
        reason: CancelReason::DataRefused,
    });
    inject_records(&p.b, &mut p.a, &cancel).await;
    let failed = next_of(&mut p.a_dash.ws, &["file_state"]).await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["reason"], file_reason::PEER_REFUSED_DATA);
    p.a.handle_ptt_change(false).await;
    let link = p.a.session_link.as_ref().unwrap();
    assert!(link.file_out.is_none());
    assert!(!queued_file_records(link)
        .iter()
        .any(|r| matches!(r, FileRecord::Data { .. })));
}

/// A sender that cancels sends none of the DATA it had queued but not
/// started, so the receiver cannot complete a cancelled file.
#[tokio::test]
async fn a_cancelled_transfer_sends_no_queued_data() {
    let mut p = connected_chat_pair().await;
    p.a.session_link.as_mut().unwrap().file_out =
        Some(OutgoingFile::accepted(1, 1, noise(600, 14), "W1AW"));
    let stream = p.a.session_link.as_mut().unwrap().select_stream(1_000);
    assert_eq!(stream, APP_STREAM);
    assert!(p.a.session_link.as_ref().unwrap().app_backlog_data > 600);
    p.a.handle_host_event(HostEvent::FileCancel {
        client_id: 1,
        transfer_id: 1,
    })
    .await;
    let state = next_of(&mut p.a_dash.ws, &["file_state"]).await;
    assert_eq!(state["state"], "cancelled");
    let link = p.a.session_link.as_ref().unwrap();
    let records = queued_file_records(link);
    assert!(
        !records.iter().any(|r| matches!(r, FileRecord::Data { .. })),
        "{records:?}"
    );
    assert!(matches!(
        records.as_slice(),
        [FileRecord::Cancel {
            role: FileRole::Sender,
            ..
        }]
    ));
    assert_eq!(link.app_backlog_data, 0);
    assert!(link
        .app_tx
        .pending_ids()
        .all(|item| matches!(item, AppItem::FileControl)));
}

/// AC7: the daemon re-checks every offer request.
#[tokio::test]
async fn daemon_refuses_a_file_offer_it_cannot_send() {
    let (mut lone, _, mut lone_out, _) =
        unconnected_pair(0, |c| c.host.websocket_enabled = true, |_| {});
    let mut dash = attach_dashboard(&mut lone).await;
    lone.handle_host_event(HostEvent::FileOffer {
        client_id: coppa_host::websocket::FIRST_CLIENT_ID,
        request_id: Some(42),
        name: "a".into(),
        data: vec![1; 10],
    })
    .await;
    let refused = next_of(&mut dash.ws, &["file_offer"]).await;
    assert_eq!(refused["state"], "failed");
    assert_eq!(refused["reason"], file_reason::NO_SESSION);
    assert_eq!(refused["request_id"], 42);
    assert_eq!(transmitted(&mut lone_out), 0);

    let mut p = connected_chat_pair().await;
    p.a.session_link.as_mut().unwrap().file_out =
        Some(OutgoingFile::accepted(1, 1, vec![1; 10], "W1AW"));
    p.a.handle_host_event(HostEvent::FileOffer {
        client_id: 1,
        request_id: None,
        name: "b".into(),
        data: vec![2; 10],
    })
    .await;
    let refused = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
    assert_eq!(refused["state"], "failed");
    assert_eq!(refused["reason"], file_reason::OUTGOING_BUSY);
    assert!(refused.get("request_id").is_none());
    assert_eq!(transmitted(&mut p.a_out), 0);

    // During a DISCONNECT drain.
    let mut p = connected_chat_pair().await;
    let reply = request_chat(&mut p.a_dash, &mut p.a, "bye", 1).await;
    assert_eq!(reply["type"], "ack");
    p.a.handle_host_event(HostEvent::DisconnectRequest { client_id: 1 })
        .await;
    assert!(p.a.pending_disconnect.is_some());
    let _ = transmitted(&mut p.a_out);
    p.a.handle_host_event(HostEvent::FileOffer {
        client_id: 1,
        request_id: None,
        name: "c".into(),
        data: vec![3; 10],
    })
    .await;
    let refused = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
    assert_eq!(refused["state"], "failed");
    assert_eq!(refused["reason"], file_reason::SESSION_CLOSING);
    assert_eq!(transmitted(&mut p.a_out), 0);
}

/// AC7: an oversized or second offer is declined without asking a client.
#[tokio::test]
async fn an_oversized_or_second_offer_is_declined_without_asking() {
    let mut p = connected_chat_pair().await;
    let declines = |link: &SessionLink| -> Vec<DeclineReason> {
        queued_file_records(link)
            .into_iter()
            .filter_map(|r| match r {
                FileRecord::Decline { reason, .. } => Some(reason),
                _ => None,
            })
            .collect()
    };
    let big = record(FileRecord::Offer {
        transfer_id: 1,
        size: 65_537,
        sha256: [0; 32],
        name: b"big".to_vec(),
    });
    inject_records(&p.a, &mut p.b, &big).await;
    assert!(of_type(&drain_ws(&mut p.b_dash.ws, 100).await, "file_offer").is_empty());
    assert_eq!(
        declines(p.b.session_link.as_ref().unwrap()),
        vec![DeclineReason::Refused]
    );
    let first = record(FileRecord::Offer {
        transfer_id: 2,
        size: 10,
        sha256: [0; 32],
        name: b"one".to_vec(),
    });
    inject_records(&p.a, &mut p.b, &first).await;
    let _ = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
    let second = record(FileRecord::Offer {
        transfer_id: 3,
        size: 10,
        sha256: [0; 32],
        name: b"two".to_vec(),
    });
    inject_records(&p.a, &mut p.b, &second).await;
    assert!(of_type(&drain_ws(&mut p.b_dash.ws, 100).await, "file_offer").is_empty());
    assert_eq!(
        declines(p.b.session_link.as_ref().unwrap()),
        vec![DeclineReason::Refused, DeclineReason::Busy]
    );
}

/// AC8: chat goes in the next segment during a transfer.
#[tokio::test]
async fn chat_goes_next_during_a_file_transfer() {
    let mut p = connected_chat_pair().await;
    accepted_on_both(&mut p, &noise(3_000, 9));
    p.a.drain_session_link().await;
    {
        let link = p.a.session_link.as_ref().unwrap();
        assert_eq!(link.tx_stream, APP_STREAM);
        assert!(queued_file_records(link)
            .iter()
            .any(|r| matches!(r, FileRecord::Data { .. })));
    }
    let reply = request_chat(&mut p.a_dash, &mut p.a, "during the file", 1).await;
    assert_eq!(reply["type"], "ack");
    assert!(relay_round(&mut p).await);
    {
        let link = p.a.session_link.as_ref().unwrap();
        assert_eq!(link.tx_stream, APP_STREAM);
        // The segment may start inside the previous DATA record, so look
        // for the chat record's bytes rather than parse from its start.
        let segment = link.tx.get_segment_data(link.tx.send_base()).unwrap();
        let chat = app_stream::chat_record("during the file").unwrap();
        assert!(
            segment.windows(chat.len()).any(|w| w == chat.as_slice()),
            "the next segment carries the chat"
        );
    }
    assert!(of_type(&drain_ws(&mut p.a_dash.ws, 50).await, "chat_receipt").is_empty());
    assert!(relay_round(&mut p).await);
    let got = next_of(&mut p.b_dash.ws, &["chat"]).await;
    assert_eq!(got["text"], "during the file");
    let receipt = next_of(&mut p.a_dash.ws, &["chat_receipt"]).await;
    assert_eq!(receipt["state"], "delivered");
}

/// AC8: host bytes and file data alternate while both wait, and both finish.
#[tokio::test]
async fn host_bytes_and_file_data_alternate() {
    let mut p = connected_chat_pair().await;
    let file = noise(3_000, 10);
    accepted_on_both(&mut p, &file);
    let host: Vec<u8> = noise(3_000, 11).iter().map(|b| b'a' + b % 26).collect();
    p.a.handle_host_event(HostEvent::DataReceived {
        client_id: 1,
        data: host.clone(),
    })
    .await;
    let mut streams = Vec::new();
    for _ in 0..40 {
        let link = p.a.session_link.as_ref().unwrap();
        if link.tx.in_flight() == 0 {
            break;
        }
        let both_wait = !link.backlog.is_empty() && link.file_out.is_some();
        streams.push((link.tx_stream, both_wait));
        assert!(relay_round(&mut p).await);
    }
    // While both waited, consecutive segments alternated.
    let waiting: Vec<u8> = streams
        .iter()
        .take_while(|(_, both)| *both)
        .map(|(s, _)| *s)
        .collect();
    assert!(waiting.len() >= 2, "{streams:?}");
    assert!(waiting.windows(2).all(|w| w[0] != w[1]), "{streams:?}");
    assert_eq!(streams[0].0, HOST_STREAM, "host bytes go first");

    let b_msgs = drain_ws(&mut p.b_dash.ws, 300).await;
    let received: String = of_type(&b_msgs, "data")
        .iter()
        .map(|m| m["data"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(received.as_bytes(), host.as_slice());
    let complete = of_type(&b_msgs, "file_complete");
    assert_eq!(complete.len(), 1);
    assert_eq!(
        coppa_host::websocket::decode_file_offer(complete[0]["data"].as_str().unwrap()).unwrap(),
        file
    );
}

/// AC12: the 32-message chat limit counts chat messages only.
#[tokio::test]
async fn chat_limit_counts_only_chat_messages() {
    let mut p = connected_chat_pair().await;
    {
        let link = p.a.session_link.as_mut().unwrap();
        for end in 1..=40 {
            link.app_tx.queue(AppItem::FileData { transfer: 1, end }, 8);
        }
        for id in 1000..1031 {
            link.app_tx.queue(AppItem::Chat(id), 8);
        }
    }
    p.a.handle_host_event(HostEvent::ChatSend {
        client_id: 1,
        text: "thirty-two".into(),
    })
    .await;
    let sent = next_of(&mut p.a_dash.ws, &["chat"]).await;
    assert_eq!(sent["state"], "sending", "{sent}");
    p.a.handle_host_event(HostEvent::ChatSend {
        client_id: 1,
        text: "thirty-three".into(),
    })
    .await;
    let refused = next_of(&mut p.a_dash.ws, &["chat"]).await;
    assert_eq!(refused["state"], "failed");
    assert_eq!(refused["reason"], chat_reason::TOO_MANY_WAITING);
}

/// AC9: one transfer each way completes together.
#[tokio::test]
async fn one_transfer_each_way_completes_together() {
    let mut p = connected_ofdm_chat_pair().await;
    let a_file = noise(600, 12);
    let b_file = noise(600, 13);
    let reply = offer(&mut p.a_dash, &mut p.a, "a.bin", &a_file, 1).await;
    assert_eq!(reply["type"], "ack");
    let reply = offer(&mut p.b_dash, &mut p.b, "b.bin", &b_file, 2).await;
    assert_eq!(reply["type"], "ack");
    pump_until_idle(&mut p, 20).await;
    let offer_at_b = loop {
        let m = next_of(&mut p.b_dash.ws, &["file_offer"]).await;
        if m["direction"] == "in" {
            break m;
        }
    };
    let offer_at_a = loop {
        let m = next_of(&mut p.a_dash.ws, &["file_offer"]).await;
        if m["direction"] == "in" {
            break m;
        }
    };
    let b_id = offer_at_b["transfer_id"].as_u64().unwrap();
    let a_id = offer_at_a["transfer_id"].as_u64().unwrap();
    assert_eq!(
        answer(&mut p.b_dash, &mut p.b, "file_accept", b_id, 3).await["type"],
        "ack"
    );
    assert_eq!(
        answer(&mut p.a_dash, &mut p.a, "file_accept", a_id, 4).await["type"],
        "ack"
    );
    pump_until_idle(&mut p, 60).await;
    for (dash, expected) in [(&mut p.a_dash, &b_file), (&mut p.b_dash, &a_file)] {
        let msgs = drain_ws(&mut dash.ws, 300).await;
        let complete = of_type(&msgs, "file_complete");
        assert_eq!(complete.len(), 1, "{msgs:?}");
        assert_eq!(
            &coppa_host::websocket::decode_file_offer(complete[0]["data"].as_str().unwrap())
                .unwrap(),
            expected
        );
        assert!(msgs
            .iter()
            .any(|m| m["type"] == "file_state" && m["state"] == "delivered"));
    }
}
