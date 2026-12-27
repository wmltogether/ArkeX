// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

#[test]
fn photo_scope_rejects_traversal_and_other_afc_services() {
    assert_eq!(
        parts("/DCIM/100APPLE/image.JPG").unwrap(),
        ["DCIM", "100APPLE", "image.JPG"]
    );
    assert!(parts("/").unwrap().is_empty());
    for path in [
        "/PhotoData",
        "/DCIM/../PhotoData",
        "/DCIM/./a.jpg",
        "/DCIM/a\\b.jpg",
        "/DCIM/a\0.jpg",
    ] {
        assert!(matches!(parts(path), Err(RemoteError::Denied)), "{path:?}");
    }
}

#[test]
fn afc_identity_is_stable_and_separate_from_mtp() {
    assert!(owns(&key("device-a")));
    assert_ne!(key("device-a"), key("device-b"));
    assert_eq!(key("device-a"), key("DEVICE-A"));
    assert!(!owns("samsung-android-123456"));
}

#[test]
fn afc_metadata_rejects_links_and_preserves_wire_time() {
    let mut values = HashMap::from([
        ("st_ifmt".into(), "S_IFREG".into()),
        ("st_size".into(), "43".into()),
        ("st_mtime".into(), "1700000000000000000".into()),
    ]);
    let info = Metadata::parse(&values).unwrap();
    assert_eq!(info.size, 43);
    assert_eq!(
        info.modified,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
    values.insert("st_link_target".into(), "/PhotoData".into());
    assert!(matches!(Metadata::parse(&values), Err(RemoteError::Denied)));
    values.remove("st_link_target");
    values.insert("st_ifmt".into(), "S_IFLNK".into());
    assert!(matches!(Metadata::parse(&values), Err(RemoteError::Denied)));
}

#[test]
fn iphone_mutations_are_refused_without_opening_a_device() {
    let adapter = Iphone::default();
    assert!(matches!(
        adapter.create_folder("absent", "/DCIM/new"),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        adapter
            .write(
                "absent",
                "/DCIM/a.jpg",
                &mut io::empty(),
                arke_remote::mtp::NewFile {
                    len: 0,
                    modified: None,
                },
                &NoProgress,
            )
            .map_err(|failure| failure.error),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        adapter.rename("absent", "/DCIM/a.jpg", "/DCIM/b.jpg"),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        adapter.delete("absent", "/DCIM/a.jpg"),
        Err(RemoteError::ReadOnly)
    ));
}

use idevice::afc::opcode::AfcOpcode;
use idevice::afc::packet::{AfcPacket, AfcPacketHeader};
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

#[derive(Default)]
struct Stats {
    opened: usize,
    closed: usize,
    bytes: usize,
    reads: usize,
}

struct Fixture {
    client: AfcClient,
    stats: Arc<Mutex<Stats>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    #[expect(
        clippy::too_many_lines,
        reason = "one owned fake peer handles the read-only AFC state machine"
    )]
    fn new(bytes: Vec<u8>, truncate: bool, stall: bool) -> Self {
        let (client, mut server) = tokio::io::duplex(CHUNK * 2);
        let stats = Arc::new(Mutex::new(Stats::default()));
        let stats_server = Arc::clone(&stats);
        let task = tokio::spawn(async move {
            let mut offset = 0;
            loop {
                let mut header = [0; 40];
                if server.read_exact(&mut header).await.is_err() {
                    break;
                }
                let number = |at| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
                assert_eq!(number(0), idevice::afc::MAGIC);
                let len = usize::try_from(number(8) - 40).unwrap();
                let mut args = vec![0; len];
                server.read_exact(&mut args).await.unwrap();
                let operation = AfcOpcode::try_from(number(32)).unwrap();
                let mut header_payload = Vec::new();
                let mut payload = Vec::new();
                let path = String::from_utf8_lossy(&args)
                    .trim_end_matches('\0')
                    .to_owned();
                let mut response = AfcOpcode::Data;
                match operation {
                    AfcOpcode::ReadDir => {
                        payload = if path == "/DCIM" {
                            b".\0..\0album\0".to_vec()
                        } else {
                            b".\0..\0photo.jpg\0clip.mov\0meta.AAE\0link.jpg\0".to_vec()
                        };
                    }
                    AfcOpcode::GetFileInfo => {
                        let kind = if path.ends_with("link.jpg") {
                            "S_IFLNK"
                        } else if matches!(path.as_str(), "/DCIM" | "/DCIM/album") {
                            "S_IFDIR"
                        } else {
                            "S_IFREG"
                        };
                        payload = format!(
                            "st_ifmt\0{kind}\0st_size\0{}\0st_mtime\0{}\0",
                            bytes.len(),
                            1_700_000_000_000_000_000_u64
                        )
                        .into_bytes();
                    }
                    AfcOpcode::FileOpen => {
                        assert_eq!(
                            u64::from_le_bytes(args[..8].try_into().unwrap()),
                            AfcFopenMode::RdOnly as u64
                        );
                        stats_server.lock().opened += 1;
                        offset = 0;
                        response = AfcOpcode::FileOpenRes;
                        header_payload = 1_u64.to_le_bytes().to_vec();
                    }
                    AfcOpcode::Read => {
                        if stall {
                            std::future::pending::<()>().await;
                        }
                        let len =
                            usize::try_from(u64::from_le_bytes(args[8..16].try_into().unwrap()))
                                .unwrap();
                        let end =
                            (offset + len).min(bytes.len().saturating_sub(usize::from(truncate)));
                        payload.extend_from_slice(&bytes[offset..end]);
                        offset = end;
                        let mut stats = stats_server.lock();
                        stats.bytes += payload.len();
                        stats.reads += 1;
                    }
                    AfcOpcode::FileClose => {
                        stats_server.lock().closed += 1;
                        response = AfcOpcode::Status;
                        header_payload = 0_u64.to_le_bytes().to_vec();
                    }
                    other => panic!("Unexpected mutation or AFC operation: {other:?}"),
                }
                let packet = AfcPacket {
                    header: AfcPacketHeader {
                        magic: idevice::afc::MAGIC,
                        entire_len: 40 + (header_payload.len() + payload.len()) as u64,
                        header_payload_len: 40 + header_payload.len() as u64,
                        packet_num: number(24),
                        operation: response,
                    },
                    header_payload,
                    payload,
                };
                if server.write_all(&packet.serialize()).await.is_err() {
                    break;
                }
            }
        });
        Self {
            client: AfcClient::new(idevice::Idevice::new(
                Box::new(client),
                "ArkeX-owned-fixture",
            )),
            stats,
            server: task,
        }
    }
}

