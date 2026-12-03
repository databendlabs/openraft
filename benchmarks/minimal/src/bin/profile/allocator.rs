//! Count allocation events and requested bytes across all runtime threads.
//! These counts include the benchmark driver and exclude allocator bookkeeping.
//! Updating the counters adds overhead to latency and throughput measurements.
//!
//! A peak phase is not synchronized with allocator events on other threads. An event updates the
//! live total, reads the tracking flag, and publishes its new total to the peak as separate atomic
//! operations. A phase samples its starting live total, resets the peak, and turns tracking on,
//! also separately, and at its finish samples the live total, turns tracking off, and reads the
//! peak. An event that overlaps the start or finish of a phase can therefore affect an adjacent
//! phase's peak, or no peak:
//!
//! - An event that updates the total before the starting sample, but reads the flag after tracking
//!   turns on, can raise that phase's peak with a total from before the phase.
//! - An event that reads the flag before a phase finishes, but publishes after the next phase
//!   resets the peak, can raise the next phase's peak.
//! - A short-lived allocation is missed when it happens after the starting sample but reads the
//!   flag before tracking turns on, or when it is freed before the final sample but publishes after
//!   the phase has read its peak.
//!
//! Synchronizing each event with the phase boundaries would slow every allocation that the phases
//! measure. The overlap it would remove needs another thread to allocate at a phase boundary.

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator::new();

struct CountingAllocator {
    allocations: AtomicUsize,
    allocated_bytes: AtomicUsize,
    live_bytes: AtomicUsize,
    peak_live_bytes: AtomicUsize,
    track_peak: AtomicBool,
}

impl CountingAllocator {
    const fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
            allocated_bytes: AtomicUsize::new(0),
            live_bytes: AtomicUsize::new(0),
            peak_live_bytes: AtomicUsize::new(0),
            track_peak: AtomicBool::new(false),
        }
    }

    /// Count one successful request of `size` bytes. `freed` is the size of the block that a
    /// reallocation replaces, or zero for a new allocation.
    ///
    /// The live total moves by the size difference in one atomic update, so a concurrent sample
    /// never sees a reallocated block missing from it.
    fn record(&self, size: usize, freed: usize) {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        self.allocated_bytes.fetch_add(size, Ordering::Relaxed);
        let live = if size >= freed {
            let growth = size - freed;
            self.live_bytes.fetch_add(growth, Ordering::Relaxed) + growth
        } else {
            // The total still holds the `freed` bytes of the block being replaced, so it does not
            // underflow.
            let shrink = freed - size;
            self.live_bytes.fetch_sub(shrink, Ordering::Relaxed) - shrink
        };
        if self.track_peak.load(Ordering::Relaxed) {
            self.peak_live_bytes.fetch_max(live, Ordering::Relaxed);
        }
    }

    #[cfg(any(test, feature = "realistic-profiles"))]
    fn begin_peak(&self, live: usize) {
        let active = self.track_peak.load(Ordering::Relaxed);
        assert!(!active, "allocation peak phases must not overlap");
        self.peak_live_bytes.store(live, Ordering::Relaxed);
        self.track_peak.store(true, Ordering::Relaxed);
    }

    fn end_peak(&self) -> usize {
        self.track_peak.store(false, Ordering::Relaxed);
        self.peak_live_bytes.load(Ordering::Relaxed)
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            self.record(layout.size(), 0);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            self.record(layout.size(), 0);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        self.live_bytes.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let result = unsafe { System.realloc(pointer, layout, size) };
        if !result.is_null() {
            self.record(size, layout.size());
        }
        result
    }
}

pub(super) fn allocations() -> usize {
    ALLOCATOR.allocations.load(Ordering::Relaxed)
}

pub(super) fn allocated_bytes() -> usize {
    ALLOCATOR.allocated_bytes.load(Ordering::Relaxed)
}

pub(super) fn live_bytes() -> usize {
    ALLOCATOR.live_bytes.load(Ordering::Relaxed)
}

#[cfg(feature = "realistic-profiles")]
pub(super) fn begin_peak(live: usize) {
    ALLOCATOR.begin_peak(live);
}

pub(super) fn end_peak() -> usize {
    ALLOCATOR.end_peak()
}

#[cfg(test)]
mod tests {
    use std::alloc::GlobalAlloc;
    use std::alloc::Layout;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;

    use super::CountingAllocator;

