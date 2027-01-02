//! Shared waveform policy for session adapters. Timers belong to the adapter.
//!
//! Both session adapters, the library `Link` (coppa-engine) and coppad's
//! event loop (coppa-daemon), own a [`FloorController`] and call the free
//! policy functions below, so the floor gate, segment limit and timers are
//! computed by one piece of code (COP-195, COP-202).
use std::time::Duration;

use coppa_codec::ofdm::CoppaProfile;

use crate::mac::{MacFrameType, MacPdu};
use crate::modem::airtime::multi_frame_airtime_s;
use crate::modem::floor::MAX_PAYLOAD as FLOOR_MAX_PAYLOAD;
use crate::session::{LinkCapabilities, Session, SessionState, HANDSHAKE_TIMEOUT_SECS};
use crate::transport::TRANSPORT_HEADER_SIZE;

/// Physical mode of a validated or transmitted session frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkPhyMode {
    /// Separate eight-second low-rate waveform.
    Floor,
    /// Numbered OFDM waveform.
    Ofdm {
        /// Speed level.
        level: u8,
    },
}

/// Waveform selection state. Call only at transmission boundaries.
#[derive(Debug, Default)]
pub struct FloorController {
    unanswered: u8,
    floor: bool,
    acknowledged: u8,
    probe: Option<u8>,
}

impl FloorController {
    /// Whether expiring the next unanswered window would select the floor.
    /// This query does not advance the controller or clear a recovery probe.
    pub fn would_timeout_select_floor(&self, enabled: bool) -> bool {
        self.floor || self.probe.is_some() || (enabled && self.unanswered >= 1)
    }

    /// Expire one complete unanswered response window.
    pub fn timeout(&mut self, enabled: bool) {
        let select_floor = self.would_timeout_select_floor(enabled);
        self.unanswered = self.unanswered.saturating_add(1);
        if select_floor {
            self.floor = true;
        }
        if self.probe.take().is_some() {
            self.floor = true;
            self.acknowledged = 0;
        }
    }

    /// Whether floor segment constraints still apply, including during an
    /// outstanding OFDM probe. Session adapters must keep that probe small
    /// enough to retransmit on the floor if its response window expires.
    pub fn floor_active(&self) -> bool {
        self.floor
    }

    /// Select the waveform for the next transmission.
    pub fn mode(&self, level: u8) -> LinkPhyMode {
        if self.floor && self.probe.is_none() {
            LinkPhyMode::Floor
        } else {
            LinkPhyMode::Ofdm {
                level: if self.probe.is_some() { 1 } else { level },
            }
        }
    }

    /// Follow a validated peer transmission, except during our outstanding probe.
    pub fn received(&mut self, mode: LinkPhyMode) {
        if self.probe.is_none() {
            self.floor = mode == LinkPhyMode::Floor;
        }
    }

    /// Record a newly acknowledged exchange. The adapter must reject stale ACKs.
    pub fn acknowledged(&mut self, seq: u8, mode: LinkPhyMode) {
        self.unanswered = 0;
        if self.probe == Some(seq) && matches!(mode, LinkPhyMode::Ofdm { .. }) {
            self.floor = false;
            self.probe = None;
            self.acknowledged = 0;
        } else if self.floor && self.probe.is_none() && mode == LinkPhyMode::Floor {
            self.acknowledged = self.acknowledged.saturating_add(1);
        }
    }

    /// Bind the single recovery probe to its next outstanding sequence.
    pub fn prepare_data(&mut self, seq: u8) {
        if self.floor && self.acknowledged >= 5 && self.probe.is_none() {
            self.probe = Some(seq);
        }
    }

    /// Request and response airtime plus two turnarounds, measured from key-up.
    pub fn response_window(mode: LinkPhyMode, ofdm: Duration, turnaround: Duration) -> Duration {
        let airtime = if mode == LinkPhyMode::Floor {
            Duration::from_secs(8)
        } else {
            ofdm
        };
        airtime * 2
            + turnaround * 2
            + if mode == LinkPhyMode::Floor {
                Duration::from_secs(2)
            } else {
                Duration::ZERO
            }
    }
}

