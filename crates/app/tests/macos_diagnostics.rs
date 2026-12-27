// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Main-thread fixture for the GPUI foreground dispatcher, without opening a window.

fn main() {
    #[cfg(target_os = "macos")]
    objc2::rc::autoreleasepool(|_| native::run());
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::{Cell, RefCell};
    use std::io::Write as _;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use arke_platform::macos::ui_activity::sample;
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSModalPanelRunLoopMode};
    use objc2_foundation::{NSDate, NSRunLoop, NSTimer};
    use parking_lot::Mutex;

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn modal_wait() {
        let run_loop = NSRunLoop::mainRunLoop();
        // SAFETY: AppKit publishes the immutable mode name for the process lifetime.
        let mode = unsafe { NSModalPanelRunLoopMode };
        let block = RcBlock::new(|_: NonNull<NSTimer>| {});
        // SAFETY: an owned, one-shot timer with a stateless block on the main thread.
        let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(1., false, &block) };
        // SAFETY: we register only on the current thread in the native modal mode.
        unsafe { run_loop.addTimer_forMode(&timer, mode) };
        let until = NSDate::dateWithTimeIntervalSinceNow(0.8);
        while until.timeIntervalSinceNow() > 0. && run_loop.runMode_beforeDate(mode, &until) {}
        timer.invalidate();
    }

    fn queued_batch(executor: &gpui::ForegroundExecutor) {
        let guard = arke_app::start_stall_log_for_test();
        assert!(guard.is_some());
        let phases = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..70 {
            let phases = Rc::clone(&phases);
            executor
                .spawn(async move {
                    phases
                        .borrow_mut()
                        .push(sample().filter(|s| s.busy).map(|s| s.since_ms));
                    std::thread::sleep(Duration::from_millis(10));
                })
                .detach();
        }
        pump(1.6);
        let phases = &mut *phases.borrow_mut();
        assert_eq!(phases.len(), 70);
        assert!(phases.iter().all(Option::is_some));
        phases.dedup();
        let lines = std::mem::take(&mut *LOG.lock());
        log::info!(
            "Prequeued 70 tasks, {} run-loop phases: {lines:?}",
            phases.len()
        );
        // A single unbroken main-queue drain keeps other input waiting for the whole batch.
        if phases.len() == 1 {
            assert_eq!(lines.len(), 1);
        }
    }

    fn short_turns(executor: gpui::ForegroundExecutor, remaining: usize, done: Rc<Cell<bool>>) {
        executor
            .clone()
            .spawn(async move {
                std::thread::sleep(Duration::from_millis(10));
                if remaining > 1 {
                    short_turns(executor, remaining - 1, done);
                } else {
                    done.set(true);
                }
            })
            .detach();
    }

    pub(super) fn run() {
        env_logger::Builder::new()
            .filter_module("macos_diagnostics", log::LevelFilter::Info)
            .filter_module("arke_app::ui_stall", log::LevelFilter::Warn)
            .format(|writer, entry| {
                if entry.target().ends_with("ui_stall") {
                    LOG.lock().push(entry.args().to_string());
                }
                writeln!(writer, "{}", entry.args())
            })
            .init();
        assert!(sample().is_none());
        let guard = arke_app::start_stall_log_for_test();
        assert!(guard.is_some());
        if let Some(main) = MainThreadMarker::new() {
            NSApplication::sharedApplication(main);
        }
        let app = gpui_platform::headless();
        let executor = app.foreground_executor();
        assert!(arke_app::start_stall_log_for_test().is_none());
        let idle_start = Instant::now();
        pump(0.8);
        assert!(idle_start.elapsed() >= Duration::from_millis(700));
        let done = Rc::new(Cell::new(false));
        short_turns(executor.clone(), 70, Rc::clone(&done));
        pump(1.6);
        assert!(done.get());
        let idle_lines = std::mem::take(&mut *LOG.lock());
        assert!(idle_lines.is_empty(), "idle or short turns: {idle_lines:?}");

        drop(guard);
        queued_batch(&executor);
        let guard = arke_app::start_stall_log_for_test();
        assert!(guard.is_some());
        let observed = Rc::new(Cell::new(None));
        let result = Rc::clone(&observed);
        executor
            .spawn(async move {
                let start = Instant::now();
                modal_wait();
                let elapsed = start.elapsed();
                result.set(Some((elapsed, sample().is_some_and(|s| s.busy))));
                std::thread::sleep(Duration::from_millis(650));
            })
            .detach();
        pump(2.2);
        assert!(
            observed
                .get()
                .is_some_and(|(wait, busy)| wait >= Duration::from_millis(700) && busy)
        );
        let lines = std::mem::take(&mut *LOG.lock());
        log::info!("Foreground work after nested wait: {lines:?}");
        assert_eq!(lines.len(), 1);
        let duration = lines[0]
            .split_whitespace()
            .nth(4)
            .and_then(|n| n.parse::<u64>().ok());
        assert!(duration.is_some_and(|ms| (600..950).contains(&ms)));
        drop(guard);
        assert!(sample().is_none());
        executor
            .spawn(async {
                std::thread::sleep(Duration::from_millis(650));
            })
            .detach();
        pump(1.3);
        assert!(sample().is_none());
        assert!(LOG.lock().is_empty());
        let restarted = arke_app::start_stall_log_for_test();
        assert!(restarted.is_some());
        executor
            .spawn(async {
                std::thread::sleep(Duration::from_millis(650));
            })
            .detach();
        pump(1.3);
        assert_eq!(LOG.lock().len(), 1);
        drop(restarted);
        assert!(sample().is_none());
    }
}
