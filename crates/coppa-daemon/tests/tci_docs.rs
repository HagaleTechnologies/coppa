//! COP-282: the operator docs, example config, changelog and the CI and
//! release feature lists describe the TCI client.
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

/// The single line of `text` that contains `needle`.
fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    let lines: Vec<&str> = text.lines().filter(|l| l.contains(needle)).collect();
    assert_eq!(
        lines.len(),
        1,
        "expected one line with {needle:?}: {lines:?}"
    );
    lines[0]
}

const OPERATING: &str = "docs/OPERATING.md";

#[test]
fn operating_guide_has_a_tci_section() {
    let guide = read(OPERATING);
    let tci = section(&guide, "## Connecting to an SDR over TCI");
    for needle in [
        "backend = \"tci\"",
        "ptt_method = \"tci\"",
        "tci_address",
        "TX_CHRONO",
        "TCI connection lost; reconnecting",
        "TRX:0,false;",
        "max_tx_duration_s",
        "48000",
        // COP-395: the single stop-time attempt and what it cannot cover.
        "one bounded connection attempt",
        "the radio can stay keyed",
    ] {
        assert!(tci.contains(needle), "TCI section lacks {needle:?}");
    }
}

#[test]
fn ptt_safety_names_tci_and_the_guardian_gap() {
    let guide = read(OPERATING);
    let safety = section(&guide, "## PTT safety when coppad stops");
    assert!(safety.contains("COP-282"), "PTT safety lacks COP-282");
    let uncovered = section(&guide, "### What is not covered");
    assert!(uncovered.contains("TCI"), "What is not covered lacks TCI");
    assert!(
        uncovered.contains("guardian does not cover TCI"),
        "What is not covered does not say the guardian misses TCI"
    );
    let guardian = section(&guide, "### The PTT guardian");
    assert!(
        guardian.contains("TCI"),
        "The PTT guardian section does not say it is not started for TCI"
    );
}

#[test]
fn freq_docs_name_tci() {
    let guide = read(OPERATING);
    let freq = section(&guide, "## Rig frequency and mode from a host (FREQ, MODE)");
    assert!(
        freq.contains("\"tci\""),
        "OPERATING FREQ section lacks \"tci\""
    );
    let host_api = read("docs/HOST-API.md");
    let row = line_with(&host_api, "| `FREQ` / `FREQ <hz>` |");
    assert!(
        row.contains("\"tci\""),
        "HOST-API FREQ row lacks \"tci\": {row}"
    );
}

#[test]
fn limitations_has_a_cop_282_section() {
    let doc = read("docs/LIMITATIONS.md");
    let tci = section(&doc, "## COP-282 TCI client");
    for needle in [
        "little-endian",
        "ExpertSDR3",
        "Thetis",
        // COP-395: the stop-time unkey is one attempt, and can still fail.
        "COP-395",
        "one connection attempt",
        "can still leave the radio keyed",
    ] {
        assert!(tci.contains(needle), "COP-282 section lacks {needle:?}");
    }
}

#[test]
fn example_config_shows_tci() {
    let example = read("coppad.toml.example");
    assert!(example.contains("backend = \"tci\""));
    assert!(example.contains("tci_address"));
}

#[test]
fn changelog_has_a_cop_282_entry() {
    let changelog = read("CHANGELOG.md");
    let unreleased = changelog
        .split("\n## ")
        .find(|s| s.starts_with("Unreleased"))
        .expect("CHANGELOG.md has an Unreleased section");
    assert!(unreleased.contains("COP-282"), "Unreleased lacks COP-282");
}

/// COP-395: `close_gracefully` ignores a failed Close write and stops
/// draining on a timeout or read error, so the release note may say only that
/// the Close lowers the risk of a reset, not that the unkey always survives.
#[test]
fn changelog_cop_395_entry_keeps_the_close_residual_risk() {
    let changelog = read("CHANGELOG.md");
    let entry = line_with(&changelog, "- COP-395:");
    assert!(
        !entry.contains("does not reset away"),
        "COP-395 entry promises the unkey survives the close: {entry}"
    );
    assert!(
        entry.contains("can still leave the unkey undelivered"),
        "COP-395 entry lacks the Close residual risk: {entry}"
    );
}

#[test]
fn ci_and_release_lists_name_the_tci_feature() {
    let release = read(".github/workflows/release.yml");
    assert!(line_with(&release, "RELEASE_FEATURES:").contains("coppa-daemon/tci"));
    let smoke = read("tools/release/smoke-linux.sh");
    assert!(line_with(&smoke, "DAEMON_FEATURES=").contains(",tci,"));
    let ci = read(".github/workflows/ci.yml");
    assert!(line_with(&ci, "cargo test --workspace --features cpal-backend").contains(",tci "));
    assert!(line_with(&ci, "cargo build --release -p coppa-daemon").contains(",tci"));
    let full = read("tools/ci/run-full-tests.sh");
    assert!(line_with(&full, "features=").contains(",tci"));
}
