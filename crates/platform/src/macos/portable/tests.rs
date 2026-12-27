// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::cell::Cell;
use std::path::Path;

use mtp_rs::virtual_device::{VirtualDeviceConfig, VirtualStorageConfig};

use super::*;

struct Fixture {
    device: MtpDevice,
    root: tempfile::TempDir,
}

impl Fixture {
    fn new(configure: impl FnOnce(&Path, &mut VirtualDeviceConfig)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut config = VirtualDeviceConfig {
            serial: root.path().to_string_lossy().into_owned(),
            storages: vec![VirtualStorageConfig {
                description: "Internal".into(),
                capacity: 64 * 1024 * 1024,
                backing_dir: root.path().to_owned(),
                read_only: true,
            }],
            ..Default::default()
        };
        configure(root.path(), &mut config);
        let device = future::block_on(MtpDevice::builder().open_virtual(config)).unwrap();
        Self { device, root }
    }
}

#[derive(Default)]
struct Progress {
    bytes: Cell<u64>,
    cancel_after: Option<u64>,
}

#[test]
fn prefix_reads_do_not_treat_the_prefix_budget_as_the_whole_file_limit() {
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("image.png"), [42; 8192]).unwrap();
    });
    future::block_on(async {
        let mut bytes = Vec::new();
        let read = read_range_with_proxy(
            &fixture.device,
            "/Internal/image.png",
            &mut bytes,
            32,
            &Progress::default(),
            None,
            ByteRange::Range { offset: 0, len: 32 },
        )
        .await
        .unwrap();
        assert_eq!(read, 32);
        assert_eq!(bytes, [42; 32]);
        bytes.clear();
        assert!(matches!(
            super::read(
                &fixture.device,
                "/Internal/image.png",
                &mut bytes,
                32,
                &Progress::default()
            )
            .await,
            Err(RemoteError::TooLarge)
        ));
        assert!(bytes.is_empty());
    });
}

#[test]
fn case_only_and_noop_renames_preserve_the_object_and_other_collisions() {
    let fixture = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::write(root.join("Report.txt"), b"report").unwrap();
        std::fs::write(root.join("other.txt"), b"other").unwrap();
    });
    future::block_on(async {
        mutations::rename(
            &fixture.device,
            "/Internal/Report.txt",
            "/Internal/Report.txt",
        )
        .await
        .unwrap();
        mutations::rename(
            &fixture.device,
            "/Internal/Report.txt",
            "/Internal/report.TXT",
        )
        .await
        .unwrap();
        assert!(matches!(
            mutations::rename(
                &fixture.device,
                "/Internal/report.TXT",
                "/Internal/OTHER.TXT"
            )
            .await,
            Err(RemoteError::Exists)
        ));
    });
    assert_eq!(
        std::fs::read(fixture.root.path().join("report.TXT")).unwrap(),
        b"report"
    );
    assert_eq!(
        std::fs::read(fixture.root.path().join("other.txt")).unwrap(),
        b"other"
    );
}

#[test]
fn a_closed_native_proxy_is_reopened_before_the_first_request() {
    use mtp_rs::virtual_device::{register_virtual_device, unregister_virtual_device};
    let root = tempfile::tempdir().unwrap();
    let config = VirtualDeviceConfig {
        serial: root.path().to_string_lossy().into_owned(),
        storages: vec![VirtualStorageConfig {
            description: "Internal".into(),
            capacity: 1024 * 1024,
            backing_dir: root.path().to_owned(),
            read_only: true,
        }],
        ..Default::default()
    };
    let info = register_virtual_device(&config);
    let key = describe(&info, Scheme::Mtp).key;
    let device = future::block_on(MtpDevice::builder().open_virtual(config)).unwrap();
    future::block_on(device.clone().close()).unwrap();
    let adapter = Mtp::new();
    adapter.sessions.lock().insert(
        key.clone(),
        Session {
            fingerprint: Fingerprint::from(&info),
            attachment: None,
            device,
            proxy: Some(image_capture::ImageCapture::closed_for_test()),
            used: Instant::now(),
        },
    );
    let first = adapter.list(&key, "/");
    unregister_virtual_device(info.location_id);
    assert_eq!(first.unwrap(), [folder("Internal".into())]);
}

impl TransferSink for Progress {
    fn cancelled(&self) -> bool {
        self.cancel_after
            .is_some_and(|limit| self.bytes.get() >= limit)
    }
    fn add_bytes(&self, count: u64) {
        self.bytes.set(self.bytes.get() + count);
    }
}

