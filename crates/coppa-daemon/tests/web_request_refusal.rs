//! COP-269: a web page in the operator's own browser must not reach coppad's
//! host ports. A page can send a no-CORS `POST` to any loopback port, and
//! before COP-269 coppad read its request line, headers and body as host
//! traffic: a body of `TUNE 1\r` keyed the transmitter.
//!
//! Each test drives the real `coppad` binary, with rigctld PTT on a
//! recording fake, and sends the bytes a browser sends. It then checks that
//! coppad closed the connection, logged one `Refused a web request` line and
//! never keyed the rig, and that a well-formed host request still works.
//!
//! Every test starts its own coppad, which binds every port on port 0, and
//! reads the ports it got from its log (COP-208, wiki `daemon-test-ports`).
//! A negative check first waits for the positive signals (the socket closed,
//! the refusal logged), and only then watches the rig for a quiet window
//! (wiki `daemon-test-quiet-windows`).
//!
//! Unix only, like `ptt_release.rs`, and skipped with `cpal-backend`: that
//! build opens the host's default audio device, and on a machine without one
//! nothing ever keys, so a "never keyed" assertion could not fail. CI runs
//! these in the `no-audio` group (`tools/ci/run-full-tests.sh`).
// COP-142: the std-clock ban in clippy.toml targets event_loop only.
#![allow(clippy::disallowed_methods)]
#![cfg(all(unix, not(feature = "cpal-backend")))]

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use coppa_host::kiss::kiss_encode_data;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

mod support;
use support::{connect, stays_false, wait_until, Daemon, FakeRigctld};

/// How long coppad may take to log `Daemon ready`. Generous: debug builds
/// of several daemons start in parallel.
const READY_DEADLINE: Duration = Duration::from_secs(30);
/// How long a refused connection may take to close, a reply to arrive or a
/// log line to appear.
const DEADLINE: Duration = Duration::from_secs(5);
/// How long the rig must stay unkeyed, and the callsign unchanged, once a
/// refusal is logged.
const QUIET: Duration = Duration::from_secs(2);
/// How long a host's transmission may take to key and release PTT.
const KEY_DEADLINE: Duration = Duration::from_secs(30);

/// A valid `[host] websocket_token` (32 hex digits).
const WS_TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// The callsign coppad starts with.
const CALLSIGN: &str = "W1AW";

/// The warning the web guard logs once per refused connection.
const REFUSED: &str = "Refused a web request; closing the connection";
/// The VARA command port's 4,096-byte line limit warning. A refused request
/// must never get far enough to trip it.
const OVER_LONG: &str = "VARA command client sent an over-long line";

const ARDOP_LISTENING: &str = "ARDOP TNC host interface listening";
const KISS_LISTENING: &str = "KISS datagram interface listening";
const WS_LISTENING: &str = "WebSocket server listening";

// ---------------------------------------------------------------------------
// The station under test
// ---------------------------------------------------------------------------

/// coppad's config: rigctld PTT on `rig` with no guardian and no pre-delay,
/// every host port on port 0, and sessionless TX on, so any host data that
/// got through would be transmitted.
fn coppad_config(rig: &FakeRigctld) -> String {
    format!(
        "[radio]\n\
         ptt_method = \"rigctld\"\n\
         rigctld_address = \"{rig}\"\n\
         ptt_guardian = false\n\
         ptt_pre_delay_ms = 0\n\
         \n\
         [host]\n\
         vara_enabled = true\n\
         vara_command_port = 0\n\
         vara_data_port = 0\n\
         ardop_enabled = true\n\
         ardop_command_port = 0\n\
         ardop_data_port = 0\n\
         kiss_enabled = true\n\
         kiss_port = 0\n\
         websocket_enabled = true\n\
         websocket_port = 0\n\
         websocket_token = \"{WS_TOKEN}\"\n\
         sessionless_tx_enabled = true\n\
         \n\
         [engine]\n\
         callsign = \"{CALLSIGN}\"\n",
        rig = rig.address()
    )
}

/// A running coppad, its fake rigctld and the ports coppad bound.
struct Station {
    /// Declared first, so coppad is killed before its rig stops.
    daemon: Daemon,
    rig: FakeRigctld,
    vara_command: u16,
    vara_data: u16,
    ardop_command: u16,
    ardop_data: u16,
    kiss: u16,
    websocket: u16,
}

