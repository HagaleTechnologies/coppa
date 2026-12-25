//! COP-122: the operator dashboard at 390 CSS px, in a real browser.
//!
//! Serves `coppa_daemon::web::INDEX_HTML`, the exact bytes `coppad` serves at
//! `GET /`, from a loopback HTTP listener. Drives headless Chrome over the
//! DevTools protocol at 390 x 844 with mobile and touch emulation, and checks
//! every control the page renders: at least 44 x 44 CSS px, inside the
//! viewport, and hit by a tap at its centre. The page's own `handle()` plays
//! the daemon's `hello` and `status` messages, so no daemon and no socket are
//! needed.
//!
//! With no Chrome or Chromium found, the test prints why and passes, unless
//! `COPPA_REQUIRE_BROWSER=1` is set (`ci-full.yml`'s `test-full` job sets
//! it). `COPPA_CHROME` names the browser binary when it is not on `PATH`.

#![cfg(feature = "websocket")]
// COP-142: the std-clock ban in clippy.toml targets event_loop only.
#![allow(clippy::disallowed_methods)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use coppa_daemon::web::INDEX_HTML;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

/// The phone width from the ticket, in CSS px.
const WIDTH: f64 = 390.0;
/// A phone-shaped viewport height, in CSS px.
const HEIGHT: f64 = 844.0;
/// The smallest touch target the page may render, in CSS px (WCAG 2.5.5,
/// Apple's guidance, and the ticket's figure).
const MIN_TARGET: f64 = 44.0;

/// How long the browser may take to print its DevTools URL. A cold start
/// on a loaded CI runner took longer than 30 s (COP-209). A browser that
/// exits before it listens is reported at once, not at this deadline.
const STARTUP: Duration = Duration::from_secs(120);
/// How long any one DevTools command or awaited event may take. The load
/// that slows the browser's start slows its first replies too (COP-209).
const STEP: Duration = Duration::from_secs(60);
/// How often the startup wait checks whether the browser has exited.
const POLL: Duration = Duration::from_millis(100);
/// How long the browser's helper processes may take to exit after the kill.
const SHUTDOWN: Duration = Duration::from_secs(10);

/// Browser names searched on `PATH` when `COPPA_CHROME` is not set.
const BROWSERS: [&str; 4] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
];

/// One measured page state: what it is, and how many controls it renders.
struct Expected {
    label: &'static str,
    controls: usize,
    token_form_hidden: bool,
}

/// The states `MEASURE` returns, in order. Before the first `status` the
<<<<<<< HEAD
/// page shows the token form (input and Connect), the Station and Chat tabs
/// (COP-121), `Auto`, the Session card's `Listen` switch (COP-270), TUNE
/// (Seconds, Two-tone, Single tone) and the command box (MYCALL, Set, Call
/// station, Call, Disconnect, Send input, Send). The
/// Chat tab's panel is hidden, so its controls render no box. `hello` hides
=======
/// page shows the token form (input and Connect), the Station, Chat
/// (COP-121) and Monitor (COP-275) tabs, `Auto`, TUNE (Seconds, Two-tone,
/// Single tone) and the command box (MYCALL, Set, Call station, Call,
/// Disconnect, Send input, Send). The Chat and Monitor tabs' panels are
/// hidden, so their contents render no box; the Monitor panel has no
/// controls of its own. `hello` hides
>>>>>>> f5acf4c4c180ad71f3f441591c318571b0742462
/// the token form and each `status` adds one button per speed level: 8 on
/// HF, 9 on VHF (`coppa-engine`'s `engine.rs`).
const STATES: [Expected; 3] = [
    Expected {
        label: "before the first status",
        controls: 16,
        token_form_hidden: false,
    },
    Expected {
        label: "after hello and an HF status (levels 1 to 8)",
        controls: 22,
        token_form_hidden: true,
    },
    Expected {
        label: "after a VHF status (levels 1 to 9)",
        controls: 23,
        token_form_hidden: true,
    },
];

/// Measures every rendered control, plays `hello` and an 8-level `status`
/// through the page's own `handle()`, measures again, plays a 9-level
/// `status`, and measures a third time. A control that renders no box
/// (`display: none`, or inside a hidden parent) is not on screen and is
/// skipped; a disabled one counts.
const MEASURE: &str = r##"(() => {
  const CONTROLS = "button, input, select, textarea, a[href], [role=button], [tabindex]";
  const name = (el) => el.id ? "#" + el.id
    : el.dataset && el.dataset.level ? "level " + el.dataset.level
    : el.tagName.toLowerCase() + " \"" + el.textContent.trim() + "\"";
  const measure = () => {
    const controls = [];
    for (const el of document.querySelectorAll(CONTROLS)) {
      const box = el.getBoundingClientRect();
      if (box.width === 0 && box.height === 0) continue;
      el.scrollIntoView({ block: "center", inline: "nearest" });
      const r = el.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      controls.push({
        name: name(el),
        width: r.width,
        height: r.height,
        left: r.left,
        right: r.right,
        hit: hit !== null && (hit === el || el.contains(hit)),
        hitName: hit === null ? "nothing" : hit.id ? "#" + hit.id : hit.tagName.toLowerCase(),
      });
    }
    window.scrollTo(0, 0);
    return {
      innerWidth: window.innerWidth,
      scrollWidth: document.documentElement.scrollWidth,
      tokenFormDisplay: getComputedStyle(document.getElementById("token-form")).display,
      controls: controls,
    };
  };
  const levels = (n) => Array.from({ length: n }, (_, i) => i + 1);
  const states = [measure()];
  handle({ type: "hello", version: 1 });
  handle({ type: "status", speed_levels: levels(8) });
  states.push(measure());
  handle({ type: "status", speed_levels: levels(9) });
  states.push(measure());
  return states;
})()"##;

