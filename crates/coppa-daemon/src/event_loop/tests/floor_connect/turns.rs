//! COP-408 (rule R4 in coppad, SPEC §23): two coppad stations on a busy
//! floor-negotiated session. One station (the streamer) keeps its send
//! backlog at or above 4,096 bytes; the other (the held station) writes
//! once, 60 s after both ends confirm. Before COP-408 the streamer's data
//! kept re-arming the held station's R1 hold, so the held bytes never left
//! (0 of 600 in 360 s). With R4 the held station keys one own data frame in
//! the slot of its ACK to the streamer's next OFDM data frame.
//!
//! The cable is the noiseless full-duplex pair cable (`cop383_station`):
//! VK3ABC dials W1AW, `HF_STANDARD` level 2, 500 ms turnarounds, zero PTT
//! delays. An overlap block is a 20 ms block in which both stations played
//! non-silent audio; the cable passes both, so the tests count them instead
//! of losing frames to them.

use super::*;

const LOWER: &str = "VK3ABC";
const HIGHER: &str = "W1AW";
/// The streamer tops its backlog up by this many bytes whenever the backlog
/// falls below it.
const TOP_UP: usize = 4096;
/// The held station writes this long after both ends confirm.
const WRITE_AFTER_CONNECT: Duration = Duration::from_secs(60);

/// A deterministic, incompressible xorshift stream of `len` bytes, different
/// for each `seed` (`cop383_payload`'s generator at any length).
fn xorshift_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// The in-flight segment's `transmit_count` at `station` (1 for a first
/// send), 0 with nothing in flight.
fn in_flight_transmits(station: &EventLoop) -> u8 {
    station
        .session_link
        .as_ref()
        .filter(|l| l.tx.in_flight() > 0)
        .and_then(|l| l.tx.transmit_count(l.tx.send_base()))
        .unwrap_or(0)
}

/// Whether `block` holds any non-silent sample.
fn keyed(block: &[f32]) -> bool {
    block.iter().any(|&x| x != 0.0)
}

/// What one busy-pair run measured.
struct Busy {
    /// From the held write to the tick its last byte reached the
    /// streamer's host.
    delivered_after: Duration,
    /// The streamer's `backlog.len()` on that tick.
    streamer_backlog: usize,
    /// The held station's `turns` on that tick.
    held_turns: u32,
    /// The streamer's `turns` on that tick.
    streamer_turns: u32,
    /// Overlap blocks from the held write to the end of the run.
    overlaps: usize,
    /// The largest in-flight `transmit_count` either station reached after
    /// the write, as (held, streamer).
    max_transmits: (u8, u8),
    /// Bytes the held station's host got from the streamer.
    streamed: usize,
}

