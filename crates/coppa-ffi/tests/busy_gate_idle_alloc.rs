//! COP-289 AC1 and AC4: an idle busy detector allocates nothing per block,
//! and the WebSocket spectrum path allocates only the vector it returns.
//!
//! The unmodified `SpectrumSensor` built a new FFT plan, window, buffer and
//! scratch on every call, and `BusyGate` transformed each segment twice: about
//! 12,500 allocations and 29.4 MB per 10 s of idle audio on x86-64. This binary
//! installs a counting global allocator, so the counts are exact and
//! independent of build profile. It lives in `coppa-ffi` because that is the
//! one workspace crate whose lints allow the `unsafe impl GlobalAlloc` a
//! counting allocator needs; the workspace forbids `unsafe_code` everywhere
//! else. The counts are per thread, so the test harness's own threads cannot
//! leak into the measurement.

use coppa_ml::{BusyGate, SpectrumSensor};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// Counts the allocation events and bytes each thread allocates.
struct Counting;

thread_local! {
    static EVENTS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

fn count(bytes: usize) {
    let _ = EVENTS.try_with(|events| events.set(events.get() + 1));
    let _ = BYTES.try_with(|total| total.set(total.get() + bytes as u64));
}

fn snapshot() -> (u64, u64) {
    (EVENTS.with(Cell::get), BYTES.with(Cell::get))
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only adds an event and byte count on the side, so `Counting`
// upholds exactly the guarantees `System` does.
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
/// The longest call in the mixed-length case: a ring drain of 8 segments.
const MAX_CALL: usize = 8192;
/// The WebSocket spectrum window and its broadcast rate.
const SPECTRUM_FFT: usize = 4096;
const SPECTRUM_CALLS_PER_10_S: usize = 40;

/// -26 dBFS RMS uniform noise from a fixed xorshift stream: the detector's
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
fn busy_gate_allocates_nothing_per_block() {
    // The daemon's 20 ms block alone, then a mix that adds a ring drain
    // (8 segments of 1024), a double block (2 of 960) and a short call.
    let length_sets: [&[usize]; 2] = [&[960], &[960, 960, 960, 8192, 1920, 100]];
    for lengths in length_sets {
        let mut gate = BusyGate::new(SAMPLE_RATE as f32);
        let mut state = 0x0c0f_f289_u64;
        let mut buffer = vec![0.0f32; MAX_CALL];
        let mut next = 0;
        let mut feed_seconds = |gate: &mut BusyGate, seconds: usize| {
            let mut fed = 0;
            while fed < seconds * SAMPLE_RATE {
                let len = lengths[next % lengths.len()];
                next += 1;
                let chunk = &mut buffer[..len];
                fill(&mut state, chunk);
                assert_eq!(gate.observe(chunk), None, "steady noise changed state");
                fed += len;
            }
        };
        // Ten seconds of warm-up plan every length the mix produces.
        feed_seconds(&mut gate, 10);
        let (events_before, bytes_before) = snapshot();
        feed_seconds(&mut gate, 10);
        let (events_after, bytes_after) = snapshot();
        let events = events_after - events_before;
        let bytes = bytes_after - bytes_before;
        println!(
            "busy gate, lengths {lengths:?}: {events} allocations, {bytes} bytes over 10 s \
             of steady-state audio"
        );
        assert_eq!(
            (events, bytes),
            (0, 0),
            "idle busy gate allocated over 10 s with lengths {lengths:?}"
        );
    }
}

#[test]
fn spectrum_sensor_allocates_only_its_result() {
    let sensor = SpectrumSensor::new(SPECTRUM_FFT, SAMPLE_RATE as f32);
    let mut state = 0x0c0f_f289_u64;
    let mut window = vec![0.0f32; SPECTRUM_FFT];
    for _ in 0..4 {
        fill(&mut state, &mut window);
        std::hint::black_box(sensor.power_spectrum(&window));
    }
    let mut total = 0.0f32;
    let (events_before, bytes_before) = snapshot();
    for _ in 0..SPECTRUM_CALLS_PER_10_S {
        fill(&mut state, &mut window);
        let spectrum = sensor.power_spectrum(&window);
        total += spectrum[1];
    }
    let (events_after, bytes_after) = snapshot();
    std::hint::black_box(total);
    let events = events_after - events_before;
    let bytes = bytes_after - bytes_before;
    let max_events = SPECTRUM_CALLS_PER_10_S as u64;
    let max_bytes = max_events * (SPECTRUM_FFT * std::mem::size_of::<f32>()) as u64;
    println!(
        "spectrum sensor: {events} allocations, {bytes} bytes over {SPECTRUM_CALLS_PER_10_S} \
         {SPECTRUM_FFT}-point calls (budget {max_events} and {max_bytes})"
    );
    assert!(
        events <= max_events && bytes <= max_bytes,
        "the 4096-point spectrum path allocated {events} times and {bytes} bytes; \
         only the {max_events} returned vectors ({max_bytes} bytes) are allowed"
    );
}
