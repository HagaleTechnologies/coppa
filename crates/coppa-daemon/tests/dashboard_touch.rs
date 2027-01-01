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
/// page shows the token form (input and Connect), the Station, Chat
/// (COP-121), Files (COP-281) and Monitor (COP-275) tabs, `Auto`, the Session card's
/// `Listen` switch (COP-270), TUNE (Seconds, Two-tone, Single tone) and the
/// command box (MYCALL, Set, Call station, Call, Disconnect, Send input,
/// Send). The Chat, Files and Monitor tabs' panels are hidden, so their contents
/// render no box; the Monitor panel has no controls of its own. `hello` hides
/// the token form and each `status` adds one button per speed level: 8 on
/// HF, 9 on VHF (`coppa-engine`'s `engine.rs`).
const STATES: [Expected; 3] = [
    Expected {
        label: "before the first status",
        controls: 18,
        token_form_hidden: false,
    },
    Expected {
        label: "after hello and an HF status (levels 1 to 8)",
        controls: 24,
        token_form_hidden: true,
    },
    Expected {
        label: "after a VHF status (levels 1 to 9)",
        controls: 25,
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
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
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
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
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

/// COP-281: helpers the Files tests install in the page. A fake socket
/// captures every frame `request()` sends, parsed; `inSession` plays `hello`
/// and a connected `status`; `pickFile` sets the real file input through a
/// `DataTransfer`; `shown` is an element's text, or null when it renders no
/// box; `socketLoss` does what the real socket's `onclose` does.
const FILES_PRELUDE: &str = r##"(() => {
  window.sent = [];
  window.realSetTimeout = window.setTimeout.bind(window);
  window.fakeSocket = () => {
    state.socket = { readyState: WebSocket.OPEN, send: (s) => window.sent.push(JSON.parse(s)) };
  };
  window.sentOf = (type) => window.sent.filter((f) => f.type === type);
  window.statusOf = (call, chat, extra) => {
    const s = { type: "status", speed_levels: [1, 2, 3, 4, 5, 6, 7, 8], max_tx_s: 30, mycall: "VK3ABC",
                connected: call !== null, remote_call: call };
    if (chat !== undefined) s.chat = chat;
    return Object.assign(s, extra || {});
  };
  window.inSession = (call, chat) => {
    fakeSocket();
    handle({ type: "hello", version: 1 });
    handle(statusOf(call, chat));
  };
  window.bytesOf = (n) => {
    const b = new Uint8Array(n);
    for (let i = 0; i < n; i += 1) b[i] = (i * 31 + 7) & 255;
    return b;
  };
  window.pickFile = (bytes, name) => {
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], name));
    const input = document.getElementById("files-input");
    input.files = dt.files;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  };
  window.shown = (id) => {
    const el = document.getElementById(id);
    return el.getClientRects().length > 0 ? el.textContent : null;
  };
  window.outView = () => [shown("files-out-name"), shown("files-out-bytes"), shown("files-out-status")];
  window.inView = () => [shown("files-in-name"), shown("files-in-size"), shown("files-in-airtime"),
    shown("files-in-bytes"), shown("files-in-status"), shown("files-accept") !== null,
    shown("files-decline") !== null, shown("files-download") !== null];
  window.offerIn = (id, name, size) => handle({ type: "file_offer", transfer_id: id, direction: "in",
    name: name, size: size, sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 1, state: "offered" });
  window.completeIn = (id, data, size) => handle({ type: "file_complete", transfer_id: id, name: "photo.jpg",
    size: size, sha256: "0".repeat(64), data: data, encoding: "base64", remote_call: "W1AW", timestamp_ms: 5 });
  window.b64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
  window.toB64 = (bytes) => btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
  window.same = (a, b) => a.length === b.length && a.every((v, i) => v === b[i]);
  window.tick = () => new Promise((resolve) => window.realSetTimeout(resolve, 30));
  window.until = (test) => new Promise((resolve, reject) => {
    const started = performance.now();
    const poll = () => {
      if (test()) resolve(true);
      else if (performance.now() - started > 20000) reject(new Error("timed out waiting"));
      else window.realSetTimeout(poll, 10);
    };
    poll();
  });
  window.measureIds = (ids) => ids.map((id) => {
    const el = document.getElementById(id);
    el.scrollIntoView({ block: "center", inline: "nearest" });
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return { id: id, width: r.width, height: r.height, left: r.left, right: r.right,
             hit: hit !== null && (hit === el || el.contains(hit)) };
  });
  window.socketLoss = () => {
    state.socket = null;
    for (const settle of state.pending.values()) settle("connection closed");
    state.pending.clear();
    resetLive();
    state.phase = "lost";
    render();
  };
  return true;
})()"##;

/// Opens the dashboard and installs `FILES_PRELUDE`.
async fn open_files_page(binary: &Path) -> (Browser, Cdp, String) {
    let (browser, mut cdp, session) = open_dashboard(binary).await;
    let installed = cdp.evaluate(Some(session.as_str()), FILES_PRELUDE).await;
    assert_eq!(installed, json!(true), "the Files test helpers install");
    (browser, cdp, session)
}

/// COP-281 AC1: the Files tab's line and controls with no socket, no
/// session, an unknown capability, a peer that declines application
/// messages, an eligible peer, and a peer change; then every other tab.
const FILES_AVAILABILITY: &str = r##"(() => {
  const look = () => [document.getElementById("tab-files").textContent, shown("files-state"),
    shown("files-controls") !== null, shown("files-input") !== null, shown("files-send") !== null];
  document.getElementById("tab-files").click();
  const steps = [look()];
  fakeSocket();
  handle({ type: "hello", version: 1 });
  handle(statusOf(null));
  steps.push(look());
  handle(statusOf("W1AW"));
  steps.push(look());
  handle(statusOf("W1AW", false));
  steps.push(look());
  handle(statusOf("W1AW", true));
  steps.push(look());
  handle({ type: "session", state: "connected", remote_call: "K1ABC" });
  steps.push(look());
  handle(statusOf("K1ABC", true));
  steps.push(look());
  handle({ type: "session", state: "disconnected" });
  steps.push(look());
  const others = ["station", "chat", "monitor", "files"].map((name) => {
    document.getElementById("tab-" + name).click();
    return ["station", "chat", "files", "monitor"].map((panel) => document.getElementById(panel + "-panel").hidden);
  });
  return { steps: steps, others: others };
})()"##;

