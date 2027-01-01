use super::*;
use crate::{PttControl, PttState};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::{
    accept, Error as WsError, HandshakeError, Message, WebSocket,
};

/// The socket under a fake server that watches the client shut down.
///
/// Tungstenite writes the automatic Pong for a client Ping at the start of
/// the next `read()`, before it decodes the frame already buffered behind the
/// Ping. Once the client has closed, that write fails with `BrokenPipe` or
/// `ConnectionReset`, and `read()` returns the error instead of the buffered
/// `AUDIO_STOP:0;` (COP-376). While `read_observed` runs, those two write
/// errors count as written. Every other result passes through unchanged, and
/// direct sends and the handshake always see the real result.
struct FakeTciStream<S> {
    inner: S,
    observing: bool,
}

impl<S> FakeTciStream<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            observing: false,
        }
    }

    fn peer_closed_while_observing(&self, error: &io::Error) -> bool {
        self.observing && peer_closed(error)
    }
}

/// Whether a socket error means the client has already dropped the connection.
fn peer_closed(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

/// Sends `message` from a fake whose client may drop the connection on
/// purpose before the message is fully written (COP-393). `BrokenPipe` and
/// `ConnectionReset` count as sent; every other error is returned.
fn send_to_departing_client<S: Read + Write>(
    ws: &mut WebSocket<S>,
    message: Message,
) -> Result<(), WsError> {
    match ws.send(message) {
        Err(WsError::Io(error)) if peer_closed(&error) => Ok(()),
        result => result,
    }
}

impl FakeTciStream<TcpStream> {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }
}

impl<S: Read> Read for FakeTciStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<S: Write> Write for FakeTciStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.inner.write(buf) {
            Err(error) if self.peer_closed_while_observing(&error) => Ok(buf.len()),
            result => result,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.inner.flush() {
            Err(error) if self.peer_closed_while_observing(&error) => Ok(()),
            result => result,
        }
    }
}

/// Reads the next message for a fake server watching the client shut down,
/// so a failed automatic Pong cannot hide the frame behind it.
fn read_observed<S: Read + Write>(
    ws: &mut WebSocket<FakeTciStream<S>>,
) -> Result<Message, WsError> {
    ws.get_mut().observing = true;
    let message = ws.read();
    ws.get_mut().observing = false;
    message
}

fn fake() -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(FakeTciStream::new(stream)).unwrap();
        ws.send(Message::Text(
            "PROTOCOL:Fake,2.1;TX_ENABLE:0,true;VFO:0,0,14105000;READY;".into(),
        ))
        .unwrap();
        let mut seen = Vec::new();
        let mut keyed = false;
        loop {
            match read_observed(&mut ws) {
                Ok(Message::Text(text)) => {
                    let text = text.to_string();
                    seen.push(text.clone());
                    match text.as_str() {
                        "AUDIO_SAMPLERATE;" => ws
                            .send(Message::Text("AUDIO_SAMPLERATE:48000;".into()))
                            .unwrap(),
                        "AUDIO_STREAM_SAMPLE_TYPE;" => ws
                            .send(Message::Text("AUDIO_STREAM_SAMPLE_TYPE:float32;".into()))
                            .unwrap(),
                        "AUDIO_STREAM_CHANNELS;" => ws
                            .send(Message::Text("AUDIO_STREAM_CHANNELS:1;".into()))
                            .unwrap(),
                        "TRX:0,true,tci;" | "TRX:0,true;" => {
                            keyed = true;
                            ws.send(Message::Text("TRX:0,true;".into())).unwrap();
                        }
                        "TRX:0,false;" => {
                            keyed = false;
                            ws.send(Message::Text("TRX:0,false;".into())).ok();
                        }
                        "TRX:0;" => {
                            let _ = ws.send(Message::Text(format!("TRX:0,{keyed};").into()));
                        }
                        "VFO:0,0;" => {
                            let _ = ws.send(Message::Text("VFO:0,0,14105000;".into()));
                        }
                        "AUDIO_STOP:0;" => break,
                        _ => {}
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        seen
    });
    (address, thread)
}

#[test]
fn connect_negotiates_float32_mono_48k_and_starts_audio() {
    let (address, thread) = fake();
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    assert_eq!(client.audio_rate(), Some(48_000));
    assert_eq!(client.server().as_deref(), Some("Fake,2.1"));
    assert!(client.rx_audio().is_some());
    assert!(client.tx_audio().is_some());
    drop(client);
    let seen = thread.join().unwrap();
    assert!(seen.contains(&"AUDIO_START:0;".to_string()));
    assert!(
        seen.contains(&"AUDIO_STOP:0;".to_string()),
        "the fake never read AUDIO_STOP:0;: {seen:?}"
    );
    assert!(!seen.contains(&"VFO:0,0;".to_string()));
}

/// A socket for the observer replays. Reads drain `input` and then report
/// `end`, or end of file when `end` is `None`. The first `write()` fails once
/// with `write_error`, and the first `flush()` once with `flush_error`.
#[derive(Default)]
struct ScriptedStream {
    input: io::Cursor<Vec<u8>>,
    end: Option<io::ErrorKind>,
    write_error: Option<io::ErrorKind>,
    flush_error: Option<io::ErrorKind>,
    writes: usize,
    flushes: usize,
}

impl Read for ScriptedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.input.read(buf)? {
            0 if !buf.is_empty() => self.end.map_or(Ok(0), |kind| Err(kind.into())),
            count => Ok(count),
        }
    }
}

impl Write for ScriptedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.write_error
            .take()
            .map_or(Ok(buf.len()), |kind| Err(kind.into()))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        self.flush_error
            .take()
            .map_or(Ok(()), |kind| Err(kind.into()))
    }
}

/// The masked frames a WebSocket client puts on the wire for `messages`.
fn client_frames(messages: &[Message]) -> Vec<u8> {
    let mut client = WebSocket::from_raw_socket(io::Cursor::new(Vec::new()), Role::Client, None);
    for message in messages {
        client.send(message.clone()).unwrap();
    }
    client.into_inner().into_inner()
}