#[test]
fn browse_storages_nested_folders_unicode_and_empty_files() {
    let fixture = Fixture::new(|root, _| {
        std::fs::create_dir(root.join("文档")).unwrap();
        std::fs::write(root.join("文档/报告.txt"), b"MTP fixture").unwrap();
        std::fs::write(root.join("empty"), []).unwrap();
    });
    future::block_on(async {
        assert_eq!(
            list(&fixture.device, "/").await.unwrap(),
            [folder("Internal".into())]
        );
        let entries = list(&fixture.device, "/Internal").await.unwrap();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|item| item.name == "文档" && item.is_folder && item.size == 0)
        );
        assert!(
            entries
                .iter()
                .any(|item| item.name == "empty" && !item.is_folder && item.size == 0)
        );
        let items = list(&fixture.device, "/Internal/文档").await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "报告.txt");
        assert_eq!(items[0].size, 11);
        let mut bytes = Vec::new();
        assert_eq!(
            read(
                &fixture.device,
                "/Internal/empty",
                &mut bytes,
                0,
                &Progress::default()
            )
            .await
            .unwrap(),
            0
        );
        assert!(bytes.is_empty());
    });
}

#[test]
fn stream_copy_reports_exact_bytes_without_modifying_source() {
    let expected: Vec<u8> = (0..512 * 1024)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("data.bin"), &expected).unwrap();
    });
    let mut bytes = Vec::new();
    let progress = Progress::default();
    let copied = future::block_on(read(
        &fixture.device,
        "/Internal/data.bin",
        &mut bytes,
        u64::MAX,
        &progress,
    ))
    .unwrap();
    assert_eq!(copied, expected.len() as u64);
    assert_eq!(progress.bytes.get(), copied);
    assert_eq!(bytes, expected);
    assert_eq!(
        std::fs::read(fixture.root.path().join("data.bin")).unwrap(),
        expected
    );
}

#[test]
fn preview_budget_rejects_before_writing_any_bytes() {
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("data.bin"), [42; 100]).unwrap();
    });
    let mut bytes = Vec::new();
    let progress = Progress::default();
    assert!(matches!(
        future::block_on(read(
            &fixture.device,
            "/Internal/data.bin",
            &mut bytes,
            99,
            &progress
        )),
        Err(RemoteError::TooLarge)
    ));
    assert!(bytes.is_empty());
    assert_eq!(progress.bytes.get(), 0);
}

#[test]
fn cancellation_and_local_write_failure_leave_device_readable() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("data.bin"), vec![42; 512 * 1024]).unwrap();
    });
    let progress = Progress {
        cancel_after: Some(1),
        ..Progress::default()
    };
    let mut bytes = Vec::new();
    assert!(matches!(
        future::block_on(read(
            &fixture.device,
            "/Internal/data.bin",
            &mut bytes,
            u64::MAX,
            &progress
        )),
        Err(RemoteError::Cancelled)
    ));
    assert_eq!(bytes.len() as u64, progress.bytes.get());
    assert!(!bytes.is_empty() && bytes.len() < 512 * 1024);
    assert!(
        matches!(future::block_on(read(&fixture.device, "/Internal/data.bin", &mut Broken, u64::MAX, &Progress::default())), Err(RemoteError::Local(error)) if error.kind() == io::ErrorKind::StorageFull)
    );
    assert_eq!(
        future::block_on(list(&fixture.device, "/Internal"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn whole_object_only_responders_still_copy() {
    let fixture = Fixture::new(|root, config| {
        config.supports_partial_object = false;
        config.supports_partial_object_64 = false;
        std::fs::write(root.join("file"), b"whole-object fixture").unwrap();
    });
    let mut bytes = Vec::new();
    future::block_on(read(
        &fixture.device,
        "/Internal/file",
        &mut bytes,
        u64::MAX,
        &Progress::default(),
    ))
    .unwrap();
    assert_eq!(bytes, b"whole-object fixture");
}

#[test]
fn path_resolution_rejects_traversal_missing_items_and_files_as_folders() {
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("file"), []).unwrap();
    });
    for path in [
        "/../file",
        "/Internal/../file",
        "/Internal/./file",
        "/Internal/a\\b",
        "/Internal/missing",
        "/Internal/file/child",
        "/missing",
    ] {
        assert!(
            matches!(
                future::block_on(resolve(&fixture.device, path)),
                Err(RemoteError::NotFound)
            ),
            "{path}"
        );
    }
    assert!(matches!(
        future::block_on(list(&fixture.device, "/Internal/file")),
        Err(RemoteError::NotFound)
    ));
}

