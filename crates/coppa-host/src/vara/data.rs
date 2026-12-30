//! VARA data port handler (TCP port 8301).

use crate::HostError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::web_guard::WebGuard;
use crate::HostEvent;

/// Payloads each data-port client's queue holds. A payload that finds the
/// queue full means the client has stopped reading, and the caller
/// disconnects it rather than skip the payload.
pub const DATA_QUEUE_DEPTH: usize = 1024;

/// A data-port client's data channel, [`DATA_QUEUE_DEPTH`] payloads deep.
pub fn data_channel() -> (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) {
    mpsc::channel(DATA_QUEUE_DEPTH)
}

/// What [`queue_data`] did with a payload.
#[derive(Debug, PartialEq)]
pub enum DataQueued {
    /// The payload is queued for the client.
    Sent,
    /// The queue is full and the payload, returned here, is not queued. The
    /// client has stopped reading; disconnect it by dropping its sender.
    Overflow(Vec<u8>),
    /// The client's connection has already ended.
    Closed,
}

/// Queue `data` for one data-port client without waiting.
///
/// Every payload is queued in order, or returned as [`DataQueued::Overflow`]
/// when the queue is full, so a client never sees a gap in its data while its
/// connection stays open.
pub fn queue_data(tx: &mpsc::Sender<Vec<u8>>, data: Vec<u8>) -> DataQueued {
    match tx.try_send(data) {
        Ok(()) => DataQueued::Sent,
        Err(TrySendError::Full(data)) => DataQueued::Overflow(data),
        Err(TrySendError::Closed(_)) => DataQueued::Closed,
    }
}

/// VARA data port TCP handler.
pub struct VaraDataPort {
    #[allow(dead_code)]
    port: u16,
}

impl VaraDataPort {
    /// Create a new data port handler on the given TCP port.
    pub fn new(port: u16) -> Self {
        Self { port }
    }