/// One busy pair: `held_is_lower` picks which station is held (VK3ABC or
/// W1AW); the other streams from the connection on. The held host writes
/// `held_write` 60 s after both ends confirm. Runs until those bytes reach
/// the streamer's host and asserts that they arrive exactly once, in order,
/// within `limit` of the write, with both ends still confirmed. With
/// `id_on_turn_reply`, the run continues through the deferred ACK's playout.
async fn busy_pair(
    held_is_lower: bool,
    held_write: &[u8],
    limit: Duration,
    id_on_turn_reply: bool,
) -> Busy {
    let (mut a, mut a_host) = cop383_station(LOWER, 0);
    let (mut b, mut b_host) = cop383_station(HIGHER, 1);
    a.station
        .handle_host_event(HostEvent::ConnectRequest {
            client_id: 1,
            source: LOWER.into(),
            destination: HIGHER.into(),
        })
        .await;
    let drain = |rx: &mut mpsc::UnboundedReceiver<HostResponse>, data: &mut Vec<u8>| {
        while let Ok(resp) = rx.try_recv() {
            if let HostResponse::DataOut { data: d, .. } = resp {
                data.extend_from_slice(&d);
            }
        }
    };
    let (mut a_data, mut b_data) = (Vec::new(), Vec::new());
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut air = Cop383Air::default();
    let mut connected_at: Option<Duration> = None;
    let mut written_at: Option<Duration> = None;
    let mut delivered_after = None;
    let mut reply_id_armed = false;
    let mut top_up_seed = 0x0408_0000_0000_1000u64;
    let mut overlaps = 0usize;
    let mut max_transmits = (0u8, 0u8);
    loop {
        let now = start.elapsed();
        step_stations(&mut a, &mut b, &mut clock).await;
        if connected_at.is_none() && both_confirmed(&a.station, &b.station, HIGHER, LOWER) {
            connected_at = Some(now);
            let caps = a
                .station
                .session_link
                .as_ref()
                .and_then(|l| a.station.session_mgr.get(l.session_id))
                .and_then(|s| s.negotiated.clone())
                .expect("negotiated capabilities");
            assert!(caps.robust_floor, "the floor is negotiated: {caps:?}");
        }
        let (held, streamer) = if held_is_lower {
            (&mut a, &mut b)
        } else {
            (&mut b, &mut a)
        };
        // Make the ID due after the held station keys its turn, before the
        // streamer hears it and keys the reply.
        if id_on_turn_reply
            && !reply_id_armed
            && held
                .station
                .session_link
                .as_ref()
                .is_some_and(|l| l.turn.is_some())
        {
            streamer.station.last_id_time = None;
            reply_id_armed = true;
        }
        if connected_at.is_some()
            && streamer
                .station
                .session_link
                .as_ref()
                .is_some_and(|l| l.backlog.len() < TOP_UP)
        {
            top_up_seed += 1;
            streamer
                .station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: xorshift_bytes(top_up_seed, TOP_UP),
                })
                .await;
        }
        if written_at.is_none() && connected_at.is_some_and(|at| now >= at + WRITE_AFTER_CONNECT) {
            written_at = Some(now);
            held.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: held_write.to_vec(),
                })
                .await;
        }
        cop383_move_block(&mut a, &mut b, &mut tx_a, &mut tx_b, false, &mut air);
        drain(&mut a_host, &mut a_data);
        drain(&mut b_host, &mut b_data);
        let (held, streamer, held_data, streamer_data) = if held_is_lower {
            (&a.station, &b.station, &a_data, &b_data)
        } else {
            (&b.station, &a.station, &b_data, &a_data)
        };
        assert!(
            streamer_data.len() <= held_write.len()
                && held_write.starts_with(streamer_data.as_slice()),
            "the streamer's host got {} bytes that are not a prefix of the held write at \
             {now:?}",
            streamer_data.len()
        );
        if let Some(written) = written_at {
            if keyed(&tx_a) && keyed(&tx_b) {
                overlaps += 1;
            }
            max_transmits.0 = max_transmits.0.max(in_flight_transmits(held));
            max_transmits.1 = max_transmits.1.max(in_flight_transmits(streamer));
            if streamer_data.len() == held_write.len() {
                delivered_after.get_or_insert(now - written);
            }
            // Delivery precedes the reply. Keep moving audio until the
            // held station has played its deferred ACK in the station-ID case.
            let finished = !id_on_turn_reply
                || (reply_id_armed
                    && !held.is_transmitting
                    && held.session_link.as_ref().is_some_and(|l| l.turn.is_none()));
            if let Some(delivered_after) = delivered_after.filter(|_| finished) {
                if id_on_turn_reply {
                    assert!(streamer.last_id_time.is_some(), "the streamer keyed its ID");
                }
                let link =
                    |s: &EventLoop| s.session_link.as_ref().map(|l| (l.turns, l.backlog.len()));
                let (held_turns, _) = link(held).expect("the held station keeps its link");
                let (streamer_turns, streamer_backlog) =
                    link(streamer).expect("the streamer keeps its link");
                assert!(
                    both_confirmed(&a.station, &b.station, HIGHER, LOWER),
                    "both ends stay confirmed"
                );
                return Busy {
                    delivered_after,
                    streamer_backlog,
                    held_turns,
                    streamer_turns,
                    overlaps,
                    max_transmits,
                    streamed: held_data.len(),
                };
            }
            assert!(
                now - written <= limit,
                "the run did not finish within {limit:?}: {} of {} bytes, held \
                 station turns {:?}",
                streamer_data.len(),
                held_write.len(),
                held.session_link.as_ref().map(|l| l.turns)
            );
        } else {
            assert!(
                now <= Duration::from_secs(30) + WRITE_AFTER_CONNECT,
                "the pair did not confirm (connected {connected_at:?})"
            );
        }
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
}