/// Whether a decoded floor PDU may reach the session handlers. Used by both
/// the library `Link` and coppad's event loop.
///
/// `session` is the session the adapter matched to the PDU's source,
/// destination and SSID (`None` when there is none). With the local floor
/// disabled nothing is admitted. A CONNECT_REQ or CONNECT_ACK is admitted
/// when its capabilities carry `robust_floor` (the floor bootstrap); a
/// CONNECT_CFM is admitted for an `Accepting` session whose local and remote
/// capabilities both carry the bit; any other PDU only once the session
/// negotiated the floor.
pub fn admits_floor_pdu(
    frame_type: MacFrameType,
    payload: &[u8],
    session: Option<&Session>,
    local_enabled: bool,
) -> bool {
    if !local_enabled {
        return false;
    }
    let bootstrap = matches!(
        frame_type,
        MacFrameType::ConnectReq | MacFrameType::ConnectAck
    ) && LinkCapabilities::from_bytes(payload).is_ok_and(|c| c.robust_floor);
    let confirming = frame_type == MacFrameType::ConnectCfm
        && session.is_some_and(|s| {
            s.state == SessionState::Accepting
                && s.local_caps.robust_floor
                && s.remote_caps.as_ref().is_some_and(|c| c.robust_floor)
        });
    let negotiated = session
        .and_then(|s| s.negotiated.as_ref())
        .is_some_and(|c| c.robust_floor);
    bootstrap || confirming || negotiated
}

/// Floor-capable capabilities whose payload limit cannot carry a single
/// session data byte on the floor. Both adapters drop such handshakes when
/// their own floor is enabled.
pub fn floor_caps_unusable(caps: &LinkCapabilities) -> bool {
    caps.robust_floor
        && usize::from(caps.max_payload_size) <= MacPdu::HEADER_SIZE + TRANSPORT_HEADER_SIZE
}

/// Largest session data segment, in bytes, whose MAC PDU fits one floor
/// frame under the negotiated payload limit. Used by both adapters.
pub fn floor_segment_limit(negotiated_max_payload: u16) -> usize {
    FLOOR_MAX_PAYLOAD
        .min(usize::from(negotiated_max_payload))
        .saturating_sub(MacPdu::HEADER_SIZE + TRANSPORT_HEADER_SIZE)
}

/// Minimum retransmission timeout for a floor exchange: the floor response
/// window plus one second of delivery margin. Used by both adapters.
pub fn floor_rto_floor(turnaround: Duration) -> Duration {
    FloorController::response_window(LinkPhyMode::Floor, Duration::ZERO, turnaround)
        + Duration::from_secs(1)
}

/// The slowest peer turnaround [`ofdm_peer_data_hold`] allows for: the top
/// of the turnaround range the COP-298 sweep tested, and the library Link's
/// `V1_PEER_TURNAROUND`. A station cannot learn its peer's turnaround, and
/// COP-384 measured a session drop when a hold sized from a 250 ms local
/// turnaround met a 1.5 s peer.
pub const PEER_SAFE_TURNAROUND: Duration = Duration::from_millis(1500);

/// COP-389 (SPEC §23, "Reference two-way timing"): the rule R1 peer-data
/// hold window on a floor-negotiated session while the peer's last data
/// frame was decoded on OFDM. One [`FloorController::response_window`] at
/// the decoded frame's airtime (`level` and `codewords`) and the greater of
/// `turnaround` and [`PEER_SAFE_TURNAROUND`], capped at [`floor_rto_floor`].
/// About 5.73 s at level 2 with one codeword and the default 500 ms
/// turnaround, against the 20 s floor window that floor-carried peer data
/// keeps.
///
/// `ack_level` is the OFDM level this station keys its one-codeword ACK to
/// that frame at. When that ACK is longer than the decoded frame, the window
/// grows by the difference, `max(0, ack_airtime − airtime)` (COP-405), so a
/// slow station does not key over a faster peer's next frame: a level 1
/// station that decodes one level 8 codeword with 1.5 s turnarounds holds
/// about 4.76 s, not 3.79 s. A caller that answers on the waveform it
/// received passes `level` and the term is zero. An invalid `level` or
/// `ack_level`, or a degenerate profile, gets [`floor_rto_floor`]. Used by
/// both adapters.
///
/// This is [`ofdm_peer_data_hold_acked`] for one ACK copy keyed with no
/// delay. coppad calls that function instead, so it can count both copies
/// of its outer-code block ACK and the wait for the burst's end (COP-406).
pub fn ofdm_peer_data_hold(
    level: u8,
    codewords: u8,
    ack_level: u8,
    turnaround: Duration,
    profile: &CoppaProfile,
) -> Duration {
    ofdm_peer_data_hold_acked(
        level,
        codewords,
        PeerDataAck {
            level: ack_level,
            copies: 1,
            delay: Duration::ZERO,
        },
        turnaround,
        profile,
    )
}

