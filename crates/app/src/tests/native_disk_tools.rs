// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Volume tools execute in place; fake backends never touch user disks.
use super::*;
use arke_platform::disk_tools::{Action, Volume};

fn shown(cx: &mut VisualTestContext, text: &str) -> bool {
    super::screen::connect(cx);
    super::screen::Screen::read(cx).find(text).is_some()
}

fn wait_done(cx: &mut VisualTestContext) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if cx.debug_bounds("disk-working").is_none() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "native disk controls stayed busy"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn show_tools(cx: &mut VisualTestContext) {
    super::properties_window::click(cx, "props-tab-tools");
    wait_done(cx);
}

fn fixture_root() -> &'static str {
    if cfg!(windows) { r"C:\" } else { "/" }
}

fn fixture() -> std::sync::Arc<crate::tests::FakeShell> {
    use std::sync::Arc;
    Arc::new(crate::tests::FakeShell {
        disk_tools: Some(false),
        native_disk: parking_lot::Mutex::new(Some(Volume {
            id: "owned-device".into(),
            identity: "owned-uuid".into(),
            name: "Fixture".into(),
            file_system: "APFS".into(),
            mount_point: Some(fixture_root().into()),
            actions: vec![Action::Unmount, Action::Check],
            details: arke_platform::disk_tools::Details {
                capacity: Some(1000),
                space: arke_platform::disk_tools::SpaceUsage::shared(1000, 300, 400),
                device: Some("owned-device".into()),
                ..arke_platform::disk_tools::Details::default()
            },
        })),
        ..crate::tests::FakeShell::default()
    })
}

#[gpui::test]
fn native_disk_controls_require_confirmation_keep_identity_and_report_failures(
    cx: &mut gpui::TestAppContext,
) {
    use crate::tests::properties_window::{click, props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    show_tools(cx);
    assert!(cx.debug_bounds("disk-unmount").is_some());
    assert!(cx.debug_bounds("disk-repair").is_none());
    click(cx, "disk-unmount");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(&t!("confirm.cancel"));
    cx.run_until_parked();
    assert!(shell.native_disk_actions.lock().is_empty());
    click(cx, "disk-unmount");
    cx.simulate_prompt_answer(&t!("disk.unmount"));
    wait_done(cx);
    assert!(cx.debug_bounds("disk-mount").is_some());
    assert!(cx.debug_bounds("disk-repair").is_some());
    assert_eq!(
        shell.native_disk.lock().as_ref().unwrap().identity,
        "owned-uuid"
    );
    shell
        .native_disk_fail
        .store(true, std::sync::atomic::Ordering::Relaxed);
    click(cx, "disk-repair");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(&t!("disk.repair"));
    wait_done(cx);
    assert!(shown(cx, t!("disk.inconsistent").as_ref()));
    assert!(
        cx.debug_bounds("disk-mount").is_some(),
        "a repair failure must keep the remount path"
    );
    click(cx, "disk-refresh");
    wait_done(cx);
    assert!(cx.debug_bounds("disk-mount").is_some());
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 1);
    click(cx, "disk-system-manager");
    wait_done(cx);
    assert_eq!(
        shell
            .native_managers
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[gpui::test]
fn a_pending_native_operation_blocks_duplicate_activation_and_closing(
    cx: &mut gpui::TestAppContext,
) {
    use crate::tests::properties_window::{click, props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    let (release, gate) = flume::bounded(1);
    *shell.native_disk_gate.lock() = Some(gate);
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    show_tools(cx);
    click(cx, "disk-check");
    let deadline = Instant::now() + Duration::from_secs(5);
    while shell.native_disk_actions.lock().is_empty() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    click(cx, "disk-check");
    click(cx, "props-tab-general");
    cx.dispatch_action(crate::properties::CloseProperties);
    assert!(cx.debug_bounds("disk-working").is_some());
    assert_eq!(shell.native_disk_actions.lock().len(), 1);
    release.send(()).unwrap();
    wait_done(cx);
}

#[gpui::test]
fn volume_tools_execute_in_place_without_intermediate_windows(cx: &mut TestAppContext) {
    use super::properties_window::{click, props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 0);
    assert!(cx.debug_bounds("disk-check").is_none());
    let before = cx.update(|window, _| window.bounds().size);
    let windows = cx.windows().len();
    show_tools(cx);
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 1);
    assert_eq!(cx.update(|window, _| window.bounds().size), before);
    assert!(cx.debug_bounds("disk-check").is_some());
    assert!(cx.debug_bounds("disk-repair").is_none());
    assert!(cx.debug_bounds("disk-open").is_none());
    click(cx, "disk-check");
    wait_done(cx);
    assert_eq!(*shell.native_disk_actions.lock(), [Action::Check]);
    assert!(shown(cx, t!("disk.done").as_ref()));
    click(cx, "disk-system-manager");
    wait_done(cx);
    assert_eq!(shell.native_managers.load(Ordering::Relaxed), 1);
    assert_eq!(
        cx.windows().len(),
        windows,
        "native actions add no ArkeX windows"
    );
    click(cx, "props-tab-general");
    assert!(cx.debug_bounds("disk-check").is_none());
    assert!(cx.debug_bounds("props-col-left").is_some());
}

#[gpui::test]
fn ordinary_file_properties_do_not_show_volume_tools(cx: &mut TestAppContext) {
    use super::properties_window::{props, ready};
    let fs = FakeFs::new();
    let root = PathBuf::from(fixture_root()).join("fixture");
    fs.insert_many(&root, 1);
    let shell = fixture();
    let (view, cx) = props(cx, &fs, &shell, &[(root.to_str().unwrap(), true)]);
    ready(cx, &view);
    assert!(cx.debug_bounds("props-tab-tools").is_none());
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 0);
}

#[gpui::test]
fn property_tool_tabs_follow_arrow_keys_without_losing_focus(cx: &mut TestAppContext) {
    use super::properties_window::{click, props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    click(cx, "props-tab-general");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "right right right"
    } else {
        "right"
    });
    cx.run_until_parked();
    wait_done(cx);
    assert!(cx.debug_bounds("disk-check").is_some());
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(cx.debug_bounds("disk-check").is_none());
    #[cfg(target_os = "macos")]
    {
        let screen = super::properties_window::read(cx);
        let selected = screen
            .with_role("Tab")
            .find(|tab| tab.selected() == Some(true))
            .unwrap();
        assert_eq!(selected.label(), "Space");
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("props-col-left").is_some());
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 1);
}