/// Scrolls speed level 3 into view and returns its centre.
const LEVEL_3_CENTRE: &str = r##"(() => {
  const button = document.querySelector('#level-buttons button[data-level="3"]');
  if (button === null) return null;
  button.scrollIntoView({ block: "center", inline: "nearest" });
  const r = button.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"##;

/// What a tap on level 3 shows with no daemon behind the page.
const TAP_RESULT: &str = "Speed level 3: refused: not connected";

#[tokio::test]
async fn every_dashboard_control_is_a_44px_touch_target_at_390px() {
    let Some(binary) = browser_or_skip() else {
        return;
    };

    let (browser, mut cdp, session) = open_dashboard(&binary).await;
    let session = Some(session.as_str());

    let measured = cdp.evaluate(session, MEASURE).await;
    let states = measured
        .as_array()
        .expect("the measuring script returns an array");
    assert_eq!(
        states.len(),
        STATES.len(),
        "one measurement per state: {measured}"
    );

    let mut problems = Vec::new();
    for (expected, state) in STATES.iter().zip(states) {
        check_state(expected, state, &mut problems);
    }
    tap_level_3(&mut cdp, session, &mut problems).await;
    let profile = browser.profile.clone();
    drop(browser);

    assert!(
        problems.is_empty(),
        "the dashboard at {WIDTH} px fails COP-122's touch bar:\n  {}",
        problems.join("\n  ")
    );
    assert!(
        !profile.exists(),
        "closing the browser left its profile directory {} behind",
        profile.display()
    );
}

/// Launches the browser, opens the served page in a 390 px mobile tab with
/// touch emulation, and waits until the page's `handle()` exists. Returns the
/// browser, the DevTools connection and the tab's session id.
async fn open_dashboard(binary: &Path) -> (Browser, Cdp, String) {
    let url = serve_page();
    let (browser, devtools_url) = Browser::launch(binary);
    let mut cdp = Cdp::connect(&devtools_url).await;

    let target = cdp
        .call(None, "Target.createTarget", json!({ "url": "about:blank" }))
        .await;
    let target_id = target["targetId"]
        .as_str()
        .expect("Target.createTarget returns a targetId")
        .to_string();
    let attached = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )
        .await;
    let session_id = attached["sessionId"]
        .as_str()
        .expect("Target.attachToTarget returns a sessionId")
        .to_string();
    let session = Some(session_id.as_str());

    cdp.call(
        session,
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": WIDTH, "height": HEIGHT, "deviceScaleFactor": 3, "mobile": true }),
    )
    .await;
    cdp.call(
        session,
        "Emulation.setTouchEmulationEnabled",
        json!({ "enabled": true, "maxTouchPoints": 5 }),
    )
    .await;
    cdp.call(session, "Page.enable", json!({})).await;
    cdp.events.clear();
    let navigated = cdp
        .call(session, "Page.navigate", json!({ "url": url }))
        .await;
    assert!(
        navigated.get("errorText").is_none(),
        "Page.navigate to {url} failed: {navigated}"
    );
    cdp.wait_event(session, "Page.loadEventFired").await;
    let ready = format!(
        "document.readyState === \"complete\" && location.href === {} && typeof handle === \"function\"",
        json!(url)
    );
    cdp.wait_until(session, &ready).await;
    (browser, cdp, session_id)
}

/// The browser to drive, or `None` (after saying why) when none is found and
/// `COPPA_REQUIRE_BROWSER=1` is not set.
fn browser_or_skip() -> Option<PathBuf> {
    let binary = find_browser();
    if binary.is_none() {
        let required = std::env::var("COPPA_REQUIRE_BROWSER").is_ok_and(|value| value == "1");
        assert!(
            !required,
            "COPPA_REQUIRE_BROWSER=1 but no browser was found: set COPPA_CHROME to a Chrome or \
             Chromium binary, or put one of {BROWSERS:?} on PATH"
        );
        eprintln!(
            "skipping dashboard_touch: no Chrome or Chromium found (set COPPA_CHROME to a browser \
             binary, or COPPA_REQUIRE_BROWSER=1 to fail instead of skipping)"
        );
    }
    binary
}