#[tokio::test]
async fn files_panel_requires_a_session_with_app_messages() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp
        .evaluate(Some(session.as_str()), FILES_AVAILABILITY)
        .await;
    drop(browser);
    let hidden = |line: &str| json!(["Files", line, false, false, false]);
    assert_eq!(
        result["steps"],
        json!([
            hidden("Not connected to coppad."),
            hidden("No session. Call a station on the Station tab to send files."),
            hidden("Checking whether the peer accepts files…"),
            hidden("This peer does not accept application messages. Files are unavailable."),
            ["Files", "Connected to W1AW", true, true, true],
            hidden("Checking whether the peer accepts files…"),
            ["Files", "Connected to K1ABC", true, true, true],
            hidden("No session. Call a station on the Station tab to send files."),
        ]),
        "the Files tab after each step: {result}"
    );
    assert_eq!(
        result["others"],
        json!([
            [false, true, true, true],
            [true, false, true, true],
            [true, true, true, false],
            [true, true, false, true],
        ]),
        "each tab shows only its own panel (station, chat, files, monitor): {result}"
    );
}

/// COP-281 AC2: picks 100 KB, 65,537 and 0 bytes, forcing a submit after
/// each, then exactly 65,536 bytes and Send. Counts every file read.
const FILES_SIZE_CHECKS: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  let reads = 0;
  const realRead = Blob.prototype.arrayBuffer;
  Blob.prototype.arrayBuffer = function () { reads += 1; return realRead.call(this); };
  const form = document.getElementById("files-form");
  const send = document.getElementById("files-send");
  const look = () => [shown("files-pick"), send.disabled, shown("files-limit")];
  const steps = [];
  for (const [size, name] of [[102400, "big.jpg"], [65537, "over.bin"], [0, "empty.txt"]]) {
    pickFile(new Uint8Array(size), name);
    steps.push(look());
    form.requestSubmit();
    await tick();
  }
  const readsBefore = reads;
  const offersBefore = sentOf("file_offer").length;
  const max = bytesOf(65536);
  pickFile(max, "max.bin");
  steps.push(look());
  send.click();
  await until(() => sentOf("file_offer").length === 1);
  Blob.prototype.arrayBuffer = realRead;
  const offer = sentOf("file_offer")[0];
  return { steps: steps, readsBefore: readsBefore, offersBefore: offersBefore, reads: reads,
           name: offer.name, dataLength: offer.data.length, same: same(b64(offer.data), max),
           keys: Object.keys(offer).sort() };
})()"##;

#[tokio::test]
async fn files_checks_size_before_read_or_offer() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp
        .evaluate_async(Some(session.as_str()), FILES_SIZE_CHECKS)
        .await;
    drop(browser);
    assert_eq!(
        result["steps"],
        json!([
            ["File exceeds the 64 KB limit.", true, "Limit 64 KB"],
            ["File exceeds the 64 KB limit.", true, "Limit 64 KB"],
            ["Choose a file with at least 1 byte.", true, "Limit 64 KB"],
            ["", false, "Limit 64 KB"],
        ]),
        "the picker message and Send after each choice: {result}"
    );
    assert_eq!(
        result["readsBefore"], 0,
        "a refused file is never read: {result}"
    );
    assert_eq!(
        result["offersBefore"], 0,
        "a refused file is never offered: {result}"
    );
    assert_eq!(result["reads"], 1, "the 65,536-byte file is read once");
    assert_eq!(result["name"], "max.bin");
    assert_eq!(result["dataLength"], 87_384, "65,536 bytes as base64");
    assert_eq!(result["same"], true, "the offer carries the file's bytes");
    assert_eq!(result["keys"], json!(["data", "id", "name", "type"]));
}

/// COP-281 AC3 and AC4: sends a 3,000-byte file and plays the daemon's
/// ack, offer, accept and progress on a controlled clock, with an ack, 100%
/// progress and events for other transfers that must not show `Delivered`.
const FILES_SEND: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  const bytes = bytesOf(3000);
  pickFile(bytes, "portrait.jpg");
  const steps = [];
  document.getElementById("files-send").click();
  steps.push(outView());
  await until(() => sentOf("file_offer").length === 1);
  const offer = sentOf("file_offer")[0];
  handle({ type: "ack", id: offer.id });
  steps.push(outView());
  handle({ type: "file_offer", request_id: offer.id, transfer_id: 1, direction: "out", name: "portrait.jpg",
           size: 3000, sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 1, state: "offered" });
  steps.push(outView());
  const realNow = now;
  let clock = 50000;
  now = () => clock;
  handle({ type: "file_state", transfer_id: 1, direction: "out", state: "accepted", timestamp_ms: 2 });
  clock += 1000;
  handle({ type: "file_progress", transfer_id: 1, direction: "out", bytes: 149, size: 3000 });
  steps.push(outView());
  clock += 2000;
  handle({ type: "file_progress", transfer_id: 1, direction: "out", bytes: 150, size: 3000 });
  steps.push(outView());
  handle({ type: "file_progress", transfer_id: 2, direction: "out", bytes: 3000, size: 3000 });
  handle({ type: "file_state", transfer_id: 2, direction: "out", state: "delivered", timestamp_ms: 3 });
  handle({ type: "file_state", transfer_id: 1, direction: "in", state: "delivered", timestamp_ms: 3 });
  handle({ type: "file_progress", transfer_id: 1, direction: "out", bytes: 100, size: 3000 });
  steps.push(outView());
  handle({ type: "file_progress", transfer_id: 1, direction: "out", bytes: 3000, size: 3000 });
  steps.push(outView());
  handle({ type: "file_state", transfer_id: 1, direction: "out", state: "delivered", timestamp_ms: 4 });
  steps.push(outView());
  handle(statusOf("W1AW", true, { files: [{ transfer_id: 1, direction: "out", name: "portrait.jpg",
    size: 3000, sha256: "0".repeat(64), remote_call: "W1AW", state: "accepted", bytes: 1500 }] }));
  steps.push(outView());
  now = realNow;
  return { steps: steps, keys: Object.keys(offer).sort(), name: offer.name,
           same: same(b64(offer.data), bytes),
           sendEnabled: !document.getElementById("files-send").disabled };
})()"##;