#[gpui::test]
fn changing_tabs_cannot_retarget_a_replaced_volume(cx: &mut TestAppContext) {
    use super::properties_window::{click, props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    show_tools(cx);
    click(cx, "props-tab-general");
    shell.native_disk.lock().as_mut().unwrap().identity = "replacement-uuid".into();
    show_tools(cx);
    assert!(shown(cx, t!("disk.changed").as_ref()));
    click(cx, "disk-check");
    assert!(shell.native_disk_actions.lock().is_empty());
    click(cx, "disk-refresh");
    wait_done(cx);
    assert_eq!(
        shell.native_disk_reads.load(Ordering::Relaxed),
        1,
        "refresh keeps the original identity instead of resolving the mount path again"
    );
    assert!(shown(cx, t!("disk.changed").as_ref()));
}

#[gpui::test]
fn volume_information_uses_generic_filesystems_and_omits_unavailable_native_facts(
    cx: &mut TestAppContext,
) {
    use super::properties_window::{click, props, ready};
    use arke_platform::disk_tools::{Details, Snapshot, SpaceUsage};
    let fs = FakeFs::new();
    let shell = fixture();
    {
        let mut snapshot = shell.native_disk.lock();
        let volume = snapshot.as_mut().unwrap();
        volume.file_system = "EXFAT".into();
        volume.details = Details {
            capacity: Some(1000),
            space: SpaceUsage::filesystem(1000, 400),
            ..Details::default()
        };
        drop(snapshot);
    }
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    show_tools(cx);
    assert!(shown(cx, &format!("{}, EXFAT", t!("props.file_system"))));
    let has_fact = |cx: &mut VisualTestContext, label: &str| {
        super::screen::connect(cx);
        super::screen::Screen::read(cx)
            .nodes()
            .any(|n| n.label().starts_with(label))
    };
    assert!(!has_fact(cx, t!("disk.other_space").as_ref()));
    assert!(!has_fact(cx, t!("disk.snapshot_name").as_ref()));
    assert!(has_fact(cx, t!("props.used").as_ref()));
    assert!(!has_fact(cx, t!("disk.volume_used").as_ref()));
    {
        let mut snapshot = shell.native_disk.lock();
        let volume = snapshot.as_mut().unwrap();
        volume.file_system = "NTFS".into();
        volume.details.space = None;
        volume.details.read_only = Some(true);
        volume.actions.clear();
        drop(snapshot);
    }
    click(cx, "disk-refresh");
    wait_done(cx);
    assert!(shown(cx, &format!("{}, NTFS", t!("props.file_system"))));
    assert!(cx.debug_bounds("disk-check").is_none());
    assert!(has_fact(cx, t!("disk.access").as_ref()));
    assert!(!has_fact(cx, t!("disk.encryption").as_ref()));
    {
        let mut snapshot = shell.native_disk.lock();
        let volume = snapshot.as_mut().unwrap();
        volume.file_system = "APFS".into();
        volume.details.space = SpaceUsage::shared(1000, 300, 400);
        volume.details.snapshot = Some(Snapshot {
            name: "Owned snapshot".into(),
            uuid: "owned-uuid".into(),
        });
        drop(snapshot);
    }
    click(cx, "disk-refresh");
    wait_done(cx);
    assert!(has_fact(cx, t!("disk.other_space").as_ref()));
    assert!(has_fact(cx, t!("disk.snapshot_used").as_ref()));
    assert!(!has_fact(cx, t!("disk.volume_used").as_ref()));
    assert!(shown(
        cx,
        &format!("{}, owned-uuid", t!("disk.snapshot_uuid"))
    ));
    shell.native_disk.lock().as_mut().unwrap().details.snapshot = None;
    click(cx, "disk-refresh");
    wait_done(cx);
    assert!(has_fact(cx, t!("disk.volume_used").as_ref()));
    assert!(!has_fact(cx, t!("disk.snapshot_used").as_ref()));
}

#[gpui::test]
fn unsupported_volume_keeps_general_properties_without_disk_tools(cx: &mut TestAppContext) {
    use super::properties_window::{props, ready};
    let fs = FakeFs::new();
    let shell = fixture();
    shell.native_disk.lock().as_mut().unwrap().actions.clear();
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    assert!(cx.debug_bounds("props-tab-tools").is_none());
    assert!(cx.debug_bounds("props-col-left").is_some());
    assert_eq!(shell.native_disk_reads.load(Ordering::Relaxed), 0);
}
