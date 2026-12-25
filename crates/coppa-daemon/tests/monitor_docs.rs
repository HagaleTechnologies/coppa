//! COP-275 (AC16, AC17): the host API reference, the operating guide, the
//! limitations list and the changelog explain the channel monitor.
use std::path::PathBuf;

fn read(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The text of the section that starts at `heading` (which must be a whole
/// line), up to the next heading of the same or a higher level. Lines inside
/// fenced code blocks are never headings.
fn section<'a>(page: &'a str, heading: &str) -> &'a str {
    let start = page
        .find(&format!("\n{heading}\n"))
        .unwrap_or_else(|| panic!("page lacks the heading {heading:?}"))
        + 1;
    let rest = &page[start..];
    let level = heading.len() - heading.trim_start_matches('#').len();
    let mut in_fence = false;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        let hashes = line.len() - line.trim_start_matches('#').len();
        if offset > 0
            && !in_fence
            && hashes > 0
            && hashes <= level
            && line[hashes..].starts_with(' ')
        {
            return &rest[..offset];
        }
        offset += line.len();
    }
    rest
}

/// Every field of a `monitor` message.
const FIELDS: [&str; 12] = [
    "direction",
    "timestamp_ms",
    "source",
    "destination",
    "ssid",
    "kind",
    "waveform",
    "speed_level",
    "snr_db",
    "payload_bytes",
    "text",
    "base64",
];

/// Every `kind` a `monitor` message can carry.
const KINDS: [&str; 13] = [
    "data",
    "ack",
    "connect_req",
    "connect_ack",
    "connect_cfm",
    "disconnect",
    "beacon",
    "keepalive",
    "relay",
    "datagram",
    "outer_data",
    "floor_fragment",
    "floor_fragment_ack",
];

#[test]
fn host_api_documents_the_monitor_stream() {
    let host_api = read("docs/HOST-API.md");
    let requests = section(&host_api, "### Requests");
    let request_row = requests
        .lines()
        .find(|line| line.starts_with("| `{\"type\":\"monitor\",\"enabled\":true"))
        .expect("HOST-API.md's request table has a monitor row");
    assert!(request_row.contains("`ack`"), "{request_row}");

    let sends = section(&host_api, "### Messages coppad sends");
    let lossy_row = sends
        .lines()
        .find(|line| line.starts_with('|') && line.contains("`monitor`"))
        .expect("HOST-API.md's message table has a monitor row");
    assert!(lossy_row.ends_with("| lossy |"), "{lossy_row}");

    let monitor = section(&host_api, "### Channel monitor");
    for field in FIELDS {
        assert!(
            monitor.contains(&format!("`{field}`")),
            "the Channel monitor section lacks the field {field}"
        );
    }
    for kind in KINDS {
        assert!(
            monitor.contains(&format!("`{kind}`")),
            "the Channel monitor section lacks the kind {kind}"
        );
    }
    for needle in [
        "{\"type\":\"monitor\",\"enabled\":true",
        "{\"type\":\"monitor\",\"enabled\":false",
        "\"direction\":\"rx\"",
        "\"direction\":\"tx\"",
        "`ofdm`",
        "`floor`",
        "Not listed",
        "lossy",
        "Invalid message:",
        "WsClientMessage::Monitor",
        "WsServerMessage::Monitor(MonitorFrame)",
    ] {
        assert!(
            monitor.contains(needle),
            "the Channel monitor section lacks {needle}"
        );
    }
}

#[test]
fn operating_guide_explains_the_monitor_tab() {
    let operating = read("docs/OPERATING.md");
    let protocol = section(&operating, "### Dashboard protocol v1");
    assert!(
        protocol.contains("{\"type\":\"monitor\",\"enabled\":true}"),
        "Dashboard protocol v1 lacks the monitor opt-in"
    );
    assert!(
        protocol.contains("HOST-API.md#channel-monitor"),
        "Dashboard protocol v1 does not point at HOST-API's Channel monitor"
    );

    let dashboard = section(&operating, "## Operator dashboard");
    assert!(
        dashboard.contains("The page has three tabs"),
        "the Operator dashboard section does not say the page has three tabs"
    );
    let tab = section(dashboard, "### The Monitor tab");
    for needle in ["200", "reload", "`binary`", "`floor`", "→ all", "12"] {
        assert!(
            tab.contains(needle),
            "The Monitor tab section lacks {needle}"
        );
    }
}

#[test]
fn limitations_and_changelog_record_the_monitor() {
    let limitations = read("docs/LIMITATIONS.md");
    let heading = "\n## COP-275 channel monitor\n";
    let at = limitations
        .rfind(heading)
        .expect("LIMITATIONS.md has a COP-275 channel monitor section");
    assert!(
        !limitations[at + heading.len()..].contains("\n## "),
        "the COP-275 channel monitor section is not the last section"
    );

    let changelog = read("CHANGELOG.md");
    let next = changelog
        .find("\n## Unreleased: 0.19.0\n")
        .expect("CHANGELOG.md has an Unreleased: 0.19.0 heading");
    let previous = changelog
        .find("\n## Unreleased: 0.18.0\n")
        .expect("CHANGELOG.md has an Unreleased: 0.18.0 heading");
    assert!(next < previous, "0.19.0 must sit above 0.18.0");
    let release = section(&changelog, "## Unreleased: 0.19.0");
    for needle in [
        "COP-275",
        "**Rust API, breaking for exhaustive matches:**",
        "WsClientMessage::Monitor",
        "WsServerMessage::Monitor",
        "MonitorFrame",
        "MonitorDirection",
        "MonitorFrameKind",
        "MonitorWaveform",
        "**Crate version:** 0.19.0",
        "**Air-protocol version:** unchanged",
        "**Host-API version:** 1, unchanged",
        "**C ABI version:** unchanged",
    ] {
        assert!(
            release.contains(needle),
            "the 0.19.0 changelog entry lacks {needle}"
        );
    }
}