#[tokio::test]
async fn files_sends_and_tracks_peer_delivery() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp.evaluate_async(Some(session.as_str()), FILES_SEND).await;
    drop(browser);
    let name = "portrait.jpg";
    assert_eq!(
        result["steps"],
        json!([
            [name, null, "Preparing file…"],
            [name, null, "Preparing file…"],
            [
                name,
                "0 of 3,000 bytes delivered",
                "Waiting for the peer to accept…"
            ],
            [
                name,
                "149 of 3,000 bytes delivered",
                "Time left: estimating"
            ],
            [
                name,
                "150 of 3,000 bytes delivered",
                "Time left: about 57 s"
            ],
            [
                name,
                "150 of 3,000 bytes delivered",
                "Time left: about 57 s"
            ],
            [
                name,
                "3,000 of 3,000 bytes delivered",
                "Time left: about 1 s"
            ],
            [name, "3,000 of 3,000 bytes delivered", "Delivered"],
            [name, "3,000 of 3,000 bytes delivered", "Delivered"],
        ]),
        "the outgoing transfer after each step: {result}"
    );
    assert_eq!(result["keys"], json!(["data", "id", "name", "type"]));
    assert_eq!(result["name"], name);
    assert_eq!(result["same"], true, "the offer carries the original bytes");
    assert_eq!(
        result["sendEnabled"], true,
        "another file can be sent once this one is delivered"
    );
}

/// COP-281 AC5: a 20 KB offer arrives while the Station tab is open; then
/// Accept (pressed three times across both buttons) is refused, Decline is
/// acknowledged, a completion for the declined offer arrives, and a second
/// offer goes unanswered.
const FILES_OFFER: &str = r##"(() => {
  inSession("W1AW", true);
  let urls = 0;
  const realCreate = URL.createObjectURL;
  URL.createObjectURL = (b) => { urls += 1; return realCreate.call(URL, b); };
  const focusBefore = document.activeElement;
  offerIn(4, "photo.jpg", 20480);
  const arrival = { tab: document.getElementById("tab-files").textContent, open: state.tab,
                    focusKept: document.activeElement === focusBefore };
  document.getElementById("tab-files").click();
  const steps = [inView()];
  offerIn(4, "photo.jpg", 20480);
  const accept = document.getElementById("files-accept");
  const decline = document.getElementById("files-decline");
  accept.click();
  accept.click();
  decline.click();
  steps.push(inView());
  const accepts = sentOf("file_accept");
  const declinesWhileAnswering = sentOf("file_decline").length;
  handle({ type: "error", id: accepts[0].id, message: "No file offer with transfer_id 4 is waiting" });
  steps.push(inView());
  decline.click();
  const declines = sentOf("file_decline");
  handle({ type: "ack", id: declines[0].id });
  steps.push(inView());
  handle({ type: "file_state", transfer_id: 4, direction: "in", state: "declined",
           reason: "Declined on this station", timestamp_ms: 2 });
  steps.push(inView());
  completeIn(4, toB64(bytesOf(20480)), 20480);
  offerIn(5, "form.txt", 900);
  handle({ type: "file_state", transfer_id: 5, direction: "in", state: "unanswered",
           reason: "Nobody answered the offer within 120 seconds", timestamp_ms: 4 });
  steps.push(inView());
  URL.createObjectURL = realCreate;
  return { arrival: arrival, steps: steps, accepts: accepts.map((f) => f.transfer_id),
           declinesWhileAnswering: declinesWhileAnswering, declines: declines.map((f) => f.transfer_id),
           urls: urls, links: document.querySelectorAll("a[href]").length,
           tabAfter: document.getElementById("tab-files").textContent };
})()"##;

#[tokio::test]
async fn files_shows_an_offer_before_answering_it() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp.evaluate(Some(session.as_str()), FILES_OFFER).await;
    drop(browser);
    assert_eq!(
        result["arrival"],
        json!({ "tab": "Files (1 offer)", "open": "station", "focusKept": true }),
        "an offer marks the tab and leaves the open tab and focus alone: {result}"
    );
    let name = "photo.jpg";
    let size = "20 KB (20,480 bytes)";
    let airtime = "Estimated airtime: about 31 min at a reference link rate.";
    assert_eq!(
        result["steps"],
        json!([
            [name, size, airtime, null, null, true, true, false],
            [
                name,
                size,
                airtime,
                null,
                "Answering offer…",
                false,
                false,
                false
            ],
            [
                name,
                size,
                airtime,
                null,
                "Could not answer the offer: No file offer with transfer_id 4 is waiting",
                true,
                true,
                false
            ],
            [name, size, null, null, "Declined.", false, false, false],
            [name, size, null, null, "Declined.", false, false, false],
            [
                "form.txt",
                "900 bytes",
                null,
                null,
                "Transfer ended: Nobody answered the offer within 120 seconds",
                false,
                false,
                false
            ],
        ]),
        "the incoming transfer after each step: {result}"
    );
    assert_eq!(result["accepts"], json!([4]), "one file_accept: {result}");
    assert_eq!(result["declinesWhileAnswering"], 0, "{result}");
    assert_eq!(result["declines"], json!([4]), "one file_decline: {result}");
    assert_eq!(result["urls"], 0, "no download without Accept: {result}");
    assert_eq!(result["links"], 0, "no download link: {result}");
    assert_eq!(result["tabAfter"], "Files");
}

/// COP-281 AC6: a hostile file name, then an accepted 600-byte transfer
/// with a completion before Accept, one for another transfer, malformed and
/// short data, the good one twice, and the final state.
const FILES_DOWNLOAD: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  const blobs = [];
  const realCreate = URL.createObjectURL;
  URL.createObjectURL = (b) => { blobs.push(b); return realCreate.call(URL, b); };
  offerIn(5, "invoice\u202efdp.exe\u0007", 10);
  const reordering = document.getElementById("files-in-name").textContent;
  const hostile = "<img src=x onerror=\"window.pwned=1\">photo<b>.jpg";
  offerIn(6, hostile, 10);
  const heading = document.getElementById("files-in-name");
  const hostileView = { same: heading.textContent === hostile, children: heading.children.length,
                        injected: document.querySelectorAll("#files-panel img, #files-panel b").length };
  document.getElementById("files-decline").click();
  handle({ type: "ack", id: sentOf("file_decline")[0].id });
  handle({ type: "file_state", transfer_id: 6, direction: "in", state: "declined", timestamp_ms: 2 });
  const bytes = bytesOf(600);
  const good = toB64(bytes);
  offerIn(7, "photo.jpg", 600);
  completeIn(7, good, 600);
  const beforeAccept = blobs.length;
  document.getElementById("files-accept").click();
  handle({ type: "ack", id: sentOf("file_accept")[0].id });
  handle({ type: "file_state", transfer_id: 7, direction: "in", state: "accepted", timestamp_ms: 6 });
  handle({ type: "file_progress", transfer_id: 7, direction: "in", bytes: 300, size: 600 });
  const receiving = inView();
  completeIn(8, good, 600);
  completeIn(7, "!!!not base64!!!", 600);
  const malformed = inView();
  completeIn(7, toB64(bytes.subarray(0, 599)), 600);
  const afterBad = blobs.length;
  completeIn(7, good, 600);
  completeIn(7, good, 600);
  handle({ type: "file_state", transfer_id: 7, direction: "in", state: "complete", timestamp_ms: 7 });
  const ready = inView();
  URL.createObjectURL = realCreate;
  const link = document.getElementById("files-download");
  const content = new Uint8Array(await blobs[0].arrayBuffer());
  return { reordering: reordering, hostileView: hostileView, pwned: window.pwned === 1, beforeAccept: beforeAccept,
           afterBad: afterBad, receiving: receiving, malformed: malformed, ready: ready,
           blobs: blobs.length, type: blobs[0].type, same: same(content, bytes),
           download: link.getAttribute("download"), blobHref: link.href.startsWith("blob:"),
           inline: document.querySelectorAll("img, iframe, embed, object, video, audio").length };
})()"##;

