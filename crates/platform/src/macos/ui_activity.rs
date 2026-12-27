// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Main run-loop progress for UI stall diagnostics. A mark spans one observed dispatch phase,
//! not necessarily one message or task. Work outside the common run-loop modes is not identified.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopActivity as Activity, CFRunLoopObserver, kCFRunLoopCommonModes,
};
use parking_lot::{Condvar, Mutex};

// Zero means detached. The low bit is busy, the remaining bits are uptime milliseconds + 1.
static MARK: AtomicU64 = AtomicU64::new(0);
// Mach thread port of the main UI thread (borrowed from pthread_mach_thread_np, 0 when unknown).
static MAIN_THREAD_PORT: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Default)]
struct WakeState {
    attached: bool,
    busy: bool,
}

static WAKE_STATE: Mutex<WakeState> = Mutex::new(WakeState {
    attached: false,
    busy: false,
});
static WAKE_COND: Condvar = Condvar::new();

const THREAD_BASIC_INFO: libc::c_int = 3;
const THREAD_BASIC_INFO_COUNT: u32 = 10;

#[repr(C)]
#[derive(Default)]
struct TimeValue {
    seconds: i32,
    microseconds: i32,
}

#[repr(C)]
#[derive(Default)]
struct ThreadBasicInfo {
    user_time: TimeValue,
    system_time: TimeValue,
    cpu_usage: i32,
    policy: i32,
    run_state: i32,
    flags: i32,
    suspend_count: i32,
    sleep_time: i32,
}

unsafe extern "C" {
    fn pthread_mach_thread_np(thread: libc::pthread_t) -> libc::mach_port_t;
    fn thread_info(
        target_act: libc::mach_port_t,
        flavor: libc::c_int,
        thread_info_out: *mut libc::c_int,
        thread_info_out_cnt: *mut u32,
    ) -> libc::kern_return_t;
}

fn uptime_ms() -> u64 {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    }
    // SAFETY: Darwin's uptime clock takes no pointer and excludes time spent asleep.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) / 1_000_000 }
}

fn set_wake_state(attached: bool, busy: bool) {
    let mut state = WAKE_STATE.lock();
    let changed = state.attached != attached || state.busy != busy;
    state.attached = attached;
    state.busy = busy;
    drop(state);
    if changed && (!attached || busy) {
        WAKE_COND.notify_all();
    }
}

fn publish(busy: bool) {
    let mark = ((uptime_ms() + 1) << 1) | u64::from(busy);
    let previous = MARK.swap(mark, Ordering::Release);
    let was_attached = previous != 0;
    let was_busy = (previous & 1) != 0;
    if !was_attached || was_busy != busy {
        set_wake_state(true, busy);
    }
}

/// Records the calling thread as the UI thread so the stall watcher can sample its CPU time.
pub fn note_main_thread() {
    // SAFETY: `pthread_self()` returns the calling thread handle.
    let current = unsafe { libc::pthread_self() };
    // SAFETY: `current` is a live thread handle; `pthread_mach_thread_np` returns its borrowed
    // Mach port without allocating a send right.
    let port = unsafe { pthread_mach_thread_np(current) };
    MAIN_THREAD_PORT.store(port, Ordering::Release);
}

/// Cumulative user + system CPU time (ms) of the recorded UI thread, if available.
pub fn main_thread_cpu_ms() -> Option<u64> {
    let port = MAIN_THREAD_PORT.load(Ordering::Acquire);
    if port == 0 {
        return None;
    }
    let mut info = ThreadBasicInfo::default();
    let mut count = THREAD_BASIC_INFO_COUNT;
    // SAFETY: `info` matches Mach's `thread_basic_info_data_t` (10 `integer_t` words).
    let status = unsafe {
        thread_info(
            port,
            THREAD_BASIC_INFO,
            (&raw mut info).cast::<libc::c_int>(),
            &raw mut count,
        )
    };
    if status != libc::KERN_SUCCESS {
        return None;
    }
    let to_ms = |t: &TimeValue| -> u64 {
        u64::try_from(t.seconds)
            .unwrap_or(0)
            .saturating_mul(1_000)
            .saturating_add(u64::try_from(t.microseconds).unwrap_or(0) / 1_000)
    };
    Some(to_ms(&info.user_time).saturating_add(to_ms(&info.system_time)))
}

/// Parks the calling thread while the observed main run loop is attached and idle, waking as soon
/// as it becomes busy again, the observer detaches, or `timeout` elapses.
pub fn wait_for_busy(timeout: Option<Duration>) {
    let deadline = timeout.map(|t| Instant::now() + t);
    let mut state = WAKE_STATE.lock();
    while state.attached && !state.busy {
        match deadline {
            Some(until) => {
                if WAKE_COND.wait_until(&mut state, until).timed_out() {
                    break;
                }
            }
            None => WAKE_COND.wait(&mut state),
        }
    }
}

/// One coherent sample of the main thread's observed run-loop progress.
pub struct Sample {
    /// Uptime at the read.
    pub now_ms: u64,
    /// Uptime when this phase started.
    pub since_ms: u64,
    /// Processing a run-loop turn rather than waiting for input.
    pub busy: bool,
    /// Cumulative UI-thread CPU time (ms), when [`note_main_thread`] was called.
    pub cpu_ms: Option<u64>,
}

