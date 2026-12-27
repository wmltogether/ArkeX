// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS Dock tile progress bar for running file operations.
//!
//! Draws an AppKit progress bar over the application icon while jobs are active (starting AppKit's
//! indeterminate animation and driving periodic `NSDockTile.display()` refreshes for
//! `Indeterminate`, and showing determinate values for `Percent` and `Paused`), and stops
//! animation, invalidates the redraw timer, and restores `contentView = nil` as soon as operations
//! finish (and before quit) so macOS renders the native layered Icon Composer icon when idle.

use std::cell::RefCell;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSImage, NSImageScaling, NSImageView,
    NSProgressIndicator, NSProgressIndicatorStyle, NSRequestUserAttentionType, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer};

use crate::platform::types::TaskbarProgress;

/// Dock tile redraw cadence while indeterminate progress is active (~12 fps).
const INDETERMINATE_REFRESH_SECS: f64 = 1.0 / 12.0;

unsafe extern "C" {
    /// Global `NSApplication` singleton pointer (`nil` until Cocoa initializes an app).
    static NSApp: *const AnyObject;
}

/// Active Dock tile overlay views owned on the main thread while operations are running.
struct DockOverlay {
    container: Retained<NSView>,
    icon: Retained<NSImageView>,
    bar: Retained<NSProgressIndicator>,
    tile_size: NSSize,
    animating: bool,
    redraw_timer: Option<Retained<NSTimer>>,
}

impl DockOverlay {
    fn new(mtm: MainThreadMarker, tile_size: NSSize) -> Self {
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), tile_size);
        let container = NSView::initWithFrame(mtm.alloc(), bounds);

        let icon = NSImageView::initWithFrame(mtm.alloc(), bounds);
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        container.addSubview(&icon);

        let bar = NSProgressIndicator::initWithFrame(mtm.alloc(), bar_rect(tile_size));
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setDisplayedWhenStopped(true);
        // Keep progress rendering on the main thread; NSDockTile snapshots the view on display().
        // SAFETY: `bar` is a live main-thread `NSProgressIndicator`.
        unsafe { bar.setUsesThreadedAnimation(false) };
        bar.setMinValue(0.0);
        bar.setMaxValue(100.0);
        container.addSubview(&bar);

        Self {
            container,
            icon,
            bar,
            tile_size,
            animating: false,
            redraw_timer: None,
        }
    }

    fn stop_animation(&mut self) {
        if let Some(timer) = self.redraw_timer.take() {
            timer.invalidate();
        }
        if self.animating {
            // SAFETY: `self.bar` is a live main-thread `NSProgressIndicator`.
            unsafe { self.bar.stopAnimation(None) };
            self.animating = false;
        }
    }

    fn update<F>(&mut self, icon_image: Option<&NSImage>, progress: TaskbarProgress, on_tick: F)
    where
        F: Fn() + 'static,
    {
        self.icon.setImage(icon_image);
        match progress {
            TaskbarProgress::Indeterminate => {
                self.bar.setIndeterminate(true);
                self.bar.setDoubleValue(0.0);
                if !self.animating {
                    // SAFETY: `self.bar` is a live main-thread `NSProgressIndicator`.
                    unsafe { self.bar.startAnimation(None) };
                    self.animating = true;
                }
                if self.redraw_timer.is_none() {
                    let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
                        on_tick();
                    });
                    // SAFETY: called on the macOS main thread (`DockOverlay` is created from a
                    // `MainThreadMarker`); the timer is invalidated in `stop_animation` and `Drop`.
                    let timer = unsafe {
                        NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                            INDETERMINATE_REFRESH_SECS,
                            true,
                            &block,
                        )
                    };
                    let run_loop = NSRunLoop::mainRunLoop();
                    // SAFETY: `NSRunLoopCommonModes` is a Foundation static constant mode name.
                    let common_modes = unsafe { NSRunLoopCommonModes };
                    // SAFETY: `timer` is a live main-thread `NSTimer` and `common_modes` is a
                    // valid Foundation run-loop mode string.
                    unsafe { run_loop.addTimer_forMode(&timer, common_modes) };
                    self.redraw_timer = Some(timer);
                }
            }
            TaskbarProgress::Percent(pct) | TaskbarProgress::Paused(pct) => {
                self.stop_animation();
                self.bar.setIndeterminate(false);
                self.bar.setDoubleValue(f64::from(pct.min(100)));
            }
            TaskbarProgress::Off => {
                self.stop_animation();
            }
        }
    }
}

impl Drop for DockOverlay {
    fn drop(&mut self) {
        self.stop_animation();
    }
}

thread_local! {
    static OVERLAY: RefCell<Option<DockOverlay>> = const { RefCell::new(None) };
}