#[tokio::test]
async fn files_downloads_only_an_accepted_completed_file() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let session = Some(session.as_str());
    let result = cdp.evaluate_async(session, FILES_DOWNLOAD).await;
    assert_eq!(
        result["hostileView"],
        json!({ "same": true, "children": 0, "injected": 0 }),
        "a file name is plain text: {result}"
    );
    assert_eq!(result["pwned"], false, "{result}");
    assert_eq!(
        result["reordering"], "invoice_fdp.exe_",
        "control and bidi-override characters in a name are replaced: {result}"
    );
    assert_eq!(
        result["beforeAccept"], 0,
        "no download before Accept: {result}"
    );
    assert_eq!(result["afterBad"], 0, "no download from bad data: {result}");
    let name = "photo.jpg";
    assert_eq!(
        result["receiving"],
        json!([
            name,
            "600 bytes",
            null,
            "300 of 600 bytes received",
            "Receiving file…",
            false,
            false,
            false
        ]),
        "{result}"
    );
    assert_eq!(
        result["malformed"],
        json!([
            name,
            "600 bytes",
            null,
            null,
            "The received file could not be read.",
            false,
            false,
            false
        ]),
        "{result}"
    );
    assert_eq!(
        result["ready"],
        json!([
            name,
            "600 bytes",
            null,
            null,
            "Ready to download.",
            false,
            false,
            true
        ]),
        "{result}"
    );
    assert_eq!(result["blobs"], 1, "one Blob URL: {result}");
    assert_eq!(result["type"], "application/octet-stream");
    assert_eq!(result["same"], true, "the Blob holds the original bytes");
    assert_eq!(result["download"], name);
    assert_eq!(result["blobHref"], true);
    assert_eq!(result["inline"], 0, "nothing received is rendered inline");

    // Save it the way an operator would, into a directory inside the
    // browser's profile, which `Browser`'s drop removes.
    let downloads = browser.profile.join("downloads");
    std::fs::create_dir(&downloads).expect("create the download directory");
    cdp.call(
        None,
        "Browser.setDownloadBehavior",
        json!({ "behavior": "allow", "downloadPath": downloads.display().to_string() }),
    )
    .await;
    cdp.evaluate(
        session,
        "document.getElementById(\"files-download\").click(), true",
    )
    .await;
    let saved = downloads.join(name);
    let expected: Vec<u8> = (0..600_u32).map(|i| ((i * 31 + 7) & 255) as u8).collect();
    let started = Instant::now();
    let content = loop {
        if let Ok(content) = std::fs::read(&saved) {
            if content.len() == expected.len() {
                break content;
            }
        }
        assert!(
            started.elapsed() < STEP,
            "{} was not saved within {STEP:?}",
            saved.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    drop(browser);
    assert_eq!(content, expected, "the saved file holds the original bytes");
}

/// COP-281 AC7: a refused request, a refusal after the ack, a read that
/// finishes after the session ended, a reply that arrives after it, a
/// download whose session ends, and an offer recovered from `status` after
/// a socket loss.
const FILES_RECOVERY: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  const send = document.getElementById("files-send");
  pickFile(bytesOf(3000), "portrait.jpg");
  const out = {};
  send.click();
  await until(() => sentOf("file_offer").length === 1);
  handle({ type: "error", id: sentOf("file_offer")[0].id, message: "boom" });
  out.refused = [outView(), send.disabled];
  send.click();
  await until(() => sentOf("file_offer").length === 2);
  handle({ type: "ack", id: sentOf("file_offer")[1].id });
  handle({ type: "file_offer", transfer_id: 2, direction: "out", name: "other.bin", size: 10,
           remote_call: "W1AW", timestamp_ms: 1, state: "offered" });
  out.otherClient = outView();
  handle({ type: "file_offer", request_id: sentOf("file_offer")[1].id, transfer_id: 3, direction: "out",
           name: "portrait.jpg", size: 3000, remote_call: "W1AW", timestamp_ms: 1, state: "failed",
           reason: "A file transfer to the peer is already in progress" });
  out.refusedAfterAck = [outView(), send.disabled];

  const realRead = Blob.prototype.arrayBuffer;
  let release = null;
  Blob.prototype.arrayBuffer = function () {
    const self = this;
    return new Promise((resolve) => { release = () => resolve(realRead.call(self)); });
  };
  send.click();
  out.reading = outView();
  handle({ type: "session", state: "disconnected" });
  out.ended = [shown("files-state"), shown("files-controls") !== null];
  release();
  await tick();
  Blob.prototype.arrayBuffer = realRead;
  out.lateReadOffers = sentOf("file_offer").length;

  handle(statusOf("W1AW", true));
  out.back = [shown("files-controls") !== null, send.disabled, shown("files-empty")];
  send.click();
  await until(() => sentOf("file_offer").length === 3);
  const stale = sentOf("file_offer")[2];
  handle({ type: "session", state: "disconnected" });
  handle(statusOf("W1AW", true));
  handle({ type: "ack", id: stale.id });
  handle({ type: "file_offer", request_id: stale.id, transfer_id: 4, direction: "out", name: "portrait.jpg",
           size: 3000, remote_call: "W1AW", timestamp_ms: 1, state: "failed", reason: "late" });
  out.staleReply = [outView(), shown("files-empty"), send.disabled];

  const revoked = [];
  const realRevoke = URL.revokeObjectURL;
  URL.revokeObjectURL = (u) => { revoked.push(u); realRevoke.call(URL, u); };
  offerIn(9, "photo.jpg", 6);
  document.getElementById("files-accept").click();
  handle({ type: "ack", id: sentOf("file_accept")[0].id });
  handle({ type: "file_state", transfer_id: 9, direction: "in", state: "complete", timestamp_ms: 8 });
  completeIn(9, toB64(bytesOf(6)), 6);
  const link = document.getElementById("files-download");
  const url = link.href;
  out.downloadBefore = [shown("files-download") !== null, url.startsWith("blob:")];
  handle({ type: "session", state: "connected", remote_call: "K1ABC" });
  out.downloadAfter = [revoked.length === 1 && revoked[0] === url, link.hasAttribute("href"),
                       shown("files-download") !== null, shown("files-in") !== null];
  URL.revokeObjectURL = realRevoke;

  handle(statusOf("K1ABC", true));
  offerIn(10, "late.txt", 40);
  socketLoss();
  out.lost = [shown("files-state"), shown("files-in") !== null, document.getElementById("tab-files").textContent];
  fakeSocket();
  handle({ type: "hello", version: 1 });
  handle(statusOf("K1ABC", true, { files: [{ transfer_id: 10, direction: "in", name: "late.txt", size: 40,
    sha256: "0".repeat(64), remote_call: "K1ABC", state: "offered", bytes: 0 }] }));
  out.recovered = [inView(), document.getElementById("tab-files").textContent];
  document.getElementById("files-accept").click();
  out.recoveredAccepts = sentOf("file_accept").map((f) => f.transfer_id);
  return out;
})()"##;

