//! COP-389 review round 1 and COP-397: a `multi_frame_ack` peer follows a
//! one-codeword frame with a multi-codeword write while this station has an
//! answer queued. The R1 peer-data hold sized from the short frame must last
//! until the long frame's header decodes; from then on the in-progress
//! extension of the hold (`rx_in_progress`) covers the rest of that frame.
//! COP-407: on coppad the hold also keeps `R1_LATENCY_ALLOWANCE` past that
//! header decode, which lets a peer a little slower than the 1.5 s
//! allowance through on the noiseless cable.
//!
//! `run` plays the exchange on two `HF_STANDARD` daemons on the noiseless
//! cable and checks the COP-397 scenario step by step. VK3ABC (A) dials
//! W1AW (B). B's host writes a 30-byte piece; when it reaches A's host, A's
//! host queues a 30-byte answer and B's host writes an incompressible
//! `SESSION_MAX_CHUNK_BYTES` stream.

use super::*;

#[derive(Clone, Copy)]
struct Setup {
    /// Speed level both engines switch to once the session confirms;
    /// `None` keeps `HF_STANDARD`'s level 2.
    level: Option<u8>,
    /// `[radio] turnaround_ms` at VK3ABC, and at W1AW unless
    /// `peer_turnaround_ms` is set.
    turnaround_ms: u64,
    /// W1AW's `[radio] turnaround_ms`; `None` uses `turnaround_ms`
    /// (COP-407).
    peer_turnaround_ms: Option<u64>,
    /// `[radio] ptt_pre_delay_ms` and `ptt_tail_delay_ms` at both
    /// stations; `None` keeps `DaemonConfig::default()`'s.
    ptt: Option<(u64, u64)>,
}

/// What VK3ABC (A) saw.
struct Run {
    /// Every W1AW data frame A decoded, in order, as
    /// `last_peer_data_mode` read on each tick its `last_peer_data` changed.
    frames: Vec<(LinkPhyMode, u8)>,
    /// Smallest `session_peer_data_hold_left(clock_now())` at A (zero when
    /// `None`) on any tick from the short write reaching A's host until the
    /// long write was delivered.
    min_hold_left: Duration,
    long_delivered_at: Duration,
    answer_keyed_at: Duration,
    /// On the tick A's answer keyed: that tick's start minus A's
    /// `last_peer_data`, and `peer_data_window` of `last_peer_data_mode`.
    answer_after_last_decode: (Duration, Duration),
    /// The PTT pre-delay both stations ran with (`setup.ptt`'s first value,
    /// or `DaemonConfig::default().radio.ptt_pre_delay_ms` when `None`).
    ptt_pre: Duration,
}

impl Run {
    /// The COP-397 summary line each test prints.
    fn print(&self, label: &str) {
        println!(
            "COP-397 short then long ({label}): frames {:?}; smallest hold left {:?}; answer \
             keyed {:?} after the last decode against a {:?} window",
            self.frames,
            self.min_hold_left,
            self.answer_after_last_decode.0,
            self.answer_after_last_decode.1
        );
    }
}

/// An `HF_STANDARD` daemon on a noiseless cable with `turnaround_ms` and
/// `setup`'s PTT delays, its host output captured. `cop383_station`
/// without its 500 ms turnaround pin.
fn station(
    callsign: &str,
    direction: u8,
    setup: Setup,
    turnaround_ms: u64,
) -> (FloorStation, mpsc::UnboundedReceiver<HostResponse>) {
    let mut config = DaemonConfig::default();
    config.engine.callsign = callsign.to_string();
    config.engine.profile = "HF_STANDARD".into();
    config.radio.turnaround_ms = turnaround_ms;
    if let Some((pre, tail)) = setup.ptt {
        config.radio.ptt_pre_delay_ms = pre;
        config.radio.ptt_tail_delay_ms = tail;
    }
    let mut station = FloorStation::from_config(config, SEED_BASE, direction, 1.0, None);
    let (tx, rx) = mpsc::unbounded_channel();
    station.station.set_response_tx(tx);
    (station, rx)
}

/// Folds A's R1 hold left now (zero when there is none) into `min`.
fn fold_hold_left(station: &EventLoop, min: &mut Option<Duration>) {
    let left = station
        .session_peer_data_hold_left(clock_now())
        .unwrap_or_default();
    *min = Some(min.map_or(left, |m| m.min(left)));
}