/// COP-210: plays `hello`, a `status` with `phy_mode`, then `speed_level` and
/// `phy_mode` pushes through the page's `handle()`, a socket loss
/// (`resetLive()`), and a `status` from a daemon without `phy_mode`, and
/// returns the Speed level card's two lines after each step.
const WAVEFORM_STEPS: &str = r##"(() => {
  const lines = () => [
    document.getElementById("tx-level").textContent,
    document.getElementById("rx-level").textContent,
  ];
  const levels = [1, 2, 3, 4, 5, 6, 7, 8];
  const steps = [];
  handle({ type: "hello", version: 1 });
  handle({ type: "status", speed_levels: levels, speed_level: 2, speed_level_mode: "auto",
           level: 2, phy_mode: { tx: "floor", rx: "floor" } });
  steps.push(lines());
  handle({ type: "speed_level", level: 2, mode: "manual" });
  steps.push(lines());
  handle({ type: "phy_mode", tx: "ofdm:2", rx: "ofdm:2" });
  steps.push(lines());
  handle({ type: "speed_level", level: 2, mode: "auto" });
  handle({ type: "phy_mode", tx: null, rx: null });
  steps.push(lines());
  handle({ type: "phy_mode", tx: "floor", rx: null });
  steps.push(lines());
  resetLive();
  handle({ type: "status", speed_levels: levels, speed_level: 3, speed_level_mode: "auto", level: 3 });
  steps.push(lines());
  return steps;
})()"##;

/// COP-210 AC8: the Speed level card names the floor while the session is
/// on it, shows the pinned level after a numbered selection, and falls back
/// to the integer text when `phy_mode` is null or absent.
#[tokio::test]
async fn speed_card_shows_the_active_waveform() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
    let steps = cdp.evaluate(Some(session.as_str()), WAVEFORM_STEPS).await;
    drop(browser);
    assert_eq!(
        steps,
        json!([
            ["TX floor · auto", "RX floor (last decoded frame)"],
            ["TX 2 · manual", "RX floor (last decoded frame)"],
            ["TX 2 · manual", "RX 2 (last decoded frame)"],
            ["TX 2 · auto", "RX 2 (last decoded frame)"],
            ["TX floor · auto", "RX 2 (last decoded frame)"],
            ["TX 3 · auto", "RX 3 (last decoded frame)"],
        ]),
        "the Speed level card's TX and RX lines after each step"
    );
}

<<<<<<< HEAD
/// COP-270: plays `hello` and `status` messages with and without
/// `listening`, a `listening` push, and a click on the Session card's
/// `Listen` button over a fake socket, then an `error` for that click.
/// Returns `[disabled, aria-pressed, #listen-text, #listen-result]` after
/// each step, plus the frame the click sent.
const LISTEN_STEPS: &str = r##"(() => {
  const button = document.getElementById("listen-button");
  const look = () => [
    button.disabled,
    button.getAttribute("aria-pressed"),
    document.getElementById("listen-text").textContent,
    document.getElementById("listen-result").textContent,
  ];
  const levels = [1, 2, 3, 4, 5, 6, 7, 8];
  const steps = [look()];
  handle({ type: "hello", version: 1 });
  handle({ type: "status", speed_levels: levels, max_tx_s: 30, mycall: "W1AW", listening: false });
  steps.push(look());
  handle({ type: "listening", state: true });
  steps.push(look());
  handle({ type: "status", speed_levels: levels, max_tx_s: 30, listening: true });
  steps.push(look());
  handle({ type: "status", speed_levels: levels, max_tx_s: 30 });
  steps.push(look());
  const sent = [];
  state.socket = { readyState: WebSocket.OPEN, send: (s) => sent.push(JSON.parse(s)) };
  handle({ type: "status", speed_levels: levels, max_tx_s: 30, mycall: "W1AW", listening: true });
  button.click();
  const frame = sent.filter((f) => f.type === "listen").pop();
  steps.push(look());
  handle({ type: "error", id: frame.id, message: "boom" });
  steps.push(look());
  state.socket = null;
  return { steps: steps, frame: frame, last: sent[sent.length - 1] };
})()"##;

/// COP-270 AC12: the Session card's `Listen` switch is disabled until the
/// daemon reports `listening`, shows the daemon's value and the station it
/// answers for, sends the opposite of the shown state on a click without
/// flipping, and shows a refusal in `#listen-result`.
#[tokio::test]
async fn session_card_listen_switch_follows_the_daemon() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
    let result = cdp.evaluate(Some(session.as_str()), LISTEN_STEPS).await;
    drop(browser);
    assert_eq!(
        result["steps"],
        json!([
            [true, "false", "", ""],
            [false, "false", "Not answering calls", ""],
            [false, "true", "Answering calls to W1AW", ""],
            [
                false,
                "true",
                "Listening, but no MYCALL is set: calls are not answered",
                ""
            ],
            [true, "false", "", ""],
            [false, "true", "Answering calls to W1AW", ""],
            [
                false,
                "true",
                "Answering calls to W1AW",
                "Listen: refused: boom"
            ],
        ]),
        "the Listen switch after each step: {result}"
    );
    let frame = &result["frame"];
    assert_eq!(
        frame["type"], "listen",
        "a click sends a listen request: {result}"
    );
    assert_eq!(
        frame["enabled"], false,
        "a click asks for the opposite of the shown state: {result}"
    );
    assert!(
        frame["id"].is_u64(),
        "the listen request carries an id: {result}"
    );
    assert_eq!(
        result["last"], *frame,
        "the click's frame is the last one sent: {result}"
    );
}

