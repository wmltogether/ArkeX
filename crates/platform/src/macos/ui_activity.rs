//! Main run-loop progress for UI stall diagnostics. A mark spans one observed dispatch phase,
//! not necessarily one message or task. Work outside the common run-loop modes is not identified.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopActivity as Activity, CFRunLoopObserver, kCFRunLoopCommonModes,
};

// Zero means detached. The low bit is busy, the remaining bits are uptime milliseconds + 1.
static MARK: AtomicU64 = AtomicU64::new(0);

fn uptime_ms() -> u64 {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    }
    // SAFETY: Darwin's uptime clock takes no pointer and excludes time spent asleep.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) / 1_000_000 }
}

fn publish(busy: bool) {
    MARK.store(
        ((uptime_ms() + 1) << 1) | u64::from(busy),
        Ordering::Relaxed,
    );
}

/// One coherent sample of the main thread's observed run-loop progress.
pub struct Sample {
    /// Uptime at the read.
    pub now_ms: u64,
    /// Uptime when this phase started.
    pub since_ms: u64,
    /// Processing a run-loop turn rather than waiting for input.
    pub busy: bool,
}

/// None before installation and after teardown.
pub fn sample() -> Option<Sample> {
    let mark = MARK.load(Ordering::Relaxed);
    Some(Sample {
        since_ms: (mark >> 1).checked_sub(1)?,
        busy: mark & 1 != 0,
        now_ms: uptime_ms(),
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
    Some(owner)
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the mode is the immutable constant used at registration.
        let mode = unsafe { kCFRunLoopCommonModes };
        self.run_loop.remove_observer(Some(&self.observer), mode);
        self.observer.invalidate();
        MARK.store(0, Ordering::Relaxed);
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
}