impl Station {
    fn start(tag: &str) -> Self {
        let rig = FakeRigctld::start();
        let mut daemon = Daemon::start(tag, &coppad_config(&rig), READY_DEADLINE);
        for marker in [ARDOP_LISTENING, KISS_LISTENING, WS_LISTENING] {
            daemon.wait_for_log(marker, DEADLINE);
        }
        let output = daemon.output();
        let (vara_command, vara_data) = daemon.vara_ports();
        Self {
            vara_command,
            vara_data,
            ardop_command: port_after(&output, ARDOP_LISTENING, "command_addr="),
            ardop_data: port_after(&output, ARDOP_LISTENING, "data_addr="),
            kiss: port_after(&output, KISS_LISTENING, "addr="),
            websocket: port_after(&output, WS_LISTENING, "addr="),
            daemon,
            rig,
        }
    }

    /// Every PTT command (`T 0`/`T 1`) coppad sent the rig, in order within
    /// each rigctld connection.
    fn ptt_commands(&self) -> Vec<String> {
        (0..self.rig.connections())
            .flat_map(|conn| self.rig.ptt_commands(conn))
            .collect()
    }

    /// Whether coppad has ever keyed the rig.
    fn keyed(&self) -> bool {
        self.ptt_commands().iter().any(|command| command == "T 1")
    }

    /// The log lines that record a refused web request.
    fn refusals(&self) -> Vec<String> {
        self.daemon
            .output()
            .lines()
            .filter(|line| line.contains(REFUSED))
            .map(str::to_owned)
            .collect()
    }

    /// A WebSocket client on coppad's port, for its `status` replies.
    fn status_client(&self) -> StatusClient {
        StatusClient::connect(self.websocket)
    }
}

/// The port of the `key` address (`command_addr=`, `addr=`, ...) on the
/// first line of `output` that holds `marker`. Panics with `output` if the
/// line or the field is missing, or the address is not a bound loopback
/// port.
fn port_after(output: &str, marker: &str, key: &str) -> u16 {
    let line = output
        .lines()
        .find(|line| line.contains(marker))
        .unwrap_or_else(|| panic!("coppad did not log {marker:?}\n{output}"));
    let value = line
        .split_whitespace()
        .find_map(|field| field.strip_prefix(key))
        .unwrap_or_else(|| panic!("no {key} field in {line:?}\n{output}"));
    let addr: SocketAddr = value
        .parse()
        .unwrap_or_else(|e| panic!("{key}{value} is not an address ({e})\n{output}"));
    assert!(
        addr.ip().is_loopback() && addr.port() != 0,
        "{key}{addr} is not a bound loopback port\n{output}"
    );
    addr.port()
}

// ---------------------------------------------------------------------------
// The web page, and host clients
// ---------------------------------------------------------------------------

/// The bytes a browser sends for a no-CORS `fetch(url, {method: "POST",
/// body})` from `http://evil.example`.
fn web_post(target: &str, body: &[u8]) -> Vec<u8> {
    let mut request = format!(
        "POST {target} HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: text/plain\r\n\
         Origin: http://evil.example\r\n\
         Content-Length: {}\r\n\
         \r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

/// Write `request` in one go, as a browser does. coppad closes a refused
/// socket after its first bytes, so the rest of a long write can fail with
/// a reset or a broken pipe. That is expected: what counts is what coppad
/// does next.
fn send_web_request(stream: &mut TcpStream, request: &[u8]) {
    stream
        .set_write_timeout(Some(DEADLINE))
        .expect("set write timeout");
    match stream.write_all(request) {
        Ok(()) => {}
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ) => {}
        Err(e) => panic!("sending the web request failed: {e}"),
    }
}

/// Read until coppad closes `stream`, and return what it sent. Closed means
/// a read of 0 bytes or a reset: coppad drops a refused socket with the
/// request still unread, which can send a reset. Panics if the connection
/// is still open after [`DEADLINE`].
fn read_until_closed(stream: &mut TcpStream, what: &str) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "{what}: the connection is still open after {DEADLINE:?}; coppad sent {:?}",
            String::from_utf8_lossy(&got)
        );
        stream
            .set_read_timeout(Some(left))
            .expect("set read timeout");
        match stream.read(&mut buf) {
            Ok(0) => return got,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) =>
            {
                return got
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(e) => panic!("{what}: read failed: {e}"),
        }
    }
}