/// How this station answers the peer data an R1 window is sized for
/// (COP-406). See [`ofdm_peer_data_hold_acked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerDataAck {
    /// The OFDM level the ACK keys at.
    pub level: u8,
    /// ACK codewords keyed back to back in one key-up: 1 for an ordinary
    /// ACK, 2 for coppad's outer-code block ACK. 0 counts as 1.
    pub copies: u8,
    /// The wait from the decode to the ACK's earliest key-up, before the
    /// turnaround: zero for an ordinary ACK, the time left to the burst's
    /// estimated end for a block ACK.
    pub delay: Duration,
}

/// COP-406 (SPEC §23): [`ofdm_peer_data_hold`] for an ACK of `ack.copies`
/// codewords keyed `ack.delay` after the decode. The window is the
/// [`FloorController::response_window`] at the decoded frame's airtime and
/// the greater of `turnaround` and [`PEER_SAFE_TURNAROUND`], plus
/// `max(0, copies × ack_airtime − airtime)`, plus `delay`, capped at
/// [`floor_rto_floor`]. One copy and no delay give [`ofdm_peer_data_hold`].
///
/// coppad answers an outer-coded burst with a block ACK of two level
/// `ack.level` codewords in one key-up, keyed at the burst's estimated end.
/// A level 1 station that decodes one level 8 outer packet with 1.5 s
/// turnarounds holds about 6.12 s, against the 5.73 s before the peer's next
/// frame can start. An invalid `level` or `ack.level`, or a degenerate
/// profile, gets [`floor_rto_floor`].
pub fn ofdm_peer_data_hold_acked(
    level: u8,
    codewords: u8,
    ack: PeerDataAck,
    turnaround: Duration,
    profile: &CoppaProfile,
) -> Duration {
    let floor_window = floor_rto_floor(turnaround);
    let (Some(airtime), Some(ack_air)) = (
        multi_frame_airtime_s(level, codewords, profile),
        multi_frame_airtime_s(ack.level, 1, profile),
    ) else {
        return floor_window;
    };
    let airtime = Duration::from_secs_f64(airtime);
    let ack_air = Duration::from_secs_f64(ack_air) * u32::from(ack.copies.max(1));
    (FloorController::response_window(
        LinkPhyMode::Ofdm { level },
        airtime,
        turnaround.max(PEER_SAFE_TURNAROUND),
    ) + ack_air.saturating_sub(airtime))
    .saturating_add(ack.delay)
    .min(floor_window)
}

/// Keepalive interval for a floor-negotiated session: at least 60 s, so a
/// keepalive never keys across a failed probe's recovery window, and at most
/// a third of the session timeout. Used by both adapters.
pub fn floor_keepalive_interval(keepalive: Duration, session_timeout: Duration) -> Duration {
    keepalive
        .max(Duration::from_secs(60))
        .min(session_timeout / 3)
}

/// Idle deadline for a calling session that still has a connect request
/// to repeat: the flat handshake timeout, extended past the retry interval
/// and its turnaround hold. Used by both adapters.
pub fn calling_handshake_timeout(retry_interval: Duration, turnaround: Duration) -> Duration {
    Duration::from_secs(HANDSHAKE_TIMEOUT_SECS)
        .max(retry_interval + turnaround + Duration::from_secs(1))
}

/// Simultaneous-call tie-break: a calling station that hears its own
/// peer's CONNECT_REQ answers it when its local callsign sorts after the
/// peer's (plain byte order of the callsign strings). The other station
/// keeps calling. Used by both adapters (COP-195, COP-210).
pub fn answers_simultaneous_call(local: &str, remote: &str) -> bool {
    local > remote
}

