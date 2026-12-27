// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Bounded producer-side `CVPixelBuffer` lease arena and consumer drop-oldest slot.
//!
//! The producer retains each original `CVPixelBuffer` here until the consumer acknowledges final
//! use (after GPU completion or drop-oldest discard) or the consumer process exits. Keeping the
//! arena at the host transport layer prevents `Close`/`Seek`/`Reopen` from prematurely freeing a
//! buffer still sampled by the consumer.

use std::sync::Arc;

use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;

/// Maximum total original `CVPixelBuffer`s retained across all active and draining sessions.
pub const MAX_IN_FLIGHT_LEASES: usize = 3;

/// Returned when all [`MAX_IN_FLIGHT_LEASES`] slots are occupied and the producer must skip
/// pulling new frames until the consumer releases a lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseExhausted;

struct ActiveLease {
    lease_id: u64,
    session_id: u64,
    _pixel_buffer: CFRetained<CVPixelBuffer>,
}

// SAFETY: `CVPixelBuffer` is retained as an immutable decoded frame handle; CoreFoundation
// retain/release is thread-safe and the arena never mutates pixel memory.
unsafe impl Send for ActiveLease {}

/// Host-level producer arena retaining original decoded `CVPixelBuffer`s until explicit consumer
/// release or consumer process death.
pub struct FrameLeaseArena {
    next_id: u64,
    active: Vec<ActiveLease>,
}

impl Default for FrameLeaseArena {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameLeaseArena {
    /// Creates an empty lease arena with monotonic lease IDs starting at 1.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            active: Vec::new(),
        }
    }

    /// Number of currently retained original `CVPixelBuffer`s across all sessions.
    #[must_use]
    pub const fn in_flight(&self) -> usize {
        self.active.len()
    }

    /// Whether at least one slot is free to accept a newly decoded frame.
    #[must_use]
    pub const fn has_capacity(&self) -> bool {
        self.active.len() < MAX_IN_FLIGHT_LEASES
    }

    /// Number of currently retained leases belonging to `session_id`.
    #[must_use]
    pub fn in_flight_for_session(&self, session_id: u64) -> usize {
        self.active
            .iter()
            .filter(|lease| lease.session_id == session_id)
            .count()
    }
}

impl FrameLeaseArena {
    /// Retains `pixel_buffer` for non-zero `session_id` and returns a unique monotonic `lease_id`.
    /// Fails with [`LeaseExhausted`] when [`MAX_IN_FLIGHT_LEASES`] are already live or `session_id == 0`.
    pub fn try_acquire(
        &mut self,
        session_id: u64,
        pixel_buffer: CFRetained<CVPixelBuffer>,
    ) -> Result<u64, LeaseExhausted> {
        if session_id == 0 || !self.has_capacity() {
            return Err(LeaseExhausted);
        }
        let lease_id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(LeaseExhausted)?;
        self.active.push(ActiveLease {
            lease_id,
            session_id,
            _pixel_buffer: pixel_buffer,
        });
        Ok(lease_id)
    }

    /// Releases the retained `CVPixelBuffer` only when both `session_id` and `lease_id` match an
    /// active lease. Stale, zero, wrong-session, or duplicate IDs return `false` safely.
    pub fn release(&mut self, session_id: u64, lease_id: u64) -> bool {
        if session_id == 0 || lease_id == 0 {
            return false;
        }
        let Some(pos) = self
            .active
            .iter()
            .position(|l| l.session_id == session_id && l.lease_id == lease_id)
        else {
            return false;
        };
        self.active.swap_remove(pos);
        true
    }

    /// Drops every remaining lease ONLY once actual consumer process exit or established teardown
    /// has been verified (never on session `Close`/`Seek`/`Reopen`). Returns the drained count.
    pub fn drain_on_consumer_exit(&mut self) -> usize {
        let count = self.active.len();
        self.active.clear();
        count
    }
}

/// A consumer-held leased frame whose producer release callback fires once when BOTH superseded
/// as the current displayed frame AND every GPU completion clone has dropped.
pub struct LeasedFrame<T> {
    session_id: u64,
    lease_id: u64,
    frame: T,
    on_release: Box<dyn FnOnce(u64, u64) + Send + Sync>,
    released: bool,
}

