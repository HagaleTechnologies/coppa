//! COP-298 reproduction driver: two library links, data queued both ways,
//! OFDM erased N seconds after connect so only floor frames get through.
//!
//! Usage: cargo build --release -p coppa-engine --example cop298_repro
//!        ./target/release/examples/cop298_repro [bytes] [erase_after_s] [level]
//!
//! Environment knobs:
//!   TURNAROUND_B_MS  station B's turnaround in ms (default 500) — skews B's
//!                    floor RTO (`floor_rto_floor` scales with turnaround).
//!   STAGGER_B_S      delay B's send by this many seconds after connect.
//!   ERASE            1 to erase OFDM (default 1), 0 to leave the cable clean.
//!   TRACE            1 to also print the example's own tick-level state.

use coppa_engine::link::{Link, LinkConfig, LinkEvent, LinkPhyMode};
use std::time::{Duration, Instant};

struct Side {
    link: Link,
    tag: &'static str,
    air: usize,
    delivered: Vec<u8>,
    connected_at: Option<f64>,
    done_at: Option<(f64, String)>,
}

// A host-only binary, never built for wasm: it fabricates the caller clock
// for virtual time, which the COP-139 lint rightly refuses in library code.
#[allow(clippy::disallowed_methods)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bytes: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(600);
    let erase_after: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(6.0);
    let level: u8 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(4);
    let erase = std::env::var("ERASE").map(|v| v != "0").unwrap_or(true);
    let turnaround_b = Duration::from_millis(
        std::env::var("TURNAROUND_B_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(500),
    );
    let stagger_b: f64 = std::env::var("STAGGER_B_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let trace = std::env::var("TRACE").map(|v| v == "1").unwrap_or(false);

    let mut ca = LinkConfig::new("N0AAA");
    let mut cb = LinkConfig::new("N0BBB");
    for c in [&mut ca, &mut cb] {
        c.engine.speed_level = level;
        c.engine.compression_enabled = false;
        c.robust_floor = true;
    }
    cb.turnaround = turnaround_b;
    let base = Instant::now();
    let mut a = Side {
        link: Link::new(ca).unwrap(),
        tag: "A",
        air: 0,
        delivered: Vec::new(),
        connected_at: None,
        done_at: None,
    };
    let mut b = Side {
        link: Link::new(cb).unwrap(),
        tag: "B",
        air: 0,
        delivered: Vec::new(),
        connected_at: None,
        done_at: None,
    };
    b.link.set_listening(true);
    a.link.connect("N0BBB", base).unwrap();

    let mut x: u32 = 0x9E37_79B9;
    let data: Vec<u8> = (0..bytes)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();

    const BLOCK: usize = 960; // 20 ms at 48 kHz
    let (mut a_out, mut b_out) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut both_connected_at: Option<f64> = None;
    let mut b_sent_at: Option<f64> = None;
    let mut request_disconnect = false;
    let mut t = 0.0f64;

    for tick in 0..150_000u64 {
        let now = base + Duration::from_millis(20 * tick);
        t = tick as f64 * 0.02;
        let (a_in, b_in) = (b_out.clone(), a_out.clone());
        a.air += a.link.process(now, &a_in, &mut a_out);
        b.air += b.link.process(now, &b_in, &mut b_out);
        if erase && both_connected_at.is_some_and(|t0| t >= t0 + erase_after) {
            if a.link.phy_mode().0 != Some(LinkPhyMode::Floor) {
                a_out.fill(0.0);
            }
            if b.link.phy_mode().0 != Some(LinkPhyMode::Floor) {
                b_out.fill(0.0);
            }
        }
        for side in [&mut a, &mut b] {
            while let Some(ev) = side.link.poll_event() {
                match ev {
                    LinkEvent::Connected { remote } => {
                        side.connected_at = Some(t);
                        if trace {
                            eprintln!("[{t:8.3}] {:>5} CONNECTED {remote}", side.tag);
                        }
                    }
                    LinkEvent::Disconnected { reason, .. } => {
                        side.done_at = Some((t, format!("{reason:?}")));
                        if trace {
                            eprintln!("[{t:8.3}] {:>5} DISCONNECTED {reason:?}", side.tag);
                        }
                    }
                    _ => {}
                }
            }
        }
        if a.connected_at.is_some() && b.connected_at.is_some() && both_connected_at.is_none() {
            both_connected_at = Some(t);
            a.link.send(&data).expect("a.send");
        }
        if let Some(t0) = both_connected_at {
            // B sends once: immediately when stagger is 0, otherwise after the
            // stagger delay measured from connect.
            if b_sent_at.is_none() && t >= t0 + stagger_b {
                b.link.send(&data).expect("b.send");
                b_sent_at = Some(t);
            }
        }
        for side in [&mut a, &mut b] {
            let mut buf = vec![0u8; side.link.received_len()];
            let n = side.link.recv(&mut buf);
            side.delivered.extend_from_slice(&buf[..n]);
        }
        let a_ok = a.delivered.len() == bytes && a.link.pending_tx_bytes() == 0;
        let b_ok = b.delivered.len() == bytes && b.link.pending_tx_bytes() == 0;
        if !request_disconnect
            && a_ok
            && b_ok
            && erase_done(both_connected_at, erase_after, t, erase)
        {
            let _ = a.link.disconnect(now);
            let _ = b.link.disconnect(now);
            request_disconnect = true;
        }
        if request_disconnect && a.done_at.is_some() && b.done_at.is_some() {
            break;
        }
        // Keep pumping past the first disconnect so the survivor's fate is
        // visible too (it normally eats the peer's DISCONNECT frame).
        let cap_s: f64 = std::env::var("CAP_S")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400.0);
        let cap = both_connected_at.is_some_and(|t0| t >= t0 + cap_s);
        if a.done_at.is_some() && b.done_at.is_some() || cap {
            break;
        }
    }

    let ok_a = a.delivered == data;
    let ok_b = b.delivered == data;
    // "Stays connected" means: never failed. A requested end shows as `Local`.
    let alive = |s: &Side| match &s.done_at {
        None => true,
        Some((_, r)) => r == "Local",
    };
    let connected_a = alive(&a);
    let connected_b = alive(&b);
    println!(
        "bytes={bytes} erase={erase} after={erase_after}s level={level} turnB={}ms staggerB={stagger_b}s",
        turnaround_b.as_millis()
    );
    println!(
        "connected_at={:?} A_delivered={}/{} ok={ok_a} stays_connected={connected_a} \
         B_delivered={}/{} ok={ok_b} stays_connected={connected_b}",
        both_connected_at,
        a.delivered.len(),
        bytes,
        b.delivered.len(),
        bytes
    );
    for side in [&a, &b] {
        let (t_end, reason) = match &side.done_at {
            Some((t, r)) => (format!("{t:.1}s"), r.clone()),
            None => (format!("{t:.1}s (cap)"), "still connected".into()),
        };
        println!(
            "{} end={t_end} reason=\"{reason}\" frames_tx={} airtime={:.1}s",
            side.tag,
            side.link.frames_transmitted(),
            side.air as f64 / 48_000.0
        );
    }
    println!(
        "VERDICT: {}",
        if ok_a && ok_b && connected_a && connected_b {
            "PASS both delivered exactly once, both stayed Connected"
        } else {
            "FAIL"
        }
    );
}

/// When the erase is on, success also needs the link to have survived past
/// the erase window long enough to show recovery (give it 30 s of floor-only
/// operation after both directions drained).
fn erase_done(connected_at: Option<f64>, erase_after: f64, t: f64, erase: bool) -> bool {
    if !erase {
        return true;
    }
    connected_at.is_some_and(|t0| t >= t0 + erase_after + 30.0)
}
