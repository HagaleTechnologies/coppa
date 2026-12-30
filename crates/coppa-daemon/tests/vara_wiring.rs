//! COP-46: `coppa_daemon::vara_wiring::serve_vara` is the one place the VARA
//! server is wired into the event loop; `coppad`'s `main` calls it, and so
//! does this test. A command written on the socket must reach the running
//! loop and get its reply, which proves the event bridge is installed.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use coppa_daemon::config::DaemonConfig;
use coppa_daemon::event_loop::{forward_data_out, EventLoop, VaraDataSenders};
use coppa_daemon::vara_wiring::serve_vara;
use coppa_host::HostResponse;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedSender;

/// Read one `\r`-terminated line, failing (not hanging) if none arrives.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> String {
    let mut line = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(10), reader.read_until(b'\r', &mut line))
        .await
        .expect("timed out waiting for a VARA response line")
        .expect("reading a VARA response line should not error");
    assert!(n > 0, "connection closed before a response line arrived");
    String::from_utf8(line).expect("VARA response lines are UTF-8")
}

#[tokio::test]
async fn serve_vara_answers_commands_from_the_running_loop() {
    let cmd_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let data_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let cmd_addr = cmd_listener.local_addr().unwrap();
    let data_addr = data_listener.local_addr().unwrap();

    let mut config = DaemonConfig::default();
    config.engine.callsign = "N1CALL".into();
    config.host.vara_enabled = true;
    config.host.vara_command_port = cmd_addr.port();
    config.host.vara_data_port = data_addr.port();
    let host = config.host.clone();

    let mut event_loop = EventLoop::new(config).unwrap();
    let (response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel();
    event_loop.set_response_tx(response_tx);

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let data_senders = serve_vara(&mut event_loop, cmd_listener, data_listener, &host);
            tokio::spawn(forward_data_out(response_rx, vec![data_senders]));
            tokio::task::spawn_local(async move {
                let _ = event_loop.run().await;
            });

            let cmd = TcpStream::connect(cmd_addr).await.unwrap();
            let _data = TcpStream::connect(data_addr).await.unwrap();
            let (read_half, mut write_half) = cmd.into_split();
            let mut reader = BufReader::new(read_half);

            assert_eq!(
                read_line(&mut reader).await,
                format!("VERSION Coppa {}\r", env!("CARGO_PKG_VERSION")),
                "the greeting comes first"
            );
            write_half.write_all(b"MYCALL N1CALL\r").await.unwrap();
            // Skip unsolicited telemetry (BUSY/BUFFER/IAMALIVE); the reply to
            // MYCALL comes from the event loop through the wired bridge.
            loop {
                let line = read_line(&mut reader).await;
                let line = line.trim_end();
                if ["BUSY", "BUFFER", "IAMALIVE", "SNR", "PTT"]
                    .iter()
                    .any(|t| line.starts_with(t))
                {
                    continue;
                }
                assert_eq!(line, "OK", "MYCALL must be answered OK");
                break;
            }
        })
        .await;
}

/// Run `test` against a coppad VARA server wired by `serve_vara`, as the
/// test above does: `test` gets the data port's address, the server's data
/// senders and the event loop's response channel, whose `DataOut` replies
/// `forward_data_out` delivers to the data-port clients.
async fn with_coppad<F, Fut>(test: F)
where
    F: FnOnce(SocketAddr, VaraDataSenders, UnboundedSender<HostResponse>) -> Fut,
    Fut: Future<Output = ()>,
{
    let cmd_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let data_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let cmd_addr = cmd_listener.local_addr().unwrap();
    let data_addr = data_listener.local_addr().unwrap();

    let mut config = DaemonConfig::default();
    config.engine.callsign = "N1CALL".into();
    config.host.vara_enabled = true;
    config.host.vara_command_port = cmd_addr.port();
    config.host.vara_data_port = data_addr.port();
    let host = config.host.clone();

    let mut event_loop = EventLoop::new(config).unwrap();
    let (response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel();
    event_loop.set_response_tx(response_tx.clone());

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let data_senders = serve_vara(&mut event_loop, cmd_listener, data_listener, &host);
            tokio::spawn(forward_data_out(response_rx, vec![data_senders.clone()]));
            tokio::task::spawn_local(async move {
                let _ = event_loop.run().await;
            });
            test(data_addr, data_senders, response_tx).await;
        })
        .await;
}

/// Wait until the data port registers a client whose id is above `above`.
async fn registered_above(data_senders: &VaraDataSenders, above: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !data_senders.lock().await.keys().any(|&id| id > above) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the data port never registered the new connection"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Send `data` to every data-port client the way received data reaches
/// them: a `DataOut` reply for client 0.
fn receive(response_tx: &UnboundedSender<HostResponse>, data: &[u8]) {
    response_tx
        .send(HostResponse::DataOut {
            client_id: 0,
            data: data.to_vec(),
        })
        .unwrap();
}

async fn read_payload(stream: &mut TcpStream, expected: &[u8]) {
    let mut buf = vec![0u8; expected.len()];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut buf))
        .await
        .expect("timed out waiting for the payload")
        .expect("the connection should deliver the payload");
    assert_eq!(buf, expected);
}

/// COP-337: a station that receives nothing never writes to its data
/// clients, so a clean close must give the slot back by itself, or 16
/// open-and-close cycles fill the data port.
#[tokio::test]
async fn a_send_only_station_keeps_accepting_data_connections() {
    with_coppad(|data_addr, data_senders, response_tx| async move {
        for _ in 0..32 {
            let mut stream = TcpStream::connect(data_addr).await.unwrap();
            stream.shutdown().await.unwrap();
            drop(stream);
        }

        let mut stream = TcpStream::connect(data_addr).await.unwrap();
        registered_above(&data_senders, 0x8000_0000 + 32).await;
        receive(&response_tx, b"hello");
        read_payload(&mut stream, b"hello").await;

        let mut buf = [0u8; 64];
        let read = tokio::time::timeout(Duration::from_millis(500), stream.read(&mut buf)).await;
        assert!(read.is_err(), "the connection should stay open: {read:?}");
    })
    .await;
}

/// COP-337: a host that half-closes its data connection still receives the
/// data coppad receives for it.
#[tokio::test]
async fn a_half_closed_data_client_still_receives_data() {
    with_coppad(|data_addr, data_senders, response_tx| async move {
        let mut stream = TcpStream::connect(data_addr).await.unwrap();
        registered_above(&data_senders, 0x8000_0000).await;
        stream.shutdown().await.unwrap();
        // Let the server read the end of stream first.
        tokio::time::sleep(Duration::from_millis(200)).await;

        receive(&response_tx, b"hello");
        read_payload(&mut stream, b"hello").await;
    })
    .await;
}
