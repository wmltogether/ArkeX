// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

#[test]
fn metadata_distinguishes_links_and_keeps_remote_properties() {
    let mut ordinary = FileInfo::default();
    ordinary.size = 7;
    ordinary.attributes = smb2::FileAttributes(smb2::FileAttributes::HIDDEN);
    ordinary.modified = smb2::pack::FileTime::from_system_time(
        std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(100),
    );
    let entry = file_entry("ordinary.lnk", ordinary);
    assert_eq!(entry.kind, EntryKind::File);
    assert_eq!(entry.size, 7);
    assert!(entry.is_hidden());
    assert!(entry.modified.is_some());
    let mut link = FileInfo::default();
    link.is_directory = true;
    link.reparse_tag = Some(smb2::ReparseTag::MOUNT_POINT);
    assert_eq!(
        file_entry("junction", link).kind,
        EntryKind::Link { is_dir: true }
    );
    let mut lookalike = FileInfo::default();
    lookalike.is_directory = true;
    assert_eq!(file_entry("junction", lookalike).kind, EntryKind::Dir);
}

#[test]
fn authentication_denial_collisions_and_disconnects_remain_distinct() {
    use smb2::types::{Command, status::NtStatus};
    let url = RemoteUrl::parse_input("smb://u@host/Share").unwrap();
    let protocol = |status| smb2::Error::Protocol {
        status,
        command: Command::Create,
    };
    assert!(matches!(
        describe(protocol(NtStatus::ACCESS_DENIED), &url),
        RemoteError::Denied
    ));
    assert!(matches!(
        describe(protocol(NtStatus::OBJECT_NAME_COLLISION), &url),
        RemoteError::Exists
    ));
    assert!(matches!(
        describe(protocol(NtStatus::OBJECT_NAME_NOT_FOUND), &url),
        RemoteError::NotFound
    ));
    assert!(matches!(
        describe(
            smb2::Error::GuestSessionRefused {
                username: "u".into(),
                anonymous: false
            },
            &url
        ),
        RemoteError::LoginFailed
    ));
    assert!(matches!(
        describe(smb2::Error::Timeout, &url),
        RemoteError::Timeout
    ));
    assert!(matches!(
        describe(smb2::Error::Disconnected, &url),
        RemoteError::Lost
    ));
}

#[tokio::test]
async fn no_implicit_guest_login_or_share_root_mutation() {
    let url = RemoteUrl::parse_input("smb://host.invalid/Share").unwrap();
    assert!(matches!(
        SmbConn::connect(&url, None).await,
        Err(RemoteError::NeedsLogin)
    ));
    let mut empty_account = url.clone();
    empty_account.user = Some("DOMAIN\\".into());
    assert!(matches!(
        SmbConn::connect(&empty_account, None).await,
        Err(RemoteError::NeedsLogin)
    ));
    assert!(matches!(item_path(&url), Err(RemoteError::Denied)));
    assert!(matches!(
        item_path(&url.with_path("/")),
        Err(RemoteError::Denied)
    ));
    let file = url.join("folder/file.txt");
    assert_eq!(item_path(&file).unwrap(), ("Share", "folder/file.txt"));
    assert_eq!(account(r"DOMAIN\u"), ("DOMAIN", "u"));
    assert_eq!(account("Guest"), ("", "Guest"));
}