    #[test]
    fn phase_peak_resets_and_tracks_live_requested_bytes() {
        let allocator = CountingAllocator::new();
        let old_layout = Layout::from_size_align(4096, 8).unwrap();
        allocator.begin_peak(0);
        let old = unsafe { allocator.alloc(old_layout) };
        let allocated = !old.is_null();
        assert!(allocated);
        let old_peak = allocator.end_peak();
        assert_eq!(4096, old_peak);
        unsafe { allocator.dealloc(old, old_layout) };

        let base_layout = Layout::from_size_align(64, 8).unwrap();
        let base = unsafe { allocator.alloc(base_layout) };
        let allocated = !base.is_null();
        assert!(allocated);
        let before = allocator.live_bytes.load(Ordering::Relaxed);
        assert_eq!(64, before);
        allocator.begin_peak(before);

        let layout = Layout::from_size_align(128, 8).unwrap();
        let pointer = unsafe { allocator.alloc_zeroed(layout) };
        let allocated = !pointer.is_null();
        assert!(allocated);
        let resized = unsafe { allocator.realloc(pointer, layout, 256) };
        let allocated = !resized.is_null();
        assert!(allocated);
        let resized_layout = Layout::from_size_align(256, 8).unwrap();
        unsafe { allocator.dealloc(resized, resized_layout) };

        let peak = allocator.end_peak();
        assert_eq!(320, peak);
        let after = allocator.live_bytes.load(Ordering::Relaxed);
        assert_eq!(64, after);
        let events = allocator.allocations.load(Ordering::Relaxed);
        assert_eq!(4, events);
        let requested = allocator.allocated_bytes.load(Ordering::Relaxed);
        assert_eq!(4544, requested);

        allocator.begin_peak(after);
        let empty_peak = allocator.end_peak();
        assert_eq!(64, empty_peak);
        unsafe { allocator.dealloc(base, base_layout) };
        let live = allocator.live_bytes.load(Ordering::Relaxed);
        assert_eq!(0, live);
    }

    #[test]
    fn realloc_charges_the_new_request_and_moves_live_bytes_by_the_difference() {
        let allocator = CountingAllocator::new();
        let counters = |allocator: &CountingAllocator| {
            let events = allocator.allocations.load(Ordering::Relaxed);
            let requested = allocator.allocated_bytes.load(Ordering::Relaxed);
            let live = allocator.live_bytes.load(Ordering::Relaxed);
            (events, requested, live)
        };

        let mut layout = Layout::from_size_align(128, 8).unwrap();
        let mut pointer = unsafe { allocator.alloc(layout) };
        let allocated = !pointer.is_null();
        assert!(allocated);
        allocator.begin_peak(128);

        let steps = [(256, (2, 384, 256)), (32, (3, 416, 32)), (32, (4, 448, 32))];
        for (size, expected) in steps {
            tracing::info!(old_size = layout.size(), new_size = size, "reallocate the live block");
            pointer = unsafe { allocator.realloc(pointer, layout, size) };
            let allocated = !pointer.is_null();
            assert!(allocated);
            layout = Layout::from_size_align(size, 8).unwrap();
            let observed = counters(&allocator);
            assert_eq!(expected, observed);
        }

        let peak = allocator.end_peak();
        assert_eq!(256, peak);
        unsafe { allocator.dealloc(pointer, layout) };
        let observed = counters(&allocator);
        assert_eq!((4, 448, 0), observed);
    }

    #[test]
    fn concurrent_sample_always_sees_the_reallocated_block() {
        let allocator = CountingAllocator::new();
        let small = Layout::from_size_align(1024, 8).unwrap();
        let large = Layout::from_size_align(2048, 8).unwrap();
        let done = AtomicBool::new(false);

        let mut pointer = unsafe { allocator.alloc(small) };
        let allocated = !pointer.is_null();
        assert!(allocated);

        let lowest = std::thread::scope(|scope| {
            let sampler = scope.spawn(|| {
                let mut lowest = usize::MAX;
                loop {
                    let live = allocator.live_bytes.load(Ordering::Relaxed);
                    lowest = lowest.min(live);
                    if done.load(Ordering::Relaxed) {
                        return lowest;
                    }
                }
            });

            tracing::info!("resize the block between 1024 and 2048 bytes while the other thread samples");
            for _ in 0..100_000 {
                pointer = unsafe { allocator.realloc(pointer, small, large.size()) };
                pointer = unsafe { allocator.realloc(pointer, large, small.size()) };
            }
            done.store(true, Ordering::Relaxed);
            sampler.join().unwrap()
        });
        assert_eq!(1024, lowest);
        unsafe { allocator.dealloc(pointer, small) };
    }
}
