//! COP-273: the library `Link` (`coppa_engine::link`) against coppad's event
//! loop, joined by a clean simulated cable on one paused tokio clock. Both
//! ends run HF_STANDARD (level 2, compression on) with a 500 ms turnaround.
//!
//! Every failure message starts with the direction whose transfer broke,
//! `link to coppad:` or `coppad to link:`, so a one-sided wire change names
//! its side (`docs/testing/link-interop.md`). The tests move data one
//! direction at a time: two hosts writing at the same moment stall the
//! stop-and-wait session (`docs/LIMITATIONS.md`, COP-38 bullet).

mod vara_loop;

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use coppa_daemon::config::{DaemonConfig, FadeProtection};
use coppa_engine::{
    CoppaCore, DisconnectReason, EngineConfig, Link, LinkConfig, LinkEvent, LinkPhyMode, LinkState,
    HF_STANDARD,
};
use coppa_protocol::mac::{MacFrameType, MacPdu};
use coppa_protocol::session::LinkCapabilities;
use tokio::io::AsyncReadExt;
use vara_loop::*;

const DAEMON: &str = "N0GW";
const LIB: &str = "N1LIB";
/// Long enough for 2,048 bytes one way (about 81 s of virtual time).
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(300);

/// The transfer a failure belongs to.
#[derive(Clone, Copy, Debug)]
enum Direction {
    LinkToCoppad,
    CoppadToLink,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Direction::LinkToCoppad => "link to coppad",
            Direction::CoppadToLink => "coppad to link",
        })
    }
}

/// coppad's clock (`event_loop::clock_now`): tokio's, so the paused runtime
/// moves both ends' timers together.
fn clock_now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

/// A Link set up like the coppad it talks to: same profile (band, level,
/// compression) and same turnaround.
fn link_config(robust_floor: bool) -> LinkConfig {
    let mut config = LinkConfig::new(LIB);
    config.engine = EngineConfig::from_profile(&HF_STANDARD);
    config.robust_floor = robust_floor;
    assert_eq!(
        config.turnaround,
        Duration::from_millis(DaemonConfig::default().radio.turnaround_ms),
        "the Link and coppad must use the same turnaround"
    );
    config
}

/// `len` bytes: the first half xorshift noise (incompressible, so several
/// segments), the second half repeated text (compressible, so compressed
/// frames cross the cable).
fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    let mut out: Vec<u8> = (0..len / 2)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    out.extend(b"COPPA LINK INTEROP ".iter().cycle().take(len - len / 2));
    out
}

/// One decoded handshake frame: who keyed it, its type and its capabilities.
#[derive(Clone, Debug)]
struct HandshakeFrame {
    from: &'static str,
    kind: MacFrameType,
    caps: LinkCapabilities,
}

/// Passive decoders on both directions of the cable, kept until the
/// handshake's CONNECT_CFM has been heard.
struct HandshakeTap {
    from_coppad: CoppaCore,
    from_link: CoppaCore,
}

impl HandshakeTap {
    fn new() -> Self {
        Self {
            from_coppad: CoppaCore::with_config(EngineConfig::from_profile(&HF_STANDARD)),
            from_link: CoppaCore::with_config(EngineConfig::from_profile(&HF_STANDARD)),
        }
    }

    fn push(&mut self, from_coppad: &[f32], from_link: &[f32], out: &mut Vec<HandshakeFrame>) {
        for (from, core, samples) in [
            ("coppad", &mut self.from_coppad, from_coppad),
            ("link", &mut self.from_link, from_link),
        ] {
            for frame in core.push_samples(samples) {
                let Ok(bytes) = frame.payload else { continue };
                let Ok(pdu) = MacPdu::from_bytes(&bytes) else {
                    continue;
                };
                if matches!(
                    pdu.frame_type,
                    MacFrameType::ConnectReq | MacFrameType::ConnectAck | MacFrameType::ConnectCfm
                ) {
                    out.push(HandshakeFrame {
                        from,
                        kind: pdu.frame_type,
                        caps: LinkCapabilities::from_bytes(&pdu.payload).unwrap(),
                    });
                }
            }
        }
    }
}