#[tokio::test]
async fn files_recovers_from_transfer_and_connection_errors() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp
        .evaluate_async(Some(session.as_str()), FILES_RECOVERY)
        .await;
    drop(browser);
    let name = "portrait.jpg";
    assert_eq!(
        result["refused"],
        json!([[name, null, "Not sent: boom"], false]),
        "a refused request frees Send: {result}"
    );
    assert_eq!(
        result["refusedAfterAck"],
        json!([
            [
                name,
                null,
                "Not sent: A file transfer to the peer is already in progress"
            ],
            false
        ]),
        "a refusal after the ack frees Send: {result}"
    );
    assert_eq!(
        result["otherClient"],
        json!([name, null, "Preparing file…"]),
        "another client's offer of another size is not this page's: {result}"
    );
    assert_eq!(result["reading"], json!([name, null, "Preparing file…"]));
    assert_eq!(
        result["ended"],
        json!([
            "No session. Call a station on the Station tab to send files.",
            false
        ]),
        "{result}"
    );
    assert_eq!(
        result["lateReadOffers"], 2,
        "a read that finishes after the session ended sends nothing: {result}"
    );
    assert_eq!(
        result["back"],
        json!([true, false, "No transfers yet."]),
        "{result}"
    );
    assert_eq!(
        result["staleReply"],
        json!([[null, null, null], "No transfers yet.", false]),
        "a reply to a request from an ended session changes nothing: {result}"
    );
    assert_eq!(result["downloadBefore"], json!([true, true]), "{result}");
    assert_eq!(
        result["downloadAfter"],
        json!([true, false, false, false]),
        "a peer change revokes and hides the download: {result}"
    );
    assert_eq!(
        result["lost"],
        json!(["Not connected to coppad.", false, "Files"]),
        "{result}"
    );
    assert_eq!(
        result["recovered"],
        json!([
            [
                "late.txt",
                "40 bytes",
                "Estimated airtime: about 1 min at a reference link rate.",
                null,
                null,
                true,
                true,
                false
            ],
            "Files (1 offer)"
        ]),
        "a reconnect brings the waiting offer back from status: {result}"
    );
    assert_eq!(
        result["recoveredAccepts"],
        json!([9, 10]),
        "the recovered offer can be accepted: {result}"
    );
}

/// COP-281 AC3/AC4, COP-353: another client's offer of the same name and
/// size is not this page's; only a push carrying this send's `request_id`
/// binds it. A push sequence replayed in validation: this page's 3,000-byte
/// `portrait.jpg` send is acknowledged, another client's 3,000-byte
/// `portrait.jpg` offer arrives as transfer 2 with no `request_id`, this
/// page's request is refused as transfer 3 with its `request_id`, and
/// transfer 2 is delivered. Then the `status.files` path, which never binds:
/// another client's same-name, same-size offer is listed, then this page's
/// own before its push; the push carrying `request_id` binds transfer 6.
/// Last, a refusal push that leaves out the size.
const FILES_SAME_SIZE: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  pickFile(bytesOf(3000), "portrait.jpg");
  const send = document.getElementById("files-send");
  send.click();
  await until(() => sentOf("file_offer").length === 1);
  const first = sentOf("file_offer")[0].id;
  handle({ type: "ack", id: first });
  const steps = [];
  handle({ type: "file_offer", transfer_id: 2, direction: "out", name: "portrait.jpg", size: 3000,
           sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 1, state: "offered" });
  steps.push(outView());
  handle({ type: "file_offer", request_id: first, transfer_id: 3, direction: "out", name: "portrait.jpg",
           size: 3000, sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 2, state: "failed",
           reason: "A file transfer to the peer is already in progress" });
  steps.push(outView());
  handle({ type: "file_state", transfer_id: 2, direction: "out", state: "accepted", timestamp_ms: 3 });
  handle({ type: "file_progress", transfer_id: 2, direction: "out", bytes: 3000, size: 3000 });
  handle({ type: "file_state", transfer_id: 2, direction: "out", state: "delivered", timestamp_ms: 4 });
  steps.push(outView());

  send.click();
  await until(() => sentOf("file_offer").length === 2);
  const second = sentOf("file_offer")[1].id;
  handle({ type: "ack", id: second });
  const entry = (id) => ({ transfer_id: id, direction: "out", name: "portrait.jpg", size: 3000,
    sha256: "0".repeat(64), remote_call: "W1AW", state: "offered", bytes: 0 });
  handle(statusOf("W1AW", true, { files: [entry(5)] }));
  steps.push(outView());
  handle(statusOf("W1AW", true, { files: [entry(6)] }));
  steps.push(outView());
  handle({ type: "file_offer", request_id: second, transfer_id: 6, direction: "out", name: "portrait.jpg",
           size: 3000, sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 5, state: "offered" });
  steps.push(outView());
  handle({ type: "file_state", transfer_id: 5, direction: "out", state: "delivered", timestamp_ms: 5 });
  steps.push(outView());
  const boundTo = state.files.out.id;

  handle({ type: "file_state", transfer_id: 6, direction: "out", state: "declined",
           reason: "The peer declined the file", timestamp_ms: 6 });
  send.click();
  await until(() => sentOf("file_offer").length === 3);
  const third = sentOf("file_offer")[2].id;
  handle({ type: "ack", id: third });
  handle({ type: "file_offer", request_id: third, transfer_id: 7, direction: "out", name: "portrait.jpg",
           remote_call: "W1AW", timestamp_ms: 7, state: "failed", reason: "The session is closing" });
  steps.push(outView());
  return { steps: steps, boundTo: boundTo };
})()"##;

