//! COP-283: a counting global allocator with one measurement window per thread.
//!
//! [`ScopedCounting`] forwards every call to [`System`] and, while the calling
//! thread has a [`Scope`] open, records:
//!
//! - allocation events: each successful `alloc`, `alloc_zeroed` and `realloc`
//!   counts one (the rule `tests/alloc_per_frame.rs` uses);
//! - requested bytes: the full requested size, and the new size on `realloc`;
//! - live bytes relative to scope entry (signed: freeing memory allocated
//!   before the window takes it below zero), and its high-water mark, the
//!   peak transient heap, floored at zero.
//!
//! Failed requests (a null return) change nothing, and `dealloc` never counts
//! as an event. Counters are constant-initialized thread-locals read with
//! `try_with`, so the allocator never allocates itself and is safe during
//! thread teardown. Another thread's allocations never reach this thread's
//! counters.
//!
//! The binary installs it (`src/main.rs`), and so do this crate's own lib
//! tests (`src/lib.rs` under `cfg(test)`). Other crates that link the
//! `coppa-bench` lib keep their own allocator; [`is_installed`] tells the
//! report to print `na` in that case.
//!
//! `coppa-bench` keeps its own `[lints]` table with `unsafe_code = "deny"`
//! (not the workspace's `forbid`) so that this one module can opt in below.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// The counting allocator. Install it with `#[global_allocator]`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScopedCounting;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static EVENTS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
}

fn active() -> bool {
    ACTIVE.try_with(Cell::get).unwrap_or(false)
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Record one successful request of `requested` bytes that changed live heap by `live_change`.
fn record(requested: usize, live_change: i64) {
    if !active() {
        return;
    }
    let _ = EVENTS.try_with(|n| n.set(n.get().saturating_add(1)));
    let _ = BYTES.try_with(|n| n.set(n.get().saturating_add(requested as u64)));
    adjust_live(live_change);
}

fn adjust_live(change: i64) {
    let _ = LIVE.try_with(|live| {
        let now = live.get().saturating_add(change);
        live.set(now);
        let _ = PEAK.try_with(|peak| {
            if now > peak.get() {
                peak.set(now);
            }
        });
    });
}

/// Record a request's result: a null pointer (a failed request) changes nothing.
fn record_result(ptr: *mut u8, requested: usize, live_change: i64) {
    if !ptr.is_null() {
        record(requested, live_change);
    }
}

fn record_free(size: usize) {
    if active() {
        adjust_live(-to_i64(size));
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged and only updates thread-local counters, which never allocate, so
// `ScopedCounting` upholds exactly the guarantees `System` does.
unsafe impl GlobalAlloc for ScopedCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        let ptr = unsafe { System.alloc(layout) };
        record_result(ptr, layout.size(), to_i64(layout.size()));
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        record_result(ptr, layout.size(), to_i64(layout.size()));
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        record_result(out, new_size, to_i64(new_size) - to_i64(layout.size()));
        out
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.dealloc(ptr, layout) };
        record_free(layout.size());
    }
}

/// What one window recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocStats {
    /// Successful `alloc`, `alloc_zeroed` and `realloc` calls.
    pub events: u64,
    /// Requested bytes, counting the new size of each `realloc`.
    pub bytes: u64,
    /// Highest live heap above the live heap at scope entry, floored at zero.
    pub peak_bytes: u64,
    /// Live heap at scope exit minus live heap at scope entry.
    pub live_delta_bytes: i64,
}

/// `Scope::begin` refused because this thread already has a window open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestedScope;

impl std::fmt::Display for NestedScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an allocation scope is already open on this thread")
    }
}

impl std::error::Error for NestedScope {}

/// An open measurement window on the current thread. Dropping it (including
/// during a panic) closes the window; [`Scope::finish`] closes it and returns
/// what it saw. Neither allocates.
#[derive(Debug)]
pub struct Scope {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Scope {
    /// Open a window with all counters at zero.
    pub fn begin() -> Result<Self, NestedScope> {
        if active() {
            return Err(NestedScope);
        }
        let _ = EVENTS.try_with(|c| c.set(0));
        let _ = BYTES.try_with(|c| c.set(0));
        let _ = LIVE.try_with(|c| c.set(0));
        let _ = PEAK.try_with(|c| c.set(0));
        let _ = ACTIVE.try_with(|c| c.set(true));
        Ok(Self {
            _not_send: std::marker::PhantomData,
        })
    }

