//! TCI 2.1 WebSocket client for radio control and audio (§3.1, §3.4, §4.7).
mod client;
mod queue;

pub use client::{TciClient, TciLink, TciOptions, TciPtt, TciRxAudio, TciTxAudio, TciTxProgress};

#[cfg(test)]
mod tests;