#[tokio::test]
async fn files_ignores_another_clients_offer_of_the_same_size() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp
        .evaluate_async(Some(session.as_str()), FILES_SAME_SIZE)
        .await;
    drop(browser);
    let name = "portrait.jpg";
    let refused = "Not sent: A file transfer to the peer is already in progress";
    let waiting = json!([
        name,
        "0 of 3,000 bytes delivered",
        "Waiting for the peer to accept…"
    ]);
    assert_eq!(
        result["steps"],
        json!([
            [name, null, "Preparing file…"],
            [name, null, refused],
            [name, null, refused],
            [name, null, "Preparing file…"],
            [name, null, "Preparing file…"],
            waiting,
            waiting,
            [name, null, "Not sent: The session is closing"],
        ]),
        "another client's same-name, same-size offer never becomes this page's send: {result}"
    );
    assert_eq!(
        result["boundTo"], 6,
        "the page follows its own transfer by request_id: {result}"
    );
}

/// COP-353: coppad renames an offered file (here it strips U+2060, U+061C
/// and U+206A). The page follows its own offer by the `request_id` coppad
/// echoes, whatever name coppad gives it: it shows coppad's name, reaches
/// `Delivered` and frees Send.
const FILES_RENAMED: &str = r##"(async () => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  pickFile(bytesOf(3000), "re\u2060po\u061Crt\u206A.txt");
  const send = document.getElementById("files-send");
  send.click();
  await until(() => sentOf("file_offer").length === 1);
  const offer = sentOf("file_offer")[0];
  handle({ type: "ack", id: offer.id });
  const steps = [];
  handle({ type: "file_offer", request_id: offer.id, transfer_id: 1, direction: "out", name: "report.txt",
           size: 3000, sha256: "0".repeat(64), remote_call: "W1AW", timestamp_ms: 1, state: "offered" });
  steps.push(outView());
  handle({ type: "file_state", transfer_id: 1, direction: "out", state: "accepted", timestamp_ms: 2 });
  handle({ type: "file_progress", transfer_id: 1, direction: "out", bytes: 3000, size: 3000 });
  handle({ type: "file_state", transfer_id: 1, direction: "out", state: "delivered", timestamp_ms: 3 });
  steps.push(outView());
  return { steps: steps, sent: offer.name, sendEnabled: !send.disabled };
})()"##;

#[tokio::test]
async fn files_follows_its_own_offer_when_coppad_renames_it() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp
        .evaluate_async(Some(session.as_str()), FILES_RENAMED)
        .await;
    drop(browser);
    assert_eq!(
        result["sent"], "re\u{2060}po\u{61c}rt\u{206a}.txt",
        "the page offers the name the operator picked: {result}"
    );
    assert_eq!(
        result["steps"],
        json!([
            [
                "report.txt",
                "0 of 3,000 bytes delivered",
                "Waiting for the peer to accept…"
            ],
            ["report.txt", "3,000 of 3,000 bytes delivered", "Delivered"],
        ]),
        "the page follows its renamed offer to delivery: {result}"
    );
    assert_eq!(
        result["sendEnabled"], true,
        "another file can be sent once the renamed one is delivered: {result}"
    );
}

/// Presses and releases `key` on the page's focused element.
async fn press(cdp: &mut Cdp, session: Option<&str>, key: &str) {
    let (code, virtual_key, text) = match key {
        "Enter" => ("Enter", 13, "\r"),
        " " => ("Space", 32, " "),
        "Tab" => ("Tab", 9, ""),
        other => panic!("no key mapping for {other:?}"),
    };
    let mut down = json!({
        "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" },
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": virtual_key,
    });
    if !text.is_empty() {
        down["text"] = json!(text);
    }
    cdp.call(session, "Input.dispatchKeyEvent", down).await;
    cdp.call(
        session,
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": virtual_key }),
    )
    .await;
}

/// The id of the page's focused element, or "" for none.
async fn focused(cdp: &mut Cdp, session: Option<&str>) -> String {
    cdp.evaluate(
        session,
        "document.activeElement ? document.activeElement.id : \"\"",
    )
    .await
    .as_str()
    .unwrap_or_default()
    .to_string()
}

