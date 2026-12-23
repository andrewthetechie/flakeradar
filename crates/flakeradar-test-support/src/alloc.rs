//! A counting allocator, for a test that asserts what a path retains.
//!
//! A test binary installs [`Counting`] as its `#[global_allocator]` and reads
//! [`live_bytes`] before and after the work under test. The difference is what
//! the work kept: every allocation it made and dropped is subtracted again. It
//! counts the bytes the allocator handed out, not the allocator's own overhead,
//! so it is exact for a comparison and not a measurement of the process.

// Rust guideline compliant 2026-07-21

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering};

/// The bytes the test binary's allocator has handed out and not got back.
static LIVE: AtomicI64 = AtomicI64::new(0);

/// The system allocator, counting the bytes it has handed out.
///
/// A test binary installs it once, then compares [`live_bytes`] around the work
/// it asserts on.
///
/// # Examples
///
/// ```ignore
/// #[global_allocator]
/// static ALLOCATOR: Counting = Counting;
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Counting;

/// The bytes the allocator has handed out and not got back.
#[must_use]
pub fn live_bytes() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

/// `size` as the signed total is kept in, saturating instead of wrapping.
fn signed(size: usize) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

// SAFETY: every method forwards to `System` with the arguments it was given
// and only counts, so `System`'s guarantees hold unchanged.
unsafe impl GlobalAlloc for Counting {
    // SAFETY: the caller passes a layout it will hand back to `dealloc`.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is the one the caller will deallocate with.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(signed(layout.size()), Ordering::Relaxed);
        }
        pointer
    }

    // SAFETY: the caller passes a pointer this allocator returned with `layout`.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with this `layout` and is live.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(signed(layout.size()), Ordering::Relaxed);
    }
}