#[test]
fn duplicate_storage_descriptions_remain_distinct_and_addressable() {
    let fixture = Fixture::new(|root, config| {
        std::fs::create_dir(root.join("second")).unwrap();
        config.storages.push(VirtualStorageConfig {
            description: "Internal".into(),
            capacity: 1024,
            backing_dir: root.join("second"),
            read_only: true,
        });
    });
    let roots = future::block_on(list(&fixture.device, "/")).unwrap();
    assert_eq!(roots.len(), 2);
    assert_ne!(roots[0].name, roots[1].name);
    for root in roots {
        assert!(future::block_on(list(&fixture.device, &format!("/{}", root.name))).is_ok());
    }
}

#[test]
fn partial_metadata_failure_is_not_reported_as_a_complete_directory() {
    let fixture = Fixture::new(|root, config| {
        config.supports_object_prop_list = false;
        std::fs::write(root.join("readable"), []).unwrap();
        std::fs::write(root.join("unreadable"), []).unwrap();
    });
    future::block_on(async {
        let stores = fixture.device.storages().await.unwrap();
        let objects = stores[0].list_objects(None).await.unwrap();
        let handle = objects
            .iter()
            .find(|info| info.filename == "unreadable")
            .unwrap()
            .handle;
        assert!(mtp_rs::virtual_device::force_object_info_error(
            &fixture.device.device_info().serial_number,
            handle,
            Some(0x2002)
        ));
        assert!(list(&fixture.device, "/Internal").await.is_err());
    });
}

#[test]
fn identity_survives_port_changes_with_serial_and_separates_twins() {
    let mut first = Fingerprint {
        vendor: 0x18d1,
        product: 0x4ee1,
        serial: Some("ABC".into()),
        location: 1,
    };
    let key = first.key("Pixel");
    first.location = 2;
    assert_eq!(key, first.key("Pixel"));
    first.serial = Some("abc".into());
    assert_ne!(key, first.key("Pixel"));
    first.serial = None;
    let no_serial = first.key("Pixel");
    first.location = 3;
    assert_ne!(no_serial, first.key("Pixel"));
}

#[test]
fn timestamps_preserve_explicit_offsets_and_pre_epoch_dates() {
    let date = mtp_rs::DateTime::new(2026, 12, 16, 12, 0, 0)
        .unwrap()
        .with_offset(mtp_rs::UtcOffset::from_minutes(9 * 60).unwrap());
    let seconds = date.to_unix_seconds().unwrap();
    assert_eq!(
        timestamp(date)
            .unwrap()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        seconds.unsigned_abs()
    );
    let before = mtp_rs::DateTime::new(1960, 1, 1, 0, 0, 0)
        .unwrap()
        .with_offset(mtp_rs::UtcOffset::from_minutes(0).unwrap());
    assert!(timestamp(before).unwrap() < SystemTime::UNIX_EPOCH);
}

#[test]
fn device_errors_keep_busy_locked_disconnect_timeout_and_permission_distinct() {
    assert!(matches!(
        remote_error(mtp_rs::Error::ExclusiveAccess),
        RemoteError::DeviceBusy
    ));
    assert!(matches!(
        remote_error(mtp_rs::Error::Busy),
        RemoteError::DeviceBusy
    ));
    assert!(matches!(
        remote_error(mtp_rs::Error::AccessDenied),
        RemoteError::Locked
    ));
    assert!(matches!(
        remote_error(mtp_rs::Error::PermissionDenied),
        RemoteError::Denied
    ));
    assert!(matches!(
        remote_error(mtp_rs::Error::Disconnected),
        RemoteError::DeviceGone
    ));
    assert!(matches!(
        remote_error(mtp_rs::Error::Timeout),
        RemoteError::Timeout
    ));
}

fn connected_device(adapter: &Mtp) -> Device {
    let devices = adapter.devices().unwrap();
    if let Ok(key) = std::env::var("ARKEX_MTP_TEST_DEVICE") {
        return devices
            .into_iter()
            .find(|device| device.key == key)
            .unwrap();
    }
    assert_eq!(
        devices.len(),
        1,
        "Connect one unlocked MTP device, or set ARKEX_MTP_TEST_DEVICE"
    );
    devices.into_iter().next().unwrap()
}

fn close_test_sessions(adapter: &Mtp) {
    let sessions = std::mem::take(&mut *adapter.sessions.lock());
    for (_, session) in sessions {
        close(session);
    }
}

#[test]
#[ignore = "requires one connected, unlocked USB MTP device in file transfer mode"]
fn connected_usb_device_discovery_and_storage_listing() {
    let adapter = Mtp::new();
    let device = connected_device(&adapter);
    let storages = adapter.list(&device.key, "/").unwrap();
    assert!(!storages.is_empty());
    assert!(
        storages
            .iter()
            .all(|storage| storage.is_folder && valid_name(&storage.name))
    );
    for storage in storages {
        let path = format!("/{}", storage.name);
        assert!(adapter.stat(&device.key, &path).unwrap().is_folder);
    }
    close_test_sessions(&adapter);
}