/// The short-then-long exchange under `setup`, with the COP-397 checks:
/// the short frame decodes as one codeword and the next as several, all at
/// the session's level; A's hold is active on every tick until the long
/// write is delivered; A keys its answer only after that delivery, and
/// within one R1 window of the last decode plus 520 ms (the 500 ms held
/// drain poll and one 20 ms block) and the PTT pre-delay; each host gets
/// each write exactly once.
async fn run(setup: Setup) -> Run {
    const LOWER: &str = "VK3ABC";
    const HIGHER: &str = "W1AW";
    let level = setup.level.unwrap_or(2);
    let ptt_pre = Duration::from_millis(setup.ptt.map_or(
        DaemonConfig::default().radio.ptt_pre_delay_ms,
        |(pre, _)| pre,
    ));
    let (mut a, mut a_host) = station(LOWER, 0, setup, setup.turnaround_ms);
    let (mut b, mut b_host) = station(
        HIGHER,
        1,
        setup,
        setup.peer_turnaround_ms.unwrap_or(setup.turnaround_ms),
    );
    // COP-408 (D7): these tests pin R1 window sizing, which still guards
    // the wait before every turn and every hold after a release. With R4 on,
    // A keys its answer as a turn on the first long frame's decode instead
    // of after the long write; `cop408_answer_takes_a_turn_after_the_first_long_frame`
    // covers that.
    a.station.legacy_no_turns = true;
    a.station
        .handle_host_event(HostEvent::ConnectRequest {
            client_id: 1,
            source: LOWER.into(),
            destination: HIGHER.into(),
        })
        .await;
    let short: Vec<u8> = cop383_payload(0x0389_0000_0000_0010)[..30].to_vec();
    // An incompressible SESSION_MAX_CHUNK_BYTES stream.
    let long = {
        let mut x = 0x0389_0000_0000_0011u64;
        (0..SESSION_MAX_CHUNK_BYTES)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect::<Vec<u8>>()
    };
    let answer: Vec<u8> = cop383_payload(0x0389_0000_0000_0012)[..30].to_vec();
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
    let mut wrote_short = false;
    let mut wrote_long_and_answer = false;
    // A's answer's sequence number when its host wrote it, when A keyed
    // it, and when B's multi-codeword frame was delivered at A.
    let mut answer_seq: Option<u8> = None;
    let mut answer_keyed_at: Option<Duration> = None;
    let mut answer_after_last_decode: Option<(Duration, Duration)> = None;
    let mut long_delivered_at: Option<Duration> = None;
    let mut frames: Vec<(LinkPhyMode, u8)> = Vec::new();
    let mut seen_peer_data: Option<Instant> = None;
    let mut min_hold_left: Option<Duration> = None;
    loop {
        let now = start.elapsed();
        let tick = clock_now();
        // The hold before this tick's step: the 500 ms held-drain poll runs
        // before the decode that may re-arm the hold, so this is the value
        // a drain check sees on the tick a header decodes.
        if wrote_long_and_answer && long_delivered_at.is_none() {
            fold_hold_left(&a.station, &mut min_hold_left);
        }
        step_stations(&mut a, &mut b, &mut clock).await;
        if !wrote_short && both_confirmed(&a.station, &b.station, HIGHER, LOWER) {
            wrote_short = true;
            let caps = b
                .station
                .session_link
                .as_ref()
                .and_then(|l| b.station.session_mgr.get(l.session_id))
                .and_then(|s| s.negotiated.clone())
                .expect("negotiated capabilities");
            assert!(
                caps.robust_floor && caps.multi_frame_ack,
                "the floor and multi-codeword frames are negotiated: {caps:?}"
            );
            if let Some(l) = setup.level {
                a.station.engine.set_speed_level(l).unwrap();
                b.station.engine.set_speed_level(l).unwrap();
            }
            b.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: short.clone(),
                })
                .await;
        }
        // The short message reached A's host: A's host answers it (its R1
        // window is armed from that decode) and B's host queues the long
        // write, which B drains once the short frame's ACK arrives.
        if wrote_short && !wrote_long_and_answer && a_data.len() >= short.len() {
            wrote_long_and_answer = true;
            answer_seq = Some(a.station.session_link.as_ref().unwrap().tx.next_seq());
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: answer.clone(),
                })
                .await;
            b.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: long.clone(),
                })
                .await;
        }
        if let Some(link) = a.station.session_link.as_ref() {
            if link.last_peer_data != seen_peer_data {
                seen_peer_data = link.last_peer_data;
                if seen_peer_data.is_some() {
                    frames.push(
                        link.last_peer_data_mode
                            .expect("a decoded data frame has a mode"),
                    );
                }
            }
        }
        if wrote_long_and_answer && long_delivered_at.is_none() {
            fold_hold_left(&a.station, &mut min_hold_left);
        }
        if let Some(seq) = answer_seq {
            let link = a.station.session_link.as_ref().unwrap();
            if answer_keyed_at.is_none() && link.tx.next_seq() != seq {
                answer_keyed_at = Some(now);
                // The tick's start stands for the key-up only if the step
                // ran no inline wait before it: the clock may move by the
                // PTT pre-delay alone, never by a turnaround.
                let stepped = clock_now().saturating_duration_since(tick);
                assert!(
                    stepped <= ptt_pre,
                    "the answer's tick moved the clock {stepped:?}, past the {ptt_pre:?} \
                     PTT pre-delay"
                );
                let heard = link.last_peer_data.expect("A decoded peer data");
                answer_after_last_decode = Some((
                    tick.saturating_duration_since(heard),
                    a.station.peer_data_window(link.last_peer_data_mode),
                ));
            }
        }
        if long_delivered_at.is_none() && a_data.len() >= short.len() + long.len() {
            long_delivered_at = Some(now);
        }
        cop383_move_block(&mut a, &mut b, &mut tx_a, &mut tx_b, false, &mut air);
        drain(&mut a_host, &mut a_data);
        drain(&mut b_host, &mut b_data);
        for station in [&a.station, &b.station] {
            assert_ne!(
                station.phy_tx,
                Some(LinkPhyMode::Floor),
                "the session stays on OFDM at {now:?}"
            );
        }
        assert!(
            a_data.len() <= short.len() + long.len(),
            "A's host received duplicated bytes at {now:?}"
        );
        assert!(
            b_data.len() <= answer.len(),
            "B's host received duplicated bytes at {now:?}"
        );
        if let Some(keyed) = answer_keyed_at {
            assert!(
                long_delivered_at.is_some_and(|delivered| keyed >= delivered),
                "A keyed its answer at {keyed:?} while B's multi-codeword frame \
                 (delivered {long_delivered_at:?}) was still arriving"
            );
        }
        if answer_keyed_at.is_some()
            && b_data.len() >= answer.len()
            && a.station
                .session_link
                .as_ref()
                .is_some_and(|l| l.tx.in_flight() == 0 && !l.has_backlog())
        {
            break;
        }
        assert!(
            now <= Duration::from_secs(150),
            "the exchange did not finish in 150 s: answer keyed \
             {answer_keyed_at:?}, long delivered {long_delivered_at:?}"
        );
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    assert!(wrote_short && wrote_long_and_answer, "the exchange ran");
    assert_eq!(
        a_data,
        [short, long].concat(),
        "A got both writes, exactly once"
    );
    assert_eq!(b_data, answer, "B got the answer, exactly once");
    let answer_keyed_at = answer_keyed_at.expect("A keyed its answer");
    let long_delivered_at = long_delivered_at.expect("B's long frame was delivered");
    let answer_after_last_decode = answer_after_last_decode.expect("the answer was timed");
    let min_hold_left = min_hold_left.expect("the hold was sampled");
    assert_eq!(
        frames.first(),
        Some(&(LinkPhyMode::Ofdm { level }, 1)),
        "the short piece went out as one level {level} codeword: {frames:?}"
    );
    assert!(
        frames.len() >= 2 && frames[1].1 >= 2,
        "the frame after the short one was multi-codeword: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .all(|(mode, _)| *mode == LinkPhyMode::Ofdm { level }),
        "every W1AW data frame went out at level {level}: {frames:?}"
    );
    assert!(
        answer_keyed_at >= long_delivered_at,
        "the answer keyed at {answer_keyed_at:?}, before the long write was delivered at \
         {long_delivered_at:?}"
    );
    assert!(
        min_hold_left > Duration::ZERO,
        "A's hold lapsed before the long write was delivered"
    );
    let (after, window) = answer_after_last_decode;
    assert!(
        after <= window + Duration::from_millis(520) + ptt_pre,
        "A keyed its answer {after:?} after the last decode, past its {window:?} window \
         plus 520 ms and the {ptt_pre:?} PTT pre-delay"
    );
    assert!(both_confirmed(&a.station, &b.station, HIGHER, LOWER));
    Run {
        frames,
        min_hold_left,
        long_delivered_at,
        answer_keyed_at,
        answer_after_last_decode,
        ptt_pre,
    }
}

