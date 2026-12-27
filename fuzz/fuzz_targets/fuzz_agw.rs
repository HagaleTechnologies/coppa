//! COP-310: the AGWPE port, driven through the real `AgwServer` over loopback TCP.
//! Input: `<step:u8><cut:u8><rest>`. `rest[..cut]` is broadcast as a received
//! over-the-air frame (monitor and raw mode on, so `monitor()` parses it);
//! `rest[cut..]` is written to the port in `step / 2`-byte chunks.
#![no_main]
use coppa_host::agw::AgwServer;
use libfuzzer_sys::fuzz_target;
use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::{broadcast, mpsc, Mutex};

struct Harness {
    rt: Runtime,
    addr: SocketAddr,
    rx: broadcast::Sender<Vec<u8>>,
    tx: Mutex<mpsc::Receiver<Vec<u8>>>,
}

fn harness() -> &'static Harness {
    static H: OnceLock<Harness> = OnceLock::new();
    H.get_or_init(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut server = AgwServer::new(0);
        let tx = server.take_tx_receiver().unwrap();
        let rx = server.rx_sender();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr = listener.local_addr().unwrap();
        rt.spawn(async move {
            let _ = server.run_with_listener(listener).await;
        });
        Harness {
            rt,
            addr,
            rx,
            tx: Mutex::new(tx),
        }
    })
}

fn record(kind: u8) -> [u8; 36] {
    let mut r = [0u8; 36];
    r[4] = kind;
    r
}

async fn read_record(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut h = vec![0u8; 36];
    s.read_exact(&mut h).await.ok()?;
    let len = u32::from_le_bytes(h[28..32].try_into().unwrap()) as usize;
    assert!(len <= 64 * 1024, "reply body {len}");
    let mut b = vec![0u8; len];
    s.read_exact(&mut b).await.ok()?;
    h.extend(b);
    Some(h)
}

fuzz_target!(|data: &[u8]| {
    let h = harness();
    let (&step, rest) = data.split_first().unwrap_or((&1, &[]));
    let (&cut, rest) = rest.split_first().unwrap_or((&0, &[]));
    let (frame, host) = rest.split_at(usize::from(cut).min(rest.len()));
    let step = usize::from(step >> 1).max(1);
    h.rt.block_on(async {
        let mut s = TcpStream::connect(h.addr).await.unwrap();
        // Raw and monitor on, then sync on the version reply.
        for k in [b'k', b'm', b'R'] {
            s.write_all(&record(k)).await.unwrap();
        }
        let r = read_record(&mut s).await.expect("version reply");
        assert_eq!(r[4], b'R');
        // The raw copy arrives after monitor() has run on the frame.
        h.rx.send(frame.to_vec()).unwrap();
        loop {
            let r = tokio::time::timeout(Duration::from_secs(5), read_record(&mut s))
                .await
                .expect("raw echo")
                .expect("raw echo");
            if r[4] == b'K' {
                break;
            }
        }
        for chunk in host.chunks(step) {
            if s.write_all(chunk).await.is_err() {
                break;
            }
        }
        let _ = s.shutdown().await;
        let mut sink = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut sink))
            .await
            .expect("server closes the connection");
        let mut tx = h.tx.lock().await;
        while let Ok(f) = tx.try_recv() {
            assert!(f.len() <= 1024 + 80, "tx frame {}", f.len());
        }
    });
});