#[test]
#[ignore = "requires Download/ArkeX-MTP-Test/mtp-test.txt containing ArkeX MTP fixture on the connected phone"]
fn connected_usb_device_fixture_copy() {
    let adapter = Mtp::new();
    let device = connected_device(&adapter);
    let storages = adapter.list(&device.key, "/").unwrap();
    let fixture =
        std::env::var("ARKEX_MTP_TEST_FOLDER").unwrap_or_else(|_| "ArkeX-MTP-Test".into());
    assert!(valid_name(&fixture) && fixture.starts_with("ArkeX-MTP-Test"));
    let mut found = false;
    for storage in storages {
        let path = format!("/{}/Download/{fixture}/mtp-test.txt", storage.name);
        let info = match adapter.stat(&device.key, &path) {
            Ok(info) => info,
            Err(RemoteError::NotFound) => continue,
            Err(error) => panic!("fixture metadata: {error}"),
        };
        assert!(!info.is_folder && info.size <= 1024);
        let local = tempfile::tempdir().unwrap();
        let destination = local.path().join("mtp-test.txt");
        let mut file = std::fs::File::create(&destination).unwrap();
        let progress = Progress::default();
        let copied = adapter
            .read(&device.key, &path, &mut file, 1024, &progress)
            .unwrap();
        assert_eq!(copied, info.size);
        assert_eq!(copied, progress.bytes.get());
        let bytes = std::fs::read(&destination).unwrap();
        assert_eq!(
            String::from_utf8(bytes)
                .unwrap()
                .trim()
                .trim_start_matches('\u{feff}'),
            "ArkeX MTP fixture"
        );
        assert_eq!(adapter.stat(&device.key, &path).unwrap().size, info.size);
        let payload = format!("/{}/Download/{fixture}/payload.bin", storage.name);
        let payload_info = adapter.stat(&device.key, &payload).unwrap();
        assert_eq!(payload_info.size, 4 * 1024 * 1024);
        let cancel = Progress {
            cancel_after: Some(64 * 1024),
            ..Progress::default()
        };
        let mut partial = Vec::new();
        assert!(matches!(
            adapter.read(&device.key, &payload, &mut partial, u64::MAX, &cancel),
            Err(RemoteError::Cancelled)
        ));
        assert!(partial.len() < 4 * 1024 * 1024);
        let mut payload_bytes = Vec::new();
        assert_eq!(
            adapter
                .read(
                    &device.key,
                    &payload,
                    &mut payload_bytes,
                    u64::MAX,
                    &Progress::default()
                )
                .unwrap(),
            payload_info.size
        );
        assert_eq!(
            payload_bytes,
            (0..4 * 1024 * 1024)
                .map(|i| u8::try_from(i % 256).unwrap())
                .collect::<Vec<_>>()
        );
        let empty = format!("/{}/Download/{fixture}/empty.txt", storage.name);
        assert_eq!(
            adapter
                .read(
                    &device.key,
                    &empty,
                    &mut Vec::new(),
                    0,
                    &Progress::default()
                )
                .unwrap(),
            0
        );
        found = true;
    }
    assert!(
        found,
        "Create the owned MTP fixture in Download/ArkeX-MTP-Test/mtp-test.txt"
    );
    close_test_sessions(&adapter);
}

#[test]
fn available_usb_avoids_the_system_session() {
    let result = open_preferred_transport(
        || Ok("USB"),
        || panic!("a working USB session needs no system session"),
        || panic!("a free interface needs no camera recovery"),
    );
    assert_eq!(result.unwrap(), "USB");
}

