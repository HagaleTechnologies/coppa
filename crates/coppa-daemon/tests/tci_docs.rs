//! COP-282 operator and release feature contracts.

fn read(path: &str) -> String {
    std::fs::read_to_string(format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn operating_guide_has_a_tci_section() {
    let guide = read("docs/OPERATING.md");
    let section = guide
        .split("## Connecting to an SDR over TCI")
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    for word in [
        "backend = \"tci\"",
        "ptt_method = \"tci\"",
        "tci_address",
        "TX_CHRONO",
        "TCI connection lost; reconnecting",
        "TRX:0,false;",
        "max_tx_duration_s",
        "48000",
    ] {
        assert!(section.contains(word), "{word}");
    }
}

#[test]
fn ptt_safety_names_tci_and_the_guardian_gap() {
    let guide = read("docs/OPERATING.md");
    assert!(guide.contains("The TCI connection drops (COP-282)"));
    assert!(guide.contains("guardian does not cover TCI"));
}

#[test]
fn freq_docs_name_tci() {
    assert!(read("docs/OPERATING.md")
        .contains("FREQ` reads also work with `[radio] ptt_method = \"tci\""));
    assert!(read("docs/HOST-API.md").contains("or `\"tci\"` for reads"));
}

#[test]
fn limitations_has_a_cop_282_section() {
    let doc = read("docs/LIMITATIONS.md");
    let section = doc.split("## COP-282 TCI client").nth(1).unwrap();
    for word in ["little-endian", "ExpertSDR3", "Thetis"] {
        assert!(section.contains(word));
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
    assert!(read("CHANGELOG.md").contains("COP-282"));
}

#[test]
fn ci_and_release_lists_name_the_tci_feature() {
    for path in [
        ".github/workflows/release.yml",
        ".github/workflows/ci.yml",
        "tools/release/smoke-linux.sh",
        "tools/ci/run-full-tests.sh",
    ] {
        assert!(read(path).contains("tci"), "{path}");
    }
}
