//! COP-286 AC3: an idle floor receiver allocates nothing in steady state.
//!
//! The unmodified receiver allocated about 47 MB per 10 s of idle audio by
//! rebuilding the matched-filter bank and 13 hypothesis views every second.
//! This binary installs a counting global allocator, so the count is exact
//! and independent of build profile. It lives in `coppa-ffi` because that is
//! the one workspace crate whose lints allow the `unsafe impl GlobalAlloc` a
//! counting allocator needs; the workspace forbids `unsafe_code` everywhere
//! else. It drives the ticket's reproduction path,
//! `CoppaCore::push_floor_samples`, which forwards to `FloorStream::push`.

use coppa_engine::CoppaCore;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// Counts the bytes each thread allocates, so the test harness's own
/// threads cannot leak into the measurement.
struct Counting;

thread_local! {
    static ALLOCATED: Cell<u64> = const { Cell::new(0) };
}

fn count(bytes: usize) {
    let _ = ALLOCATED.try_with(|total| total.set(total.get() + bytes as u64));
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only adds a byte count on the side, so `Counting` upholds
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

const SAMPLE_RATE: usize = 48_000;
const CHUNK: usize = 960;
/// Steady-state budget for 10 s of idle audio.
const BUDGET_BYTES: u64 = 1 << 20;

/// -26 dBFS RMS uniform noise from a fixed xorshift stream: the receiver's
/// allocation behaviour does not depend on the noise distribution.
fn fill(state: &mut u64, chunk: &mut [f32]) {
    // Uniform on [-a, a] has RMS a / sqrt(3); a = sqrt(3) * 10^(-26/20).
    const AMPLITUDE: f32 = 0.086_808;
    for sample in chunk {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        let unit = (*state >> 40) as f32 / (1u64 << 24) as f32;
        *sample = (2.0 * unit - 1.0) * AMPLITUDE;
    }
}

#[test]
fn floor_idle_allocates_nothing_in_steady_state() {
    let mut core = CoppaCore::new();
    let mut state = 0x0c0f_f286_u64;
    let mut chunk = vec![0.0f32; CHUNK];
    let mut push_seconds = |core: &mut CoppaCore, seconds: usize| {
        for _ in 0..seconds * SAMPLE_RATE / CHUNK {
            fill(&mut state, &mut chunk);
            assert!(
                core.push_floor_samples(&chunk).is_empty(),
                "noise delivered a PDU"
            );
        }
    };
    // Ten seconds fill the retention window: the first decode runs at 8 s
    // and the first drain at 10 s, so every buffer has reached its size.
    push_seconds(&mut core, 10);
    let before = ALLOCATED.with(Cell::get);
    push_seconds(&mut core, 10);
    let allocated = ALLOCATED.with(Cell::get) - before;
    println!("floor idle: {allocated} bytes allocated over 10 s of steady-state audio");
    assert!(
        allocated <= BUDGET_BYTES,
        "idle floor receive allocated {allocated} bytes in 10 s, budget {BUDGET_BYTES}"
    );
}
