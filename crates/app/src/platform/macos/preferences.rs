// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Bridge AppKit preference changes to GPUI without reentering an active window update.

use std::time::Duration;

use arke_platform::macos::preferences::{self, UiPreferences};
use gpui::App;
use objc2::MainThreadMarker;
use parking_lot::Mutex;

use crate::properties::Properties;
use crate::workspace::{Workspace, apply_theme};

static CURRENT: Mutex<UiPreferences> = Mutex::new(UiPreferences {
    double_click: Duration::from_millis(500),
    reduce_motion: false,
    always_show_scrollbars: false,
    accent: None,
});

pub(crate) fn double_click_time() -> Duration {
    CURRENT.lock().double_click
}

pub(crate) fn system_accent() -> Option<u32> {
    CURRENT.lock().accent
}

fn publish(settings: UiPreferences) {
    *CURRENT.lock() = settings;
    crate::motion::set_system_setting(!settings.reduce_motion);
    crate::scrollbar::set_system_setting(settings.always_show_scrollbars);
}

pub(crate) fn refresh_ui_settings() {
    if let Some(main) = MainThreadMarker::new() {
        publish(UiPreferences::read(main));
    }
}

pub(crate) fn sync_ui_settings(cx: &mut App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}

pub(crate) fn observe_ui_settings(cx: &mut App) {
    let Some(main) = MainThreadMarker::new() else {
        log::warn!("macOS preference observers require the main thread");
        return;
    };
    let (wake, changes) = flume::bounded(1);
    let observers = preferences::watch(main, wake);
    let task = cx.spawn(async move |cx| {
        while changes.recv_async().await.is_ok() {
            cx.update(apply_system_preferences);
        }
    });
    let mut subscription = Some((observers, task));
    cx.on_app_quit(move |_| {
        drop(subscription.take());
        async {}
    })
    .detach();
}

fn apply_system_preferences(cx: &mut App) {
    sync_ui_settings(cx);
    for handle in cx.windows() {
        if handle.downcast::<Workspace>().is_some() || handle.downcast::<Properties>().is_some() {
            let _ = handle.update(cx, |_, window, cx| apply_theme(window, cx));
        }
    }
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;
    use gpui::TestAppContext;

    use crate::platform::sys;
    use crate::settings::{Accent, SettingsStore};
    use crate::theme;
    use crate::workspace::chosen_accent;

    struct PreferenceFixture {
        prior: UiPreferences,
        _lock: parking_lot::MutexGuard<'static, ()>,
    }

    impl PreferenceFixture {
        fn new() -> Self {
            static WRITERS: Mutex<()> = Mutex::new(());
            let lock = WRITERS.lock();
            Self {
                prior: *CURRENT.lock(),
                _lock: lock,
            }
        }
    }

    impl Drop for PreferenceFixture {
        fn drop(&mut self) {
            publish(self.prior);
        }
    }

    #[gpui::test]
    fn open_workspace_reapplies_only_the_selected_system_accent(cx: &mut TestAppContext) {
        let _preferences = PreferenceFixture::new();
        let _accent = theme::preserve_accent_for_test();
        let fs = FakeFs::new();
        fs.insert_dir("/fixture", vec![]);
        let (_workspace, cx) = crate::tests::setup_workspace(cx, fs, "/fixture");
        let select = |accent| {
            cx.cx.update(|cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|settings| settings.accent = accent, cx);
                });
            });
            cx.run_until_parked();
        };
        let change = |accent| {
            let previous = *CURRENT.lock();
            publish(UiPreferences {
                accent: Some(accent),
                ..previous
            });
            cx.cx.update(apply_system_preferences);
            cx.run_until_parked();
        };

        select(Accent::Windows);
        change(0x12_34_56);
        let first = theme::signal();
        change(0x99_33_11);
        assert_ne!(theme::signal(), first);
        select(Accent::Color(0x12_34_56));
        assert_eq!(theme::signal(), first);
        change(0x10_67_10);
        assert_eq!(theme::signal(), first);
    }

    #[test]
    fn consumers_follow_the_initial_and_updated_snapshot() {
        let _preferences = PreferenceFixture::new();
        let initial = UiPreferences {
            double_click: Duration::from_millis(750),
            reduce_motion: true,
            always_show_scrollbars: true,
            accent: Some(0x12_34_56),
        };
        publish(initial);
        assert_eq!(sys::double_click_time(), Duration::from_millis(750));
        assert_eq!(chosen_accent(Accent::Windows), Some(0x12_34_56));
        publish(UiPreferences {
            double_click: Duration::from_millis(330),
            accent: None,
            ..initial
        });
        assert_eq!(sys::double_click_time(), Duration::from_millis(330));
        assert_eq!(chosen_accent(Accent::Windows), None);
        assert_eq!(chosen_accent(Accent::Color(42)), Some(42));
    }
}
