// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::network::{field_text, press, type_in};
use super::screen::Screen;
use super::*;
use crate::net_dialog::NetDialogKind;
use arke_core::remote::RemoteUrl;

#[gpui::test]
fn smb_connection_uses_remote_fields_and_session_credentials(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/fixture", Vec::new());
    let shell = Arc::new(FakeShell {
        smb_client: true,
        ..Default::default()
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, "/fixture");
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec!['Z'] }, None, window, cx);
        });
    });
    press(cx, &t!("net.proto_smb_client"));
    assert_eq!(field_text(cx, &t!("net.port")).as_deref(), Some("445"));
    assert!(Screen::read(cx).find(&t!("net.remember")).is_none());
    assert!(Screen::read(cx).find(&t!("net.use_system")).is_none());
    type_in(cx, &t!("net.host"), "nas");
    type_in(cx, &t!("net.user"), r"DOMAIN\alice");
    type_in(cx, &t!("net.remote_path"), "/Share/100% done");
    let dialog = ws.update(cx, |ws, _| ws.net_dialog_for_test()).unwrap();
    dialog.read_with(cx, |dialog, cx| {
        let url = dialog.remote_url_for_test(cx).unwrap();
        assert_eq!(url.user.as_deref(), Some(r"DOMAIN\alice"));
        assert_eq!(url.path, "/Share/100% done");
        assert_eq!(RemoteUrl::from_path(&url.to_path()), Some(url));
    });
}

#[gpui::test]
fn smb_titles_and_api_selection_preserve_literal_names(cx: &mut TestAppContext) {
    let root = RemoteUrl::parse_input("smb://u@nas/Share/資料").unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(
        root.to_path(),
        vec![file("report%20draft.txt", 1), file("report draft.txt", 1)],
    );
    let (ws, cx) = setup_workspace(cx, fs, &root.to_string());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "SMB folder", loaded(&root.to_string()));
    assert_eq!(
        view.read_with(cx, |v, _| v.folder_title().to_string()),
        "資料"
    );
    for name in ["report%20draft.txt", "report draft.txt"] {
        view.update(cx, |v, cx| {
            v.select_in_folder(&root.to_path(), vec![Arc::from(name)], cx)
        });
        let window = ws.update(cx, |ws, cx| ws.api_state_for_test(cx));
        let state = crate::api::state_json(
            &crate::api::Snapshot {
                windows: vec![Arc::new(window)],
            },
            true,
        );
        assert_eq!(
            state["windows"][0]["tabs"][0]["panes"][0]["selection"],
            serde_json::json!([root.child(name).unwrap().to_string()])
        );
    }
}

#[gpui::test]
#[ignore = "requires an owned loopback SMB fixture configured by ARKE_TEST_SMB"]
fn smb_dialog_browses_and_renames_a_real_share(cx: &mut TestAppContext) {
    let base = RemoteUrl::parse_input(&std::env::var("ARKE_TEST_SMB").unwrap()).unwrap();
    assert!(base.host.parse::<std::net::IpAddr>().unwrap().is_loopback());
    let cache = tempfile::Builder::new()
        .prefix("arke-smb-ui-")
        .tempdir()
        .unwrap();
    let root = base.join(cache.path().file_name().unwrap().to_str().unwrap());
    let remotes = arke_remote::Remotes::new(arke_remote::RemotesConfig {
        known_hosts: None,
        cache_dir: cache.path().join("cache"),
        secrets: Arc::new(arke_remote::creds::NoSecrets),
        transport: crate::platform::sys::webdav_transport().unwrap(),
        portable: Arc::new(arke_remote::mtp::NoDevices),
    });
    let (hub, fixture) = (Arc::clone(&remotes), root.clone());
    std::thread::spawn(move || {
        hub.sign_in(
            &base,
            Some(std::env::var("ARKE_TEST_SMB_PASSWORD").unwrap()),
            false,
        )
        .unwrap();
        hub.mkdir(&fixture).unwrap();
        hub.create_empty(&fixture.join("report%20 #.txt")).unwrap();
    })
    .join()
    .unwrap();
    let fs = FakeFs::new();
    fs.insert_dir("/fixture", Vec::new());
    let services = Services {
        fs: Arc::new(arke_remote::RoutingFs::new(fs, Arc::clone(&remotes))),
        shell: Arc::new(crate::remote_shell::RemoteShell::new(
            Arc::new(FakeShell {
                smb_client: true,
                ..Default::default()
            }),
            Arc::clone(&remotes),
        )),
        remotes: Arc::clone(&remotes),
    };
    let (ws, cx) = setup_workspace_services(cx, services, "/fixture".into());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "local folder", loaded("/fixture"));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(
                NetDialogKind::Map {
                    letters: Vec::new(),
                },
                None,
                window,
                cx,
            );
        });
    });
    press(cx, &t!("net.proto_smb_client"));
    type_in(cx, &t!("net.host"), &root.to_string());
    type_in(
        cx,
        &t!("net.password"),
        &std::env::var("ARKE_TEST_SMB_PASSWORD").unwrap(),
    );
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "SMB folder", loaded(&root.to_string()));
    assert_eq!(view.update(cx, |v, _| names(v)), ["report%20 #.txt"]);
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.dispatch_action(crate::explorer::RenameFile);
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input("renamed%20 #.txt");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "SMB rename", |v| {
        names(v) == ["renamed%20 #.txt"]
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none());
    std::thread::spawn(move || {
        assert!(remotes.stat(&root.join("renamed%20 #.txt")).is_ok());
        remotes.delete(&root, &arke_remote::NoProgress).unwrap();
    })
    .join()
    .unwrap();
}