impl<T> LeasedFrame<T> {
    /// Creates a leased frame that invokes `on_release(session_id, lease_id)` on final drop.
    pub fn new(
        session_id: u64,
        lease_id: u64,
        frame: T,
        on_release: impl FnOnce(u64, u64) + Send + Sync + 'static,
    ) -> Self {
        Self {
            session_id,
            lease_id,
            frame,
            on_release: Box::new(on_release),
            released: false,
        }
    }

    /// The session identifier that owns this frame lease.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// The producer lease identifier for this frame.
    #[must_use]
    pub const fn lease_id(&self) -> u64 {
        self.lease_id
    }

    /// Borrows the underlying frame payload.
    #[must_use]
    pub const fn frame(&self) -> &T {
        &self.frame
    }
}

impl<T> Drop for LeasedFrame<T> {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            let cb = std::mem::replace(&mut self.on_release, Box::new(|_, _| {}));
            cb(self.session_id, self.lease_id);
        }
    }
}

/// Consumer-side retained slot that keeps the current displayed frame alive across pause and
/// repeated re-presents while cloning its frame token into each GPU completion closure.
pub struct RetainedFrameSlot<T> {
    current: Option<Arc<T>>,
}

impl<T> Default for RetainedFrameSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RetainedFrameSlot<T> {
    /// Creates an empty retained frame slot.
    #[must_use]
    pub const fn new() -> Self {
        Self { current: None }
    }

    /// Installs the current frame and returns its predecessor for release outside source locks.
    pub fn set_current(&mut self, frame: Arc<T>) -> Option<Arc<T>> {
        self.current.replace(frame)
    }

    /// Clones a GPU-completion handle to the current frame WITHOUT moving it out of `current`, so
    /// paused windows and repeated re-presents continue sampling the same frame safely.
    #[must_use]
    pub fn clone_for_present(&self) -> Option<Arc<T>> {
        self.current.clone()
    }

