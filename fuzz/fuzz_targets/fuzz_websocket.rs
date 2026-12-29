//! COP-335: the WebSocket and dashboard port, driven through the real
//! `WebSocketServer` over loopback TCP. Input: `<selector:u8><step:u8><rest>`.
//!
//! `selector & 3` picks what the connection carries:
//! * 0 raw: `rest` verbatim, so the pre-auth head reader (`read_head`), the
//!   classifier, the static answers and the handshake gate see arbitrary
//!   bytes. Selector `0x10` exactly instead sends `rest` padded with `a` to a
//!   complete head of `8192 + (step >> 3) - 16` bytes, so the 8 KiB cap is
//!   reachable even though the runner caps inputs at 4 KiB.
//! * 1 lines: a fixed valid upgrade, then each `\n`-separated line of `rest`
//!   as one masked text frame (the `WsRequest` decoder and every check behind
//!   it).
//! * 2 or 3 frames: a fixed valid upgrade, then `rest` verbatim as frame bytes.
//!
//! Bit 2 publishes a `WsStatus` (turns the session checks on); bit 3 puts one
//! waiting incoming file offer on the board. The first 256 bytes go out in
//! `1 << (step & 7)`-byte writes with a scheduler yield between them, so the
//! server really sees short reads.
#![no_main]
use coppa_host::websocket::{
    FileBoard, FileDirection, FileSummary, FileTransferState, Health, WebSocketServer, WsAuth,
    WsServerMessage, WsStatus,
};
use coppa_host::HostEvent;
use libfuzzer_sys::fuzz_target;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

/// Must match the handshake bytes in `examples/write_fuzz_seeds.rs`.
const TOKEN: &str = "fuzz0token0fuzz0token";
const ORIGIN: &str = "http://localhost:3000";
const PADDED: u8 = 0x10;

struct Harness {
    rt: Runtime,
    addr: SocketAddr,
    status: Arc<tokio::sync::Mutex<WsStatus>>,
    board: Arc<Mutex<FileBoard>>,
    connected: Arc<AtomicUsize>,
    disconnected: Arc<AtomicUsize>,
}

fn harness() -> &'static Harness {
    static H: OnceLock<Harness> = OnceLock::new();
    H.get_or_init(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // As coppad builds it (crates/coppa-daemon/src/main.rs): token, origin
        // list, the COP-176 address origin, a page and a health answer.
        let mut server = WebSocketServer::new(0)
            .with_auth(WsAuth::new(TOKEN, [ORIGIN]).allow_address_origin(true))
            .with_index_html("<!doctype html><title>coppa</title>")
            .with_health(Health::Ok);
        let mut events = server.take_event_rx().unwrap();
        let status = server.status();
        let board = server.file_board();
        let connected = Arc::new(AtomicUsize::new(0));
        let disconnected = Arc::new(AtomicUsize::new(0));
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr = listener.local_addr().unwrap();
        // The event channel holds 256; draining it keeps a handler from blocking.
        let (c, d) = (connected.clone(), disconnected.clone());
        rt.spawn(async move {
            while let Some(event) = events.recv().await {
                match event {
                    HostEvent::Connected { .. } => c.fetch_add(1, Ordering::SeqCst),
                    HostEvent::Disconnected { .. } => d.fetch_add(1, Ordering::SeqCst),
                    _ => 0,
                };
            }
        });
        rt.spawn(async move {
            let r = server.run_with_listener(listener).await;
            panic!("the accept loop ended: {r:?}");
        });
        Harness {
            rt,
            addr,
            status,
            board,
            connected,
            disconnected,
        }
    })
}

fn published() -> WsStatus {
    WsStatus {
        connected: true,
        mycall: Some("N0CALL".into()),
        max_tune_s: Some(30),
        speed_levels: Some((1..=8).collect()),
        chat: Some(true),
        link_holder: Some("W1AW".into()),
        ..WsStatus::default()
    }
}

fn offer() -> FileSummary {
    FileSummary {
        transfer_id: 1,
        direction: FileDirection::In,
        name: "f.txt".into(),
        size: 1,
        sha256: "0".repeat(64),
        remote_call: "N0CALL".into(),
        state: FileTransferState::Offered,
        bytes: 0,
    }
}

fn upgrade_request() -> Vec<u8> {
    format!(
        "GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Origin: {ORIGIN}\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    )
    .into_bytes()
}

/// A final, masked client frame.
fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let key = [0x37, 0xfa, 0x21, 0x3d];
    let mut f = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n => {
            f.push(0x80 | 126);
            f.extend(
                u16::try_from(n)
                    .expect("inputs are at most 4 KiB")
                    .to_be_bytes(),
            );
        }
    }
    f.extend(key);
    f.extend(payload.iter().zip(key.iter().cycle()).map(|(b, k)| b ^ k));
    f
}