/// The accessible name Chromium's accessibility tree gives element `id`.
async fn accessible_name(cdp: &mut Cdp, session: Option<&str>, id: &str) -> String {
    let object = cdp
        .call(
            session,
            "Runtime.evaluate",
            json!({ "expression": format!("document.getElementById({})", json!(id)) }),
        )
        .await;
    let object_id = object["result"]["objectId"]
        .as_str()
        .unwrap_or_else(|| panic!("#{id} exists: {object}"))
        .to_string();
    let tree = cdp
        .call(
            session,
            "Accessibility.getPartialAXTree",
            json!({ "objectId": object_id, "fetchRelatives": false }),
        )
        .await;
    tree["nodes"][0]["name"]["value"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Checks each measured control against the 44 px touch bar at 390 px.
fn check_targets(measured: &Value, problems: &mut Vec<String>) {
    for control in measured.as_array().expect("measureIds returns an array") {
        let id = control["id"].as_str().unwrap_or("?");
        let (width, height) = (number(control, "width"), number(control, "height"));
        if width < MIN_TARGET || height < MIN_TARGET {
            problems.push(format!("#{id} is {width} x {height} CSS px"));
        }
        if number(control, "left") < 0.0 || number(control, "right") > WIDTH {
            problems.push(format!("#{id} leaves the viewport: {control}"));
        }
        if control["hit"] != json!(true) {
            problems.push(format!("a tap at the centre of #{id} misses it"));
        }
    }
}

/// COP-281 AC8: opens Files with Enter on its tab, walks the controls with
/// Tab, sends with Enter, accepts with Space and downloads with Enter, and
/// measures every Files control and its accessible name at 390 px.
#[tokio::test]
async fn files_controls_are_labelled_and_touch_sized() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let session = Some(session.as_str());
    cdp.call(
        session,
        "Emulation.setFocusEmulationEnabled",
        json!({ "enabled": true }),
    )
    .await;
    cdp.call(session, "Accessibility.enable", json!({})).await;
    let mut problems = Vec::new();

    cdp.evaluate(
        session,
        "inSession(\"W1AW\", true); offerIn(4, \"photo.jpg\", 20480); \
         document.getElementById(\"tab-files\").focus(); true",
    )
    .await;
    press(&mut cdp, session, "Enter").await;
    assert_eq!(
        cdp.evaluate(session, "state.tab").await,
        "files",
        "Enter on the Files tab opens it"
    );
    let mut order = Vec::new();
    for _ in 0..4 {
        press(&mut cdp, session, "Tab").await;
        order.push(focused(&mut cdp, session).await);
    }
    assert_eq!(
        order,
        [
            "tab-monitor",
            "files-input",
            "files-accept",
            "files-decline"
        ],
        "Tab reaches the picker and both answers (Send waits for a file)"
    );
    let offer_controls = cdp
        .evaluate(
            session,
            "measureIds([\"tab-files\", \"files-input\", \"files-send\", \"files-accept\", \"files-decline\"])",
        )
        .await;
    check_targets(&offer_controls, &mut problems);
    let mut names = Vec::new();
    for id in [
        "tab-files",
        "files-input",
        "files-send",
        "files-accept",
        "files-decline",
    ] {
        names.push((id, accessible_name(&mut cdp, session, id).await));
    }

    cdp.evaluate(
        session,
        "pickFile(bytesOf(3000), \"portrait.jpg\"); document.getElementById(\"files-input\").focus(); true",
    )
    .await;
    press(&mut cdp, session, "Tab").await;
    assert_eq!(focused(&mut cdp, session).await, "files-send");
    press(&mut cdp, session, "Enter").await;
    cdp.wait_until(session, "sentOf(\"file_offer\").length === 1")
        .await;

    cdp.evaluate(
        session,
        "document.getElementById(\"files-accept\").focus(); true",
    )
    .await;
    press(&mut cdp, session, " ").await;
    assert_eq!(
        cdp.evaluate(session, "sentOf(\"file_accept\").map((f) => f.transfer_id)")
            .await,
        json!([4]),
        "Space on Accept answers the offer"
    );
    assert_eq!(
        focused(&mut cdp, session).await,
        "files-in-name",
        "focus moves to the transfer when its buttons go"
    );
    cdp.evaluate(
        session,
        "handle({ type: \"ack\", id: sentOf(\"file_accept\")[0].id }); \
         completeIn(4, toB64(bytesOf(20480)), 20480); \
         window.downloads = 0; \
         document.getElementById(\"files-download\").addEventListener(\"click\", (e) => { \
           window.downloads += 1; e.preventDefault(); }); true",
    )
    .await;
    press(&mut cdp, session, "Tab").await;
    assert_eq!(focused(&mut cdp, session).await, "files-download");
    press(&mut cdp, session, "Enter").await;
    assert_eq!(
        cdp.evaluate(session, "window.downloads").await,
        1,
        "Enter on Download file activates it"
    );
    let download = cdp
        .evaluate(session, "measureIds([\"files-download\"])")
        .await;
    check_targets(&download, &mut problems);
    names.push((
        "files-download",
        accessible_name(&mut cdp, session, "files-download").await,
    ));
    let width = cdp
        .evaluate(
            session,
            "[window.innerWidth, document.documentElement.scrollWidth]",
        )
        .await;
    drop(browser);

    for (id, name) in &names {
        let wanted = match *id {
            "tab-files" => "Files (1 offer)",
            "files-input" => "File to send",
            "files-send" => "Send file",
            "files-accept" => "Accept",
            "files-decline" => "Decline",
            _ => "Download file",
        };
        if !name.starts_with(wanted) {
            problems.push(format!(
                "#{id}'s accessible name is {name:?}, not {wanted:?}"
            ));
        }
    }
    if width[1].as_f64() > width[0].as_f64() {
        problems.push(format!("the page scrolls sideways: {width}"));
    }
    assert!(
        problems.is_empty(),
        "the Files tab at {WIDTH} px:\n  {}",
        problems.join("\n  ")
    );
}

/// COP-281 AC9: plays a transfer and the start of a second one on a
/// controlled clock and timer queue, and records every publication in the
/// Files live region with a MutationObserver.
const FILES_ANNOUNCE: &str = r##"(() => {
  inSession("W1AW", true);
  document.getElementById("tab-files").click();
  const live = document.getElementById("files-live");
  const realNow = now;
  const realSet = window.setTimeout;
  const realClear = window.clearTimeout;
  let clock = 100000;
  let timers = [];
  let nextTimer = 1;
  now = () => clock;
  window.setTimeout = (fn, ms) => { const id = nextTimer++; timers.push({ id: id, fn: fn, at: clock + ms }); return id; };
  window.clearTimeout = (id) => { timers = timers.filter((t) => t.id !== id); };
  const pubs = [];
  const observer = new MutationObserver(() => {});
  observer.observe(live, { childList: true, characterData: true, subtree: true });
  const take = () => { if (observer.takeRecords().length > 0) pubs.push([clock - 100000, live.textContent]); };
  const advance = (to) => {
    for (;;) {
      const due = timers.filter((t) => t.at <= 100000 + to).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      timers = timers.filter((t) => t !== due);
      clock = due.at;
      due.fn();
      take();
    }
    clock = 100000 + to;
    take();
  };
  const play = (msg) => { handle(msg); take(); };
  const out = (id, extra) => Object.assign({ transfer_id: id, direction: "out" }, extra);
  const visible = () => document.getElementById("files-out-bytes").textContent + " | " +
    document.getElementById("files-out-status").textContent;
  play(Object.assign({ type: "file_offer", name: "portrait.jpg", size: 3000, remote_call: "W1AW",
    timestamp_ms: 1, state: "offered" }, out(1)));
  play(Object.assign({ type: "file_state", state: "accepted", timestamp_ms: 2 }, out(1)));
  advance(1000);
  play(Object.assign({ type: "file_progress", bytes: 150, size: 3000 }, out(1)));
  advance(5000);
  play(Object.assign({ type: "file_progress", bytes: 600, size: 3000 }, out(1)));
  advance(9999);
  play(Object.assign({ type: "file_progress", bytes: 900, size: 3000 }, out(1)));
  const at9999 = [pubs.length, visible()];
  advance(10000);
  advance(10001);
  play(Object.assign({ type: "file_progress", bytes: 3000, size: 3000 }, out(1)));
  play(Object.assign({ type: "file_state", state: "delivered", timestamp_ms: 3 }, out(1)));
  const delivered = [pubs.length, visible()];
  advance(19999);
  const before20000 = pubs.length;
  advance(20000);
  advance(21000);
  play(Object.assign({ type: "file_offer", name: "report.txt", size: 1000, remote_call: "W1AW",
    timestamp_ms: 4, state: "offered" }, out(2)));
  advance(25000);
  play(Object.assign({ type: "file_progress", bytes: 100, size: 1000 }, out(2)));
  advance(29999);
  const before30000 = pubs.length;
  advance(30000);
  now = realNow;
  window.setTimeout = realSet;
  window.clearTimeout = realClear;
  observer.disconnect();
  return { pubs: pubs, at9999: at9999, delivered: delivered, before20000: before20000,
           before30000: before30000, pending: timers.length,
           attrs: [live.getAttribute("aria-live"), live.getAttribute("aria-atomic")],
           inPanel: live.closest("[role=tabpanel]") !== null,
           holdsVisible: live.contains(document.getElementById("files-out")) };
})()"##;

