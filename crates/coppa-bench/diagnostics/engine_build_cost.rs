//! COP-287: what an engine costs to build, and what each setter costs.
//!
//! Run in release:
//!
//! ```text
//! cargo run --release -p coppa-bench --example engine_build_cost
//! ```
//!
//! With no argument it spawns itself five times with `--cold-child`; each
//! child times one cold `CoppaCore::with_config` (HF band, level 4) in a fresh
//! process, before any shared part (the NR LDPC code, the floor tone table,
//! the bulk-bias calibration, the preamble) exists. It prints the median and
//! all five, then the mean time, allocation events and KiB per call (10
//! calls after one warm-up) for warm construction and every setter.
//!
//! Allocation events count `alloc`, `alloc_zeroed` and `realloc` on the
//! calling thread, as `tests/alloc_per_frame.rs` does; KiB are the bytes
//! those calls requested. `coppa-bench` keeps `unsafe_code = "deny"` so this
//! one file can opt in to install the counting allocator.
#![allow(unsafe_code)]
// This program times wall-clock work, so it reads the clock (COP-90 guard).
#![allow(clippy::disallowed_methods)]

use coppa_engine::{CoppaCore, EngineConfig, OfdmBand};
use coppa_protocol::cp_negotiator::CpMode;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::process::Command;
use std::time::Instant;

struct Counting;

thread_local! {
    static EVENTS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

fn count(bytes: usize) {
    let _ = EVENTS.try_with(|n| n.set(n.get() + 1));
    let _ = BYTES.try_with(|n| n.set(n.get() + bytes as u64));
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only bumps thread-local counters, so `Counting` upholds
// exactly the guarantees `System` does.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Run `f` once: (output, milliseconds, events, bytes).
fn measured<T>(f: impl FnOnce() -> T) -> (T, f64, u64, u64) {
    let events = EVENTS.with(Cell::get);
    let bytes = BYTES.with(Cell::get);
    let t = Instant::now();
    let out = std::hint::black_box(f());
    let ms = t.elapsed().as_secs_f64() * 1e3;
    (
        out,
        ms,
        EVENTS.with(Cell::get) - events,
        BYTES.with(Cell::get) - bytes,
    )
}

fn config(level: u8, band: OfdmBand) -> EngineConfig {
    EngineConfig {
        speed_level: level,
        ofdm_band: band,
        ..EngineConfig::default()
    }
}

const CALLS: usize = 10;

/// Warm up with `step(0)`, then print the mean of `step(1)` through `step(CALLS)`.
fn row(name: &str, mut step: impl FnMut(usize)) {
    step(0);
    let (mut ms, mut events, mut bytes) = (0.0, 0, 0);
    for i in 1..=CALLS {
        let ((), t, e, b) = measured(|| step(i));
        ms += t;
        events += e;
        bytes += b;
    }
    let n = CALLS as f64;
    println!(
        "{name:<44} {:>9.3} ms {:>7.0} events {:>8.0} KiB",
        ms / n,
        events as f64 / n,
        bytes as f64 / n / 1024.0
    );
}

#[test]
fn alternating_row_measures_only_transitions() {
    let mut level = 4;
    let mut calls = 0;
    row("alternating levels", |i| {
        let next = if i % 2 == 0 { 5 } else { 4 };
        assert_ne!(level, next, "iteration {i} repeated the previous level");
        level = next;
        calls += 1;
    });
    assert_eq!(calls, CALLS + 1);
}

fn cold_child() {
    let (core, ms, events, bytes) = measured(|| CoppaCore::with_config(config(4, OfdmBand::Hf)));
    drop(core);
    println!("cold {ms:.3} {events} {bytes}");
}

fn cold_rows() {
    let exe = std::env::current_exe().expect("current exe");
    let mut runs: Vec<(f64, u64, u64)> = (0..5)
        .map(|_| {
            let out = Command::new(&exe)
                .arg("--cold-child")
                .output()
                .expect("spawn cold child");
            let text = String::from_utf8_lossy(&out.stdout);
            let line = text
                .lines()
                .find(|l| l.starts_with("cold "))
                .expect("cold child prints a cold line");
            let mut f = line.split_whitespace().skip(1);
            (
                f.next().unwrap().parse().unwrap(),
                f.next().unwrap().parse().unwrap(),
                f.next().unwrap().parse().unwrap(),
            )
        })
        .collect();
    let all: Vec<String> = runs.iter().map(|r| format!("{:.2}", r.0)).collect();
    runs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (ms, events, bytes) = runs[2];
    println!(
        "{:<44} {ms:>9.3} ms {events:>7} events {:>8.0} KiB  (median of 5 processes: {})",
        "cold first with_config HF 4",
        bytes as f64 / 1024.0,
        all.join(", ")
    );
}

fn main() {
    if std::env::args().any(|a| a == "--cold-child") {
        cold_child();
        return;
    }
    println!(
        "COP-287 engine construction and setter cost (mean of {CALLS} calls after one warm-up)"
    );
    cold_rows();
    row("warm with_config HF 4", |_| {
        drop(CoppaCore::with_config(config(4, OfdmBand::Hf)));
    });
    row("warm with_config VHF 9", |_| {
        drop(CoppaCore::with_config(config(9, OfdmBand::Vhf)));
    });
    let mut core = CoppaCore::with_config(config(4, OfdmBand::Hf));
    row("set_speed_level 4 and 5, HF band", |i| {
        core.set_speed_level(if i % 2 == 0 { 5 } else { 4 })
            .unwrap();
    });
    let mut core = CoppaCore::with_config(config(4, OfdmBand::Hf));
    row("set_speed_level(current), HF band", |_| {
        core.set_speed_level(4).unwrap();
    });
    let mut core = CoppaCore::new();
    core.set_speed_level(4).unwrap();
    row("set_speed_level 4 and 5, level-derived", |i| {
        core.set_speed_level(if i % 2 == 0 { 5 } else { 4 })
            .unwrap();
    });
    let mut core = CoppaCore::with_config(config(4, OfdmBand::Hf));
    row("set_cp_profile long and short", |i| {
        core.set_cp_profile(if i % 2 == 0 {
            CpMode::ShortCp
        } else {
            CpMode::LongCp
        });
    });
    let mut core = CoppaCore::with_config(config(4, OfdmBand::Hf));
    row("set_ofdm_band HF and VHF", |i| {
        core.set_ofdm_band(if i % 2 == 0 {
            OfdmBand::Vhf
        } else {
            OfdmBand::Hf
        })
        .unwrap();
    });
}