/// The library station: its Link and everything the cable task saw it do.
struct LinkEnd {
    link: Link,
    events: Vec<LinkEvent>,
    received: Vec<u8>,
    /// The Link's (tx, rx) waveforms the first time either was the floor.
    floor: Option<(Option<LinkPhyMode>, Option<LinkPhyMode>)>,
    tap: Option<HandshakeTap>,
    handshake: Vec<HandshakeFrame>,
}

type End = Rc<RefCell<LinkEnd>>;

fn link_end(robust_floor: bool, tap: bool) -> End {
    Rc::new(RefCell::new(LinkEnd {
        link: Link::new(link_config(robust_floor)).unwrap(),
        events: Vec::new(),
        received: Vec::new(),
        floor: None,
        tap: tap.then(HandshakeTap::new),
        handshake: Vec::new(),
    }))
}

/// Join `station`'s audio to the Link for the rest of the test: every 20 ms
/// the Link hears 960 samples of coppad's output and plays 960 samples into
/// coppad's input, silenced while coppad is keyed (half duplex).
fn spawn_link_cable(station: &Station, mut audio: StationAudio, end: End) {
    let keyed = station.keyed.clone();
    tokio::task::spawn_local(async move {
        let mut tick = tokio::time::interval(CABLE_TICK);
        let mut heard = vec![0.0f32; CABLE_SAMPLES];
        let mut played = vec![0.0f32; CABLE_SAMPLES];
        loop {
            tick.tick().await;
            heard.fill(0.0);
            audio.output.read(&mut heard);
            {
                let mut guard = end.borrow_mut();
                let e = &mut *guard;
                e.link.process(clock_now(), &heard, &mut played);
                if let Some(tap) = e.tap.as_mut() {
                    tap.push(&heard, &played, &mut e.handshake);
                    if e.handshake
                        .iter()
                        .any(|f| f.kind == MacFrameType::ConnectCfm)
                    {
                        e.tap = None;
                    }
                }
                while let Some(event) = e.link.poll_event() {
                    e.events.push(event);
                }
                let mut buf = vec![0u8; e.link.received_len()];
                let n = e.link.recv(&mut buf);
                e.received.extend_from_slice(&buf[..n]);
                let phy = e.link.phy_mode();
                if e.floor.is_none()
                    && (phy.0 == Some(LinkPhyMode::Floor) || phy.1 == Some(LinkPhyMode::Floor))
                {
                    e.floor = Some(phy);
                }
            }
            if keyed.load(Ordering::SeqCst) {
                played.fill(0.0);
            }
            audio.input.write(&played);
        }
    });
}

fn describe(end: &End) -> String {
    let e = end.borrow();
    format!(
        "link state {}, {} bytes unacknowledged, {} received, frames tx/rx {}/{}, events {:?}",
        e.link.state(),
        e.link.pending_tx_bytes(),
        e.received.len(),
        e.link.frames_transmitted(),
        e.link.frames_received(),
        e.events
    )
}

/// Fail at once, naming `dir`, when the session fell back to the floor (a
/// clean cable never needs it, and floor fragments carry no MAC frame type,
/// so a fallback can hide a bad data frame) or ended early.
fn check(end: &End, dir: Direction) {
    let e = end.borrow();
    if let Some(phy) = e.floor {
        drop(e);
        panic!(
            "{dir}: the session fell back to the floor on a clean cable (link tx/rx {phy:?}); {}",
            describe(end)
        );
    }
    if e.events
        .iter()
        .any(|ev| matches!(ev, LinkEvent::Disconnected { .. }))
    {
        drop(e);
        panic!("{dir}: the session ended early; {}", describe(end));
    }
}

/// Wait up to `limit` of virtual time for `done`, checking the session
/// every cable tick.
async fn wait_for(
    end: &End,
    dir: Direction,
    what: &str,
    limit: Duration,
    done: impl Fn(&LinkEnd) -> bool,
) {
    let start = tokio::time::Instant::now();
    loop {
        if done(&end.borrow()) {
            return;
        }
        check(end, dir);
        assert!(
            start.elapsed() <= limit,
            "{dir}: {what} not seen in {limit:?}; {}",
            describe(end)
        );
        tokio::time::sleep(CABLE_TICK).await;
    }
}

