//! COP-304 (AC12): the operating guide, the limitations list, the Raspberry
//! Pi guide and the changelog state that coppad exits with status 1 when its
//! sound card disappears, and since COP-330 the KISS TNC does too.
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

const TNC: &str = "docs/TNC.md";
const OPERATING: &str = "docs/OPERATING.md";
const LIMITATIONS: &str = "docs/LIMITATIONS.md";
const PI: &str = "docs/tutorials/raspberry-pi-install.md";

#[test]
fn operating_guide_states_the_exit_outcome() {
    let page = read(OPERATING);
    let text = section(&page, "## When the sound card disappears");
    for needle in [
        "status 1",
        "Audio device lost; stopping coppad so its service manager can restart it",
        "audio input device lost",
        "xrun",
        "/health",
        "COP-330",
    ] {
        assert!(text.contains(needle), "the section lacks {needle:?}");
    }
    assert!(
        section(&page, "## PTT safety when coppad stops").contains("COP-304"),
        "the PTT table lacks the audio-loss row"
    );
    assert!(
        section(&page, "### Health check").contains("When the sound card disappears"),
        "the health check does not name the exception"
    );
}

#[test]
fn limitations_health_bullet_no_longer_lists_a_dead_audio_stream() {
    let page = read(LIMITATIONS);
    let health = page
        .lines()
        .find(|line| line.starts_with("- **Health and mDNS discovery"))
        .expect("the health bullet");
    assert!(!health.contains("a dead audio stream, rigctld"), "{health}");
    assert!(health.contains("rigctld lost after startup"), "{health}");
    assert!(health.contains("COP-304"), "{health}");
    assert!(
        page.lines().any(|line| line.starts_with("- **")
            && line.contains("COP-304")
            && line.contains("unplugged")),
        "no bullet records what COP-304 did not verify"
    );
}

#[test]
fn pi_guide_says_an_unplug_restarts_coppad() {
    let page = read(PI);
    assert!(!page.contains("does **not** make it exit"));
    for heading in ["## 10. What the unit does", "## 11. Troubleshooting"] {
        assert!(
            section(&page, heading).contains("audio input device lost"),
            "{heading} lacks the device-lost line"
        );
    }
}

#[test]
fn changelog_has_a_cop_304_entry() {
    let page = read("CHANGELOG.md");
    let text = section(&page, "## Unreleased: 0.20.0");
    for needle in ["COP-304", "status 1", "LiveSource::read"] {
        assert!(text.contains(needle), "the 0.20.0 notes lack {needle:?}");
    }
}

#[test]
fn tnc_guide_states_the_exit_outcome() {
    let page = read(TNC);
    let text = section(&page, "## When the sound card disappears");
    for needle in [
        "status 1",
        "Audio device lost; stopping the TNC so its supervisor can restart it",
        "audio input device lost",
        "xrun",
        "ExecReload",
        "COP-330",
    ] {
        assert!(text.contains(needle), "TNC guide lacks {needle:?}");
    }
    assert!(section(&page, "## PTT failures").contains("lost sound card"));
}

#[test]
fn operating_guide_says_the_tnc_exits_too() {
    let page = read(OPERATING);
    let text = section(&page, "## When the sound card disappears");
    assert!(!text.contains("the TNC no longer receives"));
    assert!(!text.contains("keeps running; making it"));
    assert!(text.contains("Audio device lost; stopping the TNC so its supervisor can restart it"));
    assert!(section(&page, "## PTT safety when coppad stops").contains("COP-330"));
}

#[test]
fn limitations_no_longer_say_the_tnc_keeps_running_deaf() {
    let page = read(LIMITATIONS);
    assert!(!page.contains("keeps running deaf after an input loss"));
    assert!(page.lines().any(
        |line| line.starts_with("- **A lost sound card ends the KISS TNC")
            && line.contains("COP-330")
            && line.contains("unplug")
    ));
}

#[test]
fn changelog_has_a_cop_330_entry() {
    let page = read("CHANGELOG.md");
    let text = section(&page, "## Unreleased: 0.22.0");
    for needle in ["COP-330", "status 1", "coppa tnc"] {
        assert!(text.contains(needle), "changelog lacks {needle:?}");
    }
}