/// Read one `\r`-terminated line from a VARA command connection within
/// `timeout`. Panics if the connection closes or the line does not end in
/// time.
fn read_line(stream: &mut TcpStream, timeout: Duration, what: &str) -> String {
    let deadline = Instant::now() + timeout;
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "{what}: no complete line within {timeout:?}; got {:?}",
            String::from_utf8_lossy(&line)
        );
        stream
            .set_read_timeout(Some(left))
            .expect("set read timeout");
        match stream.read(&mut byte) {
            Ok(0) => panic!(
                "{what}: the connection closed after {:?}",
                String::from_utf8_lossy(&line)
            ),
            Ok(_) => {
                line.push(byte[0]);
                if byte[0] == b'\r' {
                    return String::from_utf8_lossy(&line).into_owned();
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(e) => panic!("{what}: read failed: {e}"),
        }
    }
}

/// The line the VARA command port greets a client with, and its `VERSION`
/// reply.
fn version_line() -> String {
    format!("VERSION Coppa {}\r", env!("CARGO_PKG_VERSION"))
}

/// Connect to the VARA command port and read its greeting.
fn vara_command_client(station: &Station, what: &str) -> TcpStream {
    let mut stream = connect(station.vara_command);
    assert_eq!(
        read_line(&mut stream, DEADLINE, what),
        version_line(),
        "{what}: wrong greeting"
    );
    stream
}

/// A WebSocket client that asks coppad for its `status` reply.
struct StatusClient {
    socket: WebSocket<TcpStream>,
    next_id: u64,
}

impl StatusClient {
    /// Open the WebSocket with the token in the query, as a script does (no
    /// `Origin`, so only the token is checked).
    fn connect(port: u16) -> Self {
        let stream = connect(port);
        stream
            .set_read_timeout(Some(DEADLINE))
            .expect("set WebSocket read timeout");
        stream
            .set_write_timeout(Some(DEADLINE))
            .expect("set WebSocket write timeout");
        let url = format!("ws://127.0.0.1:{port}/?token={WS_TOKEN}");
        let (socket, _) = tungstenite::client(url.as_str(), stream)
            .unwrap_or_else(|e| panic!("WebSocket handshake failed: {e}"));
        Self { socket, next_id: 0 }
    }