#[test]
fn non_exclusive_usb_failures_use_the_system_without_releasing_other_clients() {
    for error in [
        mtp_rs::Error::PermissionDenied,
        mtp_rs::Error::Timeout,
        mtp_rs::Error::Disconnected,
        mtp_rs::Error::Busy,
    ] {
        let mut error = Some(error);
        let calls = Cell::new(0);
        let result = open_preferred_transport(
            || {
                calls.set(calls.get() + 1);
                Err(error.take().unwrap())
            },
            || Ok("system"),
            || panic!("a working system session needs no camera recovery"),
        );
        assert_eq!(result.unwrap(), "system");
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn failed_openers_preserve_the_usb_error_without_service_recovery() {
    let result = open_preferred_transport::<()>(
        || Err(mtp_rs::Error::Timeout),
        || Err(RemoteError::DeviceGone),
        || panic!("a timeout must not release camera services"),
    );
    assert!(matches!(result, Err(RemoteError::Timeout)));
}

#[test]
fn camera_takeover_precedes_the_system_and_avoids_it_when_usb_succeeds() {
    let calls = Cell::new(0);
    let order = std::cell::RefCell::new(Vec::new());
    let result = open_preferred_transport(
        || {
            order.borrow_mut().push("USB");
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(mtp_rs::Error::ExclusiveAccess)
            } else {
                Ok("USB")
            }
        },
        || panic!("a successful takeover must not open the system session"),
        || {
            order.borrow_mut().push("release");
            1
        },
    );
    assert_eq!(result.unwrap(), "USB");
    assert_eq!(*order.borrow(), ["USB", "release", "USB"]);
}

#[test]
fn failed_takeover_falls_back_to_the_system_after_one_immediate_usb_retry() {
    let order = std::cell::RefCell::new(Vec::new());
    let result = open_preferred_transport(
        || {
            order.borrow_mut().push("USB");
            Err(mtp_rs::Error::ExclusiveAccess)
        },
        || {
            order.borrow_mut().push("system");
            Ok("system")
        },
        || {
            order.borrow_mut().push("release");
            2
        },
    );
    assert_eq!(result.unwrap(), "system");
    assert_eq!(*order.borrow(), ["USB", "release", "USB", "system"]);
}

#[test]
fn unavailable_takeover_uses_the_system_without_an_extra_usb_retry() {
    for released in [0, -libc::EPERM] {
        let order = std::cell::RefCell::new(Vec::new());
        let result = open_preferred_transport(
            || {
                order.borrow_mut().push("USB");
                Err(mtp_rs::Error::ExclusiveAccess)
            },
            || {
                order.borrow_mut().push("system");
                Ok("system")
            },
            || {
                order.borrow_mut().push("release");
                released
            },
        );
        assert_eq!(result.unwrap(), "system");
        assert_eq!(*order.borrow(), ["USB", "release", "system"]);
    }
}

#[test]
fn failed_takeover_and_system_preserve_the_latest_usb_error() {
    let calls = Cell::new(0);
    let result = open_preferred_transport::<()>(
        || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(mtp_rs::Error::ExclusiveAccess)
            } else {
                Err(mtp_rs::Error::Timeout)
            }
        },
        || Err(RemoteError::DeviceGone),
        || 1,
    );
    assert!(matches!(result, Err(RemoteError::Timeout)));
    assert_eq!(calls.get(), 2);
}

#[test]
fn camera_recovery_runs_only_after_exclusive_access_and_retries_once() {
    let calls = Cell::new(0);
    let order = std::cell::RefCell::new(Vec::new());
    let result = open_with_recovery(
        || {
            order.borrow_mut().push("open");
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(mtp_rs::Error::ExclusiveAccess)
            } else {
                Ok(42)
            }
        },
        || {
            order.borrow_mut().push("release");
            2
        },
    );
    assert_eq!(result.unwrap(), 42);
    assert_eq!(*order.borrow(), ["open", "release", "open"]);
    let calls = Cell::new(0);
    assert!(matches!(
        open_with_recovery::<()>(
            || {
                calls.set(calls.get() + 1);
                Err(mtp_rs::Error::ExclusiveAccess)
            },
            || 1
        ),
        Err(RemoteError::DeviceBusy)
    ));
    assert_eq!(calls.get(), 2);
}

#[test]
fn camera_recovery_does_not_touch_services_for_other_failures_or_success() {
    assert_eq!(
        open_with_recovery(
            || Ok(42),
            || panic!("successful opens must not release services")
        )
        .unwrap(),
        42
    );
    for error in [
        mtp_rs::Error::PermissionDenied,
        mtp_rs::Error::Timeout,
        mtp_rs::Error::Disconnected,
        mtp_rs::Error::Busy,
    ] {
        let mut error = Some(error);
        assert!(
            open_with_recovery::<()>(
                || Err(error.take().unwrap()),
                || panic!("only exclusive access permits service recovery")
            )
            .is_err()
        );
    }
    let calls = Cell::new(0);
    assert!(matches!(
        open_with_recovery::<()>(
            || {
                calls.set(calls.get() + 1);
                Err(mtp_rs::Error::ExclusiveAccess)
            },
            || 0
        ),
        Err(RemoteError::DeviceBusy)
    ));
    assert_eq!(calls.get(), 1);
}