/// The refusal text a dial gets while another session holds the link.
const BUSY: &str = "The link is busy: a session with W1AW holds it; disconnect first";

/// COP-270: clicks Call over a fake socket and answers it with an `error`
/// carrying its id, then with an `ack`, then plays an id-less `error`.
/// Returns `[#command-result, #session-text]` after each answer.
const REFUSED_CALL_STEPS: &str = r##"((busy) => {
  const look = () => [
    document.getElementById("command-result").textContent,
    document.getElementById("session-text").textContent,
  ];
  const sent = [];
  const call = () => {
    document.getElementById("call-button").click();
    return sent.filter((f) => f.type === "connect").pop();
  };
  handle({ type: "hello", version: 1 });
  handle({ type: "status", speed_levels: [1, 2, 3, 4, 5, 6, 7, 8], max_tx_s: 30, mycall: "VK3ABC",
           connected: false, listening: false });
  state.socket = { readyState: WebSocket.OPEN, send: (s) => sent.push(JSON.parse(s)) };
  document.getElementById("call-input").value = "N0XYZ";
  const steps = [];
  const first = call();
  handle({ type: "error", id: first.id, message: busy });
  steps.push(look());
  const second = call();
  handle({ type: "ack", id: second.id });
  steps.push(look());
  handle({ type: "error", message: busy });
  steps.push(look());
  state.socket = null;
  return { steps: steps, first: first, second: second };
})(BUSY_TEXT)"##;

/// COP-270 AC13: a dial refused with its id shows `connect: refused: ...`
/// and never `Calling ...`; an id-less refusal after an `ack` clears the
/// `Calling ...` line.
#[tokio::test]
async fn a_refused_call_is_shown_and_clears_calling() {
=======
/// The text of every part of every Monitor row, in order, with the panel
/// and tab state and the page width. Evaluated after the frames are played.
const MONITOR_READ: &str = r##"(() => {
  const rows = Array.from(document.getElementById("monitor-list").children)
    .map((row) => Array.from(row.children).map((part) => part.textContent));
  return {
    monitorHidden: document.getElementById("monitor-panel").hidden,
    monitorDisplay: getComputedStyle(document.getElementById("monitor-panel")).display,
    stationHidden: document.getElementById("station-panel").hidden,
    chatHidden: document.getElementById("chat-panel").hidden,
    selected: document.getElementById("tab-monitor").getAttribute("aria-selected"),
    count: document.getElementById("monitor-count").textContent,
    images: document.querySelectorAll("#monitor-list img").length,
    title: document.title,
    innerWidth: window.innerWidth,
    scrollWidth: document.documentElement.scrollWidth,
    rows: rows,
  };
})()"##;

/// COP-275 AC5: plays `hello`, a `status` and 250 `monitor` messages
/// through the page's `handle()` while the Station tab is open, then opens
/// the Monitor tab.
const MONITOR_250: &str = r##"(() => {
  handle({ type: "hello", version: 1 });
  handle({ type: "status", speed_levels: [1, 2, 3, 4, 5, 6, 7, 8] });
  for (let i = 0; i < 250; i += 1) {
    handle({ type: "monitor", direction: "rx", timestamp_ms: Date.now(), source: "VK3ABC",
             destination: "W1AW", ssid: 0, kind: "data", waveform: "ofdm", speed_level: 2,
             snr_db: 10 + (i % 20), payload_bytes: i, text: "frame " + i });
  }
  document.getElementById("tab-monitor").click();
  return true;
})()"##;

/// COP-275 AC5: the Monitor tab shows the newest 200 of 250 frames, oldest
/// first, each with time, direction, stations, kind, S/N, level, size and
/// text, and the page does not scroll sideways at 390 px.
#[tokio::test]
async fn monitor_tab_shows_the_newest_200_frames() {
>>>>>>> f5acf4c4c180ad71f3f441591c318571b0742462
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
<<<<<<< HEAD
    let script = REFUSED_CALL_STEPS.replace("BUSY_TEXT", &json!(BUSY).to_string());
    let result = cdp.evaluate(Some(session.as_str()), &script).await;
    drop(browser);
    let refused = format!("connect: refused: {BUSY}");
    assert_eq!(
        result["steps"],
        json!([
            [refused, "No session"],
            ["connect: accepted", "Calling N0XYZ…"],
            ["connect: accepted", "No session"],
        ]),
        "the command box and Session card after each answer: {result}"
    );
    assert_eq!(
        result["first"]["destination"], "N0XYZ",
        "the Call button dials the typed station: {result}"
    );
}