/// COP-389 review round 1: the R1 window sized from the last decoded
/// peer frame must not lapse while a LONGER peer frame is still
/// arriving. B (W1AW) sends a one-codeword frame, gets its ACK, and
/// then drains a newly queued multi-codeword write (a 4,096-byte
/// incompressible write, which drains at level 2 as four 8-codeword
/// frames and one 4-codeword frame) — exactly the exchange the flat 20 s
/// hold used to cover. A (VK3ABC) has its answer queued from the short
/// frame's decode; keying it over B's still-arriving frame is the
/// collision the in-progress extension of the hold (`rx_in_progress`)
/// prevents. COP-397: level 2, the default 500 ms turnaround, zero PTT
/// delays. Measured: frames of 1, 8, 8, 8, 8 and 4 codewords; smallest
/// hold left about 0.98 s (the 1 s `RX_IN_PROGRESS_SLACK` at each long
/// frame's end); answer 13.02 s after the last decode against a 12.66 s
/// window.
#[tokio::test(start_paused = true)]
async fn cop389_hold_covers_a_longer_peer_frame_still_arriving() {
    let run = run(Setup {
        level: None,
        turnaround_ms: 500,
        peer_turnaround_ms: None,
        ptt: Some((0, 0)),
    })
    .await;
    assert!(
        run.min_hold_left >= Duration::from_millis(500),
        "the smallest hold left was {:?}",
        run.min_hold_left
    );
    // The long frame really was multi-codeword: its decode re-stamped the
    // R1 entry with several codewords.
    let mode = run.frames.last().copied();
    assert!(
        matches!(&mode, Some((LinkPhyMode::Ofdm { .. }, cw)) if *cw >= 3),
        "the last peer data was a multi-codeword OFDM frame: {mode:?}"
    );
    println!(
        "COP-389 in-progress hold: long frame delivered at {:?}, answer keyed at {:?} (last \
         peer data {mode:?})",
        run.long_delivered_at, run.answer_keyed_at
    );
    assert_eq!(run.ptt_pre, Duration::ZERO);
    run.print("level 2, 0.5 s turnarounds, PTT 0/0 ms");
}