/// Applies `progress` to `slot`, creating or rebuilding the overlay as needed and dropping it on
/// `Off` so all AppKit views and animation timers are released when idle.
fn apply_overlay<F>(
    slot: &mut Option<DockOverlay>,
    mtm: MainThreadMarker,
    tile_size: NSSize,
    icon_image: Option<&NSImage>,
    progress: TaskbarProgress,
    on_tick: F,
) -> Option<Retained<NSView>>
where
    F: Fn() + 'static,
{
    if progress == TaskbarProgress::Off || tile_size.width <= 0.0 || tile_size.height <= 0.0 {
        *slot = None;
        return None;
    }
    let needs_new = slot
        .as_ref()
        .is_none_or(|existing| existing.tile_size != tile_size);
    if needs_new {
        *slot = Some(DockOverlay::new(mtm, tile_size));
    }
    let overlay = slot.as_mut()?;
    overlay.update(icon_image, progress, on_tick);
    Some(overlay.container.clone())
}

fn refresh_dock_tile_if_animating() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: `NSApp` is a global pointer managed by AppKit on the main thread.
    if unsafe { NSApp.is_null() } {
        return;
    }
    let still_animating =
        OVERLAY.with_borrow(|slot| slot.as_ref().is_some_and(|overlay| overlay.animating));
    if !still_animating {
        return;
    }
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
            app.dockTile().display();
        }
    });
}

/// Updates the Dock icon's progress bar for active file operations.
/// Must run on the main thread; safely ignored in headless, test, or background contexts.
pub(crate) fn set_dock_progress(progress: TaskbarProgress) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: `NSApp` is a global pointer managed by AppKit on the main thread; checking for null
    // avoids bootstrapping WindowServer during headless CLI or test runs.
    if unsafe { NSApp.is_null() } {
        return;
    }
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() != NSApplicationActivationPolicy::Regular {
            return;
        }
        let tile = app.dockTile();
        let tile_size = tile.size();
        let icon_image = app.applicationIconImage();
        let content_view = OVERLAY.with_borrow_mut(|slot| {
            apply_overlay(
                slot,
                mtm,
                tile_size,
                icon_image.as_deref(),
                progress,
                refresh_dock_tile_if_animating,
            )
        });
        tile.setBadgeLabel(None);
        tile.setContentView(content_view.as_deref());
        tile.display();
    });
}

fn app_owns_foreground(app: &NSApplication) -> bool {
    app.isActive()
        && app
            .keyWindow()
            .is_some_and(|window| window.isVisible() && !window.isMiniaturized())
}

/// Checks native visibility as well as activation, so minimizing the last window counts as away.
pub(crate) fn owns_foreground() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    // SAFETY: AppKit owns NSApp on the main thread; do not initialize it in CLI processes.
    if unsafe { NSApp.is_null() } {
        return false;
    }
    autoreleasepool(|_| app_owns_foreground(&NSApplication::sharedApplication(mtm)))
}

/// Uses informational Dock attention for completed background operations. The title and detail
/// stay in the operation center; this avoids notification-center registration or permission
/// prompts while the user is working in another application.
pub(crate) fn notify_completion(_title: &str, _detail: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: AppKit owns NSApp on the main thread; headless helpers have no Dock to notify.
    if unsafe { NSApp.is_null() } {
        return;
    }
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() == NSApplicationActivationPolicy::Regular
            && !app_owns_foreground(&app)
        {
            let _ = app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
        }
    });
}

/// Position of the progress bar along the lower edge of the Dock tile.
fn bar_rect(tile: NSSize) -> NSRect {
    let inset_x = (tile.width * 0.08).round();
    let height = (tile.height * 0.14).clamp(10.0, 20.0).round();
    let y = (tile.height * 0.08).round();
    let width = (tile.width - inset_x * 2.0).max(1.0);
    NSRect::new(NSPoint::new(inset_x, y), NSSize::new(width, height))
}