#[test]
fn uploads_are_exclusive_and_commit_only_complete_files() {
    let fixture = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::write(root.join("keep.txt"), b"original").unwrap();
    });
    future::block_on(async {
        mutations::mkdir(&fixture.device, "/Internal/文档")
            .await
            .unwrap();
        let progress = Progress::default();
        mutations::upload(
            &fixture.device,
            "/Internal/文档/报告.txt",
            &mut &b"payload"[..],
            7,
            &progress,
        )
        .await
        .unwrap();
        assert_eq!(progress.bytes.get(), 7);
        assert_eq!(
            std::fs::read(fixture.root.path().join("文档/报告.txt")).unwrap(),
            b"payload"
        );
        mutations::upload(
            &fixture.device,
            "/Internal/empty",
            &mut io::empty(),
            0,
            &Progress::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::metadata(fixture.root.path().join("empty"))
                .unwrap()
                .len(),
            0
        );
        assert!(matches!(
            mutations::upload(
                &fixture.device,
                "/Internal/keep.txt",
                &mut &b"changed"[..],
                7,
                &progress
            )
            .await,
            Err(RemoteError::Exists)
        ));
        assert_eq!(
            std::fs::read(fixture.root.path().join("keep.txt")).unwrap(),
            b"original"
        );
        assert!(
            matches!(mutations::upload(&fixture.device, "/Internal/short.txt", &mut &b"short"[..], 99, &Progress::default()).await, Err(RemoteError::Local(error)) if error.kind() == io::ErrorKind::UnexpectedEof)
        );
        assert!(!fixture.root.path().join("short.txt").exists());
        assert!(
            !list(&fixture.device, "/Internal")
                .await
                .unwrap()
                .iter()
                .any(|entry| entry.name.starts_with(".arkex-mtp-"))
        );
    });
}

#[test]
fn upload_cancel_removes_only_its_own_staging_and_can_retry() {
    let fixture = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::write(root.join("keep"), b"keep").unwrap();
    });
    let payload = vec![42; 1024 * 1024];
    future::block_on(async {
        let progress = Progress {
            cancel_after: Some(1),
            ..Progress::default()
        };
        assert!(matches!(
            mutations::upload(
                &fixture.device,
                "/Internal/cancelled",
                &mut &payload[..],
                payload.len() as u64,
                &progress
            )
            .await,
            Err(RemoteError::Cancelled)
        ));
        assert_eq!(
            list(&fixture.device, "/Internal")
                .await
                .unwrap()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["keep"]
        );
        mutations::upload(
            &fixture.device,
            "/Internal/retry",
            &mut &payload[..],
            payload.len() as u64,
            &Progress::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(fixture.root.path().join("retry")).unwrap(),
            payload
        );
    });
}

#[test]
fn portable_single_delete_never_recurses_and_protects_storage_roots() {
    let fixture = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::create_dir(root.join("folder")).unwrap();
        std::fs::write(root.join("folder/file"), b"owned fixture").unwrap();
    });
    future::block_on(async {
        for path in ["/", "/Internal"] {
            assert!(matches!(
                mutations::remove_one(&fixture.device, path).await,
                Err(RemoteError::ReadOnly)
            ));
        }
        assert!(
            matches!(mutations::remove_one(&fixture.device, "/Internal/folder").await,
            Err(RemoteError::Local(error)) if error.kind() == io::ErrorKind::DirectoryNotEmpty)
        );
        assert_eq!(
            std::fs::read(fixture.root.path().join("folder/file")).unwrap(),
            b"owned fixture"
        );
        mutations::remove_one(&fixture.device, "/Internal/folder/file")
            .await
            .unwrap();
        mutations::remove_one(&fixture.device, "/Internal/folder")
            .await
            .unwrap();
        assert!(!fixture.root.path().join("folder").exists());
    });
}

#[test]
fn delete_is_postorder_cancellable_and_protects_device_and_storage_roots() {
    let fixture = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::create_dir_all(root.join("tree/child")).unwrap();
        std::fs::write(root.join("tree/child/file"), b"fixture").unwrap();
        std::fs::write(root.join("sibling"), b"unchanged").unwrap();
    });
    future::block_on(async {
        for path in ["/", "/Internal"] {
            assert!(matches!(
                mutations::delete(&fixture.device, path, &Progress::default()).await,
                Err(RemoteError::ReadOnly)
            ));
        }
        let cancelled = Progress {
            cancel_after: Some(0),
            ..Progress::default()
        };
        assert!(matches!(
            mutations::delete(&fixture.device, "/Internal/tree", &cancelled).await,
            Err(RemoteError::Cancelled)
        ));
        assert!(fixture.root.path().join("tree/child/file").exists());
        mutations::delete(&fixture.device, "/Internal/tree", &Progress::default())
            .await
            .unwrap();
        assert!(!fixture.root.path().join("tree").exists());
        assert_eq!(
            std::fs::read(fixture.root.path().join("sibling")).unwrap(),
            b"unchanged"
        );
    });
}