/// COP-397: the smallest spare inside the 1.5 s peer-turnaround
/// allowance. Both engines switch to level 8 once the session confirms
/// (one codeword is 0.394 s of air) and both stations use a 1.5 s
/// turnaround, with zero PTT delays. The hold sized from the one-codeword
/// frame must last until B's next frame's header decodes, about 0.2 s
/// after its audio starts. COP-407: and past it by `R1_LATENCY_ALLOWANCE`
/// (350 ms with no pre-delay), the room a real radio's audio and decode
/// latency needs; the assertion allows 50 ms for the harness's 20 ms
/// sampling. Measured: frames of 1, 8, 8, 8 and 3 codewords at level 8;
/// smallest hold left 333.75 ms (187.5 ms before COP-407); answer 4.62 s
/// after the last decode against a 4.575 s window.
#[tokio::test(start_paused = true)]
async fn cop397_level_8_slow_turnarounds_hold_until_the_long_frame() {
    let run = run(Setup {
        level: Some(8),
        turnaround_ms: 1500,
        peer_turnaround_ms: None,
        ptt: Some((0, 0)),
    })
    .await;
    assert!(
        run.min_hold_left + Duration::from_millis(50) >= R1_LATENCY_ALLOWANCE,
        "the smallest hold left was {:?}, more than 50 ms short of the {:?} latency allowance",
        run.min_hold_left,
        R1_LATENCY_ALLOWANCE
    );
    run.print("level 8, 1.5 s turnarounds, PTT 0/0 ms");
}

