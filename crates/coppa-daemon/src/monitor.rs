//! COP-275: records of the coppa MAC frames this station decodes or keys,
//! for the WebSocket `monitor` stream (`docs/HOST-API.md`, "Channel
//! monitor").
//!
//! The event loop builds an [`AirFrame`] from the exact MAC bytes it decoded
//! or encoded, and turns it into a `monitor` message only when a WebSocket
//! host is attached. Without the `websocket` feature `AirFrame` is an
//! uninhabited enum: every `Vec<AirFrame>` is empty and the transmit path
//! carries no monitor work.

#[cfg(feature = "websocket")]
pub(crate) use imp::AirFrame;

/// Without the `websocket` feature there is no consumer, so no frame record
/// can exist.
#[cfg(not(feature = "websocket"))]
pub(crate) enum AirFrame {}

#[cfg(feature = "websocket")]
mod imp {
    use coppa_host::websocket::{
        MonitorDirection, MonitorFrame, MonitorFrameKind, MonitorWaveform, WsServerMessage,
    };
    use coppa_protocol::floor_controller::LinkPhyMode;
    use coppa_protocol::mac::{Callsign, MacFrameType, MacPdu};
    use coppa_protocol::outer_code::{shard_len_for_level, OUTER_HEADER_LEN, OUTER_N};
    use coppa_protocol::transport::TRANSPORT_HEADER_SIZE;