/// A fake server reading `messages` from the client, whose automatic Pong
/// fails once with `kind` on `write()`, or on `flush()` when `on_flush`.
fn pong_fails(
    messages: &[Message],
    kind: io::ErrorKind,
    on_flush: bool,
) -> WebSocket<FakeTciStream<ScriptedStream>> {
    let stream = ScriptedStream {
        input: io::Cursor::new(client_frames(messages)),
        write_error: (!on_flush).then_some(kind),
        flush_error: on_flush.then_some(kind),
        ..Default::default()
    };
    WebSocket::from_raw_socket(FakeTciStream::new(stream), Role::Server, None)
}

fn ping() -> Message {
    Message::Ping(Default::default())
}

fn audio_stop() -> Message {
    Message::Text("AUDIO_STOP:0;".into())
}

#[test]
fn fake_reads_audio_stop_after_pong_io_fails() {
    for kind in [io::ErrorKind::BrokenPipe, io::ErrorKind::ConnectionReset] {
        for on_flush in [false, true] {
            let case = format!("{kind:?} on {}", if on_flush { "flush" } else { "write" });

            // A plain read returns the Pong error and never reaches the stop.
            let mut strict = pong_fails(&[ping(), audio_stop()], kind, on_flush);
            assert!(matches!(strict.read(), Ok(Message::Ping(_))), "{case}");
            let message = strict.read();
            assert!(
                matches!(&message, Err(WsError::Io(error)) if error.kind() == kind),
                "{case}: {message:?}"
            );

            // The observer reads past the failed Pong to the stop behind it.
            let mut ws = pong_fails(&[ping(), audio_stop()], kind, on_flush);
            assert!(
                matches!(read_observed(&mut ws), Ok(Message::Ping(_))),
                "{case}"
            );
            assert_eq!(ws.get_ref().inner.writes, 0, "{case}");
            let message = read_observed(&mut ws);
            assert!(
                matches!(&message, Ok(Message::Text(text)) if text.as_str() == "AUDIO_STOP:0;"),
                "{case}: {message:?}"
            );
            let socket = &ws.get_ref().inner;
            assert!(socket.writes >= 1, "{case}: the Pong was never written");
            assert!(!on_flush || socket.flushes >= 1, "{case}: never flushed");
            assert!(socket.write_error.is_none() && socket.flush_error.is_none());
            assert!(!ws.get_ref().observing, "{case}");
        }
    }
}

#[test]
fn fake_shutdown_observer_preserves_other_io_errors() {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, PermissionDenied};

    // A read error after the failed Pong still reaches the caller.
    let mut ws = pong_fails(&[ping()], BrokenPipe, false);
    ws.get_mut().inner.end = Some(ConnectionReset);
    assert!(matches!(read_observed(&mut ws), Ok(Message::Ping(_))));
    let message = read_observed(&mut ws);
    assert!(
        matches!(&message, Err(WsError::Io(error)) if error.kind() == ConnectionReset),
        "{message:?}"
    );
    assert_eq!(ws.get_ref().inner.writes, 1);
    assert!(!ws.get_ref().observing);

    // A Pong write or flush error that is not a closed peer still surfaces.
    for on_flush in [false, true] {
        let mut ws = pong_fails(&[ping(), audio_stop()], PermissionDenied, on_flush);
        assert!(matches!(read_observed(&mut ws), Ok(Message::Ping(_))));
        let message = read_observed(&mut ws);
        assert!(
            matches!(&message, Err(WsError::Io(error)) if error.kind() == PermissionDenied),
            "on_flush={on_flush}: {message:?}"
        );
        assert!(!ws.get_ref().observing);
    }

    // Outside an observer read, a direct send reports a closed peer.
    for kind in [BrokenPipe, ConnectionReset] {
        for on_flush in [false, true] {
            let mut ws = pong_fails(&[], kind, on_flush);
            let sent = ws.send(Message::Text("TRX:0,false;".into()));
            assert!(
                matches!(&sent, Err(WsError::Io(error)) if error.kind() == kind),
                "{kind:?} on_flush={on_flush}: {sent:?}"
            );
        }
    }

    // A direct send after an observer read is strict again.
    let mut ws = pong_fails(&[ping(), audio_stop()], BrokenPipe, false);
    assert!(matches!(read_observed(&mut ws), Ok(Message::Ping(_))));
    assert!(matches!(read_observed(&mut ws), Ok(Message::Text(_))));
    ws.get_mut().inner.write_error = Some(BrokenPipe);
    let sent = ws.send(Message::Text("TRX:0,false;".into()));
    assert!(
        matches!(&sent, Err(WsError::Io(error)) if error.kind() == BrokenPipe),
        "{sent:?}"
    );

    // The handshake reports a closed peer too.
    let request = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\n\
                   Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    let stream = ScriptedStream {
        input: io::Cursor::new(request.as_bytes().to_vec()),
        write_error: Some(BrokenPipe),
        ..Default::default()
    };
    let handshake = accept(FakeTciStream::new(stream));
    assert!(matches!(
        handshake,
        Err(HandshakeError::Failure(WsError::Io(error))) if error.kind() == BrokenPipe
    ));
}

#[test]
fn a_send_to_a_departing_client_ignores_only_a_closed_peer() {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, PermissionDenied};

    // A closed peer on the write or the flush counts as sent.
    for kind in [BrokenPipe, ConnectionReset] {
        for on_flush in [false, true] {
            let mut ws = pong_fails(&[], kind, on_flush);
            let sent = send_to_departing_client(&mut ws, Message::Binary(vec![0; 16].into()));
            assert!(sent.is_ok(), "{kind:?} on_flush={on_flush}: {sent:?}");
            let socket = &ws.get_ref().inner;
            assert!(
                socket.write_error.is_none() && socket.flush_error.is_none(),
                "{kind:?} on_flush={on_flush}: the scripted error never fired"
            );
        }
    }

    // Any other write or flush error still reaches the caller.
    for on_flush in [false, true] {
        let mut ws = pong_fails(&[], PermissionDenied, on_flush);
        let sent = send_to_departing_client(&mut ws, Message::Binary(vec![0; 16].into()));
        assert!(
            matches!(&sent, Err(WsError::Io(error)) if error.kind() == PermissionDenied),
            "on_flush={on_flush}: {sent:?}"
        );
    }
}

