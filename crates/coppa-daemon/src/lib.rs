//! Coppa daemon library: the `coppad` event loop and the components it runs
//! (config, logging, the audio input loop and its failure report
//! (`audio_input`, COP-304), audio output, level metering, PTT guardian, TX chunking,
//! VARA wiring, ARDOP wiring, startup report, received-audio recording
//! (`recording`, COP-278)), shared with the `coppad` binary and `coppa-cli`.
//! The KISS TNC (`tnc`) needs the `kiss-tnc` feature,
//! the spectrum stream (`spectrum`) needs `websocket`, the ARDOP host
//! wiring (`ardop_wiring`) needs `ardop`, and the TCI audio adapters
//! (`tci_audio`, COP-282) need `tci`; none is on by default.

// Diagnostics go through `tracing`, never straight to stdout/stderr.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
// COP-142: the std-clock ban targets event_loop production code only.
#![allow(clippy::disallowed_methods)]

#[cfg(feature = "ardop")]
pub mod ardop_wiring;
pub mod audio_input;
pub mod audio_output;
pub mod build_info;
pub mod config;
pub mod event_loop;
#[cfg(feature = "kiss-tnc")]
pub mod kiss_wiring;
pub mod level_meter;
pub mod logging;
pub mod mdns;
mod monitor;
pub mod ptt_guardian;
<<<<<<< HEAD
mod session_files;
mod session_fragments;
=======
pub mod recording;
>>>>>>> 2bac012bf24a9a67dcbca1e932e977c9d37495b2
mod session_outer;
pub mod signals;
#[cfg(feature = "websocket")]
pub mod spectrum;
pub mod startup_report;
#[cfg(feature = "tci")]
pub mod tci_audio;
#[cfg(feature = "kiss-tnc")]
pub mod tnc;
pub mod tx_chunker;
pub mod vara_wiring;
#[cfg(feature = "websocket")]
pub mod web;

#[cfg(feature = "websocket")]
pub mod ws_log;