=======
    let session = Some(session.as_str());
    assert_eq!(cdp.evaluate(session, MONITOR_250).await, json!(true));
    let page = cdp.evaluate(session, MONITOR_READ).await;
    drop(browser);

    assert_eq!(page["monitorHidden"], json!(false), "{page}");
    assert_ne!(page["monitorDisplay"], json!("none"), "{page}");
    assert_eq!(page["stationHidden"], json!(true), "{page}");
    assert_eq!(page["chatHidden"], json!(true), "{page}");
    assert_eq!(page["selected"], json!("true"), "{page}");
    assert_eq!(
        page["count"],
        json!("Showing the newest 200 of 250 frames since this page opened.")
    );
    let rows = page["rows"].as_array().expect("the rows are an array");
    assert_eq!(
        rows.len(),
        200,
        "the Monitor list keeps the newest 200 rows"
    );
    for (row, i) in rows.iter().zip(50_u32..) {
        let parts: Vec<&str> = row
            .as_array()
            .expect("a row is an array of parts")
            .iter()
            .map(|part| part.as_str().expect("a part's text"))
            .collect();
        assert_eq!(parts.len(), 8, "row for frame {i}: {parts:?}");
        let time = parts[0].as_bytes();
        assert!(
            time.len() == 8
                && time[2] == b':'
                && time[5] == b':'
                && [0, 1, 3, 4, 6, 7]
                    .iter()
                    .all(|&at| time[at].is_ascii_digit()),
            "row for frame {i}: time {:?} is not HH:MM:SS",
            parts[0]
        );
        let size = if i == 1 {
            "1 byte".to_string()
        } else {
            format!("{i} bytes")
        };
        assert_eq!(
            parts[1..],
            [
                "RX",
                "VK3ABC → W1AW",
                "data",
                format!("S/N {} dB", 10 + (i % 20)).as_str(),
                "level 2",
                size.as_str(),
                format!("frame {i}").as_str(),
            ],
            "row for frame {i}"
        );
    }
    let scroll_width = number(&page, "scrollWidth");
    let inner_width = number(&page, "innerWidth");
    assert!(
        scroll_width <= inner_width,
        "the Monitor tab is {scroll_width} px wide at {inner_width} px, so it scrolls sideways"
    );
}

/// COP-275 AC6: a `data` frame whose text is markup, a right-to-left
/// override, a bell and a line feed, then a binary frame.
const MONITOR_UNTRUSTED: &str = r##"(() => {
  handle({ type: "hello", version: 1 });
  handle({ type: "monitor", direction: "rx", timestamp_ms: Date.now(), source: "VK3ABC",
           destination: "W1AW", ssid: 0, kind: "data", waveform: "ofdm", speed_level: 2,
           snr_db: 20, payload_bytes: 51,
           text: "<img src=x onerror=\"document.title='owned'\">\u202eevil\u0007\n" });
  handle({ type: "monitor", direction: "rx", timestamp_ms: Date.now(), source: "VK3ABC",
           destination: "W1AW", ssid: 0, kind: "data", waveform: "ofdm", speed_level: 2,
           snr_db: 24, payload_bytes: 20, base64: "gIGCg4SFhoeIiYqLjI2Oj5CRkpM=" });
  document.getElementById("tab-monitor").click();
  return document.title;
})()"##;

/// COP-275 AC6: text off the air is shown as text and never as markup, with
/// control and bidirectional characters replaced, and binary as `binary`.
#[tokio::test]
async fn monitor_rows_show_untrusted_text_as_text() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
    let session = Some(session.as_str());
    let title = cdp.evaluate(session, MONITOR_UNTRUSTED).await;
    // Give a stray `onerror` the chance to run before reading the page.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let page = cdp.evaluate(session, MONITOR_READ).await;
    drop(browser);

    assert_eq!(title, json!("Coppa operator dashboard"));
    assert_eq!(page["title"], title, "an off-air frame changed the title");
    assert_eq!(page["images"], json!(0), "an off-air frame made an element");
    let rows = page["rows"].as_array().expect("the rows are an array");
    assert_eq!(rows.len(), 2, "{page}");
    let content = rows[0][7].as_str().expect("the first row's content");
    assert!(content.contains("<img src=x"), "{content:?}");
    assert_eq!(
        content, "<img src=x onerror=\"document.title='owned'\">\u{FFFD}evil\u{FFFD} ",
        "U+202E and U+0007 show as U+FFFD and LF as a space"
    );
    assert_eq!(rows[1][7], json!("binary"));
}

