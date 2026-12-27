// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Owned-fixture acceptance; never operates outside the explicitly supplied test directory.

#[cfg(target_os = "macos")]
fn main() {
    arke_platform::macos::portable::run_with_main_loop(|| {
        if let Err(error) = acceptance::run() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "MTP acceptance failed: {error}");
            std::process::exit(1);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod acceptance {
    use arke_platform::macos::portable::Mtp;
    use arke_remote::mtp::Portable as _;
    use arke_remote::{NoProgress, RemoteError};
    use std::cell::Cell;
    use std::io::Write as _;
    use std::path::Path;

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    struct Diagnostics;
    impl log::Log for Diagnostics {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.target().contains("macos::portable")
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                let _ = writeln!(std::io::stderr().lock(), "{}", record.args());
            }
        }
        fn flush(&self) {}
    }

    pub(super) fn run() -> Result<()> {
        log::set_logger(&Diagnostics).map_err(|error| std::io::Error::other(error.to_string()))?;
        log::set_max_level(log::LevelFilter::Debug);
        let adapter = Mtp::new();
        let result = run_connected(&adapter);
        adapter.close_sessions();
        result
    }

    fn run_connected(adapter: &Mtp) -> Result<()> {
        let devices = adapter.devices()?;
        assert_eq!(
            devices.len(),
            1,
            "Connect exactly one unlocked MTP test device"
        );
        let device = &devices[0];
        let fixture = std::env::var("ARKEX_MTP_TEST_FOLDER")?;
        assert!(fixture.starts_with("ArkeX-MTP-Test-") && !fixture.contains(['/', '\\', '\0']));
        let local = std::env::var("ARKEX_MTP_LOCAL_FIXTURES")?;
        let store = adapter
            .list(&device.key, "/")?
            .into_iter()
            .find(|store| {
                adapter
                    .stat(
                        &device.key,
                        &format!("/{}/Download/{fixture}/mtp-test.txt", store.name),
                    )
                    .is_ok()
            })
            .ok_or("Owned fixture directory was not found")?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)?
            .as_nanos();
        let base = format!("/{}/Download/{fixture}/proxy-{nonce:x}", store.name);
        adapter.mkdir(&device.key, &base)?;
        for name in [
            "sample.mp4",
            "sample.mp3",
            "sample.txt",
            "sample.pdf",
            "sample.png",
            "sample.tga",
            "sample.zip",
            "sample.7z",
            "large.bin",
            "empty.txt",
        ] {
            round_trip(adapter, &device.key, &base, Path::new(&local), name)?;
        }
        let image = format!("{base}/sample.png");
        let prefix = adapter.read_head(&device.key, &image, 17)?;
        assert_eq!(
            prefix,
            std::fs::read(Path::new(&local).join("sample.png"))?[..17]
        );
        assert!(matches!(
            adapter.read(&device.key, &image, &mut Vec::new(), 17, &NoProgress),
            Err(RemoteError::TooLarge)
        ));
        let text = format!("{base}/sample.txt");
        let upper = format!("{base}/SAMPLE.TXT");
        adapter.rename(&device.key, &text, &text)?;
        adapter.rename(&device.key, &text, &upper)?;
        adapter.rename(&device.key, &upper, &text)?;
        adapter.close_sessions();
        assert!(
            adapter
                .list(&device.key, &base)?
                .iter()
                .any(|entry| entry.name == "sample.txt")
        );
        writeln!(
            std::io::stdout().lock(),
            "{{\"bounded_prefix\":true,\"case_only_rename\":true,\"session_reopen\":true}}"
        )?;
        cancellation(adapter, &device.key, &base, Path::new(&local))?;
        adapter.mkdir(&device.key, &format!("{base}/nested"))?;
        adapter.upload(
            &device.key,
            &format!("{base}/nested/child.txt"),
            &mut &b"owned fixture"[..],
            arke_remote::mtp::NewFile {
                len: 13,
                modified: None,
            },
            &NoProgress,
        )?;
        adapter.delete(&device.key, &base, &NoProgress)?;
        assert!(matches!(
            adapter.stat(&device.key, &base),
            Err(RemoteError::NotFound)
        ));
        writeln!(
            std::io::stdout().lock(),
            "{{\"recursive_delete\":true,\"owned_fixture_only\":true}}"
        )?;
        Ok(())
    }

    fn transport(adapter: &Mtp, key: &str) -> &'static str {
        if adapter.uses_image_capture(key) {
            "ImageCaptureCore"
        } else {
            "USB"
        }
    }

    struct CancelAfter {
        bytes: Cell<u64>,
        limit: u64,
    }

    impl arke_remote::TransferSink for CancelAfter {
        fn cancelled(&self) -> bool {
            self.bytes.get() >= self.limit
        }
        fn add_bytes(&self, count: u64) {
            self.bytes.set(self.bytes.get() + count);
        }
    }

    fn cancellation(adapter: &Mtp, key: &str, base: &str, local: &Path) -> Result<()> {
        let expected = std::fs::read(local.join("large.bin"))?;
        let source = format!("{base}/large.bin");
        assert!(matches!(
            adapter.upload(
                key,
                &source,
                &mut &b"replacement"[..],
                arke_remote::mtp::NewFile {
                    len: 11,
                    modified: None,
                },
                &NoProgress,
            ),
            Err(RemoteError::Exists)
        ));
        let sink = CancelAfter {
            bytes: Cell::new(0),
            limit: 1024 * 1024,
        };
        let mut partial = Vec::new();
        assert!(matches!(
            adapter.read(key, &source, &mut partial, u64::MAX, &sink),
            Err(RemoteError::Cancelled)
        ));
        assert!(!partial.is_empty() && partial.len() < expected.len());
        let sink = CancelAfter {
            bytes: Cell::new(0),
            limit: 8 * 1024 * 1024,
        };
        let target = format!("{base}/cancelled.bin");
        assert!(matches!(
            adapter.upload(
                key,
                &target,
                &mut &expected[..],
                arke_remote::mtp::NewFile {
                    len: expected.len() as u64,
                    modified: None,
                },
                &sink
            ),
            Err(RemoteError::Cancelled)
        ));
        assert!(matches!(
            adapter.stat(key, &target),
            Err(RemoteError::NotFound)
        ));
        assert!(
            adapter
                .list(key, base)?
                .iter()
                .all(|entry| !entry.name.starts_with(".arkex-mtp-"))
        );
        let mut actual = Vec::new();
        adapter.read(key, &source, &mut actual, u64::MAX, &NoProgress)?;
        assert!(
            actual == expected,
            "Cancellation or collision changed the source"
        );
        writeln!(
            std::io::stdout().lock(),
            "{{\"cancel_read\":true,\"cancel_upload_cleanup\":true,\"overwrite_refused\":true,\"retry_intact\":true}}"
        )?;
        Ok(())
    }

    fn round_trip(adapter: &Mtp, key: &str, base: &str, local: &Path, name: &str) -> Result<()> {
        let expected = std::fs::read(local.join(name))?;
        let path = format!("{base}/{name}");
        adapter.upload(
            key,
            &path,
            &mut &expected[..],
            arke_remote::mtp::NewFile {
                len: expected.len() as u64,
                modified: None,
            },
            &NoProgress,
        )?;
        let mut actual = Vec::new();
        adapter.read(key, &path, &mut actual, u64::MAX, &NoProgress)?;
        assert!(actual == expected, "Fixture round trip mismatch");
        if matches!(name, "sample.png" | "sample.tga") {
            let picture = adapter
                .thumbnail(key, &path)?
                .ok_or("Missing image thumbnail")?;
            assert!(arke_core::thumbs::decode_photo(&picture, 512).is_ok());
            let format = if Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tga"))
            {
                image::ImageFormat::Tga
            } else {
                image::ImageFormat::Png
            };
            assert!(arke_core::thumbs::decode_photo_as(&actual, 1024, format).is_ok());
        }
        let result = serde_json::json!({"file":name,"bytes":expected.len(),"transport":transport(adapter, key),"roundtrip":true});
        writeln!(std::io::stdout().lock(), "{result}")?;
        Ok(())
    }
}
