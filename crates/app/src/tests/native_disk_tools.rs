//! Native volume Properties controls use a fake backend and never operate on user disks.
use super::*;
use arke_platform::disk_tools::{Action, Volume};

fn wait_done(cx: &mut VisualTestContext) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if !super::properties_window::texts(cx)
            .iter()
            .any(|text| text == t!("disk.working").as_ref())
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "native disk controls stayed busy"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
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
    assert!(
        crate::tests::properties_window::texts(cx)
            .iter()
            .any(|text| text.contains(t!("disk.inconsistent").as_ref()))
    );
    assert!(
        cx.debug_bounds("disk-mount").is_some(),
        "a repair failure must keep the remount path"
    );
    click(cx, "disk-manager");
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
    use crate::tests::properties_window::{click, props, ready, wait_for};
    let fs = FakeFs::new();
    let shell = fixture();
    let (release, gate) = flume::bounded(1);
    *shell.native_disk_gate.lock() = Some(gate);
    let (view, cx) = props(cx, &fs, &shell, &[(fixture_root(), true)]);
    ready(cx, &view);
    click(cx, "disk-check");
    wait_for(cx, &view, "check running", |_| {
        !shell.native_disk_actions.lock().is_empty()
    });
    click(cx, "disk-check");
    cx.dispatch_action(crate::properties::CloseProperties);
    assert!(
        super::properties_window::texts(cx)
            .iter()
            .any(|text| text == t!("disk.working").as_ref())
    );
    assert_eq!(shell.native_disk_actions.lock().len(), 1);
    release.send(()).unwrap();
    wait_done(cx);
}