/// Extra delay a calling station adds before repeating its connect request.
/// A floor-enabled caller that sorts after its peer (the station
/// [`answers_simultaneous_call`] makes the answerer) waits one more retry
/// interval plus one floor response window while its last request was not
/// on the floor, so it listens through the peer's two OFDM requests and its
/// first complete floor request. Zero otherwise. These complementary roles
/// cannot give two distinct callsigns equal delays. Used by both adapters.
pub fn calling_retry_stagger(
    local: &str,
    remote: &str,
    floor_enabled: bool,
    last_request: LinkPhyMode,
    retry_interval: Duration,
    turnaround: Duration,
) -> Duration {
    if floor_enabled
        && last_request != LinkPhyMode::Floor
        && answers_simultaneous_call(local, remote)
    {
        retry_interval
            + FloorController::response_window(LinkPhyMode::Floor, Duration::ZERO, turnaround)
    } else {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::Callsign;
    use std::time::Instant;

    fn caps(robust_floor: bool) -> LinkCapabilities {
        LinkCapabilities {
            robust_floor,
            ..LinkCapabilities::default()
        }
    }

    fn session(
        state: SessionState,
        local: bool,
        remote: bool,
        negotiated: Option<bool>,
    ) -> Session {
        let mut s = Session::new(
            0,
            Callsign::new("VK3ABC").unwrap(),
            Callsign::new("W1AW").unwrap(),
            0,
            caps(local),
            Instant::now(),
        );
        s.state = state;
        s.remote_caps = Some(caps(remote));
        s.negotiated = negotiated.map(caps);
        s
    }

    #[test]
    fn floor_pdu_gate_admits_bootstrap_confirm_and_negotiated() {
        let with = caps(true).to_bytes();
        let without = caps(false).to_bytes();
        for t in [MacFrameType::ConnectReq, MacFrameType::ConnectAck] {
            assert!(admits_floor_pdu(t, &with, None, true));
            assert!(!admits_floor_pdu(t, &without, None, true));
            assert!(!admits_floor_pdu(t, &with, None, false));
        }
        let accepting = session(SessionState::Accepting, true, true, None);
        assert!(admits_floor_pdu(
            MacFrameType::ConnectCfm,
            &with,
            Some(&accepting),
            true
        ));
        assert!(!admits_floor_pdu(
            MacFrameType::ConnectCfm,
            &with,
            None,
            true
        ));
        let one_sided = session(SessionState::Accepting, true, false, None);
        assert!(!admits_floor_pdu(
            MacFrameType::ConnectCfm,
            &with,
            Some(&one_sided),
            true
        ));
        let connecting = session(SessionState::Connecting, true, true, None);
        assert!(!admits_floor_pdu(
            MacFrameType::ConnectCfm,
            &with,
            Some(&connecting),
            true
        ));
        let negotiated = session(SessionState::Established, true, true, Some(true));
        let legacy = session(SessionState::Established, true, false, Some(false));
        for t in [
            MacFrameType::Data,
            MacFrameType::Ack,
            MacFrameType::Keepalive,
            MacFrameType::Disconnect,
        ] {
            assert!(admits_floor_pdu(t, &[], Some(&negotiated), true));
            assert!(!admits_floor_pdu(t, &[], Some(&legacy), true));
            assert!(!admits_floor_pdu(t, &[], None, true));
            assert!(!admits_floor_pdu(t, &[], Some(&negotiated), false));
        }
    }

    #[test]
    fn floor_segment_limit_and_unusable_caps() {
        assert_eq!(floor_segment_limit(200), 19);
        assert_eq!(floor_segment_limit(30), 9);
        assert_eq!(floor_segment_limit(21), 0);
        let small = LinkCapabilities {
            max_payload_size: 21,
            ..caps(true)
        };
        assert!(floor_caps_unusable(&small));
        assert!(!floor_caps_unusable(&LinkCapabilities {
            max_payload_size: 22,
            ..caps(true)
        }));
        assert!(!floor_caps_unusable(&LinkCapabilities {
            robust_floor: false,
            ..small
        }));
    }

    #[test]
    fn floor_session_timers() {
        let ms = Duration::from_millis;
        let s = Duration::from_secs;
        assert_eq!(floor_rto_floor(ms(500)), s(20));
        assert_eq!(floor_keepalive_interval(s(30), s(120)), s(40));
        assert_eq!(floor_keepalive_interval(s(30), s(600)), s(60));
        assert_eq!(calling_handshake_timeout(s(20), ms(500)), s(30));
        assert_eq!(calling_handshake_timeout(s(31), ms(500)), ms(32_500));
    }
    #[test]
    fn cop389_ofdm_peer_data_hold_is_one_response_window_at_the_peer_safe_turnaround() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(500);
        let air = crate::modem::frame_airtime_s(2, &profile).unwrap();
        let window = ofdm_peer_data_hold(2, 1, 2, ta, &profile);
        assert_eq!(
            window,
            FloorController::response_window(
                LinkPhyMode::Ofdm { level: 2 },
                Duration::from_secs_f64(air),
                Duration::from_millis(1500),
            )
        );
        assert_eq!(window.as_millis(), 5730, "{window:?}");
        // COP-384's v1 hold at the same level and turnaround: one data/ACK
        // RTO floor plus the 1 s peer-turnaround allowance and 1 s margin.
        let v1 = crate::arq::rto_floor(1, 2, 2, ta, &profile)
            + PEER_SAFE_TURNAROUND.saturating_sub(ta)
            + Duration::from_secs(1);
        assert!(
            window.abs_diff(v1) < Duration::from_millis(1),
            "{window:?} vs {v1:?}"
        );
        assert!(window < floor_rto_floor(ta));
    }

    #[test]
    fn cop389_ofdm_peer_data_hold_scales_with_codewords_and_caps_at_the_floor_rto_floor() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(500);
        let one = ofdm_peer_data_hold(2, 1, 2, ta, &profile);
        let four = ofdm_peer_data_hold(2, 4, 2, ta, &profile);
        assert!(four > one, "{four:?} vs {one:?}");
        assert!(four < floor_rto_floor(ta));
        assert_eq!(
            ofdm_peer_data_hold(2, 8, 2, ta, &profile),
            floor_rto_floor(ta)
        );
    }

    #[test]
    fn cop389_ofdm_peer_data_hold_uses_the_local_turnaround_above_1_5_s() {
        let profile = CoppaProfile::hf_standard();
        let low = ofdm_peer_data_hold(2, 1, 2, Duration::from_millis(250), &profile);
        let default = ofdm_peer_data_hold(2, 1, 2, Duration::from_millis(500), &profile);
        let peer_safe = ofdm_peer_data_hold(2, 1, 2, Duration::from_millis(1500), &profile);
        let high = ofdm_peer_data_hold(2, 1, 2, Duration::from_secs(2), &profile);
        assert_eq!(low, default);
        assert_eq!(default, peer_safe);
        assert_eq!(high, peer_safe + Duration::from_secs(1));
    }

    #[test]
    fn cop389_ofdm_peer_data_hold_falls_back_to_the_floor_window() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(500);
        assert_eq!(
            ofdm_peer_data_hold(0, 1, 0, ta, &profile),
            floor_rto_floor(ta)
        );
        assert_eq!(
            ofdm_peer_data_hold(42, 1, 42, ta, &profile),
            floor_rto_floor(ta)
        );
    }

    #[test]
    fn cop405_ofdm_peer_data_hold_covers_a_slower_local_ack() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(1500);
        let us = Duration::from_micros(1);
        let air8 = Duration::from_secs_f64(multi_frame_airtime_s(8, 1, &profile).unwrap());
        let ack1 = Duration::from_secs_f64(multi_frame_airtime_s(1, 1, &profile).unwrap());
        let hold = ofdm_peer_data_hold(8, 1, 1, ta, &profile);
        // The local turnaround, the level 1 ACK and the peer's turnaround
        // pass before the peer's next frame can start.
        let next_start = ta + ack1 + ta;
        assert!(hold >= next_start, "{hold:?} vs {next_start:?}");
        assert!(
            hold.abs_diff(next_start + air8) < us,
            "{hold:?} vs {:?}",
            next_start + air8
        );
        assert!(
            hold.abs_diff(Duration::from_micros(4_758_750)) < us,
            "{hold:?}"
        );
        // Answering at the decoded level keeps the COP-389 window.
        assert_eq!(
            ofdm_peer_data_hold(8, 1, 8, ta, &profile).as_micros(),
            3_787_500
        );
    }

    #[test]
    fn cop405_ofdm_peer_data_hold_adds_only_the_ack_excess() {
        let profile = CoppaProfile::hf_standard();
        let us = Duration::from_micros(1);
        for level in 1..=8u8 {
            for codewords in [1u8, 2, 4, 8] {
                for ack_level in 1..=8u8 {
                    for ta_ms in [0u64, 250, 500, 1500, 2000] {
                        let ta = Duration::from_millis(ta_ms);
                        let t = ta.max(PEER_SAFE_TURNAROUND);
                        let air = Duration::from_secs_f64(
                            multi_frame_airtime_s(level, codewords, &profile).unwrap(),
                        );
                        let ack = Duration::from_secs_f64(
                            multi_frame_airtime_s(ack_level, 1, &profile).unwrap(),
                        );
                        let cap = floor_rto_floor(ta);
                        let window =
                            FloorController::response_window(LinkPhyMode::Ofdm { level }, air, t);
                        let today = window.min(cap);
                        let hold = ofdm_peer_data_hold(level, codewords, ack_level, ta, &profile);
                        let case = format!("L{level} x{codewords} ack L{ack_level} ta {ta_ms} ms");
                        assert!(hold >= today, "{case}: {hold:?} < {today:?}");
                        assert!(hold <= cap, "{case}: {hold:?} > {cap:?}");
                        if ack <= air {
                            assert_eq!(hold, today, "{case}");
                        } else {
                            let want = (window + ack - air).min(cap);
                            assert!(hold.abs_diff(want) < us, "{case}: {hold:?} vs {want:?}");
                        }
                        let exact = (air + ack + t * 2).min(cap);
                        assert!(hold + us >= exact, "{case}: {hold:?} < {exact:?}");
                    }
                }
            }
        }
        assert_eq!(
            ofdm_peer_data_hold(2, 1, 2, Duration::from_millis(500), &profile).as_millis(),
            5730
        );
    }

    #[test]
    fn cop405_invalid_ack_level_falls_back_to_the_floor_window() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(500);
        for ack_level in [0u8, 42] {
            let hold = ofdm_peer_data_hold(8, 1, ack_level, ta, &profile);
            assert_eq!(hold, floor_rto_floor(ta), "ack level {ack_level}");
            assert_eq!(hold, Duration::from_secs(20), "ack level {ack_level}");
        }
    }

    #[test]
    fn cop406_one_copy_no_delay_matches_ofdm_peer_data_hold() {
        let profile = CoppaProfile::hf_standard();
        for level in 1..=8u8 {
            for codewords in [1u8, 2, 4, 8] {
                for ack_level in 1..=8u8 {
                    for ta_ms in [0u64, 250, 500, 1500, 2000] {
                        let ta = Duration::from_millis(ta_ms);
                        let case = format!("L{level} x{codewords} ack L{ack_level} ta {ta_ms} ms");
                        let old = ofdm_peer_data_hold(level, codewords, ack_level, ta, &profile);
                        for copies in [0u8, 1] {
                            let ack = PeerDataAck {
                                level: ack_level,
                                copies,
                                delay: Duration::ZERO,
                            };
                            assert_eq!(
                                ofdm_peer_data_hold_acked(level, codewords, ack, ta, &profile),
                                old,
                                "{case} copies {copies}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cop406_two_block_ack_copies_cover_the_peers_next_frame() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(1500);
        let us = Duration::from_micros(1);
        let ack1 = Duration::from_secs_f64(multi_frame_airtime_s(1, 1, &profile).unwrap());
        let block_ack = PeerDataAck {
            level: 1,
            copies: 2,
            delay: Duration::ZERO,
        };
        let hold = ofdm_peer_data_hold_acked(8, 1, block_ack, ta, &profile);
        // The local turnaround, both level 1 ACK copies and the peer's
        // turnaround pass before the peer's next frame can start.
        let next_start = ta + ack1 * 2 + ta;
        assert!(hold >= next_start, "{hold:?} vs {next_start:?}");
        assert!(
            next_start.abs_diff(Duration::from_millis(5730)) < us,
            "{next_start:?}"
        );
        assert!(
            hold.abs_diff(Duration::from_micros(6_123_750)) < us,
            "{hold:?}"
        );
        // The single-copy window this replaces was short of that instant.
        let one = ofdm_peer_data_hold(8, 1, 1, ta, &profile);
        assert!(one < next_start, "{one:?} vs {next_start:?}");
        // Equal levels: two level 2 copies after a level 2 packet.
        let equal = PeerDataAck {
            level: 2,
            copies: 2,
            delay: Duration::ZERO,
        };
        assert!(
            ofdm_peer_data_hold_acked(2, 1, equal, ta, &profile)
                .abs_diff(Duration::from_micros(7_095_000))
                < us
        );
        for level in 1..=8u8 {
            for codewords in [1u8, 2, 4, 8] {
                for ack_level in 1..=8u8 {
                    for ta_ms in [0u64, 250, 500, 1500, 2000] {
                        for delay in [Duration::ZERO, Duration::from_micros(2_362_500)] {
                            let ta = Duration::from_millis(ta_ms);
                            let t = ta.max(PEER_SAFE_TURNAROUND);
                            let air = Duration::from_secs_f64(
                                multi_frame_airtime_s(level, codewords, &profile).unwrap(),
                            );
                            let ack = Duration::from_secs_f64(
                                multi_frame_airtime_s(ack_level, 1, &profile).unwrap(),
                            );
                            let cap = floor_rto_floor(ta);
                            let acked = PeerDataAck {
                                level: ack_level,
                                copies: 2,
                                delay,
                            };
                            let hold =
                                ofdm_peer_data_hold_acked(level, codewords, acked, ta, &profile);
                            let case = format!(
                                "L{level} x{codewords} ack L{ack_level} ta {ta_ms} ms delay {delay:?}"
                            );
                            let exact = (air + ack * 2 + t * 2 + delay).min(cap);
                            assert!(hold + us >= exact, "{case}: {hold:?} < {exact:?}");
                            assert!(hold <= cap, "{case}: {hold:?} > {cap:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cop406_block_ack_delay_adds_to_the_window_up_to_the_cap() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(1500);
        let us = Duration::from_micros(1);
        let block_ack = PeerDataAck {
            level: 1,
            copies: 2,
            delay: Duration::ZERO,
        };
        let no_delay = ofdm_peer_data_hold_acked(8, 1, block_ack, ta, &profile);
        let delay = Duration::from_micros(2_362_500);
        let delayed =
            ofdm_peer_data_hold_acked(8, 1, PeerDataAck { delay, ..block_ack }, ta, &profile);
        assert_eq!(delayed, no_delay + delay);
        assert!(
            delayed.abs_diff(Duration::from_micros(8_486_250)) < us,
            "{delayed:?}"
        );
        let long = PeerDataAck {
            delay: Duration::from_secs(30),
            ..block_ack
        };
        assert_eq!(
            ofdm_peer_data_hold_acked(8, 1, long, ta, &profile),
            floor_rto_floor(ta)
        );
        let huge = PeerDataAck {
            delay: Duration::MAX,
            ..block_ack
        };
        assert_eq!(
            ofdm_peer_data_hold_acked(8, 1, huge, ta, &profile),
            floor_rto_floor(ta)
        );
    }

    #[test]
    fn cop406_invalid_levels_fall_back_to_the_floor_window() {
        let profile = CoppaProfile::hf_standard();
        let ta = Duration::from_millis(500);
        for bad in [0u8, 42] {
            let block_ack = PeerDataAck {
                level: 1,
                copies: 2,
                delay: Duration::from_secs(1),
            };
            assert_eq!(
                ofdm_peer_data_hold_acked(bad, 1, block_ack, ta, &profile),
                floor_rto_floor(ta),
                "level {bad}"
            );
            let bad_ack = PeerDataAck {
                level: bad,
                ..block_ack
            };
            assert_eq!(
                ofdm_peer_data_hold_acked(8, 1, bad_ack, ta, &profile),
                floor_rto_floor(ta),
                "ack level {bad}"
            );
        }
    }

    #[test]
    fn floor_active_tracks_floor_and_probe() {
        let mut c = FloorController::default();
        assert!(!c.floor_active());
        c.timeout(true);
        assert!(!c.floor_active());
        c.timeout(true);
        assert!(c.floor_active());
        for seq in 0..5 {
            c.prepare_data(seq);
            c.acknowledged(seq, LinkPhyMode::Floor);
        }
        c.prepare_data(5);
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 1 });
        assert!(c.floor_active(), "a probe still needs floor-sized segments");
        c.acknowledged(4, LinkPhyMode::Ofdm { level: 1 });
        assert!(c.floor_active(), "a stale ACK cannot complete the probe");
        c.acknowledged(5, LinkPhyMode::Ofdm { level: 1 });
        assert!(!c.floor_active());
    }

    #[test]
    fn window_expiry_after_successful_probe_follows_enabled() {
        let probed = || {
            let mut c = FloorController::default();
            c.received(LinkPhyMode::Floor);
            for seq in 0..5 {
                c.prepare_data(seq);
                c.acknowledged(seq, LinkPhyMode::Floor);
            }
            c.prepare_data(5);
            c.acknowledged(5, LinkPhyMode::Ofdm { level: 1 });
            assert!(!c.floor_active());
            c
        };
        let mut off = probed();
        for _ in 0..20 {
            off.timeout(false);
        }
        let mut on = probed();
        on.timeout(true);
        let first = on.mode(2);
        on.timeout(true);
        assert_eq!(first, LinkPhyMode::Ofdm { level: 2 });
        assert_eq!(on.mode(2), LinkPhyMode::Floor);
        assert_eq!(off.mode(2), LinkPhyMode::Ofdm { level: 2 });
    }

    #[test]
    fn floor_two_window_fallback() {
        let mut c = FloorController::default();
        c.timeout(true);
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 2 });
        c.timeout(true);
        assert_eq!(c.mode(2), LinkPhyMode::Floor);
        assert_eq!(
            FloorController::response_window(
                LinkPhyMode::Floor,
                Duration::ZERO,
                Duration::from_millis(500)
            ),
            Duration::from_secs(19)
        );
        let mut legacy = FloorController::default();
        for _ in 0..10 {
            legacy.timeout(false);
        }
        assert_eq!(legacy.mode(2), LinkPhyMode::Ofdm { level: 2 });
    }
    #[test]
    fn floor_timeout_prediction_matches_waveform() {
        let mut c = FloorController::default();
        assert!(!c.would_timeout_select_floor(true));
        assert!(!c.would_timeout_select_floor(false));
        let mut off = FloorController::default();
        off.timeout(false);
        assert!(!off.would_timeout_select_floor(false));
        off.timeout(false);
        assert_eq!(off.mode(2), LinkPhyMode::Ofdm { level: 2 });
        c.timeout(true);
        assert!(c.would_timeout_select_floor(true));
        assert!(!c.would_timeout_select_floor(false));
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 2 });
        c.timeout(true);
        assert!(c.would_timeout_select_floor(true));
        assert!(c.would_timeout_select_floor(false));
        assert_eq!(c.mode(2), LinkPhyMode::Floor);
        for seq in 0..5 {
            c.prepare_data(seq);
            c.acknowledged(seq, LinkPhyMode::Floor);
        }
        c.prepare_data(5);
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 1 });
        assert!(c.would_timeout_select_floor(true));
        assert!(c.would_timeout_select_floor(false));
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 1 });
        c.timeout(false);
        assert_eq!(c.mode(2), LinkPhyMode::Floor);
        assert!(c.floor_active());
    }
    #[test]
    fn floor_five_ack_probe() {
        let mut c = FloorController::default();
        c.received(LinkPhyMode::Floor);
        for seq in 0..5 {
            c.prepare_data(seq);
            assert_eq!(c.mode(2), LinkPhyMode::Floor);
            c.acknowledged(seq, LinkPhyMode::Floor);
        }
        c.prepare_data(5);
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 1 });
        c.acknowledged(4, LinkPhyMode::Ofdm { level: 1 });
        c.timeout(true);
        assert_eq!(c.mode(2), LinkPhyMode::Floor);
        for seq in 5..10 {
            c.acknowledged(seq, LinkPhyMode::Floor);
        }
        c.prepare_data(10);
        c.acknowledged(10, LinkPhyMode::Ofdm { level: 1 });
        assert_eq!(c.mode(2), LinkPhyMode::Ofdm { level: 2 });
    }

    #[test]
    fn simultaneous_call_answerer_is_the_higher_callsign() {
        assert!(answers_simultaneous_call("W1AW", "VK3ABC"));
        assert!(!answers_simultaneous_call("VK3ABC", "W1AW"));
        assert!(!answers_simultaneous_call("W1AW", "W1AW"));
    }

    #[test]
    fn retry_stagger_applies_only_to_the_floor_enabled_answerer_before_the_floor() {
        let interval = Duration::from_secs(8);
        let turnaround = Duration::from_millis(250);
        let ofdm = LinkPhyMode::Ofdm { level: 1 };
        let window =
            FloorController::response_window(LinkPhyMode::Floor, Duration::ZERO, turnaround);
        assert_eq!(
            calling_retry_stagger("W1AW", "VK3ABC", true, ofdm, interval, turnaround),
            interval + window
        );
        // The lower station, a pinned (floor-disabled) caller and a caller
        // whose last request went on the floor do not stagger.
        for (local, remote, enabled, last) in [
            ("VK3ABC", "W1AW", true, ofdm),
            ("W1AW", "VK3ABC", false, ofdm),
            ("W1AW", "VK3ABC", true, LinkPhyMode::Floor),
        ] {
            assert_eq!(
                calling_retry_stagger(local, remote, enabled, last, interval, turnaround),
                Duration::ZERO,
                "{local} -> {remote}, enabled {enabled}, last {last:?}"
            );
        }
    }
}