>>>>>>> f5acf4c4c180ad71f3f441591c318571b0742462
/// Adds one line to `problems` for every way `state` misses the bar.
fn check_state(expected: &Expected, state: &Value, problems: &mut Vec<String>) {
    let label = expected.label;
    let inner_width = number(state, "innerWidth");
    if inner_width != WIDTH {
        problems.push(format!(
            "{label}: innerWidth is {inner_width}, expected {WIDTH}"
        ));
    }
    let scroll_width = number(state, "scrollWidth");
    if scroll_width > WIDTH {
        problems.push(format!(
            "{label}: the page is {scroll_width} px wide, so it scrolls sideways at {WIDTH} px"
        ));
    }

    let controls = state["controls"]
        .as_array()
        .expect("every state lists its controls");
    if controls.len() != expected.controls {
        problems.push(format!(
            "{label}: {} controls rendered, expected {}. If a control was added or removed on \
             purpose, update the count in STATES and keep every new control at least {MIN_TARGET} \
             x {MIN_TARGET} px",
            controls.len(),
            expected.controls
        ));
    }
    for control in controls {
        let name = control["name"].as_str().unwrap_or("an unnamed control");
        let width = number(control, "width");
        let height = number(control, "height");
        if width < MIN_TARGET || height < MIN_TARGET {
            problems.push(format!(
                "{label}: {name} is {width:.1} x {height:.1} px, below {MIN_TARGET} x {MIN_TARGET}"
            ));
        }
        let left = number(control, "left");
        let right = number(control, "right");
        if left < 0.0 || right > WIDTH {
            problems.push(format!(
                "{label}: {name} spans {left:.1} to {right:.1} px, outside the {WIDTH} px viewport"
            ));
        }
        if control["hit"] != json!(true) {
            problems.push(format!(
                "{label}: a tap at the centre of {name} lands on {}",
                control["hitName"]
            ));
        }
    }

    let token_form = state["tokenFormDisplay"].as_str().unwrap_or("");
    if expected.token_form_hidden && token_form != "none" {
        problems.push(format!(
            "{label}: the token form is still shown (display: {token_form}) after hello hid it"
        ));
    }
    if !expected.token_form_hidden && token_form == "none" {
        problems.push(format!(
            "{label}: the token form is hidden, so the operator cannot type the token"
        ));
    }
}

