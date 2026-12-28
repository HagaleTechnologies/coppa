//! COP-287: a level change inside one profile builds nothing, and
//! construction shares its expensive parts (the NR LDPC code, the floor tone
//! table and the bulk-bias calibration) instead of rebuilding them.
//!
//! Counts allocation events (`alloc`, `alloc_zeroed`, `realloc`) and the
//! bytes they request on the calling thread, as `alloc_per_frame.rs` does.
//! Counting per thread keeps the harness's other test threads out.
//!
//! `coppa-bench` keeps its own `[lints]` table with `unsafe_code = "deny"`
//! (not the workspace's `forbid`) so that this one file can opt in below.
#![allow(unsafe_code)]

use coppa_engine::{CoppaCore, EngineConfig, OfdmBand};
use coppa_protocol::cp_negotiator::CpMode;
use coppa_protocol::fec::ldpc::NrLdpc;
use coppa_protocol::modem::floor::FloorFrame;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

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

/// Run `f` and return its output with the allocation events and requested
/// bytes it made on this thread.
fn counted<T>(f: impl FnOnce() -> T) -> (T, u64, u64) {
    let events = EVENTS.with(Cell::get);
    let bytes = BYTES.with(Cell::get);
    let out = f();
    (
        out,
        EVENTS.with(Cell::get) - events,
        BYTES.with(Cell::get) - bytes,
    )
}

fn hf(level: u8) -> EngineConfig {
    EngineConfig {
        speed_level: level,
        ofdm_band: OfdmBand::Hf,
        ..EngineConfig::default()
    }
}

fn vhf(level: u8) -> EngineConfig {
    EngineConfig {
        speed_level: level,
        ofdm_band: OfdmBand::Vhf,
        ..EngineConfig::default()
    }
}

/// 101 calls alternating `a` and `b`: (events, bytes, median duration).
fn level_changes(core: &mut CoppaCore, a: u8, b: u8) -> (u64, u64, Duration) {
    core.set_speed_level(b).unwrap(); // warm
    let mut times = Vec::with_capacity(101); // allocated before counting
    let mut events = 0;
    let mut bytes = 0;
    for i in 0..101 {
        let level = if i % 2 == 0 { a } else { b };
        let t = Instant::now();
        let ((), e, by) = counted(|| core.set_speed_level(level).unwrap());
        times.push(t.elapsed());
        events += e;
        bytes += by;
    }
    times.sort();
    (events, bytes, times[50])
}

/// AC2: a level change inside one profile allocates nothing and returns in
/// well under a millisecond, even in the `cargo test` profile, where a full
/// rebuild took about 96 ms and 802 allocation events before COP-287.
#[test]
fn in_band_level_change_allocates_nothing_and_returns_under_1_ms() {
    let cases: [(&str, EngineConfig, u8, u8); 3] = [
        ("HF 4<->5", hf(4), 4, 5),
        ("VHF 5<->9", vhf(9), 5, 9),
        ("HF 4<->4 (current level)", hf(4), 4, 4),
    ];
    for (name, config, a, b) in cases {
        let mut core = CoppaCore::with_config(config);
        let (events, bytes, median) = level_changes(&mut core, a, b);
        println!("{name}: 101 calls, {events} events, {bytes} bytes, median {median:?}");
        assert_eq!(events, 0, "{name}: a level change must not allocate");
        assert_eq!(bytes, 0, "{name}: a level change must not allocate");
        assert!(
            median < Duration::from_millis(1),
            "{name}: median level change took {median:?}"
        );
    }
}

/// AC8: after the first build in a process, `NrLdpc::new` and
/// `FloorFrame::new` clone the shared parts instead of rebuilding them.
#[test]
fn shared_codec_parts_are_cloned_not_rebuilt() {
    drop(NrLdpc::new());
    drop(FloorFrame::new());
    let (ldpc, ldpc_events, ldpc_bytes) = counted(NrLdpc::new);
    drop(ldpc);
    let (floor, floor_events, floor_bytes) = counted(FloorFrame::new);
    drop(floor);
    println!("NrLdpc::new: {ldpc_events} events (budget 4), {ldpc_bytes} bytes (budget 131072)");
    println!(
        "FloorFrame::new: {floor_events} events (budget 6), {floor_bytes} bytes (budget 131072)"
    );
    assert!(ldpc_events <= 4, "NrLdpc::new made {ldpc_events} events");
    assert!(
        ldpc_bytes < 128 * 1024,
        "NrLdpc::new allocated {ldpc_bytes}"
    );
    assert!(
        floor_events <= 6,
        "FloorFrame::new made {floor_events} events"
    );
    assert!(
        floor_bytes < 128 * 1024,
        "FloorFrame::new allocated {floor_bytes}"
    );
}

/// AC10: construction and a profile rebuild stay within allocation budgets
/// once the shared parts exist. Before COP-287: 802 events and 8207 KiB for
/// HF level 4, 735 and 5721 KiB for VHF level 9, 808 and 7726 KiB for a
/// `set_cp_profile` toggle (`cargo test` profile).
#[test]
fn construction_and_rebuild_stay_within_allocation_budgets() {
    drop(CoppaCore::with_config(hf(4)));
    drop(CoppaCore::with_config(vhf(9)));

    let (core, hf_events, hf_bytes) = counted(|| CoppaCore::with_config(hf(4)));
    drop(core);
    let (core, vhf_events, vhf_bytes) = counted(|| CoppaCore::with_config(vhf(9)));
    drop(core);

    let mut core = CoppaCore::with_config(hf(4));
    core.set_cp_profile(CpMode::ShortCp); // warm the short-CP profile
    core.set_cp_profile(CpMode::LongCp);
    let ((), cp_events, cp_bytes) = counted(|| {
        core.set_cp_profile(CpMode::ShortCp);
        core.set_cp_profile(CpMode::LongCp);
    });
    // Per call: the toggle is two rebuilds.
    let (cp_events, cp_bytes) = (cp_events / 2, cp_bytes / 2);

    println!(
        "with_config(HF 4): {hf_events} events (budget <300), {} KiB (budget <2048)",
        hf_bytes / 1024
    );
    println!(
        "with_config(VHF 9): {vhf_events} events (budget <250), {} KiB (budget <1024)",
        vhf_bytes / 1024
    );
    println!(
        "set_cp_profile long/short: {cp_events} events (budget <300), {} KiB (budget <2048)",
        cp_bytes / 1024
    );
    assert!(hf_events < 300, "with_config(HF 4) made {hf_events} events");
    assert!(
        hf_bytes < 2048 * 1024,
        "with_config(HF 4) allocated {hf_bytes}"
    );
    assert!(
        vhf_events < 250,
        "with_config(VHF 9) made {vhf_events} events"
    );
    assert!(
        vhf_bytes < 1024 * 1024,
        "with_config(VHF 9) allocated {vhf_bytes}"
    );
    assert!(cp_events < 300, "set_cp_profile made {cp_events} events");
    assert!(
        cp_bytes < 2048 * 1024,
        "set_cp_profile allocated {cp_bytes}"
    );
}