/// COP-397: as `cop397_level_8_slow_turnarounds_hold_until_the_long_frame`,
/// with `DaemonConfig::default()`'s PTT delays (50 ms pre, 200 ms tail) at
/// both stations. The pre-delays eat into the spare. COP-407: the window
/// adds both pre-delays to `R1_LATENCY_ALLOWANCE`, so the spare past the
/// next header decode is the same as with no PTT delays. Measured: the
/// same frames; smallest hold left 333.75 ms (87.5 ms before COP-407);
/// answer 5.07 s after the last decode against a 4.575 s window.
#[tokio::test(start_paused = true)]
async fn cop397_level_8_slow_turnarounds_default_ptt_hold_until_the_long_frame() {
    let radio = DaemonConfig::default().radio;
    assert_eq!(
        (radio.ptt_pre_delay_ms, radio.ptt_tail_delay_ms),
        (50, 200),
        "the default PTT delays this test is named for"
    );
    let run = run(Setup {
        level: Some(8),
        turnaround_ms: 1500,
        peer_turnaround_ms: None,
        ptt: None,
    })
    .await;
    assert!(
        run.min_hold_left + Duration::from_millis(50) >= R1_LATENCY_ALLOWANCE,
        "the smallest hold left was {:?}, more than 50 ms short of the {:?} latency allowance",
        run.min_hold_left,
        R1_LATENCY_ALLOWANCE
    );
    run.print("level 8, 1.5 s turnarounds, PTT 50/200 ms");
}

/// COP-407: the ticket's slow-peer probe. As
/// `cop397_level_8_slow_turnarounds_hold_until_the_long_frame` (level 8,
/// zero PTT delays), but W1AW turns around in 1.8 s against VK3ABC's
/// 1.5 s, outside the 1.5 s peer allowance. The latency allowance in the
/// window absorbs the extra 0.3 s on the noiseless cable, so A's hold
/// still lasts until B's next header decodes and A keys its answer only
/// after the long write is delivered (`run` asserts both). Before COP-407
/// the hold lapsed for about 0.1 s before that header decoded. Measured:
/// smallest hold left 33.75 ms.
#[tokio::test(start_paused = true)]
async fn cop407_level_8_slower_peer_hold_until_the_long_frame() {
    let run = run(Setup {
        level: Some(8),
        turnaround_ms: 1500,
        peer_turnaround_ms: Some(1800),
        ptt: Some((0, 0)),
    })
    .await;
    assert_eq!(run.ptt_pre, Duration::ZERO);
    run.print("level 8, 1.5 s local and 1.8 s peer turnarounds, PTT 0/0 ms");
}

/// COP-407: as `cop407_level_8_slower_peer_hold_until_the_long_frame`,
/// with `DaemonConfig::default()`'s PTT delays (50 ms pre, 200 ms tail) at
/// both stations. Before COP-407, A keyed its answer while B's long frame
/// was still arriving. Measured: smallest hold left 33.75 ms.
#[tokio::test(start_paused = true)]
async fn cop407_level_8_slower_peer_default_ptt_hold_until_the_long_frame() {
    let radio = DaemonConfig::default().radio;
    assert_eq!(
        (radio.ptt_pre_delay_ms, radio.ptt_tail_delay_ms),
        (50, 200),
        "the default PTT delays this test is named for"
    );
    let run = run(Setup {
        level: Some(8),
        turnaround_ms: 1500,
        peer_turnaround_ms: Some(1800),
        ptt: None,
    })
    .await;
    assert_eq!(run.ptt_pre, Duration::from_millis(50));
    run.print("level 8, 1.5 s local and 1.8 s peer turnarounds, PTT 50/200 ms");
}