#[tokio::test]
async fn afc_listing_exposes_only_direct_photos_and_folders() {
    let mut fixture = Fixture::new(vec![42; 100], false, false);
    assert_eq!(
        listing(&mut fixture.client, "/").await.unwrap(),
        [folder("DCIM")]
    );
    let list = listing(&mut fixture.client, "/DCIM/album").await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "photo.jpg");
    assert_eq!(fixture.stats.lock().opened, 0);
    assert!(matches!(
        metadata(&mut fixture.client, "/DCIM/album/link.jpg").await,
        Err(RemoteError::Denied)
    ));
}

#[tokio::test]
async fn afc_prefix_budget_does_not_download_the_original() {
    let mut fixture = Fixture::new(vec![42; CHUNK * 3], false, false);
    let mut out = Vec::new();
    assert_eq!(
        copy(
            &mut fixture.client,
            "/DCIM/album/photo.jpg",
            &mut out,
            32,
            true,
            &NoProgress
        )
        .await
        .unwrap(),
        32
    );
    assert_eq!(out, [42; 32]);
    let stats = fixture.stats.lock();
    assert_eq!((stats.bytes, stats.opened, stats.closed), (32, 1, 1));
}

#[tokio::test]
async fn afc_read_budget_refuses_before_open_or_output() {
    let mut fixture = Fixture::new(vec![42; 100], false, false);
    let mut out = Vec::new();
    assert!(matches!(
        copy(
            &mut fixture.client,
            "/DCIM/album/photo.jpg",
            &mut out,
            32,
            false,
            &NoProgress
        )
        .await,
        Err(RemoteError::TooLarge)
    ));
    assert!(out.is_empty());
    assert_eq!(fixture.stats.lock().opened, 0);
}

#[tokio::test]
async fn afc_read_closes_handles_and_reports_exact_bytes_or_early_eof() {
    for truncated in [false, true] {
        let bytes = vec![42; CHUNK + 17];
        let mut fixture = Fixture::new(bytes.clone(), truncated, false);
        let mut out = Vec::new();
        let result = copy(
            &mut fixture.client,
            "/DCIM/album/photo.jpg",
            &mut out,
            bytes.len() as u64,
            false,
            &NoProgress,
        )
        .await;
        if truncated {
            assert!(
                matches!(result, Err(RemoteError::Local(e)) if e.kind() == io::ErrorKind::UnexpectedEof)
            );
        } else {
            assert_eq!(result.unwrap(), bytes.len() as u64);
            assert_eq!(out, bytes);
        }
        assert_eq!(fixture.stats.lock().closed, 1);
    }
}