    /// Close the window and return its counters.
    pub fn finish(self) -> AllocStats {
        let _ = ACTIVE.try_with(|c| c.set(false));
        let read =
            |cell: &'static std::thread::LocalKey<Cell<u64>>| cell.try_with(Cell::get).unwrap_or(0);
        let live = LIVE.try_with(Cell::get).unwrap_or(0);
        let peak = PEAK.try_with(Cell::get).unwrap_or(0).max(0);
        AllocStats {
            events: read(&EVENTS),
            bytes: read(&BYTES),
            peak_bytes: peak as u64,
            live_delta_bytes: live,
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let _ = ACTIVE.try_with(|c| c.set(false));
    }
}

/// Run `f` inside one window on this thread.
pub fn measure<T>(f: impl FnOnce() -> T) -> Result<(T, AllocStats), NestedScope> {
    let scope = Scope::begin()?;
    let out = f();
    Ok((out, scope.finish()))
}

/// Whether [`ScopedCounting`] is this process's global allocator: a probe
/// allocation inside a window is seen only when it is.
pub fn is_installed() -> bool {
    match measure(|| std::hint::black_box(Box::new(std::hint::black_box(0u64)))) {
        Ok((probe, stats)) => {
            drop(probe);
            stats.events > 0
        }
        Err(NestedScope) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Allocate through the allocator directly so the optimizer cannot elide
    /// the request the assertion depends on.
    fn raw_alloc(size: usize) -> (*mut u8, Layout) {
        let layout = Layout::from_size_align(size, 8).unwrap();
        // SAFETY: `layout` has a nonzero size.
        let ptr = unsafe { ScopedCounting.alloc(layout) };
        assert!(!ptr.is_null());
        (ptr, layout)
    }

    fn raw_free(ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `ScopedCounting` with this `layout`.
        unsafe { ScopedCounting.dealloc(ptr, layout) };
    }

    #[test]
    fn tracks_alloc_zeroed_realloc_and_peak() {
        assert!(is_installed(), "lib tests install ScopedCounting");
        let scope = Scope::begin().unwrap();
        let (a, la) = raw_alloc(1000);
        let lz = Layout::from_size_align(500, 8).unwrap();
        // SAFETY: nonzero size.
        let z = unsafe { ScopedCounting.alloc_zeroed(lz) };
        assert!(!z.is_null());
        // Growth: 1000 -> 4000 bytes.
        // SAFETY: `a` came from this allocator with `la`; 4000 is nonzero.
        let grown = unsafe { ScopedCounting.realloc(a, la, 4000) };
        assert!(!grown.is_null());
        let lg = Layout::from_size_align(4000, 8).unwrap();
        // Shrink: 4000 -> 100 bytes.
        // SAFETY: `grown` came from this allocator with `lg`; 100 is nonzero.
        let shrunk = unsafe { ScopedCounting.realloc(grown, lg, 100) };
        assert!(!shrunk.is_null());
        let ls = Layout::from_size_align(100, 8).unwrap();
        raw_free(z, lz);
        let stats_mid = Scope::finish(scope);
        // alloc + alloc_zeroed + two reallocs; the dealloc is not an event.
        assert_eq!(stats_mid.events, 4);
        assert_eq!(stats_mid.bytes, 1000 + 500 + 4000 + 100);
        // Peak: 4000 (grown) + 500 (zeroed) live at once.
        assert_eq!(stats_mid.peak_bytes, 4500);
        // 100 bytes still live.
        assert_eq!(stats_mid.live_delta_bytes, 100);
        raw_free(shrunk, ls);

        // A failed request (null) changes nothing. Checked through the
        // allocator's own result path: an optimizer may assume a real
        // oversized request succeeds and elide it.
        let scope = Scope::begin().unwrap();
        record_result(std::ptr::null_mut(), 1 << 30, 1 << 30);
        assert_eq!(scope.finish(), AllocStats::default());

        // An unchanged-size realloc is one event with no live change.
        let (b, lb) = raw_alloc(64);
        let scope = Scope::begin().unwrap();
        // SAFETY: `b` came from this allocator with `lb`; 64 is nonzero.
        let same = unsafe { ScopedCounting.realloc(b, lb, 64) };
        assert!(!same.is_null());
        let stats = scope.finish();
        assert_eq!(
            (stats.events, stats.bytes, stats.live_delta_bytes),
            (1, 64, 0)
        );
        raw_free(same, lb);
    }

    #[test]
    fn deallocation_below_entry_is_negative_and_peak_floors_at_zero() {
        let (old, lo) = raw_alloc(2048);
        let scope = Scope::begin().unwrap();
        raw_free(old, lo);
        let stats = scope.finish();
        assert_eq!(stats.events, 0);
        assert_eq!(stats.bytes, 0);
        assert_eq!(stats.peak_bytes, 0);
        assert_eq!(stats.live_delta_bytes, -2048);
    }

    #[test]
    fn isolates_windows_and_threads() {
        // Outside any window nothing is recorded, and a new window starts at zero.
        let (p, l) = raw_alloc(256);
        let first = measure(|| raw_alloc(128)).unwrap();
        let ((q, lq), stats) = first;
        assert_eq!(stats.events, 1);
        assert_eq!(stats.bytes, 128);
        raw_free(q, lq);
        raw_free(p, l);
        let (_, empty) = measure(|| ()).unwrap();
        assert_eq!(empty, AllocStats::default());

        // Nesting is refused and leaves the open window intact.
        let scope = Scope::begin().unwrap();
        assert_eq!(Scope::begin().unwrap_err(), NestedScope);
        assert!(measure(|| ()).is_err());
        drop(scope);
        // Another thread's allocations never reach this thread's window, even
        // while it is open: the other thread asks for 1 MiB.
        let scope = Scope::begin().unwrap();
        let other = std::thread::spawn(|| {
            let (r, lr) = raw_alloc(1 << 20);
            raw_free(r, lr);
        });
        other.join().unwrap();
        let stats = scope.finish();
        assert!(
            stats.bytes < 1 << 20,
            "another thread's 1 MiB reached this window: {stats:?}"
        );
    }

    #[test]
    fn scope_closes_on_unwind() {
        let result = std::panic::catch_unwind(|| {
            let _scope = Scope::begin().unwrap();
            panic!("inside the window");
        });
        assert!(result.is_err());
        // The window closed with the panic, so a new one opens.
        let scope = Scope::begin().expect("the panicking window closed");
        drop(scope);
    }
}