/// Verifies the native AppKit `DockOverlay` lifecycle on the macOS main thread without
/// bootstrapping `NSApplication` or modifying user settings. Called by the `harness = false`
/// `macos_dock` integration test, which runs directly on OS thread 0.
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test-only verification helper invoked from tests/macos_dock.rs"
)]
pub(crate) fn verify_dock_overlay_for_test() {
    use std::cell::Cell;
    use std::rc::Rc;

    use objc2_foundation::NSDate;

    let mtm = MainThreadMarker::new()
        .expect("macos_dock integration test must run on the macOS main thread");
    // SAFETY: this harness runs on the main thread without constructing NSApplication.
    assert!(unsafe { NSApp.is_null() });
    assert!(!owns_foreground());
    notify_completion("Fixture completed", "Fixture details");
    // SAFETY: completion feedback must not bootstrap an application in a CLI/test process.
    assert!(unsafe { NSApp.is_null() });
    autoreleasepool(|_| {
        let mut slot = None;
        let tile = NSSize::new(128.0, 128.0);
        let ticks = Rc::new(Cell::new(0usize));

        // 1. Indeterminate starts AppKit animation and schedules a valid main-RunLoop redraw timer.
        let t1 = Rc::clone(&ticks);
        let view = apply_overlay(
            &mut slot,
            mtm,
            tile,
            None,
            TaskbarProgress::Indeterminate,
            move || t1.set(t1.get() + 1),
        )
        .expect("indeterminate builds overlay view");
        assert_eq!(view.subviews().count(), 2);
        let timer1 = {
            let overlay = slot.as_ref().unwrap();
            assert!(overlay.bar.isIndeterminate());
            assert!(overlay.bar.isDisplayedWhenStopped());
            assert!(overlay.animating);
            let timer = overlay
                .redraw_timer
                .clone()
                .expect("indeterminate schedules redraw timer");
            assert!(timer.isValid());
            timer
        };

        // Pumping the main RunLoop drives periodic Dock redraw ticks while indeterminate.
        let until = NSDate::dateWithTimeIntervalSinceNow(0.25);
        NSRunLoop::mainRunLoop().runUntilDate(&until);
        assert!(
            ticks.get() >= 1,
            "indeterminate redraw timer did not fire on the main run loop"
        );

        // 2. Percent reuses the overlay, stops animation, invalidates the timer, and sets value.
        let same_view = apply_overlay(
            &mut slot,
            mtm,
            tile,
            None,
            TaskbarProgress::Percent(42),
            || {},
        )
        .expect("percent reuses overlay view");
        assert_eq!(Retained::as_ptr(&same_view), Retained::as_ptr(&view));
        assert!(
            !timer1.isValid(),
            "leaving indeterminate must invalidate the redraw timer"
        );
        {
            let overlay = slot.as_ref().unwrap();
            assert!(!overlay.bar.isIndeterminate());
            assert!(!overlay.animating);
            assert!(overlay.redraw_timer.is_none());
            assert!((overlay.bar.doubleValue() - 42.0).abs() < f64::EPSILON);
        }
        let ticks_after_stop = ticks.get();
        let quiet_until = NSDate::dateWithTimeIntervalSinceNow(0.15);
        NSRunLoop::mainRunLoop().runUntilDate(&quiet_until);
        assert_eq!(
            ticks.get(),
            ticks_after_stop,
            "redraw timer must not fire after transitioning to determinate progress"
        );

        // 3. Paused keeps determinate progress without animating or scheduling a timer.
        let _ = apply_overlay(
            &mut slot,
            mtm,
            tile,
            None,
            TaskbarProgress::Paused(15),
            || {},
        )
        .expect("paused keeps overlay view");
        {
            let overlay = slot.as_ref().unwrap();
            assert!(!overlay.bar.isIndeterminate());
            assert!(!overlay.animating);
            assert!(overlay.redraw_timer.is_none());
            assert!((overlay.bar.doubleValue() - 15.0).abs() < f64::EPSILON);
        }

        // 4. Re-entering indeterminate schedules a fresh timer; Off and Drop both invalidate it.
        verify_dock_overlay_cleanup(mtm, tile, &mut slot);
    });
}

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test-only verification helper invoked from verify_dock_overlay_for_test"
)]
fn verify_dock_overlay_cleanup(
    mtm: MainThreadMarker,
    tile: NSSize,
    slot: &mut Option<DockOverlay>,
) {
    let _ = apply_overlay(slot, mtm, tile, None, TaskbarProgress::Indeterminate, || {})
        .expect("re-entering indeterminate");
    let timer2 = slot
        .as_ref()
        .unwrap()
        .redraw_timer
        .clone()
        .expect("second indeterminate timer");
    assert!(timer2.isValid());
    assert!(apply_overlay(slot, mtm, tile, None, TaskbarProgress::Off, || {}).is_none());
    assert!(slot.is_none());
    assert!(!timer2.isValid(), "Off must invalidate the redraw timer");

    // Dropping the overlay directly (e.g. on quit or tile resize) also invalidates timer.
    let _ = apply_overlay(slot, mtm, tile, None, TaskbarProgress::Indeterminate, || {})
        .expect("third indeterminate");
    let timer3 = slot
        .as_ref()
        .unwrap()
        .redraw_timer
        .clone()
        .expect("third indeterminate timer");
    assert!(timer3.isValid());
    *slot = None;
    assert!(!timer3.isValid(), "Drop must invalidate the redraw timer");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_progress_bar_fits_inside_tile_and_is_safe_when_headless() {
        let tile = NSSize::new(128.0, 128.0);
        let rect = bar_rect(tile);
        assert!(rect.origin.x > 0.0);
        assert!(rect.origin.y > 0.0);
        assert!(rect.origin.x + rect.size.width < tile.width);
        assert!(rect.origin.y + rect.size.height < tile.height);
        assert!(rect.size.height >= 10.0 && rect.size.height <= 20.0);

        // Calling from a background test thread or headless binary must not panic or hang.
        set_dock_progress(TaskbarProgress::Percent(42));
        set_dock_progress(TaskbarProgress::Indeterminate);
        set_dock_progress(TaskbarProgress::Paused(15));
        set_dock_progress(TaskbarProgress::Off);
        assert!(!owns_foreground());
        notify_completion("Fixture completed", "Fixture details");
    }
}