#[tokio::test]
async fn cancelling_a_stalled_afc_read_drops_the_pending_request() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Sink(AtomicBool);
    impl TransferSink for Sink {
        fn cancelled(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
        fn add_bytes(&self, _: u64) {}
    }
    let sink = Arc::new(Sink(AtomicBool::new(false)));
    let cancel = Arc::clone(&sink);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        cancel.0.store(true, Ordering::Relaxed);
    });
    let mut fixture = Fixture::new(vec![42; 100], false, true);
    let mut out = Vec::new();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        cancellable(
            copy(
                &mut fixture.client,
                "/DCIM/album/photo.jpg",
                &mut out,
                100,
                false,
                sink.as_ref(),
            ),
            sink.as_ref(),
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(RemoteError::Cancelled)));
    assert!(out.is_empty());
}

#[test]
fn afc_refusals_preserve_expected_access_and_transport_errors() {
    assert!(matches!(
        error(IdeviceError::InvalidHostID),
        RemoteError::IPhonePhotosRestricted
    ));
    assert!(matches!(
        error(AfcError::ObjectNotFound.into()),
        RemoteError::NotFound
    ));
    assert!(matches!(
        error(AfcError::OpTimeout.into()),
        RemoteError::Timeout
    ));
    assert!(matches!(
        error(IdeviceError::DeviceNotFound),
        RemoteError::DeviceGone
    ));
}

#[test]
fn portable_facade_routes_iphone_mutations_to_read_only_afc() {
    let devices = crate::macos::portable::Devices::new();
    let host = key("owned-device");
    assert!(matches!(
        devices.create_folder(&host, "/DCIM/new"),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        devices
            .write(
                &host,
                "/DCIM/a.jpg",
                &mut io::empty(),
                arke_remote::mtp::NewFile {
                    len: 0,
                    modified: None,
                },
                &NoProgress,
            )
            .map_err(|failure| failure.error),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        devices.rename(&host, "/DCIM/a.jpg", "/DCIM/b.jpg"),
        Err(RemoteError::ReadOnly)
    ));
    assert!(matches!(
        devices.delete(&host, "/DCIM/a.jpg"),
        Err(RemoteError::ReadOnly)
    ));
    assert!(
        Iphone::default()
            .read_head(&host, "/DCIM/a.jpg", 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn iphone_identity_reports_afc_without_opening_mtp() {
    let host = key("owned-iphone");
    let devices = super::super::portable::Devices::new();
    assert_eq!(devices.scheme(&host), arke_core::remote::Scheme::Afc);
    assert_eq!(
        devices.scheme("owned-android"),
        arke_core::remote::Scheme::Mtp
    );
    let device = Device {
        scheme: devices.scheme(&host),
        key: host,
        name: "iPhone".into(),
    };
    assert!(device.location().to_string().starts_with("afc://"));
}

#[tokio::test]
async fn mux_notifications_follow_usb_attachments_and_ignore_network_duplicates() {
    let device = UsbmuxdDevice {
        udid: "owned-phone".into(),
        device_id: 17,
        connection_type: Connection::Usb,
    };
    let network = UsbmuxdDevice {
        udid: "owned-phone".into(),
        device_id: 18,
        connection_type: Connection::Network("127.0.0.1".parse().unwrap()),
    };
    let events = futures_lite::stream::iter([
        Ok(UsbmuxdListenEvent::Connected(device.clone())),
        Ok(UsbmuxdListenEvent::Connected(device)),
        Ok(UsbmuxdListenEvent::Connected(network)),
        Ok(UsbmuxdListenEvent::Disconnected(18)),
        Ok(UsbmuxdListenEvent::Disconnected(17)),
    ]);
    let (tx, rx) = flume::unbounded();
    assert!(matches!(
        forward_events(events, HashSet::new(), &tx).await,
        Err(RemoteError::Lost)
    ));
    assert_eq!(rx.len(), 2);
    assert!(matches!(rx.recv().unwrap(), crate::DriveEvent::Phones));
    assert!(matches!(rx.recv().unwrap(), crate::DriveEvent::Phones));
    drop(rx);
    assert!(
        forward_events(futures_lite::stream::pending(), HashSet::new(), &tx)
            .await
            .is_ok()
    );
}

#[test]
fn afc_operation_identity_rejects_a_replacement_before_opening_a_connection() {
    let device = UsbmuxdDevice {
        udid: "owned-phone".into(),
        device_id: 17,
        connection_type: Connection::Usb,
    };
    let host = key(&device.udid);
    let expected = (host.clone(), attachment_identity(&device));
    assert!(require_attachment(&host, Some(&expected), &device).is_ok());
    let replacement = UsbmuxdDevice {
        device_id: 18,
        ..device.clone()
    };
    assert!(matches!(
        require_attachment(&host, Some(&expected), &replacement),
        Err(RemoteError::DeviceGone)
    ));
    assert!(matches!(
        require_attachment("another-host", Some(&expected), &device),
        Err(RemoteError::DeviceGone)
    ));
    assert_ne!(
        attachment_identity(&device),
        attachment_identity(&replacement)
    );
}
