//! COP-314: the reference implementation holds only code the modem runs.
//!
//! The legacy single-carrier chain (`BpskModem` with its RRC filter, Costas
//! loop and Gardner timing recovery), the K=7 convolutional codec and the
//! pre-OFDM `Frame` were deleted, not hidden. These checks keep them from
//! coming back into the public crates, the criterion bench or the documents
//! that describe the current system. The air format and the production
//! waveform did not change; `crates/coppa-protocol/tests/golden_vectors.rs`
//! and the `coppa-bench` waterfall brackets guard that.

use std::fs;
use std::path::{Path, PathBuf};

/// Source files of the deleted legacy modules.
const DELETED_FILES: [&str; 5] = [
    "crates/coppa-dsp/src/carrier_recovery.rs",
    "crates/coppa-dsp/src/timing_recovery.rs",
    "crates/coppa-dsp/src/filter.rs",
    "crates/coppa-protocol/src/fec/convolutional.rs",
    "crates/coppa-protocol/src/frame.rs",
];

/// Public types of the deleted legacy modules.
const DELETED_TYPES: [&str; 6] = [
    "BpskModem",
    "CostasLoop",
    "GardnerTimingRecovery",
    "RrcFilter",
    "ConvEncoder",
    "ViterbiDecoder",
];

/// Rust source trees that make up the workspace's code. The root `tests/`
/// directory is left out because this file names the deleted types.
const RUST_ROOTS: [&str; 6] = [
    "crates",
    "src",
    "benches",
    "examples",
    "fuzz/fuzz_targets",
    "tools",
];

/// Documents that describe the current system, as opposed to records such as
/// `CHANGELOG.md` and the ADRs, which keep the history.
const CURRENT_DOCS: [&str; 7] = [
    "ARCHITECTURE.md",
    "README.md",
    "docs/SPEC.md",
    "crates/coppa-dsp/README.md",
    "wiki/pages/coppa-dsp.md",
    "wiki/pages/coppa-protocol.md",
    "wiki/pages/overview.md",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("readable directory entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn legacy_module_files_are_deleted() {
    for file in DELETED_FILES {
        assert!(!repo().join(file).exists(), "{file} is back");
    }
}

#[test]
fn no_rust_source_names_a_deleted_type() {
    let mut files = Vec::new();
    for root in RUST_ROOTS {
        rust_files(&repo().join(root), &mut files);
    }
    assert!(
        files.len() > 100,
        "the walk found only {} files",
        files.len()
    );
    for file in files {
        let text = fs::read_to_string(&file).expect("readable Rust source");
        for name in DELETED_TYPES {
            assert!(!text.contains(name), "{} names {name}", file.display());
        }
    }
}

#[test]
fn current_docs_do_not_describe_the_deleted_code() {
    let mut needles: Vec<&str> = DELETED_TYPES.to_vec();
    needles.extend([
        "fec::convolutional",
        "coppa_protocol::frame",
        "coppa_protocol::Frame",
        "convolutional",
        "Viterbi",
        "Costas",
        "Gardner timing",
    ]);
    for doc in CURRENT_DOCS {
        let text = fs::read_to_string(repo().join(doc)).expect("readable doc");
        for needle in &needles {
            assert!(!text.contains(needle), "{doc} still names {needle:?}");
        }
    }
}