#[test]
fn read_only_storage_refuses_all_mutations_and_rename_does_not_replace() {
    let readonly = Fixture::new(|root, _| {
        std::fs::write(root.join("file"), []).unwrap();
    });
    future::block_on(async {
        assert!(matches!(
            mutations::mkdir(&readonly.device, "/Internal/folder").await,
            Err(RemoteError::ReadOnly)
        ));
        assert!(matches!(
            mutations::upload(
                &readonly.device,
                "/Internal/new",
                &mut io::empty(),
                0,
                &Progress::default()
            )
            .await,
            Err(RemoteError::ReadOnly)
        ));
        assert!(matches!(
            mutations::delete(&readonly.device, "/Internal/file", &Progress::default()).await,
            Err(RemoteError::ReadOnly)
        ));
    });
    let writable = Fixture::new(|root, config| {
        config.storages[0].read_only = false;
        std::fs::write(root.join("source"), b"source").unwrap();
        std::fs::write(root.join("target"), b"target").unwrap();
    });
    future::block_on(async {
        assert!(matches!(
            mutations::rename(&writable.device, "/Internal/source", "/Internal/target").await,
            Err(RemoteError::Exists)
        ));
        mutations::rename(&writable.device, "/Internal/source", "/Internal/renamed")
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(writable.root.path().join("renamed")).unwrap(),
            b"source"
        );
        assert_eq!(
            std::fs::read(writable.root.path().join("target")).unwrap(),
            b"target"
        );
    });
}

#[test]
fn preview_policy_allows_only_images_and_never_folder_scans() {
    let adapter = Mtp::new();
    for path in [
        "/Internal/photo.JPG",
        "/Internal/photo.heic",
        "/Internal/photo.png",
        "/Internal/photo.TGA",
    ] {
        assert!(adapter.supports_preview(path, false));
        assert!(!adapter.supports_preview(path, true));
    }
    for path in [
        "/",
        "/Internal/document.pdf",
        "/Internal/video.mp4",
        "/Internal/text.txt",
    ] {
        assert!(!adapter.supports_preview(path, false));
    }
}

#[test]
fn expected_refusals_keep_sessions_but_transport_failures_invalidate_them() {
    for error in [
        RemoteError::Exists,
        RemoteError::NotFound,
        RemoteError::ReadOnly,
        RemoteError::TooLarge,
        io::Error::from(io::ErrorKind::Unsupported).into(),
    ] {
        assert!(!invalidates_session(&error));
    }
    for error in [
        RemoteError::Timeout,
        RemoteError::Lost,
        RemoteError::DeviceGone,
        RemoteError::Cancelled,
        invalid_data(),
    ] {
        assert!(invalidates_session(&error));
    }
}

#[test]
fn device_notifications_exit_when_the_native_stream_ends() {
    let (sender, receiver) = flume::unbounded();
    future::block_on(forward_device_events(
        futures_lite::stream::iter([(), ()]),
        &sender,
    ));
    assert_eq!(
        receiver.drain().collect::<Vec<_>>(),
        [crate::DriveEvent::Phones, crate::DriveEvent::Phones]
    );
    drop(receiver);
    future::block_on(forward_device_events(
        futures_lite::stream::pending::<()>(),
        &sender,
    ));
}

#[test]
#[ignore = "writes and deletes only a new subdirectory of the owned ARKEX_MTP_TEST_FOLDER fixture"]
fn connected_usb_device_upload_images_and_delete_owned_tree() {
    let adapter = Mtp::new();
    let device = connected_device(&adapter);
    let fixture = std::env::var("ARKEX_MTP_TEST_FOLDER").unwrap();
    assert!(valid_name(&fixture) && fixture.starts_with("ArkeX-MTP-Test-"));
    let stores = adapter.list(&device.key, "/").unwrap();
    let store = stores
        .into_iter()
        .find(|store| {
            adapter
                .stat(
                    &device.key,
                    &format!("/{}/Download/{fixture}/mtp-test.txt", store.name),
                )
                .is_ok()
        })
        .unwrap();
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = format!("/{}/Download/{fixture}/native-{nonce:x}", store.name);
    adapter.mkdir(&device.key, &base).unwrap();
    let folder = format!("{base}/文档");
    adapter.mkdir(&device.key, &folder).unwrap();
    let path = format!("{folder}/报告.txt");
    adapter
        .upload(
            &device.key,
            &path,
            &mut &b"native upload fixture"[..],
            arke_remote::mtp::NewFile {
                len: 21,
                modified: None,
            },
            &Progress::default(),
        )
        .unwrap();
    let mut bytes = Vec::new();
    adapter
        .read(&device.key, &path, &mut bytes, 1024, &Progress::default())
        .unwrap();
    assert_eq!(bytes, b"native upload fixture");
    assert!(matches!(
        adapter.upload(
            &device.key,
            &path,
            &mut &b"replace"[..],
            arke_remote::mtp::NewFile {
                len: 7,
                modified: None,
            },
            &Progress::default()
        ),
        Err(RemoteError::Exists)
    ));
    let empty = format!("{folder}/empty.txt");
    adapter
        .upload(
            &device.key,
            &empty,
            &mut io::empty(),
            arke_remote::mtp::NewFile {
                len: 0,
                modified: None,
            },
            &Progress::default(),
        )
        .unwrap();
    assert_eq!(adapter.stat(&device.key, &empty).unwrap().size, 0);
    verify_connected_image(&adapter, &device.key, &base);
    adapter
        .delete(&device.key, &base, &Progress::default())
        .unwrap();
    assert!(matches!(
        adapter.stat(&device.key, &base),
        Err(RemoteError::NotFound)
    ));
    assert_eq!(
        adapter
            .stat(
                &device.key,
                &format!("/{}/Download/{fixture}/payload.bin", store.name)
            )
            .unwrap()
            .size,
        4 * 1024 * 1024
    );
    close_test_sessions(&adapter);
}