#[test]
fn fake_shutdown_observer_does_not_invent_audio_stop() {
    for kind in [io::ErrorKind::BrokenPipe, io::ErrorKind::ConnectionReset] {
        for on_flush in [false, true] {
            let case = format!("{kind:?} on {}", if on_flush { "flush" } else { "write" });

            // Ping then Close: the observer yields the Close.
            let mut ws = pong_fails(&[ping(), Message::Close(None)], kind, on_flush);
            assert!(
                matches!(read_observed(&mut ws), Ok(Message::Ping(_))),
                "{case}"
            );
            let message = read_observed(&mut ws);
            assert!(
                matches!(&message, Ok(Message::Close(_))),
                "{case}: {message:?}"
            );
            assert!(ws.get_ref().inner.writes >= 1, "{case}");

            // Ping then end of input: the reset is reported, not a message.
            let mut ws = pong_fails(&[ping()], kind, on_flush);
            assert!(
                matches!(read_observed(&mut ws), Ok(Message::Ping(_))),
                "{case}"
            );
            let message = read_observed(&mut ws);
            assert!(
                matches!(
                    &message,
                    Err(WsError::Protocol(
                        ProtocolError::ResetWithoutClosingHandshake
                    ))
                ),
                "{case}: {message:?}"
            );
        }
    }
}

#[test]
fn connect_with_audio_off_never_starts_audio_and_keys_without_the_tci_source() {
    let (address, thread) = fake();
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    assert_eq!(ptt.query_frequency().unwrap(), 14_105_000);
    ptt.set_ptt(PttState::Tx).unwrap();
    ptt.set_ptt(PttState::Rx).unwrap();
    drop(ptt);
    drop(client);
    let seen = thread.join().unwrap();
    assert!(seen.contains(&"TRX:0,true;".to_string()));
    assert!(!seen.contains(&"AUDIO_START:0;".to_string()));
}

#[test]
fn tx_queue_accounts_every_sample_as_consumed_or_discarded() {
    let mut tx = queue::TxQueue::new(48_000, 2);
    tx.write(&vec![1.0; 10_000], true, true);
    assert_eq!(tx.len(), 10_000);
    let mut sent = vec![0.0; 3_000];
    tx.pop_into(&mut sent, true, 48_000);
    assert!(sent.iter().all(|v| *v == 1.0));
    assert_eq!(tx.consumed + tx.discard(), 10_000);
}

#[test]
fn tx_write_drops_instead_of_blocking_while_down_or_starved() {
    let mut tx = queue::TxQueue::new(48_000, 2);
    let start = std::time::Instant::now();
    tx.write(&vec![1.0; 20_000], false, true);
    assert!(start.elapsed() < Duration::from_millis(50));
    assert_eq!(tx.discard(), 20_000);
}

fn scripted_server(
    reply: &'static str,
    options: TciOptions,
) -> (
    Result<TciClient, anyhow::Error>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        if reply != "no-ready" {
            ws.send(Message::Text("READY;".into())).unwrap();
        }
        loop {
            let Ok(message) = ws.read() else {
                break;
            };
            let Message::Text(text) = message else {
                continue;
            };
            let answer = match text.as_str() {
                "AUDIO_SAMPLERATE;" => {
                    if reply == "24k" {
                        "AUDIO_SAMPLERATE:24000;"
                    } else {
                        "AUDIO_SAMPLERATE:48000;"
                    }
                }
                "AUDIO_STREAM_SAMPLE_TYPE;" => {
                    if reply == "int16" {
                        "AUDIO_STREAM_SAMPLE_TYPE:int16;"
                    } else {
                        "AUDIO_STREAM_SAMPLE_TYPE:float32;"
                    }
                }
                "AUDIO_STREAM_CHANNELS;" => {
                    if reply == "stereo" {
                        "AUDIO_STREAM_CHANNELS:2;"
                    } else {
                        "AUDIO_STREAM_CHANNELS:1;"
                    }
                }
                _ => continue,
            };
            if ws.send(Message::Text(answer.into())).is_err() {
                break;
            }
        }
    });
    (TciClient::connect(&address, options), thread)
}

#[test]
fn connect_fails_when_the_server_sends_no_ready() {
    let (result, thread) = scripted_server(
        "no-ready",
        TciOptions {
            ready_timeout: Duration::from_millis(100),
            ..Default::default()
        },
    );
    assert!(format!("{:#}", result.err().unwrap()).contains("READY"));
    thread.join().unwrap();
}

#[test]
fn connect_fails_on_a_two_channel_or_non_float32_reply() {
    for (reply, expected) in [("stereo", "CHANNELS:2"), ("int16", "SAMPLE_TYPE:int16")] {
        let (result, thread) = scripted_server(reply, TciOptions::default());
        assert!(format!("{:#}", result.err().unwrap()).contains(expected));
        thread.join().unwrap();
    }
}

#[test]
fn a_24_khz_reply_is_accepted_and_reported() {
    let (result, thread) = scripted_server("24k", TciOptions::default());
    let client = result.unwrap();
    assert_eq!(client.audio_rate(), Some(24_000));
    drop(client);
    thread.join().unwrap();
}

fn session<F>(action: F) -> (String, std::thread::JoinHandle<()>)
where
    F: FnOnce(&mut tokio_tungstenite::tungstenite::WebSocket<std::net::TcpStream>) + Send + 'static,
{
    session_with("PROTOCOL:Fake,2.1;TX_ENABLE:0,true;READY;", action)
}

fn session_with<F>(initial: &'static str, action: F) -> (String, std::thread::JoinHandle<()>)
where
    F: FnOnce(&mut tokio_tungstenite::tungstenite::WebSocket<std::net::TcpStream>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        ws.send(Message::Text(initial.into())).unwrap();
        loop {
            let Ok(message) = ws.read() else {
                return;
            };
            let Message::Text(text) = message else {
                continue;
            };
            match text.as_str() {
                "AUDIO_SAMPLERATE;" => {
                    let _ = ws.send(Message::Text("AUDIO_SAMPLERATE:48000;".into()));
                }
                "AUDIO_STREAM_SAMPLE_TYPE;" => {
                    let _ = ws.send(Message::Text("AUDIO_STREAM_SAMPLE_TYPE:float32;".into()));
                }
                "AUDIO_STREAM_CHANNELS;" => {
                    let _ = ws.send(Message::Text("AUDIO_STREAM_CHANNELS:1;".into()));
                }
                "AUDIO_START:0;" => break,
                _ => {}
            }
        }
        action(&mut ws);
    });
    (address, thread)
}

