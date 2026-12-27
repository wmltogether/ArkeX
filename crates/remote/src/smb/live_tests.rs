// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Run only against an explicitly configured disposable loopback SMB server.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::remote::{RemoteUrl, Scheme};

use crate::{NoProgress, RemoteError, Remotes, RemotesConfig, TransferSink};

struct NoHttp;
impl crate::dav::Transport for NoHttp {
    fn send(
        &self,
        _: crate::dav::Request<'_>,
        _: &mut dyn std::io::Write,
        _: crate::dav::Progress<'_>,
    ) -> crate::RemoteResult<u16> {
        Err(RemoteError::Timeout)
    }
}

fn fixture(cache: &Path) -> (Arc<Remotes>, RemoteUrl) {
    let url = RemoteUrl::parse_input(&std::env::var("ARKE_TEST_SMB").unwrap()).unwrap();
    assert_eq!(url.scheme, Scheme::Smb);
    assert!(url.host.parse::<std::net::IpAddr>().unwrap().is_loopback());
    let hub = Remotes::new(RemotesConfig {
        known_hosts: None,
        cache_dir: cache.to_path_buf(),
        secrets: Arc::new(crate::creds::NoSecrets),
        transport: Arc::new(NoHttp),
        portable: Arc::new(crate::mtp::NoDevices),
    });
    let mut anonymous = url.clone();
    anonymous.user = None;
    assert!(matches!(hub.list(&anonymous), Err(RemoteError::NeedsLogin)));
    assert!(matches!(
        hub.sign_in(&url, Some("incorrect fixture password".into()), false),
        Err(RemoteError::LoginFailed)
    ));
    hub.sign_in(
        &url,
        Some(std::env::var("ARKE_TEST_SMB_PASSWORD").unwrap()),
        false,
    )
    .unwrap();
    (hub, url)
}

struct CancelAfterChunk(AtomicU64);
impl TransferSink for CancelAfterChunk {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed) > 0
    }
    fn add_bytes(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }
}

#[test]
#[ignore = "requires an owned loopback SMB fixture configured by ARKE_TEST_SMB"]
fn smb_streams_cancels_and_preserves_existing_data() {
    let temp = tempfile::Builder::new()
        .prefix("arke-smb-io-")
        .tempdir()
        .unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let file = dir.join("report.txt");
    let data: Vec<u8> = (0..(768 * 1024 + 17))
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    hub.upload_file(
        Path::new("fixture"),
        &file,
        &mut data.as_slice(),
        data.len() as u64,
        &NoProgress,
    )
    .unwrap();
    assert!(matches!(hub.create_empty(&file), Err(RemoteError::Exists)));
    assert_eq!(hub.read_head(&file, 17).unwrap(), data[..17]);
    let mut copy = Vec::new();
    hub.download_to(&file, &mut copy, &NoProgress).unwrap();
    assert_eq!(copy, data);
    let local = temp.path().join("existing.txt");
    std::fs::write(&local, b"keep existing").unwrap();
    assert!(matches!(
        hub.download_file(&file, &local, None, &CancelAfterChunk(AtomicU64::new(0))),
        Err(RemoteError::Cancelled)
    ));
    assert_eq!(std::fs::read(&local).unwrap(), b"keep existing");
    assert!(matches!(
        hub.upload_file(
            &local,
            &dir.join("cancelled.bin"),
            &mut data.as_slice(),
            data.len() as u64,
            &CancelAfterChunk(AtomicU64::new(0))
        ),
        Err(RemoteError::Cancelled)
    ));
    assert_eq!(hub.stat(&file).unwrap().size, data.len() as u64);
    let renamed = dir.join("renamed.txt");
    hub.rename(&file, &renamed).unwrap();
    hub.create_empty(&file).unwrap();
    assert!(matches!(
        hub.rename(&renamed, &file),
        Err(RemoteError::Exists)
    ));
    hub.disconnect(&base);
    assert_eq!(hub.stat(&renamed).unwrap().size, data.len() as u64);
    hub.delete(&dir, &NoProgress).unwrap();
    assert!(matches!(hub.stat(&dir), Err(RemoteError::NotFound)));
    assert!(matches!(
        hub.delete(&base, &NoProgress),
        Err(RemoteError::Denied)
    ));
}