/// None before installation and after teardown.
pub fn sample() -> Option<Sample> {
    let mark = MARK.load(Ordering::Acquire);
    Some(Sample {
        since_ms: (mark >> 1).checked_sub(1)?,
        busy: mark & 1 != 0,
        now_ms: uptime_ms(),
        cpu_ms: main_thread_cpu_ms(),
    })
}

#[derive(Default)]
struct Turns {
    busy: bool,
    parents: Vec<bool>,
}

impl Turns {
    fn advance(&mut self, activity: Activity) -> bool {
        self.busy = match activity {
            Activity::Entry => {
                self.parents.push(self.busy);
                true
            }
            // Resume with a fresh timestamp so modal waits never count towards the parent.
            Activity::Exit => self.parents.pop().unwrap_or(false),
            Activity::BeforeWaiting => false,
            _ => true,
        };
        self.busy
    }
}

/// Main-thread owner of the common-mode run-loop observer.
pub struct Registration {
    run_loop: CFRetained<CFRunLoop>,
    observer: CFRetained<CFRunLoopObserver>,
    _turns: Rc<RefCell<Turns>>,
}

/// Register once, on the main thread, before running the application.
pub fn observe(_main: MainThreadMarker) -> Option<Registration> {
    if MARK.load(Ordering::Relaxed) != 0 {
        return None;
    }
    let run_loop = CFRunLoop::main()?;
    let turns = Rc::new(RefCell::new(Turns::default()));
    let weak = Rc::downgrade(&turns);
    let block = RcBlock::new(move |_: *mut CFRunLoopObserver, activity: Activity| {
        if let Some(turns) = weak.upgrade() {
            publish(turns.borrow_mut().advance(activity));
        }
    });
    // SAFETY: Core Foundation copies the block. It runs only on this main loop and captures
    // a weak reference that cannot update the mark after the registration has been dropped.
    let observer = unsafe {
        CFRunLoopObserver::with_handler(None, Activity::AllActivities.bits(), true, 0, Some(&block))
    }?;
    // SAFETY: the mode is an immutable Core Foundation constant.
    let mode = unsafe { kCFRunLoopCommonModes }?;
    run_loop.add_observer(Some(&observer), Some(mode));
    let owner = Registration {
        run_loop,
        observer,
        _turns: turns,
    };
    if !owner
        .run_loop
        .contains_observer(Some(&owner.observer), Some(mode))
    {
        return None;
    }
    publish(false);
    note_main_thread();
    Some(owner)
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the mode is the immutable constant used at registration.
        let mode = unsafe { kCFRunLoopCommonModes };
        self.run_loop.remove_observer(Some(&self.observer), mode);
        self.observer.invalidate();
        MARK.store(0, Ordering::Release);
        set_wake_state(false, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_and_nested_waits_suspend_the_parent_turn() {
        let mut turns = Turns::default();
        assert!(!turns.advance(Activity::Exit));
        assert!(turns.advance(Activity::Entry));
        assert!(turns.advance(Activity::BeforeTimers));
        assert!(turns.advance(Activity::BeforeSources));
        assert!(!turns.advance(Activity::BeforeWaiting));
        assert!(turns.advance(Activity::AfterWaiting));
        assert!(turns.advance(Activity::Entry));
        assert!(!turns.advance(Activity::BeforeWaiting));
        assert!(turns.advance(Activity::Entry));
        assert!(!turns.advance(Activity::Exit));
        assert!(turns.advance(Activity::AfterWaiting));
        assert!(turns.advance(Activity::Exit));
        assert!(!turns.advance(Activity::Exit));
        assert!(!turns.advance(Activity::Exit));
    }

    #[test]
    fn wait_for_busy_wakes_on_busy_transition_and_timeout_and_detach() {
        let previous = MARK.swap(0, Ordering::Release);
        set_wake_state(false, false);
        // Detached: returns immediately.
        let start = Instant::now();
        wait_for_busy(Some(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_millis(200));

        // Idle: honors timeout.
        publish(false);
        let start = Instant::now();
        wait_for_busy(Some(Duration::from_millis(30)));
        assert!(start.elapsed() >= Duration::from_millis(20));

        // Idle -> busy transition wakes a parked waiter promptly.
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(25));
            publish(true);
        });
        let start = Instant::now();
        wait_for_busy(Some(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
        handle.join().unwrap();

        // Idle -> detached wakes a parked waiter promptly, and re-registration arms idle again.
        publish(false);
        let handle = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(25));
            MARK.store(0, Ordering::Release);
            set_wake_state(false, false);
        });
        let start = Instant::now();
        wait_for_busy(Some(Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
        handle.join().unwrap();

        // Repeated concurrent idle/busy/detach/re-register interleavings never hang.
        for _ in 0..25 {
            publish(false);
            let waker = std::thread::spawn(|| {
                std::thread::yield_now();
                publish(true);
            });
            let start = Instant::now();
            wait_for_busy(Some(Duration::from_secs(2)));
            assert!(start.elapsed() < Duration::from_secs(1));
            waker.join().unwrap();
        }

        MARK.store(previous, Ordering::Release);
        set_wake_state(previous != 0, (previous & 1) != 0);
    }

    #[test]
    fn main_thread_cpu_time_is_readable_after_note() {
        let previous = MAIN_THREAD_PORT.load(Ordering::Acquire);
        note_main_thread();
        assert!(main_thread_cpu_ms().is_some());
        MAIN_THREAD_PORT.store(previous, Ordering::Release);
    }
}