/// COP-408 AC7: the short-then-long exchange of `run` with R4 on at both
/// stations, under each of the five `Setup`s the tests above use. A's
/// answer now keys as a turn, in the slot of its ACK to B's first
/// multi-codeword frame, so it keys no earlier than the tick that frame is
/// delivered at A, and never over it. Asserted from the answer write to
/// the end: no overlap block (a 20 ms block in which both stations played
/// audio), B never retransmits, each host gets each write exactly once, and
/// A takes exactly one turn. Measured: in every setup A keyed its answer
/// on the tick the first long frame decoded, with 0 overlap blocks and one
/// turn; the exchange was done at 71.86 s (level 2, 0.5 s), 37.08 s and
/// 37.78 s (level 8, 1.5 s, PTT 0/0 and 50/200), and 39.18 s and 39.88 s
/// (level 8, 1.5/1.8 s, PTT 0/0 and 50/200).
#[tokio::test(start_paused = true)]
async fn cop408_answer_takes_a_turn_after_the_first_long_frame() {
    let setups = [
        (
            "level 2, 0.5 s turnarounds, PTT 0/0 ms",
            Setup {
                level: None,
                turnaround_ms: 500,
                peer_turnaround_ms: None,
                ptt: Some((0, 0)),
            },
        ),
        (
            "level 8, 1.5 s turnarounds, PTT 0/0 ms",
            Setup {
                level: Some(8),
                turnaround_ms: 1500,
                peer_turnaround_ms: None,
                ptt: Some((0, 0)),
            },
        ),
        (
            "level 8, 1.5 s turnarounds, PTT 50/200 ms",
            Setup {
                level: Some(8),
                turnaround_ms: 1500,
                peer_turnaround_ms: None,
                ptt: None,
            },
        ),
        (
            "level 8, 1.5 s local and 1.8 s peer turnarounds, PTT 0/0 ms",
            Setup {
                level: Some(8),
                turnaround_ms: 1500,
                peer_turnaround_ms: Some(1800),
                ptt: Some((0, 0)),
            },
        ),
        (
            "level 8, 1.5 s local and 1.8 s peer turnarounds, PTT 50/200 ms",
            Setup {
                level: Some(8),
                turnaround_ms: 1500,
                peer_turnaround_ms: Some(1800),
                ptt: None,
            },
        ),
    ];
    for (label, setup) in setups {
        run_with_turns(label, setup).await;
    }
}