    /// Clears `current` (e.g. on session close); any frame still referenced by an in-flight GPU
    /// completion clone stays alive until that GPU clone drops.
    pub fn clear_current(&mut self) -> Option<Arc<T>> {
        self.current.take()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2_core_video::{
        CVPixelBufferCreateWithBytes, kCVPixelFormatType_32BGRA, kCVReturnSuccess,
    };

    use super::*;

    fn tracked_pixel_buffer(releases: Arc<AtomicUsize>) -> CFRetained<CVPixelBuffer> {
        struct Backing {
            bytes: Box<[u8; 64]>,
            releases: Arc<AtomicUsize>,
        }

        unsafe extern "C-unwind" fn release_cb(refcon: *mut c_void, _base_address: *const c_void) {
            // SAFETY: `refcon` was created with `Box::into_raw` below and is freed exactly once.
            let backing = unsafe { Box::from_raw(refcon.cast::<Backing>()) };
            backing.releases.fetch_add(1, Ordering::SeqCst);
        }

        let backing = Box::new(Backing {
            bytes: Box::new([0xAA; 64]),
            releases,
        });
        let base_ptr = backing.bytes.as_ptr().cast_mut().cast::<c_void>();
        let refcon = Box::into_raw(backing).cast::<c_void>();
        let mut raw = ptr::null_mut();
        // SAFETY: `base_ptr` lives in `Backing` until `release_cb` frees `refcon`; 4x4 BGRA = 64 bytes.
        let status = unsafe {
            CVPixelBufferCreateWithBytes(
                None,
                4,
                4,
                kCVPixelFormatType_32BGRA,
                NonNull::new(base_ptr).unwrap(),
                16,
                Some(release_cb),
                refcon,
                None,
                NonNull::from(&mut raw),
            )
        };
        assert_eq!(status, kCVReturnSuccess);
        // SAFETY: `CVPixelBufferCreateWithBytes` transferred one owned retain into `raw`.
        unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) }
    }

    #[test]
    fn arena_retains_original_buffers_across_close_reopen_pause_and_budget() {
        let mut arena = FrameLeaseArena::new();
        let mut slot = RetainedFrameSlot::new();
        let (ack_tx, ack_rx) = flume::unbounded::<(u64, u64)>();
        let wrap = |sid: u64, lid: u64| {
            let tx = ack_tx.clone();
            Arc::new(LeasedFrame::new(sid, lid, (), move |s, l| {
                let _ = tx.send((s, l));
            }))
        };

        let rel1 = Arc::new(AtomicUsize::new(0));
        let rel2 = Arc::new(AtomicUsize::new(0));
        let rel3 = Arc::new(AtomicUsize::new(0));
        let rel4 = Arc::new(AtomicUsize::new(0));

        // Zero session ID is rejected.
        let rel0 = Arc::new(AtomicUsize::new(0));
        assert_eq!(
            arena.try_acquire(0, tracked_pixel_buffer(Arc::clone(&rel0))),
            Err(LeaseExhausted)
        );
        assert_eq!(rel0.load(Ordering::SeqCst), 1);

        // Session 1 acquires frame 1; two overlapping GPU presents clone the Arc without losing
        // `current` (supports pause + repeated re-present).
        let l1 = arena
            .try_acquire(1, tracked_pixel_buffer(Arc::clone(&rel1)))
            .unwrap();
        drop(slot.set_current(wrap(1, l1)));
        let gpu_a = slot.clone_for_present().expect("first present");
        let gpu_b = slot.clone_for_present().expect("paused re-present");
        assert_eq!((gpu_a.session_id(), gpu_a.lease_id()), (1, l1));
        assert_eq!((gpu_b.session_id(), gpu_b.lease_id()), (1, l1));

        // Frame 2 supersedes current; l1 stays alive while GPU clones exist.
        let l2 = arena
            .try_acquire(1, tracked_pixel_buffer(Arc::clone(&rel2)))
            .unwrap();
        drop(slot.set_current(wrap(1, l2)));
        assert!(ack_rx.try_recv().is_err());

        // Session 1 closes: unpresented l2 drops and ACKs immediately; l1 stays pinned by GPU!
        drop(slot.clear_current());
        assert_eq!(ack_rx.try_recv().unwrap(), (1, l2));
        assert!(!arena.release(2, l2)); // wrong session rejected!
        assert!(arena.release(1, l2));
        assert_eq!(rel2.load(Ordering::SeqCst), 1);
        assert_eq!(rel1.load(Ordering::SeqCst), 0);

        // Session 2 fills remaining 2 slots up to MAX_IN_FLIGHT_LEASES (3 total with draining l1).
        let l3 = arena
            .try_acquire(2, tracked_pixel_buffer(Arc::clone(&rel3)))
            .unwrap();
        let l4 = arena
            .try_acquire(2, tracked_pixel_buffer(Arc::clone(&rel4)))
            .unwrap();
        assert_eq!(arena.in_flight(), MAX_IN_FLIGHT_LEASES);
        let rel5 = Arc::new(AtomicUsize::new(0));
        assert_eq!(
            arena.try_acquire(2, tracked_pixel_buffer(Arc::clone(&rel5))),
            Err(LeaseExhausted)
        );
        assert_eq!(rel5.load(Ordering::SeqCst), 1);

        // First GPU clone finishes -> still pinned by second GPU clone.
        drop(gpu_a);
        assert!(ack_rx.try_recv().is_err());
        assert_eq!(rel1.load(Ordering::SeqCst), 0);

        // Final GPU clone finishes -> ACK fires, releasing session 1's original buffer.
        drop(gpu_b);
        assert_eq!(ack_rx.try_recv().unwrap(), (1, l1));
        assert!(arena.release(1, l1));
        assert_eq!(rel1.load(Ordering::SeqCst), 1);
        assert_eq!(arena.in_flight_for_session(1), 0);

        // Drop-oldest: l4 supersedes unpresented l3 -> l3 ACKs immediately.
        drop(slot.set_current(wrap(2, l3)));
        drop(slot.set_current(wrap(2, l4)));
        assert_eq!(ack_rx.try_recv().unwrap(), (2, l3));
        assert!(arena.release(2, l3));
        assert_eq!(rel3.load(Ordering::SeqCst), 1);

        // Verified consumer exit drains remaining leases cleanly.
        assert_eq!(arena.drain_on_consumer_exit(), 1);
        assert_eq!(rel4.load(Ordering::SeqCst), 1);
        assert_eq!(arena.in_flight(), 0);
    }
}