#[tokio::test]
async fn files_announces_progress_at_most_once_every_ten_seconds() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_files_page(&binary).await;
    let result = cdp.evaluate(Some(session.as_str()), FILES_ANNOUNCE).await;
    drop(browser);
    assert_eq!(
        result["pubs"],
        json!([
            [
                0,
                "portrait.jpg: 0 of 3,000 bytes delivered. Waiting for the peer to accept…"
            ],
            [
                10000,
                "portrait.jpg: 900 of 3,000 bytes delivered. Time left: about 24 s"
            ],
            [
                20000,
                "portrait.jpg: 3,000 of 3,000 bytes delivered. Delivered"
            ],
            [
                30000,
                "report.txt: 100 of 1,000 bytes delivered. Time left: estimating"
            ],
        ]),
        "one publication per 10 s, each the latest text: {result}"
    );
    assert_eq!(
        result["at9999"],
        json!([1, "900 of 3,000 bytes delivered | Time left: about 24 s"]),
        "visible progress updates at once while the live region waits: {result}"
    );
    assert_eq!(
        result["delivered"],
        json!([2, "3,000 of 3,000 bytes delivered | Delivered"]),
        "Delivered shows at once and is announced at the 10 s mark: {result}"
    );
    assert_eq!(result["before20000"], 2, "{result}");
    assert_eq!(
        result["before30000"], 3,
        "the gate holds across transfers: {result}"
    );
    assert_eq!(result["pending"], 0, "{result}");
    assert_eq!(result["attrs"], json!(["polite", "true"]), "{result}");
    assert_eq!(result["inPanel"], false, "heard from every tab: {result}");
    assert_eq!(result["holdsVisible"], false, "{result}");
}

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

    /// Evaluates `expression`, waits for the promise it returns to settle,
    /// and returns its value as JSON (COP-281: file reads are asynchronous).
    async fn evaluate_async(&mut self, session: Option<&str>, expression: &str) -> Value {
        let result = self
            .call(
                session,
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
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

const COP357_TUNE_FLOW: &str = r##"(() => {
  const button = document.getElementById('tune-single');
  const two = document.getElementById('tune-two');
  const sent = [];
  const view = () => [button.textContent, button.disabled, two.disabled, sent.filter(x => x.type === 'tune')];
  const socket = () => ({readyState: WebSocket.OPEN, send: text => sent.push(JSON.parse(text)), close: () => {}});
  const steps = [view()];
  state.socket = socket(); state.phase = 'connecting'; render(); steps.push(view());
  handle({type:'hello', version:1}); steps.push(view());
  handle({type:'status'}); steps.push(view());
  handle({type:'status', tune_single_hz:575.5}); steps.push(view());
  handle({type:'status', tune_single_hz:299}); const lowInvalid = view();
  handle({type:'status', tune_single_hz:3001}); const highInvalid = view();
  handle({type:'status', tune_single_hz:575}); steps.push(view());
  two.click(); button.click(); steps.push(view());
  const lastTune = sent.filter(x => x.type === 'tune').at(-1);
  handle({type:'error', id:lastTune.id, message:'No callsign is set; set MYCALL before TUNE'});
  const refusal = document.getElementById('tune-result').textContent;
  handle({type:'ptt', state:true}); steps.push(view());
  handle({type:'ptt', state:false});
  const old = state.socket;
  state.socket = null; resetLive(); state.phase = 'lost'; render(); steps.push(view());
  state.socket = socket(); state.phase = 'connecting'; render(); steps.push(view());
  handle({type:'hello', version:1}); steps.push(view());
  button.click(); steps.push(view());
  handle({type:'status', tune_single_hz:1500}); button.click(); steps.push(view());
  const RealWebSocket = window.WebSocket;
  class FakeWebSocket {
    static OPEN = 1;
    constructor() { this.readyState = 1; }
    send() {}
    close() {}
  }
  window.WebSocket = FakeWebSocket;
  connect(false);
  const stale = state.socket;
  connect(false);
  stale.onmessage({data:JSON.stringify({type:'status', tune_single_hz:575})});
  const staleIgnored = state.tuneSingleHz === null;
  window.WebSocket = RealWebSocket;
  return {steps, lowInvalid, highInvalid, refusal, staleIgnored, oldSocketDifferent: old !== state.socket};
})()"##;

#[tokio::test]
async fn cop357_dashboard_uses_current_tune_frequency() {
    let Some(binary) = browser_or_skip() else {
        return;
    };
    let (browser, mut cdp, session) = open_dashboard(&binary).await;
    let result = cdp.evaluate(Some(session.as_str()), COP357_TUNE_FLOW).await;
    drop(browser);
    let steps = result["steps"].as_array().expect("steps");
    for i in [0, 1, 2, 3, 4, 8, 9, 10, 11] {
        assert_eq!(steps[i][0], "Single tone", "step {i}: {result}");
        assert_eq!(steps[i][1], true, "step {i}: {result}");
    }
    for invalid in [&result["lowInvalid"], &result["highInvalid"]] {
        assert_eq!(invalid[0], "Single tone");
        assert_eq!(invalid[1], true);
    }
    assert_eq!(steps[5][0], "Single tone 575 Hz");
    assert_eq!(steps[5][1], false);
    let requests = steps[6][3].as_array().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["seconds"], 10);
    assert!(requests[0].get("single_hz").is_none());
    assert_eq!(requests[1]["single_hz"], 575);
    assert_eq!(steps[7][1], true);
    assert_eq!(
        steps[11][3], steps[10][3],
        "a click before fresh status sends nothing"
    );
    assert_eq!(
        result["refusal"],
        "TUNE: refused: No callsign is set; set MYCALL before TUNE"
    );
    assert_eq!(steps[12][0], "Single tone 1500 Hz");
    assert_eq!(
        steps[12][3].as_array().unwrap().last().unwrap()["single_hz"],
        1500
    );
    assert_eq!(result["oldSocketDifferent"], true);
    assert_eq!(result["staleIgnored"], true);
}