#[test]
#[ignore = "requires an owned loopback SMB fixture configured by ARKE_TEST_SMB"]
fn smb_cross_share_move_copies_before_deleting_and_keeps_failed_sources() {
    let base = RemoteUrl::parse_input(&std::env::var("ARKE_TEST_SMB").unwrap()).unwrap();
    assert!(base.host.parse::<std::net::IpAddr>().unwrap().is_loopback());
    let cache = tempfile::Builder::new()
        .prefix("arke-smb-move-")
        .tempdir()
        .unwrap();
    let remotes = arke_remote::Remotes::new(arke_remote::RemotesConfig {
        known_hosts: None,
        cache_dir: cache.path().join("cache"),
        secrets: Arc::new(arke_remote::creds::NoSecrets),
        transport: crate::platform::sys::webdav_transport().unwrap(),
        portable: Arc::new(arke_remote::mtp::NoDevices),
    });
    remotes
        .sign_in(
            &base,
            Some(std::env::var("ARKE_TEST_SMB_PASSWORD").unwrap()),
            false,
        )
        .unwrap();
    let name = cache.path().file_name().unwrap().to_str().unwrap();
    let source_dir = base.join(name);
    let target_dir = base.with_path("/Other").join(name);
    remotes.mkdir(&source_dir).unwrap();
    remotes.mkdir(&target_dir).unwrap();
    let source = source_dir.join("report% #.txt");
    let bytes = b"confirmed SMB destination contents";
    remotes
        .upload_file(
            Path::new("fixture"),
            &source,
            &mut bytes.as_slice(),
            bytes.len() as u64,
            &arke_remote::NoProgress,
        )
        .unwrap();
    let shell =
        crate::remote_shell::RemoteShell::new(Arc::new(FakeShell::default()), Arc::clone(&remotes));
    assert!(
        shell
            .file_op(
                &FileOp::Move {
                    sources: vec![source.to_path()],
                    dest: target_dir.to_path()
                },
                None
            )
            .is_ok()
    );
    assert!(matches!(
        remotes.stat(&source),
        Err(arke_remote::RemoteError::NotFound)
    ));
    let moved = target_dir.join("report% #.txt");
    assert_eq!(remotes.read_head(&moved, 1024).unwrap(), bytes);
    let readonly = base.with_path("/ReadOnly");
    assert!(
        shell
            .file_op(
                &FileOp::Move {
                    sources: vec![moved.to_path()],
                    dest: readonly.to_path()
                },
                None
            )
            .is_err()
    );
    assert_eq!(remotes.read_head(&moved, 1024).unwrap(), bytes);
    let absent = remotes.stat(&readonly.join("report% #.txt"));
    assert!(
        matches!(absent, Err(arke_remote::RemoteError::NotFound)),
        "{absent:?}"
    );
    remotes
        .delete(&source_dir, &arke_remote::NoProgress)
        .unwrap();
    remotes
        .delete(&target_dir, &arke_remote::NoProgress)
        .unwrap();
}