    /// One coppa MAC frame on the air, as the channel monitor reports it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct AirFrame {
        pub kind: MacFrameType,
        pub source: String,
        pub destination: String,
        pub ssid: u8,
        pub phy: LinkPhyMode,
        /// Bytes after the MAC header, and after the transport header for
        /// `Data`.
        pub payload_bytes: usize,
        /// The counted payload, for non-empty `Data` and `Datagram` only.
        pub content: Option<Vec<u8>>,
    }

    impl AirFrame {
        /// The record of `pdu`, carried on `phy`.
        pub(crate) fn from_pdu(pdu: &MacPdu, phy: LinkPhyMode) -> Self {
            // A `Data` payload shorter than the transport header falls back
            // to the whole MAC payload.
            let body: &[u8] = match pdu.frame_type {
                MacFrameType::Data if pdu.payload.len() >= TRANSPORT_HEADER_SIZE => {
                    &pdu.payload[TRANSPORT_HEADER_SIZE..]
                }
                _ => &pdu.payload,
            };
            let carries_content =
                matches!(pdu.frame_type, MacFrameType::Data | MacFrameType::Datagram);
            AirFrame {
                kind: pdu.frame_type,
                source: pdu.src.as_str().to_owned(),
                destination: pdu.dest.as_str().to_owned(),
                ssid: pdu.ssid,
                phy,
                payload_bytes: body.len(),
                content: (carries_content && !body.is_empty()).then(|| body.to_vec()),
            }
        }

        /// The [`OUTER_N`] `OuterData` frames of one fade-protection burst
        /// from `local` to `remote` at `level`. Every shard of a level has
        /// the same length, so the records need no shard bytes.
        pub(crate) fn outer_burst(
            remote: &Callsign,
            local: &Callsign,
            ssid: u8,
            level: u8,
        ) -> Vec<AirFrame> {
            let payload_bytes = OUTER_HEADER_LEN + shard_len_for_level(level).unwrap_or(0);
            let frame = AirFrame {
                kind: MacFrameType::OuterData,
                source: local.as_str().to_owned(),
                destination: remote.as_str().to_owned(),
                ssid,
                phy: LinkPhyMode::Ofdm { level },
                payload_bytes,
                content: None,
            };
            vec![frame; OUTER_N]
        }

        /// The `monitor` message for this frame. `snr_db` is rounded as the
        /// `snr` message rounds it. `None` for a frame type or waveform the
        /// host API has no name for.
        pub(crate) fn to_ws(
            &self,
            direction: MonitorDirection,
            snr_db: Option<f32>,
            timestamp_ms: u64,
        ) -> Option<WsServerMessage> {
            let kind = monitor_kind(self.kind)?;
            let (waveform, speed_level, snr_db) = match self.phy {
                LinkPhyMode::Ofdm { level } => (
                    MonitorWaveform::Ofdm,
                    Some(level),
                    snr_db.map(|db| db.round() as i32),
                ),
                LinkPhyMode::Floor => (MonitorWaveform::Floor, None, None),
                _ => return None,
            };
            let mut frame = MonitorFrame {
                direction,
                timestamp_ms,
                source: self.source.clone(),
                destination: self.destination.clone(),
                ssid: self.ssid,
                kind,
                waveform,
                speed_level,
                snr_db,
                payload_bytes: u32::try_from(self.payload_bytes).unwrap_or(u32::MAX),
                text: None,
                base64: None,
            };
            if let Some(content) = &self.content {
                frame.set_content(content);
            }
            Some(WsServerMessage::Monitor(frame))
        }
    }

    /// The host API's name for a MAC frame type.
    fn monitor_kind(kind: MacFrameType) -> Option<MonitorFrameKind> {
        Some(match kind {
            MacFrameType::Data => MonitorFrameKind::Data,
            MacFrameType::Ack => MonitorFrameKind::Ack,
            MacFrameType::ConnectReq => MonitorFrameKind::ConnectReq,
            MacFrameType::ConnectAck => MonitorFrameKind::ConnectAck,
            MacFrameType::ConnectCfm => MonitorFrameKind::ConnectCfm,
            MacFrameType::Disconnect => MonitorFrameKind::Disconnect,
            MacFrameType::Beacon => MonitorFrameKind::Beacon,
            MacFrameType::Keepalive => MonitorFrameKind::Keepalive,
            MacFrameType::Relay => MonitorFrameKind::Relay,
            MacFrameType::Datagram => MonitorFrameKind::Datagram,
            MacFrameType::OuterData => MonitorFrameKind::OuterData,
            MacFrameType::FloorFragment => MonitorFrameKind::FloorFragment,
            MacFrameType::FloorFragmentAck => MonitorFrameKind::FloorFragmentAck,
            _ => return None,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use coppa_protocol::transport::TransportPdu;

        fn call(s: &str) -> Callsign {
            Callsign::new(s).unwrap()
        }

        fn pdu(kind: MacFrameType, dest: Callsign, payload: Vec<u8>) -> MacPdu {
            MacPdu::new(kind, dest, call("VK3ABC"), 0, payload)
        }

        fn json(frame: &AirFrame) -> serde_json::Value {
            let message = frame
                .to_ws(MonitorDirection::Rx, Some(25.6), 1)
                .expect("every MAC frame type has a kind");
            serde_json::to_value(message).unwrap()
        }

        const ALL_TYPES: [MacFrameType; 13] = [
            MacFrameType::Data,
            MacFrameType::Ack,
            MacFrameType::ConnectReq,
            MacFrameType::ConnectAck,
            MacFrameType::ConnectCfm,
            MacFrameType::Disconnect,
            MacFrameType::Beacon,
            MacFrameType::Keepalive,
            MacFrameType::Relay,
            MacFrameType::Datagram,
            MacFrameType::OuterData,
            MacFrameType::FloorFragment,
            MacFrameType::FloorFragmentAck,
        ];

        #[test]
        fn every_mac_frame_type_has_a_kind() {
            let expected = [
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
            let mut seen = std::collections::BTreeSet::new();
            for (nibble, (ty, name)) in ALL_TYPES.iter().zip(expected).enumerate() {
                assert_eq!(*ty as u8, nibble as u8, "{ty:?} is nibble {nibble}");
                let kind = monitor_kind(*ty).expect("a kind");
                assert_eq!(serde_json::to_value(kind).unwrap(), name);
                let frame = AirFrame::from_pdu(
                    &pdu(*ty, call("W1AW"), vec![0; 8]),
                    LinkPhyMode::Ofdm { level: 2 },
                );
                assert_eq!(json(&frame)["kind"], name);
                seen.insert(name);
            }
            assert_eq!(seen.len(), 13, "13 distinct wire names");
        }

        #[test]
        fn data_payload_is_counted_after_the_transport_header() {
            let segment = TransportPdu::new_reliable(0, 3, 0, b"hello".to_vec()).to_bytes();
            assert_eq!(segment.len(), TRANSPORT_HEADER_SIZE + 5);
            let frame = AirFrame::from_pdu(
                &pdu(MacFrameType::Data, call("W1AW"), segment),
                LinkPhyMode::Ofdm { level: 2 },
            );
            let value = json(&frame);
            assert_eq!(value["payload_bytes"], 5);
            assert_eq!(value["text"], "hello");
            assert_eq!(value["snr_db"], 26);
            assert_eq!(value["speed_level"], 2);
            assert_eq!(value["waveform"], "ofdm");
            // Shorter than a transport header: the whole MAC payload counts.
            let short = AirFrame::from_pdu(
                &pdu(MacFrameType::Data, call("W1AW"), b"abc".to_vec()),
                LinkPhyMode::Ofdm { level: 2 },
            );
            assert_eq!(short.payload_bytes, 3);
            assert_eq!(short.content.as_deref(), Some(&b"abc"[..]));
        }

        #[test]
        fn only_data_and_datagram_carry_content() {
            // A station-ID payload is valid UTF-8 but is control bytes.
            let beacon = AirFrame::from_pdu(
                &pdu(
                    MacFrameType::Beacon,
                    call("VK3ABC"),
                    b"\x06VK3ABC\x00".to_vec(),
                ),
                LinkPhyMode::Ofdm { level: 1 },
            );
            let value = json(&beacon);
            assert_eq!(value["payload_bytes"], 8);
            assert!(value.get("text").is_none() && value.get("base64").is_none());
            for ty in ALL_TYPES {
                let frame = AirFrame::from_pdu(
                    &pdu(ty, call("W1AW"), vec![b'a'; 12]),
                    LinkPhyMode::Ofdm { level: 2 },
                );
                assert_eq!(
                    frame.content.is_some(),
                    matches!(ty, MacFrameType::Data | MacFrameType::Datagram),
                    "{ty:?}"
                );
            }
            let empty = AirFrame::from_pdu(
                &pdu(MacFrameType::Datagram, Callsign::broadcast(), Vec::new()),
                LinkPhyMode::Ofdm { level: 2 },
            );
            assert_eq!(empty.content, None);
        }

        #[test]
        fn broadcast_datagram_has_an_empty_destination() {
            let frame = AirFrame::from_pdu(
                &pdu(
                    MacFrameType::Datagram,
                    Callsign::broadcast(),
                    vec![0x82, 0xC0],
                ),
                LinkPhyMode::Ofdm { level: 3 },
            );
            let value = json(&frame);
            assert_eq!(value["destination"], "");
            assert_eq!(value["source"], "VK3ABC");
            assert_eq!(value["base64"], "gsA=");
            assert!(value.get("text").is_none());
        }

        #[test]
        fn an_outer_burst_is_twelve_frames() {
            let frames = AirFrame::outer_burst(&call("W1AW"), &call("VK3ABC"), 0, 2);
            assert_eq!(frames.len(), OUTER_N);
            let shard = shard_len_for_level(2).unwrap();
            for frame in &frames {
                assert_eq!(frame.kind, MacFrameType::OuterData);
                assert_eq!(frame.source, "VK3ABC");
                assert_eq!(frame.destination, "W1AW");
                assert_eq!(frame.payload_bytes, OUTER_HEADER_LEN + shard);
                assert_eq!(frame.content, None);
                let value = json(frame);
                assert_eq!(value["kind"], "outer_data");
                assert_eq!(value["speed_level"], 2);
            }
        }

        #[test]
        fn floor_frames_have_no_level_or_snr() {
            let frame = AirFrame::from_pdu(
                &pdu(MacFrameType::Keepalive, call("W1AW"), Vec::new()),
                LinkPhyMode::Floor,
            );
            let value = json(&frame);
            assert_eq!(value["waveform"], "floor");
            assert!(value.get("speed_level").is_none() && value.get("snr_db").is_none());
        }
    }
}
