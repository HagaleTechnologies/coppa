---
id: channel-monitor
title: What will bite you about coppad's channel monitor?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-daemon/src/monitor.rs
  - crates/coppa-daemon/src/event_loop.rs
  - crates/coppa-host/src/websocket.rs
  - crates/coppa-daemon/src/web/index.html
  - docs/HOST-API.md
verified:
  commit: f3db7cb
  date: 2026-12-24
links:
  - overview
  - session-fade-protection
---
The receive taps sit in the two dispatch loops, `decode_and_dispatch_audio`
right after `MacPdu::from_bytes` and `dispatch_floor_payloads` right after
`MacPdu::from_floor_bytes`, not in `handle_mac_pdu`. Every `Ack` and every
fade-protected `OuterData` frame bypasses `handle_mac_pdu`, the floor gate
(`admits_floor_pdu`) drops other stations' frames before it, and only the
decode loop knows the frame's S/N and speed level. A tap in `handle_mac_pdu`
would also report some frames twice.

Own frames are reported at the transmit chokepoint from the frames each
caller hands in. A new transmit site that carries a MAC frame must call
`transmit_frames` or `transmit_frames_keyed` with the bytes it encoded, not
`transmit_samples`, and its function must join the list in the monitor test
`mac_transmit_paths_hand_their_frames_to_the_monitor`. Otherwise its frames
never show as `tx`. A transmission the chokepoint refuses reports nothing,
and a prepended station ID reports as a `beacon` before the caller's frames.

Without the `websocket` feature, `AirFrame` is an empty enum, so every
`Vec<AirFrame>` is empty and the monitor costs nothing. With the feature but
no WebSocket host attached, `monitor_tx` returns an empty `Vec` before it
parses anything.

`MonitorFrameKind` and `MonitorWaveform` are `#[non_exhaustive]`, so a new
frame kind is not another semver break. Adding a variant to
`WsClientMessage` or `WsServerMessage` is: append it last and bump the minor
crate version, as COP-275 did for 0.19.0.

A new dashboard tab touches four tests: the tab and panel count in
`page_hides_tab_panels_with_a_scoped_rule`, `REQUEST_TYPES` and `WORDING` in
`crates/coppa-daemon/src/web/mod.rs`, and the per-state control counts in
`crates/coppa-daemon/tests/dashboard_touch.rs`. Monitor rows carry text off
the air, so every part is set with `textContent`.

The message fields and examples are in
[HOST-API.md](../../docs/HOST-API.md#channel-monitor), and the gaps in
[LIMITATIONS.md](../../docs/LIMITATIONS.md).