    /// Handle a single data port client connection.
    pub async fn handle_client(
        stream: TcpStream,
        client_id: u32,
        event_tx: mpsc::Sender<HostEvent>,
        data_rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<(), HostError> {
        Self::serve(stream, client_id, event_tx, data_rx, || {}).await
    }

    /// Serve one data-port client, as [`Self::handle_client`] does, and call
    /// `finished_sending` once when the host closes its sending side cleanly
    /// (a full close or a half-close; the server cannot tell them apart).
    /// The connection stays open: a half-closed host still receives data
    /// until its sender is dropped. COP-337: the server uses the call to
    /// give such a connection's slot to a new one when the port is full.
    pub(crate) async fn serve(
        stream: TcpStream,
        client_id: u32,
        event_tx: mpsc::Sender<HostEvent>,
        mut data_rx: mpsc::Receiver<Vec<u8>>,
        finished_sending: impl FnOnce() + Send + 'static,
    ) -> Result<(), HostError> {
        let peer = stream.peer_addr().ok();
        let (reader, mut writer) = stream.into_split();
        // COP-269: a connection that starts like a web request is refused.
        let mut reader = WebGuard::new(reader, "VARA data", peer);

        let event_tx_clone = event_tx.clone();
        // A read error, a refused web request among them, stops the writer
        // too, so the socket closes. A clean end of stream does not: a host
        // that half-closes still receives data, as before. It calls
        // `finished_sending` instead (COP-337).
        let (read_failed_tx, mut read_failed_rx) = mpsc::channel::<()>(1);

        // Read data from client
        let read_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => {
                        finished_sending();
                        break;
                    }
                    Ok(n) => {
                        let event = HostEvent::DataReceived {
                            client_id,
                            data: buf[..n].to_vec(),
                        };
                        if event_tx_clone.send(event).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = read_failed_tx.try_send(());
                        break;
                    }
                }
            }
        });
        let read_abort = read_task.abort_handle();

        // Write data to client
        let write_task = tokio::spawn(async move {
            loop {
                let data = tokio::select! {
                    data = data_rx.recv() => match data {
                        Some(data) => data,
                        None => break,
                    },
                    Some(()) = read_failed_rx.recv() => break,
                };
                if writer.write_all(&data).await.is_err() {
                    break;
                }
            }
            // Writing has stopped, so stop reading too: the socket closes and
            // the client's writes stop reaching the daemon.
            read_abort.abort();
        });

        let _ = tokio::join!(read_task, write_task);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_data_port_new() {
        let port = VaraDataPort::new(8301);
        assert_eq!(port.port, 8301);
    }

    fn numbered(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| (i as u32).to_be_bytes().to_vec()).collect()
    }

    #[test]
    fn queue_data_queues_every_payload_up_to_the_depth_in_order() {
        let (tx, mut rx) = data_channel();
        let payloads = numbered(DATA_QUEUE_DEPTH);
        for payload in &payloads {
            assert_eq!(queue_data(&tx, payload.clone()), DataQueued::Sent);
        }
        let mut got = Vec::new();
        while let Ok(payload) = rx.try_recv() {
            got.push(payload);
        }
        assert_eq!(got, payloads);
    }

    #[test]
    fn queue_data_reports_overflow_when_the_queue_is_full() {
        let (tx, mut rx) = data_channel();
        let payloads = numbered(DATA_QUEUE_DEPTH);
        for payload in &payloads {
            assert_eq!(queue_data(&tx, payload.clone()), DataQueued::Sent);
        }
        assert_eq!(
            queue_data(&tx, b"late".to_vec()),
            DataQueued::Overflow(b"late".to_vec())
        );
        let mut got = Vec::new();
        while let Ok(payload) = rx.try_recv() {
            got.push(payload);
        }
        assert_eq!(got, payloads, "the late payload must not be queued");
        drop(rx);
        assert_eq!(queue_data(&tx, b"after".to_vec()), DataQueued::Closed);
    }

    #[tokio::test]
    async fn web_post_closes_the_data_connection_and_forwards_nothing() {
        use std::time::Duration;
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted, client) = tokio::join!(listener.accept(), TcpStream::connect(addr));
        let (server, _) = accepted.unwrap();
        let mut client = client.unwrap();
        let (event_tx, mut event_rx) = mpsc::channel(16);
        // The test keeps the data sender, as the server does while the
        // client is registered: the refusal alone must close the socket.
        let (_data_tx, data_rx) = data_channel();
        let handler = tokio::spawn(VaraDataPort::handle_client(
            server,
            0x8000_0001,
            event_tx,
            data_rx,
        ));
        let body = b"hello from a web page";
        let mut request = format!(
            "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: text/plain\r\n\
             Origin: http://evil.example\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        client.write_all(&request).await.unwrap();
        let mut buf = [0u8; 64];
        match tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("the refused data connection must close")
        {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected the connection to close, got {other:?}"),
        }
        tokio::time::timeout(Duration::from_secs(2), handler)
            .await
            .expect("the handler must return while the data sender lives")
            .unwrap()
            .unwrap();
        assert!(
            event_rx.try_recv().is_err(),
            "a refused request reached the daemon"
        );
    }

    #[tokio::test]
    async fn dropping_the_data_sender_closes_the_data_connection() {
        use std::time::Duration;
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted, client) = tokio::join!(listener.accept(), TcpStream::connect(addr));
        let (server, _) = accepted.unwrap();
        let (mut client_read, _client_write) = client.unwrap().into_split();
        let (event_tx, _event_rx) = mpsc::channel(16);
        let (data_tx, data_rx) = data_channel();
        let handler = tokio::spawn(VaraDataPort::handle_client(
            server,
            0x8000_0001,
            event_tx,
            data_rx,
        ));
        assert_eq!(queue_data(&data_tx, b"one".to_vec()), DataQueued::Sent);
        assert_eq!(queue_data(&data_tx, b"two".to_vec()), DataQueued::Sent);
        drop(data_tx);
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client_read.read_to_end(&mut got))
            .await
            .expect("the client must see EOF")
            .unwrap();
        assert_eq!(got, b"onetwo");
        tokio::time::timeout(Duration::from_secs(5), handler)
            .await
            .expect("the handler must return while the client still holds its write half")
            .unwrap()
            .unwrap();
    }
}