/// The text payloads of the complete server frames in `b`. Server frames are
/// never masked.
fn server_texts(mut b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    while b.len() >= 2 {
        assert_eq!(b[1] & 0x80, 0, "a server frame is masked");
        let (len, head) = match b[1] & 0x7f {
            126 if b.len() >= 4 => (usize::from(u16::from_be_bytes([b[2], b[3]])), 4),
            127 if b.len() >= 10 => {
                let n = u64::from_be_bytes(b[2..10].try_into().unwrap());
                (usize::try_from(n).unwrap_or(usize::MAX), 10)
            }
            n @ 0..=125 => (usize::from(n), 2),
            _ => break,
        };
        if b.len() - head < len {
            break;
        }
        if b[0] & 0x0f == 1 {
            let text = std::str::from_utf8(&b[head..head + len]).expect("text frame is UTF-8");
            out.push(text.to_owned());
        }
        b = &b[head + len..];
    }
    out
}

fn head_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|x| x == b"\r\n\r\n").map(|p| p + 4)
}

/// `rest`, then `a` filler, then the terminator: a head of 8 KiB - 16 to
/// 8 KiB + 15 bytes.
fn padded(rest: &[u8], step: u8) -> Vec<u8> {
    let total = 8192 + usize::from(step >> 3) - 16;
    let mut bytes = rest[..rest.len().min(total - 4)].to_vec();
    bytes.resize(total - 4, b'a');
    bytes.extend_from_slice(b"\r\n\r\n");
    bytes
}

/// Read the fixed handshake's `101` and the server's `hello` into `got`.
async fn read_hello(r: &mut OwnedReadHalf, got: &mut Vec<u8>) {
    let mut buf = [0u8; 1024];
    loop {
        if let Some(end) = head_end(got) {
            assert!(
                got.starts_with(b"HTTP/1.1 101"),
                "the fixed upgrade was refused"
            );
            if let Some(hello) = server_texts(&got[end..]).first() {
                let hello: WsServerMessage = serde_json::from_str(hello).expect("hello parses");
                assert!(
                    matches!(hello, WsServerMessage::Hello { .. }),
                    "first frame is hello"
                );
                return;
            }
        }
        let n = r.read(&mut buf).await.expect("handshake read");
        assert!(n > 0, "the server closed during the fixed upgrade");
        got.extend_from_slice(&buf[..n]);
    }
}

async fn write_chunks(w: &mut OwnedWriteHalf, bytes: &[u8], chunk: usize) {
    let (head, tail) = bytes.split_at(bytes.len().min(256));
    for piece in head.chunks(chunk).chain(tail.chunks(1024)) {
        if w.write_all(piece).await.is_err() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = w.shutdown().await;
}

fuzz_target!(|data: &[u8]| {
    let h = harness();
    let (&selector, rest) = data.split_first().unwrap_or((&0, &[]));
    let (&step, rest) = rest.split_first().unwrap_or((&0, &[]));
    let mode = selector & 3;
    h.rt.block_on(async {
        // Equal to `connected` here: the last input's barrier checked it.
        let base = h.disconnected.load(Ordering::SeqCst);
        *h.status.lock().await = if selector & 4 != 0 {
            published()
        } else {
            WsStatus::default()
        };
        {
            let mut board = h.board.lock().unwrap();
            *board = FileBoard::default();
            if selector & 8 != 0 {
                board.upsert(offer());
            }
        }
        let s = TcpStream::connect(h.addr).await.unwrap();
        s.set_nodelay(true).unwrap();
        let (mut r, mut w) = s.into_split();
        let mut got = Vec::new();
        let mut lines = 0usize;
        let bytes = match mode {
            0 if selector == PADDED => padded(rest, step),
            0 => rest.to_vec(),
            _ => {
                w.write_all(&upgrade_request()).await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), read_hello(&mut r, &mut got))
                    .await
                    .expect("the fixed upgrade is answered");
                if mode == 1 {
                    rest.split(|&b| b == b'\n')
                        .flat_map(|line| {
                            lines += 1;
                            frame(1, line)
                        })
                        .collect()
                } else {
                    rest.to_vec()
                }
            }
        };
        let exchange = async {
            let reader = async {
                let _ = r.read_to_end(&mut got).await;
            };
            tokio::join!(write_chunks(&mut w, &bytes, 1 << (step & 7)), reader);
        };
        tokio::time::timeout(Duration::from_secs(10), exchange)
            .await
            .expect("the server closes the connection");
        drop((r, w));
        // Barrier: every upgraded connection must deregister (Connected, then
        // Disconnected) before the next input resets the shared state. The
        // server's own count also counts, in case a reset hid its `101`.
        let want = base + usize::from(got.starts_with(b"HTTP/1.1 101"));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (c, d) = (
                    h.connected.load(Ordering::SeqCst),
                    h.disconnected.load(Ordering::SeqCst),
                );
                if d >= want.max(c) {
                    assert_eq!(c, d, "a client deregistered without registering");
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("an upgraded client was never deregistered");
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        if mode == 0 {
            assert!(
                got.is_empty() || got.starts_with(b"HTTP/1.1 "),
                "reply is not HTTP"
            );
        } else {
            let texts = server_texts(&got[head_end(&got).unwrap()..]);
            for t in &texts {
                serde_json::from_str::<WsServerMessage>(t).expect("reply is a WsServerMessage");
            }
            if mode == 1 {
                assert!(texts.len() <= 1 + lines, "more than one reply per request");
            }
        }
    });
});