fn link_connected(e: &LinkEnd) -> bool {
    e.events
        .iter()
        .any(|ev| matches!(ev, LinkEvent::Connected { remote } if remote == DAEMON))
}

/// Read `expected.len()` bytes from coppad's host data port and compare.
async fn coppad_receives(pat: &mut PatVara, end: &End, expected: &[u8]) {
    let dir = Direction::LinkToCoppad;
    let start = tokio::time::Instant::now();
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    while got.len() < expected.len() {
        check(end, dir);
        assert!(
            start.elapsed() <= DELIVERY_TIMEOUT,
            "{dir}: coppad's host data port delivered {} of {} bytes in {DELIVERY_TIMEOUT:?}; {}; coppad lines {:?}",
            got.len(),
            expected.len(),
            describe(end),
            pat.seen
        );
        if let Ok(read) =
            tokio::time::timeout(Duration::from_millis(100), pat.data.read(&mut chunk)).await
        {
            let n = read.unwrap();
            assert!(n > 0, "{dir}: coppad closed its host data port");
            got.extend_from_slice(&chunk[..n]);
        }
    }
    assert!(
        got == expected,
        "{dir}: coppad's host data port delivered {} bytes that differ from the payload",
        got.len()
    );
}

/// Wait for the Link to return `expected.len()` bytes and compare.
async fn link_receives(end: &End, expected: &[u8]) {
    let dir = Direction::CoppadToLink;
    let what = format!("the link returning {} bytes", expected.len());
    wait_for(end, dir, &what, DELIVERY_TIMEOUT, |e| {
        e.received.len() >= expected.len()
    })
    .await;
    let e = end.borrow();
    assert!(
        e.received == expected,
        "{dir}: the link returned {} bytes that differ from the payload",
        e.received.len()
    );
}

/// Wait for the Link's `Disconnected { reason }` and its return to idle.
async fn link_disconnected(end: &End, dir: Direction, reason: DisconnectReason) {
    let start = tokio::time::Instant::now();
    loop {
        let done = end
            .borrow()
            .events
            .iter()
            .any(|ev| matches!(ev, LinkEvent::Disconnected { reason: r, .. } if *r == reason));
        if done {
            break;
        }
        assert!(
            start.elapsed() <= DISCONNECT_TIMEOUT,
            "{dir}: no Disconnected {{ {reason:?} }} from the link in {DISCONNECT_TIMEOUT:?}; {}",
            describe(end)
        );
        tokio::time::sleep(CABLE_TICK).await;
    }
    assert_eq!(
        end.borrow().link.state(),
        LinkState::Idle,
        "{dir}: link not idle"
    );
}

/// Scenario: the library calls the daemon.
#[tokio::test(start_paused = true)]
async fn the_library_calls_the_daemon() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let dir = Direction::LinkToCoppad;
            let (daemon, audio, _) = station_with(DAEMON, |_| {}).await;
            let end = link_end(true, false);
            spawn_link_cable(&daemon, audio, end.clone());
            let mut pat = PatVara::open(&daemon).await;
            pat.command("LISTEN ON", "OK").await;

            end.borrow_mut().link.connect(DAEMON, clock_now()).unwrap();
            pat.wait("CONNECTED", CONNECT_TIMEOUT).await;
            wait_for(
                &end,
                dir,
                "the link's Connected",
                CONNECT_TIMEOUT,
                link_connected,
            )
            .await;

            let data = payload(2048, 0x273);
            end.borrow_mut().link.send(&data).unwrap();
            coppad_receives(&mut pat, &end, &data).await;

            end.borrow_mut().link.disconnect(clock_now()).unwrap();
            pat.wait("DISCONNECTED", DISCONNECT_TIMEOUT).await;
            link_disconnected(&end, dir, DisconnectReason::Local).await;
        })
        .await;
}