/// The callsign order's label: the streamer first.
fn order(held_is_lower: bool) -> &'static str {
    if held_is_lower {
        "W1AW streams, VK3ABC held"
    } else {
        "VK3ABC streams, W1AW held"
    }
}

/// COP-408 AC2 (ticket scenario 2): two coppad stations share a busy
/// floor-negotiated session. The streamer keeps its backlog at or above
/// 4,096 incompressible bytes; the held station's host writes 600
/// incompressible bytes 60 s after both ends confirm. In both callsign
/// orders the 600 bytes reach the streamer's host exactly once and in order
/// within 90 s of the write, while the streamer still has backlog, with no
/// overlap block and no retransmission at either station after the write.
/// Before COP-408: 0 of 600 in 360 s. Measured: 16.74 s (VK3ABC streams)
/// and 17.08 s (W1AW streams), one turn each, streamer backlog 6,798 B.
#[tokio::test(start_paused = true)]
async fn cop408_busy_coppad_pair_lets_the_held_station_through() {
    let held_write = cop383_payload(0x0408_0000_0000_0600);
    for held_is_lower in [false, true] {
        let label = order(held_is_lower);
        let run = busy_pair(held_is_lower, &held_write, Duration::from_secs(90), false).await;
        println!(
            "COP-408 busy pair ({label}): 600 B delivered {:?} after the write; held turns {}, \
             streamer turns {}; streamer backlog {} B; overlap blocks {}; max in-flight \
             transmit count (held, streamer) {:?}; {} B streamed the other way",
            run.delivered_after,
            run.held_turns,
            run.streamer_turns,
            run.streamer_backlog,
            run.overlaps,
            run.max_transmits,
            run.streamed
        );
        assert!(
            run.streamer_backlog > 0,
            "{label}: the streamer's backlog drained before the held bytes arrived"
        );
        assert!(
            run.held_turns >= 1,
            "{label}: the held station took no turn"
        );
        assert_eq!(run.overlaps, 0, "{label}: overlap blocks after the write");
        assert!(
            run.max_transmits.0 <= 1 && run.max_transmits.1 <= 1,
            "{label}: an in-flight segment was retransmitted after the write: {:?}",
            run.max_transmits
        );
    }
}

/// COP-408 AC3 (long turn frames, D5): as
/// `cop408_busy_coppad_pair_lets_the_held_station_through`, but the held
/// host writes 4,096 incompressible bytes, so its turn frames are eight
/// codewords long. R1's in-progress extension applies before any peer data
/// was decoded, so the streamer does not key its retry over the held
/// station's first long turn frame. In both callsign orders all 4,096
/// bytes arrive exactly once within 240 s of the write, with no overlap
/// block, and both ends stay confirmed. Without D5 the VK3ABC-streams order
/// had 88 overlap blocks. Measured: 172.48 s (VK3ABC streams) and
/// 172.98 s (W1AW streams), 0 overlap blocks.
#[tokio::test(start_paused = true)]
async fn cop408_long_turn_frames_are_not_keyed_over() {
    let held_write = xorshift_bytes(0x0408_0000_0000_4096, 4096);
    for held_is_lower in [false, true] {
        let label = order(held_is_lower);
        let run = busy_pair(held_is_lower, &held_write, Duration::from_secs(240), false).await;
        println!(
            "COP-408 long turn frames ({label}): 4,096 B delivered {:?} after the write; held \
             turns {}, streamer turns {}; streamer backlog {} B; overlap blocks {}; max \
             in-flight transmit count (held, streamer) {:?}",
            run.delivered_after,
            run.held_turns,
            run.streamer_turns,
            run.streamer_backlog,
            run.overlaps,
            run.max_transmits
        );
        assert_eq!(run.overlaps, 0, "{label}: overlap blocks after the write");
    }
}

/// The streamer can prepend an ID to the answer to a turn frame in the
/// same key-up. The held station must let that answer finish.
#[tokio::test(start_paused = true)]
async fn cop408_station_id_does_not_release_the_deferred_ack() {
    let held_write = cop383_payload(0x0408_0000_0000_0600);
    for held_is_lower in [false, true] {
        let run = busy_pair(held_is_lower, &held_write, Duration::from_secs(90), true).await;
        assert_eq!(
            run.overlaps,
            0,
            "{}: overlap blocks with a station ID",
            order(held_is_lower)
        );
    }
}
