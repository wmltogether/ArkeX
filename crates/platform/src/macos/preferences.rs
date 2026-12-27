// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! AppKit preferences read on the main thread and invalidated by native notifications.

use std::cell::Cell;
use std::ptr::NonNull;
use std::time::Duration;

use block2::{RcBlock, StackBlock};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationDidBecomeActiveNotification, NSColor, NSColorSpace, NSEvent,
    NSPreferredScrollerStyleDidChangeNotification, NSScroller, NSScrollerStyle,
    NSSystemColorsDidChangeNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName};

/// A single main-thread reading, safe to share with background consumers.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct UiPreferences {
    /// Maximum time between clicks of a double-click.
    pub double_click: Duration,
    /// Whether to suppress nonessential motion.
    pub reduce_motion: bool,
    /// Whether scrollbars stay expanded when idle.
    pub always_show_scrollbars: bool,
    /// Resolved system control accent in 0xRRGGBB sRGB, if convertible.
    pub accent: Option<u32>,
}

impl UiPreferences {
    /// Read after the application has installed its NSApplication subclass.
    pub fn read(main: MainThreadMarker) -> Self {
        let accent = Cell::new(None);
        let appearance = NSApplication::sharedApplication(main).effectiveAppearance();
        appearance.performAsCurrentDrawingAppearance(&StackBlock::new(|| {
            accent.set(accent_rgb(&NSColor::controlAccentColor()));
        }));
        Self {
            double_click: click_interval(NSEvent::doubleClickInterval()),
            reduce_motion: NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
            always_show_scrollbars: NSScroller::preferredScrollerStyle(main)
                == NSScrollerStyle::Legacy,
            accent: accent.get(),
        }
    }
}

fn click_interval(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::from_millis(500))
}

fn accent_rgb(color: &NSColor) -> Option<u32> {
    let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let channel = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
    Some(
        (channel(color.redComponent()) << 16)
            | (channel(color.greenComponent()) << 8)
            | channel(color.blueComponent()),
    )
}

/// An owned notification registration, removed on drop.
pub struct Observer {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: The token was returned by this center and is still retained.
        unsafe { self.center.removeObserver(self.token.as_ref()) };
    }
}

fn observe(
    center: &NSNotificationCenter,
    name: &NSNotificationName,
    wake: flume::Sender<()>,
) -> Observer {
    let notify = RcBlock::new(move |_: NonNull<NSNotification>| {
        let _ = wake.try_send(());
    });
    // SAFETY: No sender or queue filters. The block owns a thread-safe sender.
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &notify)
    };
    Observer {
        center: center.retain(),
        token,
    }
}

/// Notify the application to reread on its main thread. Never enqueue a possibly stale snapshot.
#[must_use]
pub fn watch(_main: MainThreadMarker, wake: flume::Sender<()>) -> [Observer; 4] {
    let app = NSNotificationCenter::defaultCenter();
    let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: AppKit exports immutable notification names for the application's lifetime.
    let active = unsafe { NSApplicationDidBecomeActiveNotification };
    // SAFETY: AppKit exports this immutable notification name.
    let colors = unsafe { NSSystemColorsDidChangeNotification };
    // SAFETY: AppKit exports this immutable notification name.
    let scrollers = unsafe { NSPreferredScrollerStyleDidChangeNotification };
    // SAFETY: AppKit exports this immutable workspace notification name.
    let accessibility = unsafe { NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification };
    [
        observe(&app, active, wake.clone()),
        observe(&app, colors, wake.clone()),
        observe(&app, scrollers, wake.clone()),
        observe(&workspace, accessibility, wake),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_coalesce_and_stop_when_the_registration_drops() {
        let center = NSNotificationCenter::new();
        let name = objc2_foundation::ns_string!("ArkeXPreferenceTest");
        let (send, receive) = flume::bounded(1);
        let observer = observe(&center, name, send);
        let post = || {
            // SAFETY: This private center accepts a notification without a sender.
            unsafe { center.postNotificationName_object(name, None) };
        };
        post();
        post();
        assert_eq!(receive.try_recv(), Ok(()));
        assert!(receive.is_empty());
        drop(observer);
        post();
        assert!(receive.is_empty());
    }

    #[test]
    fn double_click_interval_preserves_fractional_seconds() {
        assert_eq!(click_interval(0.75), Duration::from_millis(750));
    }

    #[test]
    fn accent_rounds_srgb_channels_and_omits_alpha() {
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(1., 0.5, 0., 0.25);
        assert_eq!(accent_rgb(&color), Some(0xff_80_00));
    }
}