fn header(stream_type: u32, length: u32) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    bytes[8..12].copy_from_slice(&3u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&length.to_le_bytes());
    bytes[24..28].copy_from_slice(&stream_type.to_le_bytes());
    bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
    bytes
}

#[test]
fn invalid_rx_blocks_are_dropped_and_valid_ones_delivered() {
    let (address, thread) = session(|ws| {
        let mut bad = header(1, 2);
        bad.extend_from_slice(&1f32.to_le_bytes());
        let _ = ws.send(Message::Binary(bad.into()));
        let mut good = header(1, 2);
        good.extend_from_slice(&1.25f32.to_le_bytes());
        good.extend_from_slice(&(-2.5f32).to_le_bytes());
        let _ = ws.send(Message::Binary(good.into()));
        std::thread::sleep(Duration::from_millis(200));
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut rx = client.rx_audio().unwrap();
    let mut out = [0.0; 2];
    for _ in 0..20 {
        if rx.read(&mut out).unwrap() == 2 {
            break;
        }
    }
    assert_eq!(out, [1.25, -2.5]);
    drop(rx);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn tx_chrono_with_an_oversized_length_is_ignored() {
    let (address, thread) = session(|ws| {
        let _ = ws.send(Message::Binary(header(3, 4097).into()));
        ws.get_mut()
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        assert!((0..4).all(|_| !matches!(ws.read(), Ok(Message::Binary(_)))));
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    thread.join().unwrap();
    drop(client);
}

#[test]
fn tx_chrono_is_answered_with_silence_until_the_radio_reports_transmit() {
    let (address, thread) = session(|ws| {
        let _ = ws.send(Message::Binary(header(3, 8).into()));
        let bytes = loop {
            match ws.read().unwrap() {
                Message::Binary(bytes) => break bytes,
                _ => continue,
            }
        };
        assert_eq!(&bytes[24..28], &2u32.to_le_bytes());
        assert_eq!(&bytes[64..], &[0; 32]);
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut tx = client.tx_audio().unwrap();
    assert_eq!(tx.write(&[1.0; 8]).unwrap(), 8);
    thread.join().unwrap();
    drop(tx);
    drop(client);
}

#[test]
fn tx_chrono_is_answered_with_queued_audio_once_keyed_and_progress_counts_it() {
    let (address, thread) = session(|ws| {
        loop {
            let Ok(message) = ws.read() else {
                return;
            };
            if let Message::Text(text) = message {
                if text.starts_with("TRX:0,true") {
                    let _ = ws.send(Message::Text("TRX:0,true;".into()));
                    break;
                }
            }
        }
        let _ = ws.send(Message::Binary(header(3, 8).into()));
        let mut got = false;
        for _ in 0..5 {
            if let Ok(Message::Binary(bytes)) = ws.read() {
                assert_eq!(&bytes[24..28], &2u32.to_le_bytes());
                got = bytes[64..]
                    .chunks_exact(4)
                    .any(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()) != 0.0);
                break;
            }
        }
        assert!(got);
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut ptt = client.ptt();
    let mut tx = client.tx_audio().unwrap();
    tx.write(&[1.0; 8]).unwrap();
    ptt.set_ptt(PttState::Tx).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(tx.progress().unwrap().consumed, 8);
    thread.join().unwrap();
    drop(tx);
    drop(ptt);
    drop(client);
}

fn control_session<F>(initial: &'static str, action: F) -> (String, std::thread::JoinHandle<()>)
where
    F: FnOnce(&mut WebSocket<FakeTciStream<TcpStream>>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let mut ws = accept(FakeTciStream::new(stream)).unwrap();
        ws.send(Message::Text(initial.into())).unwrap();
        action(&mut ws);
    });
    (address, thread)
}

#[test]
fn set_ptt_rx_is_an_error_when_the_server_does_not_confirm() {
    let (address, thread) = control_session("READY;TX_ENABLE:0,true;", |ws| {
        ws.get_mut()
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        while ws.read().is_ok() {}
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            reply_timeout: Duration::from_millis(150),
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    assert!(ptt.set_ptt(PttState::Rx).is_err());
    drop(ptt);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn set_ptt_tx_is_refused_while_the_server_reports_tx_enable_false() {
    let (address, thread) = control_session("TX_ENABLE:0,false;READY;", |ws| {
        ws.get_mut()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        while ws.read().is_ok() {}
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    assert!(format!("{:#}", ptt.set_ptt(PttState::Tx).unwrap_err()).contains("TX_ENABLE"));
    drop(ptt);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn query_frequency_reads_vfo_fresh_and_errors_while_down() {
    let (address, thread) = control_session("VFO:0,0,14105000;READY;", |ws| {
        let mut reads = 0;
        loop {
            let Ok(message) = ws.read() else {
                break;
            };
            if let Message::Text(text) = message {
                if text == "VFO:0,0;" {
                    reads += 1;
                    let value = "VFO:0,0,7074000;";
                    let _ = ws.send(Message::Text(value.into()));
                    if reads == 2 {
                        std::thread::sleep(Duration::from_millis(100));
                        break;
                    }
                }
            }
        }
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    assert_eq!(ptt.query_frequency().unwrap(), 7_074_000);
    thread.join().unwrap();
    for _ in 0..20 {
        if !client.link().borrow().connected {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ptt.query_frequency().is_err());
    drop(ptt);
    drop(client);
}

#[test]
fn timed_out_vfo_reply_cannot_answer_the_next_query() {
    use std::net::TcpStream;
    use std::sync::mpsc;
    use std::time::Instant;
    use tokio_tungstenite::tungstenite::{Error, WebSocket};

    fn read_vfo(ws: &mut WebSocket<TcpStream>) -> Result<(), Error> {
        loop {
            if matches!(ws.read()?, Message::Text(text) if text == "VFO:0,0;") {
                return Ok(());
            }
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (done, done_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let open = || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut ws = accept(stream).unwrap();
            ws.send(Message::Text("VFO:0,0,14105000;READY;".into()))
                .unwrap();
            ws
        };
        let mut ws = open();
        read_vfo(&mut ws).unwrap();
        // Withhold the first answer until another VFO query or a disconnect.
        let reply = if read_vfo(&mut ws).is_ok() {
            "VFO:0,0,14105000;"
        } else {
            ws = open();
            read_vfo(&mut ws).unwrap();
            "VFO:0,0,7074000;"
        };
        ws.send(Message::Text(reply.into())).unwrap();
        // Keep the connection up until the caller has consumed the answer.
        let _ = done_rx.recv_timeout(Duration::from_secs(5));
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            reply_timeout: Duration::from_millis(300),
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    let error = ptt.query_frequency().unwrap_err();
    assert!(error.to_string().contains("did not answer VFO"));
    let deadline = Instant::now() + Duration::from_secs(4);
    let hz = loop {
        match ptt.query_frequency() {
            Ok(hz) => break hz,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("frequency query failed after reconnect: {error}"),
        }
    };
    // Read the count before the fake closes its second connection.
    let losses = client.link().borrow().losses;
    done.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(hz, 7_074_000, "a timed-out VFO reply is stale");
    assert_eq!(losses, 1);
}

#[test]
fn a_vfo_timeout_while_keyed_unkeys_before_dropping_the_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        ws.send(Message::Text("TX_ENABLE:0,true;READY;".into()))
            .unwrap();
        let mut seen = Vec::new();
        let mut keyed = false;
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => {
                    let text = text.to_string();
                    seen.push(text.clone());
                    match text.as_str() {
                        "TRX:0,true;" => keyed = true,
                        "TRX:0,false;" => keyed = false,
                        "TRX:0;" => {
                            let _ = ws.send(Message::Text(format!("TRX:0,{keyed};").into()));
                        }
                        // Never answer VFO:0,0; so the read times out.
                        _ => {}
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        seen
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            reply_timeout: Duration::from_millis(300),
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    ptt.set_ptt(PttState::Tx).unwrap();
    assert!(ptt.query_frequency().is_err());
    let seen = thread.join().unwrap();
    drop(client);
    let vfo = seen.iter().position(|t| t == "VFO:0,0;").unwrap();
    assert!(
        seen[vfo..].contains(&"TRX:0,false;".to_string()),
        "the old socket closed without transmit off: {seen:?}"
    );
}

#[test]
fn dropping_the_client_unkeys_if_it_may_be_keyed_and_stops_audio() {
    let (address, thread) = control_session("TX_ENABLE:0,true;READY;", |ws| {
        let mut keyed = false;
        let mut off_seen = false;
        loop {
            let Ok(message) = read_observed(ws) else {
                break;
            };
            if let Message::Text(text) = message {
                if text.starts_with("TRX:0,true") {
                    keyed = true;
                    let _ = ws.send(Message::Text("TRX:0,true;".into()));
                }
                if text == "TRX:0;" {
                    let _ = ws.send(Message::Text(format!("TRX:0,{keyed};").into()));
                }
                if text == "TRX:0,false;" {
                    off_seen = true;
                    break;
                }
            }
        }
        assert!(off_seen);
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    ptt.set_ptt(PttState::Tx).unwrap();
    drop(ptt);
    drop(client);
    thread.join().unwrap();
}

fn reconnect_server(key_before_drop: bool) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        ws.send(Message::Text("TX_ENABLE:0,true;READY;".into()))
            .unwrap();
        let mut keyed = false;
        // The client's heartbeat pings keep reads from timing out, so the
        // first connection ends on a deadline as well.
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() >= Duration::from_secs(3) {
                break;
            }
            let Ok(message) = ws.read() else {
                break;
            };
            if let Message::Text(text) = message {
                if text == "TRX:0;" {
                    let _ = ws.send(Message::Text(format!("TRX:0,{keyed};").into()));
                }
                if text.starts_with("TRX:0,true") {
                    keyed = true;
                    let _ = ws.send(Message::Text("TRX:0,true;".into()));
                }
                if text == "TRX:0,false;" {
                    keyed = false;
                    let _ = ws.send(Message::Text("TRX:0,false;".into()));
                }
                if keyed == key_before_drop && text.starts_with("TRX:0,") {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(80));
        drop(ws);
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        if !key_before_drop {
            ws.send(Message::Text("READY;".into())).unwrap();
        }
        let first = loop {
            let Ok(message) = ws.read() else {
                panic!("no reconnect command");
            };
            if let Message::Text(text) = message {
                break text.to_string();
            }
        };
        if key_before_drop {
            let _ = ws.send(Message::Text("TRX:0,false;READY;".into()));
        }
        std::thread::sleep(Duration::from_millis(100));
        first
    });
    (address, thread)
}

#[test]
fn reconnect_sends_transmit_off_first_when_it_may_have_keyed() {
    let (address, thread) = reconnect_server(true);
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ptt = client.ptt();
    ptt.set_ptt(PttState::Tx).unwrap();
    let first = thread.join().unwrap();
    assert_eq!(first, "TRX:0,false;");
    drop(ptt);
    drop(client);
}

#[test]
fn reconnect_after_a_confirmed_unkey_does_not_send_transmit_off() {
    let (address, thread) = reconnect_server(false);
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let first = thread.join().unwrap();
    assert_ne!(first, "TRX:0,false;");
    drop(client);
}

#[test]
fn link_watch_counts_each_loss() {
    let (address, thread) = reconnect_server(false);
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let watcher = client.link();
    let _ = thread.join().unwrap();
    for _ in 0..100 {
        if watcher.borrow().losses >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(watcher.borrow().losses >= 2);
    drop(client);
}

#[test]
fn an_oversized_message_drops_the_connection_without_buffering_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept(stream).unwrap();
        ws.send(Message::Text("READY;".into())).unwrap();
        // The client drops the connection once it reads past its 64 KiB
        // limit, so this send races the client's reset.
        send_to_departing_client(&mut ws, Message::Binary(vec![0; 1_048_576].into())).unwrap();
        std::thread::sleep(Duration::from_millis(200));
    });
    let client = TciClient::connect(
        &address,
        TciOptions {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let watcher = client.link();
    for _ in 0..100 {
        if watcher.borrow().losses > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(watcher.borrow().losses > 0);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn healthy_full_queue_retains_audio_and_a_new_key_resets_starvation() {
    let mut tx = queue::TxQueue::new(4, 1);
    assert_eq!(tx.write(&[1.0; 6], true, true), 4);
    let mut played = [0.0; 4];
    tx.pop_into(&mut played, true, 4);
    assert_eq!(played, [1.0; 4]);
    std::thread::sleep(Duration::from_millis(1100));
    tx.on_key();
    assert_eq!(tx.write(&[2.0; 2], true, true), 2);
    let mut next = [0.0; 2];
    tx.pop_into(&mut next, true, 4);
    assert_eq!(next, [2.0; 2]);
    assert_eq!(tx.consumed, 6);
    assert_eq!(tx.discard(), 0);
}

#[test]
fn a_refused_key_drops_audio_written_to_a_full_tx_queue_at_once() {
    let (address, thread) = session_with("PROTOCOL:Fake,2.1;TX_ENABLE:0,false;READY;", |ws| {
        while ws.read().is_ok() {}
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut ptt = client.ptt();
    let mut tx = client.tx_audio().unwrap();
    assert!(format!("{:#}", ptt.set_ptt(PttState::Tx).unwrap_err()).contains("TX_ENABLE"));
    // The 2 s queue at 48 kHz holds exactly 96,000 samples; this fills it.
    assert_eq!(tx.write(&vec![1.0; 96_000]).unwrap(), 96_000);
    let start = std::time::Instant::now();
    let accepted = tx.write(&vec![1.0; 4_000]).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(accepted, 4_000, "a refused key must not push back");
    assert!(
        elapsed < Duration::from_millis(50),
        "write took {elapsed:?}"
    );
    assert_eq!(tx.progress().unwrap().consumed, 0);
    assert_eq!(tx.discard().unwrap(), 100_000);
    drop(tx);
    drop(ptt);
    drop(client);
    thread.join().unwrap();
}

#[test]
fn a_full_tx_queue_drops_at_once_while_no_key_is_active() {
    let mut tx = queue::TxQueue::new(4, 1);
    // Never keyed: a full queue accepts and drops further writes.
    assert_eq!(tx.write(&[1.0; 4], true, false), 4);
    assert_eq!(tx.len(), 4);
    assert_eq!(tx.write(&[1.0; 2], true, false), 2);
    assert_eq!(tx.len(), 4);
    assert_eq!(tx.discard(), 6);

    // A key refused straight after a finished job: the last real sample went
    // out 0 s ago, yet the full queue still drops at once.
    tx.on_key();
    assert_eq!(tx.write(&[1.0; 4], true, true), 4);
    let mut played = [0.0; 4];
    tx.pop_into(&mut played, true, 4);
    assert_eq!(played, [1.0; 4]);
    assert_eq!(tx.write(&[2.0; 4], true, false), 4);
    assert_eq!(tx.len(), 4);
    let start = std::time::Instant::now();
    assert_eq!(tx.write(&[2.0; 2], true, false), 2);
    assert!(start.elapsed() < Duration::from_millis(50));
    assert_eq!(tx.len(), 4);

    // A keyed full queue with a recent real send keeps its backpressure.
    assert_eq!(tx.write(&[2.0; 2], true, true), 0);
    assert_eq!(tx.len(), 4);

    // Every accepted sample is consumed or returned by discard().
    assert_eq!(tx.consumed + tx.discard(), 10);
}

#[test]
fn a_keyed_full_tx_queue_pushes_back_then_drops_once_starved_for_1_s() {
    let (address, thread) = session(|ws| {
        while let Ok(message) = ws.read() {
            if let Message::Text(text) = message {
                if text.starts_with("TRX:0,true") || text.as_str() == "TRX:0;" {
                    let _ = ws.send(Message::Text("TRX:0,true;".into()));
                }
            }
        }
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut ptt = client.ptt();
    let mut tx = client.tx_audio().unwrap();
    ptt.set_ptt(PttState::Tx).unwrap();
    // No TX_CHRONO ever arrives, so nothing is sent and the queue fills.
    assert_eq!(tx.write(&vec![1.0; 96_000]).unwrap(), 96_000);
    assert_eq!(tx.write(&vec![1.0; 4_000]).unwrap(), 0);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(tx.write(&vec![1.0; 4_000]).unwrap(), 4_000);
    assert_eq!(tx.progress().unwrap().consumed, 0);
    assert_eq!(tx.discard().unwrap(), 100_000);
    drop(tx);
    drop(ptt);
    drop(client);
    thread.join().unwrap();
}

/// COP-378: the client must not close its socket while the server has sent
/// data it has not read. Linux answers such a close with a reset and drops
/// what the client has not sent yet, which can be its `TRX:0,false;`.
#[test]
fn closing_with_unread_server_data_ends_in_an_orderly_close_not_a_reset() {
    use futures_util::SinkExt;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = WebSocket::from_raw_socket(stream, Role::Server, None);
        // A reply the client has not read when it starts to close.
        ws.send(Message::Text("TRX:0,true;".into())).unwrap();
        let mut seen = Vec::new();
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => seen.push(text.to_string()),
                Ok(Message::Close(_)) => break,
                Ok(_) => {}
                Err(error) => return (seen, Err(format!("read: {error}"))),
            }
        }
        // Send the Close reply tungstenite queued, then see how the TCP
        // connection ends: Ok(0) is the client's FIN, an error its reset.
        // tungstenite reports a server's written Close reply as ConnectionClosed.
        let end = match ws.flush() {
            Ok(()) | Err(WsError::ConnectionClosed) => ws
                .get_mut()
                .read(&mut [0; 16])
                .map_err(|error| format!("end: {error}")),
            Err(error) => Err(format!("flush: {error}")),
        };
        (seen, end)
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        // Start closing only once the server's frame is waiting unread.
        stream.peek(&mut [0; 1]).await.unwrap();
        let mut ws =
            tokio_tungstenite::WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
        ws.send(Message::Text("TRX:0,false;".into())).await.unwrap();
        super::client::close_gracefully(&mut ws).await;
    });
    let (seen, end) = server.join().unwrap();
    assert_eq!(seen, ["TRX:0,false;"]);
    assert_eq!(end, Ok(0), "the client reset the connection");
}

#[test]
fn closing_stops_waiting_for_a_server_that_never_answers_close() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (done, done_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        // Hold the connection open and read nothing, so no Close comes back.
        let _ = done_rx.recv_timeout(Duration::from_secs(5));
        drop(stream);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let elapsed = runtime.block_on(async {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut ws =
            tokio_tungstenite::WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
        let start = std::time::Instant::now();
        super::client::close_gracefully(&mut ws).await;
        start.elapsed()
    });
    done.send(()).unwrap();
    server.join().unwrap();
    assert!(elapsed < Duration::from_secs(2), "closing took {elapsed:?}");
}

/// Answers the commands a keying client sends on its first connection.
fn answer_first_session<S: Read + Write>(ws: &mut WebSocket<S>, text: &str, keyed: &mut bool) {
    let reply = match text {
        "AUDIO_SAMPLERATE;" => Some("AUDIO_SAMPLERATE:48000;".to_string()),
        "AUDIO_STREAM_SAMPLE_TYPE;" => Some("AUDIO_STREAM_SAMPLE_TYPE:float32;".to_string()),
        "AUDIO_STREAM_CHANNELS;" => Some("AUDIO_STREAM_CHANNELS:1;".to_string()),
        "TRX:0;" => Some(format!("TRX:0,{keyed};")),
        "TRX:0,false;" => {
            *keyed = false;
            Some("TRX:0,false;".to_string())
        }
        text if text.starts_with("TRX:0,true") => {
            *keyed = true;
            Some("TRX:0,true;".to_string())
        }
        _ => None,
    };
    if let Some(reply) = reply {
        let _ = ws.send(Message::Text(reply.into()));
    }
}

/// Serves one session until `drop_now` fires, then drops it without a Close.
fn serve_until_dropped(listener: &TcpListener, drop_now: &std::sync::mpsc::Receiver<()>) {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut ws = accept(stream).unwrap();
    ws.send(Message::Text("TX_ENABLE:0,true;READY;".into()))
        .unwrap();
    let mut keyed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while drop_now.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the test never dropped the first session"
        );
        match ws.read() {
            Ok(Message::Text(text)) => answer_first_session(&mut ws, &text, &mut keyed),
            Ok(_) => {}
            Err(WsError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("first session: {error}"),
        }
    }
}

/// What a keyed-loss server saw after the client was told to stop.
struct StopOutcome<T> {
    /// What the handler made of the first connection after the stop.
    last: Option<T>,
    /// Every TCP connection accepted after the stop.
    accepts: usize,
}

/// A server whose first session is dropped on a test signal, which then
/// refuses two reconnects so the client waits out a 1 s backoff. Once
/// `refused` fires, the test stops the client; the first connection after
/// that goes to `last`, and later accepts are only counted (COP-395).
fn keyed_loss_server<T, F>(last: F) -> KeyedLossServer<T>
where
    T: Send + 'static,
    F: FnOnce(TcpStream) -> T + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (drop_tx, drop_rx) = std::sync::mpsc::channel();
    let (refused_tx, refused_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        serve_until_dropped(&listener, &drop_rx);
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            drop(stream);
        }
        refused_tx.send(()).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut last = Some(last);
        let mut outcome = StopOutcome {
            last: None,
            accepts: 0,
        };
        // Long enough for a stop-time dial, and for a wrong second one.
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    outcome.accepts += 1;
                    stream.set_nonblocking(false).unwrap();
                    if let Some(last) = last.take() {
                        outcome.last = Some(last(stream));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(error) => panic!("accept: {error}"),
            }
            if drop_rx.try_recv().is_ok() {
                break;
            }
        }
        outcome
    });
    KeyedLossServer {
        address,
        drop_tx,
        refused: refused_rx,
        thread,
    }
}

/// A running `keyed_loss_server`.
struct KeyedLossServer<T> {
    address: String,
    /// Drops the first session, and later ends the accept loop.
    drop_tx: std::sync::mpsc::Sender<()>,
    /// Fires once two reconnects have been refused.
    refused: std::sync::mpsc::Receiver<()>,
    thread: std::thread::JoinHandle<StopOutcome<T>>,
}

/// Reads a stop-time connection: its text frames, and whether it closed
/// with a Close frame. With `ready`, the server sends `READY;` only after
/// the first text arrives.
fn read_stop_connection(stream: TcpStream, ready: bool) -> (Vec<String>, bool) {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut ws = accept(FakeTciStream::new(stream)).unwrap();
    let mut texts = Vec::new();
    loop {
        match read_observed(&mut ws) {
            Ok(Message::Text(text)) => {
                texts.push(text.to_string());
                if ready && texts.len() == 1 {
                    send_to_departing_client(&mut ws, Message::Text("READY;".into())).unwrap();
                }
            }
            Ok(Message::Close(_)) => {
                let _ = ws.flush();
                return (texts, true);
            }
            Ok(_) => {}
            Err(_) => return (texts, false),
        }
    }
}

/// Keys the radio, confirmed, and then has the server drop the session.
/// Returns once the client has seen the loss and two refused reconnects.
fn key_then_lose(
    client: &TciClient,
    unkey: bool,
    drop_tx: &std::sync::mpsc::Sender<()>,
    refused: &std::sync::mpsc::Receiver<()>,
) {
    let mut ptt = client.ptt();
    ptt.set_ptt(PttState::Tx).unwrap();
    if unkey {
        ptt.set_ptt(PttState::Rx).unwrap();
    }
    let mut link = client.link();
    drop_tx.send(()).unwrap();
    let lost = std::time::Instant::now() + Duration::from_secs(5);
    while link.borrow_and_update().losses == 0 {
        assert!(
            std::time::Instant::now() < lost,
            "the client never lost the link"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    refused
        .recv_timeout(Duration::from_secs(5))
        .expect("the client never retried twice");
}

fn control_options() -> TciOptions {
    TciOptions {
        audio: false,
        ..Default::default()
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Waits for the socket task to end: every link sender is then gone.
fn wait_for_worker(watcher: &mut tokio::sync::watch::Receiver<TciLink>) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        if watcher.has_changed().is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// COP-395 AC1: a stop during keyed reconnect backoff opens one connection
/// that only unkeys, repeating it after an early `READY;`, then closes.
#[test]
fn stopping_during_keyed_backoff_makes_one_unkey_connection() {
    // An explicit shutdown while a PTT adapter still holds the session, to a
    // server that sends READY; once it has the first unkey.
    let KeyedLossServer {
        address,
        drop_tx,
        refused,
        thread: server,
    } = keyed_loss_server(|stream| read_stop_connection(stream, true));
    let client = TciClient::connect(&address, control_options()).unwrap();
    let ptt = client.ptt();
    key_then_lose(&client, false, &drop_tx, &refused);
    let started = std::time::Instant::now();
    runtime().block_on(client.shutdown());
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "shutdown took {elapsed:?}"
    );
    assert!(!client.link().borrow().connected);
    assert!(client.ptt().get_ptt().is_err());
    drop((ptt, client));
    std::thread::sleep(Duration::from_millis(500));
    drop_tx.send(()).unwrap();
    let outcome = server.join().unwrap();
    let (texts, closed) = outcome.last.expect("no stop-time connection");
    assert_eq!(texts, ["TRX:0,false;", "TRX:0,false;"]);
    assert!(closed, "the stop-time connection ended without a Close");
    assert_eq!(outcome.accepts, 1);

    // The last handle dropped, to a server that never sends READY;.
    let KeyedLossServer {
        address,
        drop_tx,
        refused,
        thread: server,
    } = keyed_loss_server(|stream| read_stop_connection(stream, false));
    let client = TciClient::connect(&address, control_options()).unwrap();
    let mut watcher = client.link();
    key_then_lose(&client, false, &drop_tx, &refused);
    drop(client);
    assert!(wait_for_worker(&mut watcher), "the socket task never ended");
    std::thread::sleep(Duration::from_millis(500));
    drop_tx.send(()).unwrap();
    let outcome = server.join().unwrap();
    let (texts, closed) = outcome.last.expect("no stop-time connection");
    assert_eq!(texts, ["TRX:0,false;"]);
    assert!(closed, "the stop-time connection ended without a Close");
    assert_eq!(outcome.accepts, 1);
}

/// COP-395 AC2: a server that accepts TCP and never answers the upgrade
/// costs the stop one connect time-out, not a full negotiation.
#[test]
fn stopping_during_keyed_backoff_bounds_a_stalled_upgrade() {
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let KeyedLossServer {
        address,
        drop_tx,
        refused,
        thread: server,
    } = keyed_loss_server(move |stream| {
        // Hold the connection open without answering the upgrade.
        let _ = hold_rx.recv_timeout(Duration::from_secs(5));
        drop(stream);
    });
    let options = TciOptions {
        connect_timeout: Duration::from_millis(300),
        ..control_options()
    };
    let client = TciClient::connect(&address, options).unwrap();
    let mut watcher = client.link();
    key_then_lose(&client, false, &drop_tx, &refused);
    let started = std::time::Instant::now();
    runtime().block_on(client.shutdown());
    let elapsed = started.elapsed();
    drop(client);
    assert!(wait_for_worker(&mut watcher), "the socket task never ended");
    hold_tx.send(()).unwrap();
    assert!(
        elapsed < Duration::from_millis(1500),
        "a stalled upgrade held the stop for {elapsed:?}"
    );
    std::thread::sleep(Duration::from_millis(500));
    drop_tx.send(()).unwrap();
    let outcome = server.join().unwrap();
    assert!(outcome.last.is_some(), "no stop-time connection");
    assert_eq!(outcome.accepts, 1);
}

/// COP-395 AC3: after a confirmed unkey, a stop during backoff dials nobody.
#[test]
fn stopping_during_confirmed_unkey_backoff_skips_the_dial() {
    let KeyedLossServer {
        address,
        drop_tx,
        refused,
        thread: server,
    } = keyed_loss_server(|_stream| ());
    let client = TciClient::connect(&address, control_options()).unwrap();
    let mut watcher = client.link();
    key_then_lose(&client, true, &drop_tx, &refused);
    let started = std::time::Instant::now();
    runtime().block_on(client.shutdown());
    let elapsed = started.elapsed();
    drop(client);
    assert!(wait_for_worker(&mut watcher), "the socket task never ended");
    assert!(
        elapsed < Duration::from_secs(1),
        "shutdown took {elapsed:?}"
    );
    std::thread::sleep(Duration::from_millis(500));
    drop_tx.send(()).unwrap();
    let outcome = server.join().unwrap();
    assert_eq!(outcome.accepts, 0);
}

/// COP-395 AC5: a keyed reconnect that has sent its unkeys and then fails on
/// an unsupported audio rate closes with a Close frame rather than dropping
/// a socket with unread data, which Linux answers with a reset.
#[test]
fn failed_keyed_reconnect_closes_after_sending_unkey() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (drop_tx, drop_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        serve_until_dropped(&listener, &drop_rx);
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(FakeTciStream::new(stream)).unwrap();
        let mut seen = Vec::new();
        let mut next_text = |ws: &mut WebSocket<FakeTciStream<TcpStream>>| loop {
            match read_observed(ws) {
                Ok(Message::Text(text)) => {
                    seen.push(text.to_string());
                    return text.to_string();
                }
                Ok(_) => {}
                Err(error) => panic!("reconnect: {error}"),
            }
        };
        assert_eq!(next_text(&mut ws), "TRX:0,false;");
        ws.send(Message::Text("READY;".into())).unwrap();
        assert_eq!(next_text(&mut ws), "TRX:0,false;");
        while next_text(&mut ws) != "AUDIO_SAMPLERATE;" {}
        ws.send(Message::Text("AUDIO_SAMPLERATE:96000;".into()))
            .unwrap();
        // Data the client will not read before it gives up on this socket.
        send_to_departing_client(&mut ws, Message::Text("TX_ENABLE:0,true;".into())).unwrap();
        let end = loop {
            match read_observed(&mut ws) {
                Ok(Message::Close(_)) => {
                    let _ = ws.flush();
                    break Ok(());
                }
                Ok(_) => {}
                Err(error) => break Err(error.to_string()),
            }
        };
        (seen, end)
    });
    let client = TciClient::connect(&address, TciOptions::default()).unwrap();
    let mut ptt = client.ptt();
    ptt.set_ptt(PttState::Tx).unwrap();
    drop_tx.send(()).unwrap();
    let (seen, end) = server.join().unwrap();
    drop(ptt);
    drop(client);
    assert_eq!(seen[..2], ["TRX:0,false;", "TRX:0,false;"]);
    assert_eq!(end, Ok(()), "the failed reconnect dropped its socket");
}
