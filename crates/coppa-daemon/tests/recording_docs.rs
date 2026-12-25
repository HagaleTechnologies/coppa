//! COP-278 (AC17): the operating guide, the field-report form, the
//! limitations list and the changelog explain received-audio recording.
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

#[test]
fn operating_guide_and_field_report_explain_recordings() {
    let operating = read("docs/OPERATING.md");
    let recording = section(&operating, "## Recording received audio");
    let attaching = section(recording, "### Attaching a recording to a field report");
    for needle in [
        "ReadWritePaths=",
        "coppa rx --json --profile",
        "tx_on",
        "tx_off",
        "frame_failed",
        "max_total_mb",
        "max_file_minutes",
        "Recording stopped",
    ] {
        assert!(
            recording.contains(needle),
            "OPERATING.md recording section lacks {needle}"
        );
    }
    for needle in [
        "Recording of the failure",
        "zip",
        "sudo cp",
        "chown",
        "25 MB",
    ] {
        assert!(
            attaching.contains(needle),
            "the attaching subsection lacks {needle}"
        );
    }
    let restart_only = operating
        .split("\n\n")
        .find(|paragraph| paragraph.starts_with("Restart-only:"))
        .expect("OPERATING.md has a restart-only paragraph");
    assert!(restart_only.contains("`[recording]`"), "{restart_only}");
    assert!(
        operating.contains("| `Recording received audio` |"),
        "startup table row"
    );

    let form = read(".github/ISSUE_TEMPLATE/field-report.yml");
    let field = form
        .split("\n  - type: ")
        .find(|item| item.contains("id: recording"))
        .expect("the field-report form has a recording field");
    assert!(field.starts_with("textarea"), "{field}");
    for needle in [
        "label: Recording of the failure",
        "Attaching a recording to a field report",
        "placeholder: Drag the zip here, or paste a link to it",
    ] {
        assert!(
            field.contains(needle),
            "the recording field lacks {needle}:\n{field}"
        );
    }
    assert!(
        !field.contains("required: true"),
        "the recording field is optional"
    );

    let limitations = read("docs/LIMITATIONS.md");
    assert!(limitations.contains("\n## COP-278 received-audio recording\n"));
    let changelog = read("CHANGELOG.md");
<<<<<<< HEAD
    // COP-270: a later release can open its own Unreleased section above
    // 0.18.0's, so search every Unreleased section, not only the first.
    let mut unreleased = changelog
        .split("\n## ")
        .filter(|release| release.starts_with("Unreleased"))
        .peekable();
    assert!(
        unreleased.peek().is_some(),
        "CHANGELOG.md has an Unreleased section"
    );
    assert!(
        unreleased.any(|release| release.contains("COP-278")),
        "the Unreleased section lacks COP-278"
=======
    assert!(
        changelog
            .split("\n## ")
            .filter(|release| release.starts_with("Unreleased"))
            .any(|release| release.contains("COP-278")),
        "no Unreleased section of CHANGELOG.md names COP-278"
>>>>>>> f5acf4c4c180ad71f3f441591c318571b0742462
    );
}