/// One `cop408_answer_takes_a_turn_after_the_first_long_frame` exchange:
/// `run`'s traffic with R4 on at both stations and the AC7 checks.
async fn run_with_turns(label: &str, setup: Setup) {
    const LOWER: &str = "VK3ABC";
    const HIGHER: &str = "W1AW";
    let (mut a, mut a_host) = station(LOWER, 0, setup, setup.turnaround_ms);
    let (mut b, mut b_host) = station(
        HIGHER,
        1,
        setup,
        setup.peer_turnaround_ms.unwrap_or(setup.turnaround_ms),
    );
    assert!(!a.station.legacy_no_turns && !b.station.legacy_no_turns);
    a.station
        .handle_host_event(HostEvent::ConnectRequest {
            client_id: 1,
            source: LOWER.into(),
            destination: HIGHER.into(),
        })
        .await;
    let short: Vec<u8> = cop383_payload(0x0389_0000_0000_0010)[..30].to_vec();
    let long = {
        let mut x = 0x0389_0000_0000_0011u64;
        (0..SESSION_MAX_CHUNK_BYTES)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect::<Vec<u8>>()
    };
    let answer: Vec<u8> = cop383_payload(0x0389_0000_0000_0012)[..30].to_vec();
    let drain = |rx: &mut mpsc::UnboundedReceiver<HostResponse>, data: &mut Vec<u8>| {
        while let Ok(resp) = rx.try_recv() {
            if let HostResponse::DataOut { data: d, .. } = resp {
                data.extend_from_slice(&d);
            }
        }
    };
    let in_flight_transmits = |station: &EventLoop| {
        station
            .session_link
            .as_ref()
            .filter(|l| l.tx.in_flight() > 0)
            .and_then(|l| l.tx.transmit_count(l.tx.send_base()))
            .unwrap_or(0)
    };
    let (mut a_data, mut b_data) = (Vec::new(), Vec::new());
    let start = tokio::time::Instant::now();
    let mut clock = PairClock::new(start);
    let (mut tx_a, mut tx_b) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut air = Cop383Air::default();
    let mut wrote_short = false;
    let mut wrote_long_and_answer = false;
    let mut answer_seq: Option<u8> = None;
    let mut answer_keyed_at: Option<Duration> = None;
    // The tick B's first multi-codeword data frame decoded at A.
    let mut first_long_at: Option<Duration> = None;
    let mut seen_peer_data: Option<Instant> = None;
    let mut overlaps = 0usize;
    let mut max_b_transmits = 0u8;
    loop {
        let now = start.elapsed();
        step_stations(&mut a, &mut b, &mut clock).await;
        if !wrote_short && both_confirmed(&a.station, &b.station, HIGHER, LOWER) {
            wrote_short = true;
            if let Some(l) = setup.level {
                a.station.engine.set_speed_level(l).unwrap();
                b.station.engine.set_speed_level(l).unwrap();
            }
            b.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: short.clone(),
                })
                .await;
        }
        if wrote_short && !wrote_long_and_answer && a_data.len() >= short.len() {
            wrote_long_and_answer = true;
            answer_seq = Some(a.station.session_link.as_ref().unwrap().tx.next_seq());
            a.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: answer.clone(),
                })
                .await;
            b.station
                .handle_host_event(HostEvent::DataReceived {
                    client_id: 1,
                    data: long.clone(),
                })
                .await;
        }
        if let Some(link) = a.station.session_link.as_ref() {
            if link.last_peer_data != seen_peer_data {
                seen_peer_data = link.last_peer_data;
                if first_long_at.is_none()
                    && wrote_long_and_answer
                    && link.last_peer_data_mode.is_some_and(|(_, cw)| cw >= 2)
                {
                    first_long_at = Some(now);
                }
            }
        }
        if let Some(seq) = answer_seq {
            let link = a.station.session_link.as_ref().unwrap();
            if answer_keyed_at.is_none() && link.tx.next_seq() != seq {
                answer_keyed_at = Some(now);
            }
        }
        cop383_move_block(&mut a, &mut b, &mut tx_a, &mut tx_b, false, &mut air);
        drain(&mut a_host, &mut a_data);
        drain(&mut b_host, &mut b_data);
        if wrote_long_and_answer {
            if tx_a.iter().any(|&x| x != 0.0) && tx_b.iter().any(|&x| x != 0.0) {
                overlaps += 1;
            }
            max_b_transmits = max_b_transmits.max(in_flight_transmits(&b.station));
        }
        assert!(
            a_data.len() <= short.len() + long.len(),
            "{label}: A's host received duplicated bytes at {now:?}"
        );
        assert!(
            b_data.len() <= answer.len(),
            "{label}: B's host received duplicated bytes at {now:?}"
        );
        if let Some(keyed) = answer_keyed_at {
            assert!(
                first_long_at.is_some_and(|long_at| keyed >= long_at),
                "{label}: A keyed its answer at {keyed:?}, before B's first multi-codeword \
                 frame was delivered (at {first_long_at:?})"
            );
        }
        let idle = |s: &EventLoop| {
            s.session_link
                .as_ref()
                .is_some_and(|l| l.tx.in_flight() == 0 && !l.has_backlog())
        };
        if answer_keyed_at.is_some()
            && b_data.len() >= answer.len()
            && a_data.len() >= short.len() + long.len()
            && idle(&a.station)
            && idle(&b.station)
        {
            let turns = a.station.session_link.as_ref().map_or(0, |l| l.turns);
            println!(
                "COP-408 short then long with turns ({label}): first long frame at {:?}, \
                 answer keyed at {:?}, done at {now:?}; A turns {turns}; overlap blocks \
                 {overlaps}; B's largest in-flight transmit count {max_b_transmits}",
                first_long_at, answer_keyed_at
            );
            assert_eq!(turns, 1, "{label}: A took one turn");
            break;
        }
        assert!(
            now <= Duration::from_secs(150),
            "{label}: the exchange did not finish in 150 s: answer keyed {answer_keyed_at:?}, \
             first long frame {first_long_at:?}, A got {} of {} bytes, B got {} of {}",
            a_data.len(),
            short.len() + long.len(),
            b_data.len(),
            answer.len()
        );
        tokio::time::advance(Duration::from_millis(20)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(
        a_data,
        [short, long].concat(),
        "{label}: A got both writes, exactly once"
    );
    assert_eq!(b_data, answer, "{label}: B got the answer, exactly once");
    assert_eq!(
        overlaps, 0,
        "{label}: overlap blocks from the answer write on"
    );
    assert!(
        max_b_transmits <= 1,
        "{label}: B retransmitted (in-flight transmit count {max_b_transmits})"
    );
    assert!(both_confirmed(&a.station, &b.station, HIGHER, LOWER));
}
