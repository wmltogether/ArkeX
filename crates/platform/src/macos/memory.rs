// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! macOS memory pressure notifications and heap page release.
//!
//! Uses a GCD `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` dispatch source to receive kernel memory
//! pressure notifications without polling, edge-triggered on transitions into warning or critical
//! pressure and re-armed after normal pressure returns. Uses `malloc_zone_pressure_relief` to
//! return unused pages from all malloc zones to the kernel after caches are dropped.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use parking_lot::Mutex;

const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;
const DISPATCH_MEMORYPRESSURE_NORMAL: usize = 0x01;
const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x02;
const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x04;
const WATCH_MASK: usize = DISPATCH_MEMORYPRESSURE_NORMAL
    | DISPATCH_MEMORYPRESSURE_WARN
    | DISPATCH_MEMORYPRESSURE_CRITICAL;

unsafe extern "C" {
    static _dispatch_source_type_memorypressure: c_void;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const c_void;
    fn dispatch_source_create(
        source_type: *const c_void,
        handle: usize,
        mask: usize,
        queue: *const c_void,
    ) -> *mut c_void;
    fn dispatch_source_set_event_handler_f(
        source: *mut c_void,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
    fn dispatch_source_get_data(source: *mut c_void) -> usize;
    fn dispatch_resume(object: *mut c_void);
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

/// Edge-triggered gate so repeated warning/critical events without a normal phase in between do
/// not fire a storm of cache drops.
#[derive(Default)]
struct PressureGate {
    pressured: bool,
}

impl PressureGate {
    /// Returns `true` when `flags` represent a new entry into warning or critical pressure.
    fn observe(&mut self, flags: usize) -> bool {
        let low = (flags & (DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL)) != 0;
        let normal = (flags & DISPATCH_MEMORYPRESSURE_NORMAL) != 0;
        if low {
            let fire = !self.pressured || normal;
            self.pressured = true;
            fire
        } else if normal {
            self.pressured = false;
            false
        } else {
            false
        }
    }
}

struct WatchState {
    gate: PressureGate,
    on_low: Option<fn()>,
}

static WATCH: Mutex<WatchState> = Mutex::new(WatchState {
    gate: PressureGate { pressured: false },
    on_low: None,
});

/// Keeps the process-lifetime dispatch source pointer alive after registration.
static SOURCE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

extern "C" fn handle_memory_pressure(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` is the live dispatch source passed to `dispatch_set_context`.
    let flags = unsafe { dispatch_source_get_data(context) };
    let callback = {
        let mut state = WATCH.lock();
        state.gate.observe(flags).then_some(state.on_low).flatten()
    };
    if let Some(on_low) = callback {
        on_low();
    }
}

/// Starts listening to Darwin's kernel memory-pressure dispatch source once for the process.
pub(crate) fn start_low_memory_watch(on_low: fn()) {
    {
        let mut state = WATCH.lock();
        state.on_low = Some(on_low);
    }
    // SAFETY: Standard libSystem call returning an immutable global concurrent queue.
    let queue = unsafe { dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0) };
    if queue.is_null() {
        log::debug!("macOS global dispatch queue unavailable for memory pressure watch");
        return;
    }
    // SAFETY: `_dispatch_source_type_memorypressure` is an immutable exported descriptor and
    // `queue` is a valid global dispatch queue.
    let source = unsafe {
        dispatch_source_create(
            &raw const _dispatch_source_type_memorypressure,
            0,
            WATCH_MASK,
            queue,
        )
    };
    if source.is_null() {
        log::debug!("macOS memory pressure dispatch source unavailable");
        return;
    }
    // SAFETY: `source` is live for the remainder of the process and passed back to its handler.
    unsafe { dispatch_set_context(source, source) };
    // SAFETY: `source` is suspended and `handle_memory_pressure` has the GCD C callback ABI.
    unsafe { dispatch_source_set_event_handler_f(source, handle_memory_pressure) };
    // SAFETY: `source` is fully configured and starts delivering kernel memory pressure events.
    unsafe { dispatch_resume(source) };
    SOURCE.store(source, Ordering::Release);
}

/// Asks macOS malloc zones to return unused pages to the kernel.
pub(crate) fn release_heap_pages() {
    // SAFETY: Passing NULL requests pressure relief across all malloc zones; goal 0 releases as
    // much free memory as possible without touching live allocations.
    let _ = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_gate_fires_once_per_pressure_episode_and_rearms_after_normal() {
        let mut gate = PressureGate::default();
        assert!(!gate.observe(0));
        assert!(!gate.observe(DISPATCH_MEMORYPRESSURE_NORMAL));
        assert!(gate.observe(DISPATCH_MEMORYPRESSURE_WARN));
        assert!(!gate.observe(DISPATCH_MEMORYPRESSURE_WARN));
        assert!(!gate.observe(DISPATCH_MEMORYPRESSURE_CRITICAL));
        // Coalesced NORMAL + WARN means memory recovered and became low again.
        assert!(gate.observe(DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN));
        assert!(!gate.observe(DISPATCH_MEMORYPRESSURE_CRITICAL));
        assert!(!gate.observe(DISPATCH_MEMORYPRESSURE_NORMAL));
        assert!(gate.observe(DISPATCH_MEMORYPRESSURE_CRITICAL));
    }

    #[test]
    fn heap_pressure_relief_preserves_live_allocations() {
        let data = vec![0xA5u8; 256 * 1024];
        release_heap_pages();
        assert_eq!(data.len(), 256 * 1024);
        assert!(data.iter().all(|&b| b == 0xA5));
    }
}