/// Taps speed level 3 with a touch event and checks the page's answer.
async fn tap_level_3(cdp: &mut Cdp, session: Option<&str>, problems: &mut Vec<String>) {
    let centre = cdp.evaluate(session, LEVEL_3_CENTRE).await;
    if centre.is_null() {
        problems.push("no speed level 3 button to tap".to_string());
        return;
    }
    let x = number(&centre, "x");
    let y = number(&centre, "y");
    cdp.call(
        session,
        "Input.dispatchTouchEvent",
        json!({ "type": "touchStart", "touchPoints": [{ "x": x, "y": y }] }),
    )
    .await;
    cdp.call(
        session,
        "Input.dispatchTouchEvent",
        json!({ "type": "touchEnd", "touchPoints": [] }),
    )
    .await;

    let read = "document.getElementById(\"level-result\").textContent";
    let expected = json!(TAP_RESULT);
    let shown = timeout(STEP, async {
        loop {
            let text = cdp.evaluate(session, read).await;
            if text == expected {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if shown.is_err() {
        let text = cdp.evaluate(session, read).await;
        problems.push(format!(
            "a touch tap on speed level 3 left #level-result reading {text}, expected \
             {expected} within {STEP:?}"
        ));
    }
}

fn number(value: &Value, key: &str) -> f64 {
    value[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} is a number in {value}"))
}

/// `COPPA_CHROME` if set, else the first of `BROWSERS` found on `PATH`.
fn find_browser() -> Option<PathBuf> {
    let configured = std::env::var_os("COPPA_CHROME").unwrap_or_default();
    if !configured.is_empty() {
        return Some(PathBuf::from(configured));
    }
    let path = std::env::var_os("PATH")?;
    for name in BROWSERS {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Serves `INDEX_HTML` for every request on a loopback port; returns its URL.
fn serve_page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let address = listener.local_addr().expect("the listener's address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            // One thread per connection: a speculative connection that never
            // sends a request must not hold up the real one.
            std::thread::spawn(move || {
                let _ = answer(stream);
            });
        }
    });
    format!("http://{address}/")
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(STEP))?;
    let mut head = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") && head.len() < 64 * 1024 {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        INDEX_HTML.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.write_all(INDEX_HTML.as_bytes())?;
    stream.flush()
}

/// A headless browser child and its profile directory. Dropping it kills
/// the browser, waits up to `SHUTDOWN` for its helper processes to exit,
/// and removes the directory.
struct Browser {
    child: Child,
    profile: PathBuf,
    /// Disconnects when the stderr drain thread ends. The helper processes
    /// (zygote, renderer, GPU, network and storage services, crash handler)
    /// inherit the browser's stderr, so the pipe reaches EOF only once the
    /// last of them has exited and stopped writing into the profile.
    stderr_closed: mpsc::Receiver<()>,
}

/// Numbers each launch, so tests running in parallel in one process never
/// share, or remove, each other's profile directory.
static LAUNCHES: AtomicUsize = AtomicUsize::new(0);

impl Browser {
    /// Starts `binary` and returns it with its browser-level DevTools URL.
    /// Panics if the browser exits first, or prints no URL within `STARTUP`.
    fn launch(binary: &Path) -> (Self, String) {
        Self::start(Command::new(binary), STARTUP).unwrap_or_else(|message| panic!("{message}"))
    }

    /// Runs `command` with the headless browser flags and waits up to
    /// `startup` for its DevTools URL. Fails at once if the process exits
    /// first, and with the stderr it wrote either way.
    fn start(mut command: Command, startup: Duration) -> Result<(Self, String), String> {
        let name = Path::new(command.get_program()).display().to_string();
        let launch = LAUNCHES.fetch_add(1, Ordering::Relaxed);
        let profile = std::env::temp_dir().join(format!(
            "coppa-dashboard-touch-{}-{launch}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&profile);
        // `create_dir`, not `create_dir_all`: a path that survived the
        // removal (another user's directory or symlink in a shared temp
        // dir) fails here instead of becoming the browser's profile.
        std::fs::create_dir(&profile).map_err(|error| {
            format!(
                "create the browser profile directory {}: {error}",
                profile.display()
            )
        })?;
        let spawned = command
            .args([
                "--headless=new",
                "--no-sandbox",
                "--disable-gpu",
                "--remote-debugging-port=0",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&profile);
                return Err(format!("start {name}: {error}"));
            }
        };
        let stderr = child.stderr.take().expect("the browser's stderr is piped");
        let (stderr_open, stderr_closed) = mpsc::channel::<()>();
        let mut browser = Self {
            child,
            profile,
            stderr_closed,
        };

        // Read stderr on a thread so the wait is bounded, and keep draining
        // it afterwards so a full pipe never stalls the browser. The thread
        // sends the URL, or `None` at EOF without one, and keeps every line
        // before the URL for the failure message.
        let before = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&before);
        let (sender, receiver) = mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            // Dropped when this thread ends, at EOF: see `stderr_closed`.
            let _stderr_open = stderr_open;
            let mut sent = false;
            let mut reader = BufReader::new(stderr);
            for line in reader.by_ref().lines() {
                let Ok(line) = line else { break };
                if sent {
                    continue;
                }
                match line.strip_prefix("DevTools listening on ") {
                    Some(url) => {
                        let _ = sender.send(Some(url.trim().to_string()));
                        sent = true;
                    }
                    None => lines.lock().expect("the stderr lines").push(line),
                }
            }
            if !sent {
                let _ = sender.send(None);
            }
            // A line that is not UTF-8 ends the loop early; read on to EOF.
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });

        let deadline = Instant::now() + startup;
        let failure = loop {
            match receiver.recv_timeout(POLL) {
                Ok(Some(url)) => return Ok((browser, url)),
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break "exited before DevTools listened".to_string()
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            // The stderr pipe closes only once every helper process has
            // exited too, so poll the browser process itself.
            let exited = browser
                .child
                .try_wait()
                .unwrap_or_else(|error| panic!("poll {name}: {error}"));
            if let Some(status) = exited {
                break format!("exited with {status} before DevTools listened");
            }
            if Instant::now() >= deadline {
                break format!("printed no DevTools URL within {startup:?}");
            }
        };
        // `Drop` kills the browser and waits for its stderr to close, so the
        // message below carries every line it wrote.
        drop(browser);
        let output = before.lock().expect("the stderr lines").join("\n");
        Err(format!("{name} {failure}; its stderr:\n{output}"))
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Nothing is ever sent, so this returns once every browser process
        // has exited, or after `SHUTDOWN`.
        let _ = self.stderr_closed.recv_timeout(SHUTDOWN);
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A DevTools protocol client: JSON commands with increasing ids, and the
/// events that arrive while it waits for a reply.
struct Cdp {
    socket: Socket,
    next_id: u64,
    events: Vec<Value>,
}

impl Cdp {
    async fn connect(url: &str) -> Self {
        let (socket, _) = timeout(STEP, tokio_tungstenite::connect_async(url))
            .await
            .unwrap_or_else(|_| panic!("connect to {url}: no answer within {STEP:?}"))
            .unwrap_or_else(|error| panic!("connect to {url}: {error}"));
        Self {
            socket,
            next_id: 0,
            events: Vec::new(),
        }
    }

    /// Sends one command and returns its `result`; a protocol error panics.
    async fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut command = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        timeout(STEP, self.socket.send(Message::text(command.to_string())))
            .await
            .unwrap_or_else(|_| panic!("{method}: not sent within {STEP:?}"))
            .unwrap_or_else(|error| panic!("{method}: {error}"));
        let reply = timeout(STEP, async {
            loop {
                let message = self.read().await;
                if message["id"] == json!(id) {
                    return message;
                }
                self.events.push(message);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{method}: no reply within {STEP:?}"));
        let error = reply.get("error");
        assert!(error.is_none(), "{method} failed: {reply}");
        reply["result"].clone()
    }

    /// Waits for the event `method` on `session`, including one that arrived
    /// while an earlier command waited for its reply.
    async fn wait_event(&mut self, session: Option<&str>, method: &str) {
        let wanted = |event: &Value| {
            event["method"] == json!(method) && event["sessionId"].as_str() == session
        };
        let seen = self.events.iter().position(wanted);
        if let Some(index) = seen {
            self.events.remove(index);
            return;
        }
        timeout(STEP, async {
            loop {
                let message = self.read().await;
                if wanted(&message) {
                    return;
                }
                self.events.push(message);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {method} within {STEP:?}"));
    }

    /// Evaluates `expression` in the page and returns its value as JSON.
    async fn evaluate(&mut self, session: Option<&str>, expression: &str) -> Value {
        let result = self
            .call(
                session,
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true }),
            )
            .await;
        let exception = result.get("exceptionDetails");
        assert!(
            exception.is_none(),
            "the page threw evaluating {expression}: {result}"
        );
        result["result"]["value"].clone()
    }

    /// Polls `expression` until it is `true`.
    async fn wait_until(&mut self, session: Option<&str>, expression: &str) {
        timeout(STEP, async {
            loop {
                if self.evaluate(session, expression).await == json!(true) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{expression} not true within {STEP:?}"));
    }

    async fn read(&mut self) -> Value {
        loop {
            let message = self
                .socket
                .next()
                .await
                .expect("the DevTools socket stays open")
                .expect("a DevTools message");
            if message.is_text() {
                let text = message.to_text().expect("a text message");
                return serde_json::from_str(text).expect("DevTools sends JSON");
            }
        }
    }
}

/// The startup wait against fake browsers: `/bin/sh` scripts that print a
/// DevTools URL late, exit early, or never listen, so each outcome is
/// proven in seconds without a real browser.
#[cfg(unix)]
mod startup {
    use super::*;

    /// A fake browser: `/bin/sh` running `script`, with the browser flags as
    /// `$@`. `sh -c` writes no script file, so a test thread forking at the
    /// same moment can never make it fail with `ETXTBSY`.
    fn fake(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script, "fake-browser"]);
        command
    }

    #[test]
    fn a_browser_that_listens_late_is_waited_for() {
        let url = "ws://127.0.0.1:9/devtools/browser/fake";
        let script = format!("sleep 2; echo 'DevTools listening on {url}' >&2; exec sleep 60");
        let started = Instant::now();
        let (browser, devtools_url) = Browser::start(fake(&script), Duration::from_secs(20))
            .unwrap_or_else(|message| panic!("a browser that listens after 2 s: {message}"));
        assert!(
            started.elapsed() >= Duration::from_secs(2),
            "returned after {:?}, before the fake printed its URL",
            started.elapsed()
        );
        assert_eq!(devtools_url, url);
        let profile = browser.profile.clone();
        assert!(
            profile.is_dir(),
            "the profile {} exists while the browser runs",
            profile.display()
        );
        drop(browser);
        assert!(
            !profile.exists(),
            "closing the browser left its profile directory {} behind",
            profile.display()
        );
    }

    #[test]
    fn a_browser_that_exits_is_reported_at_once_while_a_helper_holds_stderr() {
        // The background `sleep` keeps stderr open after the main process
        // exits, as a Chromium helper process does.
        let script = "echo 'fake: giving up' >&2; sleep 4 & exit 7";
        let budget = Duration::from_secs(30);
        let started = Instant::now();
        let Err(message) = Browser::start(fake(script), budget) else {
            panic!("a browser that exits 7 was reported as listening");
        };
        assert!(
            started.elapsed() < budget,
            "an exit took {:?} to report, the whole {budget:?} budget: {message}",
            started.elapsed()
        );
        assert!(
            message.contains("exited with exit status: 7"),
            "the message names the exit status: {message}"
        );
        assert!(
            message.contains("fake: giving up"),
            "the message carries the browser's stderr: {message}"
        );
    }

    #[test]
    fn a_browser_that_never_listens_fails_at_the_deadline() {
        let script = "echo 'fake: still starting' >&2; exec sleep 60";
        let budget = Duration::from_secs(2);
        let started = Instant::now();
        let Err(message) = Browser::start(fake(script), budget) else {
            panic!("a browser that never listens was reported as listening");
        };
        assert!(
            started.elapsed() >= budget,
            "failed after {:?}, before the {budget:?} deadline: {message}",
            started.elapsed()
        );
        assert!(
            message.contains("printed no DevTools URL within 2s"),
            "the message names the deadline: {message}"
        );
        assert!(
            message.contains("fake: still starting"),
            "the message carries the browser's stderr: {message}"
        );
    }
}