fn verify_connected_image(adapter: &Mtp, key: &str, base: &str) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(64, 64, |x, y| {
        image::Rgba([
            u8::try_from(x * 4).unwrap(),
            u8::try_from(y * 4).unwrap(),
            128,
            255,
        ])
    }))
    .write_to(&mut png, image::ImageFormat::Png)
    .unwrap();
    let png = png.into_inner();
    let image_path = format!("{base}/测试.png");
    adapter
        .upload(
            key,
            &image_path,
            &mut &png[..],
            arke_remote::mtp::NewFile {
                len: png.len() as u64,
                modified: None,
            },
            &Progress::default(),
        )
        .unwrap();
    let thumbnail = adapter.thumbnail(key, &image_path).unwrap().unwrap();
    assert!(arke_core::thumbs::load_any_image(&thumbnail).is_ok());
    let mut original = Vec::new();
    adapter
        .read(
            key,
            &image_path,
            &mut original,
            1024 * 1024,
            &Progress::default(),
        )
        .unwrap();
    assert_eq!(original, png);
}

#[test]
fn large_jpeg_thumbnail_uses_embedded_preview_without_reading_original() {
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(32, 24)
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    let jpeg = jpeg.into_inner();
    let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
    tiff.extend_from_slice(&0_u16.to_le_bytes());
    tiff.extend_from_slice(&14_u32.to_le_bytes());
    tiff.extend_from_slice(&3_u16.to_le_bytes());
    for (tag, value) in [
        (0x0103_u16, 6_u32),
        (0x0201, 56),
        (0x0202, u32::try_from(jpeg.len()).unwrap()),
    ] {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&4_u16.to_le_bytes());
        tiff.extend_from_slice(&1_u32.to_le_bytes());
        tiff.extend_from_slice(&value.to_le_bytes());
    }
    tiff.extend_from_slice(&0_u32.to_le_bytes());
    tiff.extend_from_slice(&jpeg);
    let mut source = vec![0xff, 0xd8, 0xff, 0xe1];
    source.extend_from_slice(&u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
    source.extend_from_slice(b"Exif\0\0");
    source.extend_from_slice(&tiff);
    source.extend_from_slice(&jpeg[2..]);
    // An original beyond the whole-file fallback limit proves only its prefix can serve this.
    source.resize(usize::try_from(THUMB_FALLBACK_MAX + 1).unwrap(), 0);
    assert!(arke_core::thumbs::exif_preview_unscaled(&source).is_some());
    let fixture = Fixture::new(|root, _| {
        std::fs::write(root.join("photo.jpg"), &source).unwrap();
    });
    let bytes = future::block_on(thumbnail_source(
        &fixture.device,
        None,
        "/Internal/photo.jpg",
    ))
    .unwrap()
    .expect("embedded thumbnail above the original-file size limit");
    let image = arke_core::thumbs::load_any_image(&bytes).unwrap();
    assert_eq!((image.width(), image.height()), (32, 24));
}

#[test]
fn missing_embedded_thumbnail_preserves_large_file_budget() {
    let fixture = Fixture::new(|root, _| {
        let file = std::fs::File::create(root.join("photo.jpg")).unwrap();
        file.set_len(THUMB_FALLBACK_MAX + 1).unwrap();
    });
    assert!(
        future::block_on(thumbnail_source(
            &fixture.device,
            None,
            "/Internal/photo.jpg"
        ))
        .unwrap()
        .is_none()
    );
}