#[test]
#[ignore = "requires an owned loopback SMB fixture configured by ARKE_TEST_SMB"]
fn smb_names_and_preview_cache_preserve_distinct_files() {
    let temp = tempfile::Builder::new()
        .prefix("arke-smb-names-")
        .tempdir()
        .unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let names = [
        "a:b",
        "a?b",
        r"a\b",
        "a%5Cb",
        "100%20 complete #&.txt",
        "報告.txt",
    ];
    for (index, name) in names.iter().enumerate() {
        let file = dir.child(name).unwrap();
        let bytes = vec![u8::try_from(index).unwrap(); 16];
        hub.upload_file(
            Path::new("fixture"),
            &file,
            &mut bytes.as_slice(),
            16,
            &NoProgress,
        )
        .unwrap();
        assert_eq!(std::fs::read(hub.fetch(&file, 32).unwrap()).unwrap(), bytes);
    }
    let entries = hub.list(&dir).unwrap();
    assert_eq!(entries.len(), names.len());
    for name in names {
        assert!(entries.iter().any(|entry| entry.name.as_ref() == name));
    }
    let other_share = base.with_path("/Other");
    assert!(matches!(
        hub.rename(&dir.join("a:b"), &other_share.join("no-cross-share-rename")),
        Err(RemoteError::Denied)
    ));
    assert_eq!(hub.stat(&dir.join("a:b")).unwrap().size, 16);
    hub.delete(&dir, &NoProgress).unwrap();
    hub.forget(&base);
    assert!(matches!(hub.stat(&base), Err(RemoteError::LoginFailed)));
}

#[test]
#[ignore = "requires tools/smb-fixture/run.py --faults"]
fn smb_fault_early_eof_keeps_existing_destination() {
    let temp = tempfile::tempdir().unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let file = dir.join("early-eof.bin");
    let data = vec![b'x'; 512 * 1024 + 17];
    hub.upload_file(
        Path::new("fixture"),
        &file,
        &mut data.as_slice(),
        data.len() as u64,
        &NoProgress,
    )
    .unwrap();
    let local = temp.path().join("existing.txt");
    std::fs::write(&local, b"keep existing").unwrap();
    assert!(matches!(
        hub.download_file(&file, &local, None, &NoProgress),
        Err(RemoteError::Lost)
    ));
    assert_eq!(std::fs::read(&local).unwrap(), b"keep existing");
    let new = temp.path().join("new.bin");
    assert!(matches!(
        hub.download_file(&file, &new, None, &NoProgress),
        Err(RemoteError::Lost)
    ));
    assert!(!new.exists());
    assert_eq!(hub.stat(&file).unwrap().size, data.len() as u64);
    hub.delete(&dir, &NoProgress).unwrap();
}

#[test]
#[ignore = "requires tools/smb-fixture/run.py --faults"]
fn smb_fault_stale_tree_recovers_on_next_listing() {
    let temp = tempfile::tempdir().unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let stale = dir.join("stale-listing");
    hub.mkdir(&stale).unwrap();
    assert!(matches!(hub.list(&stale), Err(RemoteError::Lost)));
    assert!(hub.list(&stale).unwrap().is_empty());
    assert!(hub.list(&stale).unwrap().is_empty());
    hub.delete(&dir, &NoProgress).unwrap();
}

#[test]
#[ignore = "requires tools/smb-fixture/run.py --faults"]
fn smb_fault_streams_recover_without_replaying_upload() {
    let temp = tempfile::tempdir().unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let data = vec![b'x'; 256 * 1024 + 17];
    let head = dir.join("stale-read-head.bin");
    let download = dir.join("stale-download.bin");
    for file in [&head, &download] {
        hub.upload_file(
            Path::new("fixture"),
            file,
            &mut data.as_slice(),
            data.len() as u64,
            &NoProgress,
        )
        .unwrap();
    }
    assert!(matches!(hub.read_head(&head, 16), Err(RemoteError::Lost)));
    assert_eq!(hub.read_head(&head, 16).unwrap(), data[..16]);
    let mut out = Vec::new();
    assert!(matches!(
        hub.download_to(&download, &mut out, &NoProgress),
        Err(RemoteError::Lost)
    ));
    assert!(out.is_empty());
    hub.download_to(&download, &mut out, &NoProgress).unwrap();
    assert_eq!(out, data);
    let upload = dir.join("stale-upload.bin");
    assert!(matches!(
        hub.upload_file(
            Path::new("fixture"),
            &upload,
            &mut data.as_slice(),
            data.len() as u64,
            &NoProgress
        ),
        Err(RemoteError::Lost)
    ));
    assert_eq!(hub.stat(&upload).unwrap().size, 0);
    assert!(matches!(
        hub.create_empty(&upload),
        Err(RemoteError::Exists)
    ));
    hub.delete(&dir, &NoProgress).unwrap();
}

#[test]
#[ignore = "requires tools/smb-fixture/run.py --faults"]
fn smb_fault_lost_rename_reply_is_not_replayed() {
    let temp = tempfile::tempdir().unwrap();
    let (hub, base) = fixture(temp.path());
    let dir = base.join(temp.path().file_name().unwrap().to_str().unwrap());
    hub.mkdir(&dir).unwrap();
    let source = dir.join("rename-lost-reply.txt");
    let target = dir.join("renamed.txt");
    hub.create_empty(&source).unwrap();
    assert!(matches!(
        hub.rename(&source, &target),
        Err(RemoteError::Lost)
    ));
    assert!(hub.stat(&target).is_ok());
    assert!(matches!(hub.stat(&source), Err(RemoteError::NotFound)));
    hub.delete(&dir, &NoProgress).unwrap();
}