    /// The `mycall` field of a fresh `status` reply.
    fn mycall(&mut self) -> serde_json::Value {
        self.next_id += 1;
        let id = self.next_id;
        self.socket
            .send(Message::text(format!(r#"{{"type":"status","id":{id}}}"#)))
            .expect("send the status request");
        let deadline = Instant::now() + DEADLINE;
        loop {
            assert!(
                Instant::now() < deadline,
                "no status reply {id} within {DEADLINE:?}"
            );
            let message = self.socket.read().expect("read a WebSocket message");
            let Message::Text(text) = message else {
                continue;
            };
            let value: serde_json::Value =
                serde_json::from_str(text.as_str()).expect("WebSocket message is JSON");
            if value["type"] == "status" && value["id"] == id {
                return value["mycall"].clone();
            }
        }
    }
}

/// Check that a refusal log line names `port` and `kind`, gives the peer's
/// loopback address and holds none of `request_bytes`.
fn assert_refusal_line(line: &str, port: &str, request_bytes: &[&str]) {
    assert!(line.contains(&format!("port=\"{port}\"")), "{line}");
    assert!(line.contains("kind=\"HTTP\""), "{line}");
    assert!(line.contains("peer=127.0.0.1:"), "{line}");
    for bytes in request_bytes {
        assert!(
            !line.contains(bytes),
            "the refusal line leaks request bytes {bytes:?}: {line}"
        );
    }
}

// ---------------------------------------------------------------------------
// AC1 to AC4
// ---------------------------------------------------------------------------

/// AC1 (ticket scenario 1): a web page posts `TUNE 1` to the VARA command
/// port. coppad sends only its greeting, closes the connection, logs one
/// refusal and never keys the rig. A host that sends `TUNE 1` itself still
/// keys it.
#[test]
fn web_post_to_the_command_port_never_keys_ptt() {
    let mut station = Station::start("web-tune");

    let mut page = vara_command_client(&station, "web page greeting");
    send_web_request(&mut page, &web_post("/", b"TUNE 1\r"));
    let reply = read_until_closed(&mut page, "web POST to the VARA command port");
    assert!(
        reply.is_empty(),
        "coppad answered the web request with {:?}",
        String::from_utf8_lossy(&reply)
    );

    station.daemon.wait_for_count(REFUSED, 1, DEADLINE);
    assert!(
        stays_false(QUIET, || station.keyed()),
        "a web page keyed the rig: {:?}\n{}",
        station.ptt_commands(),
        station.daemon.output()
    );
    let refusals = station.refusals();
    assert_eq!(refusals.len(), 1, "{refusals:#?}");
    assert_refusal_line(
        &refusals[0],
        "VARA command",
        &["evil.example", "TUNE", "HTTP/1.1", "text/plain"],
    );

    // Control: the same command from a host keys the rig, exactly once.
    let mut host = vara_command_client(&station, "host greeting");
    host.write_all(b"TUNE 1\r").expect("send TUNE 1");
    assert!(
        wait_until(KEY_DEADLINE, || station.keyed()),
        "TUNE 1 from a host did not key the rig\n{}",
        station.daemon.output()
    );
    assert!(
        wait_until(KEY_DEADLINE, || station
            .ptt_commands()
            .last()
            .is_some_and(|command| command == "T 0")),
        "the rig was not released after TUNE 1: {:?}",
        station.ptt_commands()
    );
    let commands = station.ptt_commands();
    assert_eq!(
        commands.iter().filter(|command| *command == "T 1").count(),
        1,
        "{commands:?}"
    );
    assert_eq!(station.refusals().len(), 1, "{:#?}", station.refusals());
}

/// AC2 (ticket scenario 2): a `POST` with a 16,000-character request target
/// and the body `MYCALL N0CALL\r` is refused by the web check, not by the
/// 4,096-byte line limit, and the callsign stays `W1AW`. So is a
/// 3,000-character target, which fits under the line limit. A host that
/// sends `MYCALL N0CALL\r` itself still changes the callsign.
#[test]
fn long_path_post_never_changes_the_callsign() {
    let mut station = Station::start("web-mycall");
    let mut status = station.status_client();
    assert!(
        wait_until(DEADLINE, || status.mycall() == CALLSIGN),
        "coppad did not start as {CALLSIGN}: {}",
        status.mycall()
    );

    for (refused_before, target_len) in [16_000usize, 3_000].into_iter().enumerate() {
        let target = format!("/{}", "a".repeat(target_len - 1));
        assert_eq!(target.len(), target_len);
        let what = format!("web POST with a {target_len}-character target");

        let mut page = vara_command_client(&station, &what);
        send_web_request(&mut page, &web_post(&target, b"MYCALL N0CALL\r"));
        let reply = read_until_closed(&mut page, &what);
        assert!(
            reply.is_empty(),
            "{what}: coppad answered with {:?}",
            String::from_utf8_lossy(&reply)
        );

        station
            .daemon
            .wait_for_count(REFUSED, refused_before + 1, DEADLINE);
        assert!(
            stays_false(QUIET, || status.mycall() != CALLSIGN),
            "{what}: the callsign changed to {}",
            status.mycall()
        );
        let refusals = station.refusals();
        assert_eq!(refusals.len(), refused_before + 1, "{what}: {refusals:#?}");
        assert_refusal_line(
            refusals.last().expect("a refusal line"),
            "VARA command",
            &["MYCALL", "N0CALL", "aaaaaaaa", "evil.example"],
        );
        let output = station.daemon.output();
        assert!(
            !output.contains(OVER_LONG),
            "{what}: the line limit closed the connection, not the web check\n{output}"
        );
    }

    // Control: the same command from a host changes the callsign.
    let mut host = vara_command_client(&station, "host greeting");
    host.write_all(b"MYCALL N0CALL\r").expect("send MYCALL");
    assert_eq!(read_line(&mut host, DEADLINE, "MYCALL reply"), "OK\r");
    assert!(
        wait_until(DEADLINE, || status.mycall() == "N0CALL"),
        "MYCALL N0CALL from a host did not change the callsign: {}",
        status.mycall()
    );
    assert_eq!(station.refusals().len(), 2, "{:#?}", station.refusals());
}

/// AC3 (ticket scenario 3): web `POST`s whose bodies are valid host traffic
/// for the VARA data, ARDOP command, ARDOP data and KISS ports are each
/// refused and closed, and nothing is transmitted. A well-formed KISS frame
/// from a host afterwards is transmitted.
#[test]
fn web_posts_to_the_other_host_ports_transmit_nothing() {
    let mut station = Station::start("web-ports");

    // Each body is traffic the port would act on. With sessionless TX on,
    // VARA and ARDOP data would be transmitted. ARDOP `SENDID` transmits an
    // ID frame, and `MYCALL` logs `Local callsign set by MYCALL`. The ARDOP
    // data body is long enough to complete the 20,559-byte frame that `PO`
    // (0x504F) announces. The KISS body is a whole data frame, which the
    // decoder finds after the headers.
    let posts: [(&str, u16, Vec<u8>); 4] = [
        (
            "VARA data",
            station.vara_data,
            b"hello from a web page".to_vec(),
        ),
        (
            "ARDOP command",
            station.ardop_command,
            b"MYCALL K1ABC\rSENDID\r".to_vec(),
        ),
        ("ARDOP data", station.ardop_data, vec![b'x'; 21_000]),
        ("KISS", station.kiss, kiss_encode_data(b"web-page-datagram")),
    ];
    for (refused_before, (port, number, body)) in posts.iter().enumerate() {
        let what = format!("web POST to the {port} port");
        let mut page = connect(*number);
        send_web_request(&mut page, &web_post("/", body));
        read_until_closed(&mut page, &what);
        station
            .daemon
            .wait_for_count(REFUSED, refused_before + 1, DEADLINE);
        let refusals = station.refusals();
        assert_eq!(refusals.len(), refused_before + 1, "{what}: {refusals:#?}");
        assert_refusal_line(
            refusals.last().expect("a refusal line"),
            port,
            &["evil.example", "HTTP/1.1"],
        );
    }

    assert!(
        stays_false(QUIET, || station.keyed()),
        "a web page keyed the rig: {:?}\n{}",
        station.ptt_commands(),
        station.daemon.output()
    );
    let output = station.daemon.output();
    for needle in ["Sending KISS datagram", "Local callsign set by MYCALL"] {
        assert!(
            !output.contains(needle),
            "a web request reached the modem ({needle:?})\n{output}"
        );
    }
    let refusals = station.refusals();
    assert_eq!(refusals.len(), 4, "{refusals:#?}");
    for (port, _, _) in &posts {
        let label = format!("port=\"{port}\"");
        assert_eq!(
            refusals.iter().filter(|line| line.contains(&label)).count(),
            1,
            "{port}: {refusals:#?}"
        );
    }

    // Control: a well-formed KISS frame from a host is transmitted.
    let mut host = connect(station.kiss);
    host.write_all(&kiss_encode_data(b"host-datagram"))
        .expect("send a KISS frame");
    station
        .daemon
        .wait_for_log("Sending KISS datagram", KEY_DEADLINE);
    assert!(
        wait_until(KEY_DEADLINE, || station.keyed()),
        "the host's KISS frame did not key the rig\n{}",
        station.daemon.output()
    );
    assert_eq!(station.refusals().len(), 4, "{:#?}", station.refusals());
}

/// AC4 (ticket scenario 4): a host that connects and stays silent is not
/// mistaken for a web page. It gets the greeting within 2 s, and after 10 s
/// of silence `VERSION\r` still gets its reply on the same open connection.
#[test]
fn silent_host_gets_greeting_and_version_reply() {
    let station = Station::start("silent-host");

    let mut host = connect(station.vara_command);
    assert_eq!(
        read_line(&mut host, Duration::from_secs(2), "greeting"),
        version_line()
    );
    thread::sleep(Duration::from_secs(10));
    host.write_all(b"VERSION\r").expect("send VERSION");
    assert_eq!(
        read_line(&mut host, DEADLINE, "VERSION reply"),
        version_line()
    );

    // Still open: a short read times out rather than seeing the end.
    host.set_read_timeout(Some(Duration::from_millis(500)))
        .expect("set read timeout");
    let mut buf = [0u8; 64];
    match host.read(&mut buf) {
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        Ok(0) => panic!("coppad closed the silent host's connection"),
        Ok(n) => panic!(
            "coppad sent unexpected bytes {:?}",
            String::from_utf8_lossy(&buf[..n])
        ),
        Err(e) => panic!("the silent host's connection failed: {e}"),
    }
    let refusals = station.refusals();
    assert!(
        refusals.is_empty(),
        "a silent host was refused: {refusals:#?}"
    );
}