/// Scenario: the daemon calls the library.
#[tokio::test(start_paused = true)]
async fn the_daemon_calls_the_library() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let dir = Direction::CoppadToLink;
            let (daemon, audio, _) = station_with(DAEMON, |_| {}).await;
            let end = link_end(true, false);
            end.borrow_mut().link.set_listening(true);
            spawn_link_cable(&daemon, audio, end.clone());
            let mut pat = PatVara::open(&daemon).await;

            pat.command(&format!("CONNECT {DAEMON} {LIB}"), "OK").await;
            pat.wait("CONNECTED", CONNECT_TIMEOUT).await;
            wait_for(
                &end,
                dir,
                "the link's Connected",
                CONNECT_TIMEOUT,
                link_connected,
            )
            .await;

            let data = payload(2048, 0x274);
            pat.write_data(&data).await;
            link_receives(&end, &data).await;
            pat.flush().await;
            assert_eq!(pat.buffers.last(), Some(&0), "{dir}: coppad's BUFFER");

            pat.close().await;
            link_disconnected(&end, dir, DisconnectReason::Remote).await;
        })
        .await;
}

/// Scenario: optional features negotiate down. coppad advertises the floor
/// and fragments (automatic speed), multi-codeword frames, the outer code
/// (`fade_protection = "request"`) and, in a `websocket` build with the
/// WebSocket API on, app messages; the Link advertises none of them.
#[tokio::test(start_paused = true)]
async fn optional_features_negotiate_down() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (daemon, audio, _) = station_with(DAEMON, |c| {
                c.host.websocket_enabled = true;
                c.session.fade_protection = FadeProtection::Request;
            })
            .await;
            let end = link_end(false, true);
            end.borrow_mut().link.set_listening(true);
            spawn_link_cable(&daemon, audio, end.clone());
            let mut pat = PatVara::open(&daemon).await;

            pat.command(&format!("CONNECT {DAEMON} {LIB}"), "OK").await;
            pat.wait("CONNECTED", CONNECT_TIMEOUT).await;
            let dir = Direction::CoppadToLink;
            wait_for(
                &end,
                dir,
                "the link's Connected",
                CONNECT_TIMEOUT,
                link_connected,
            )
            .await;
            wait_for(
                &end,
                dir,
                "the CONNECT_CFM on the cable",
                CONNECT_TIMEOUT,
                |e| e.tap.is_none(),
            )
            .await;

            let handshake = end.borrow().handshake.clone();
            let first = |from: &str, kind: MacFrameType| {
                handshake
                    .iter()
                    .find(|f| f.from == from && f.kind == kind)
                    .unwrap_or_else(|| panic!("no {kind:?} from {from}: {handshake:?}"))
                    .caps
                    .clone()
            };
            let offered = first("coppad", MacFrameType::ConnectReq);
            assert!(
                offered.robust_floor
                    && offered.floor_fragments
                    && offered.multi_frame_ack
                    && offered.outer_code_rx
                    && offered.outer_code_req,
                "coppad's CONNECT_REQ lacks an optional feature: {offered:?}"
            );
            assert_eq!(
                offered.app_messages,
                cfg!(feature = "websocket"),
                "{offered:?}"
            );
            let answered = first("link", MacFrameType::ConnectAck);
            let confirmed = first("coppad", MacFrameType::ConnectCfm);
            // COP-300: both ends compress (HF_STANDARD) and advertise it, so
            // bit 0 is the one flag the Link sets and the one that survives.
            assert_eq!(answered.to_bytes()[5], 0x01, "the Link's CONNECT_ACK flags");
            assert_eq!(
                confirmed.to_bytes()[5],
                0x01,
                "the negotiated (CONNECT_CFM) flags"
            );

            let up = payload(1024, 0x275);
            end.borrow_mut().link.send(&up).unwrap();
            coppad_receives(&mut pat, &end, &up).await;
            let down = payload(1024, 0x276);
            pat.write_data(&down).await;
            link_receives(&end, &down).await;
            pat.flush().await;

            pat.close().await;
            link_disconnected(&end, dir, DisconnectReason::Remote).await;
        })
        .await;
}
