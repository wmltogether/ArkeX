// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Read-only timing of discovery, storage enumeration and an optional explicit image path.

#[cfg(target_os = "macos")]
fn main() {
    arke_platform::macos::portable::run_with_main_loop(probe);
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn probe() {
    use arke_platform::macos::portable::Mtp;
    use arke_remote::mtp::Portable as _;
    use std::io::Write as _;
    use std::time::Instant;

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
    let adapter = Mtp::new();
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        log::set_logger(&Diagnostics).map_err(|error| std::io::Error::other(error.to_string()))?;
        log::set_max_level(log::LevelFilter::Debug);
        let started = Instant::now();
        let devices = adapter.devices()?;
        writeln!(
            std::io::stdout().lock(),
            "Discovery: {} devices in {:?}",
            devices.len(),
            started.elapsed()
        )?;
        if devices.len() != 1 {
            return Err("Connect exactly one unlocked MTP device in file transfer mode".into());
        }
        writeln!(
            std::io::stdout().lock(),
            "Protocol: {}",
            devices[0].scheme.as_str()
        )?;
        if let Ok(expected) = std::env::var("ARKEX_PORTABLE_EXPECT_PROTOCOL")
            && devices[0].scheme.as_str() != expected
        {
            return Err("Unexpected portable protocol".into());
        }
        let repeated = adapter.devices()?;
        if repeated != devices {
            return Err("Device changed during discovery".into());
        }
        let key = &devices[0].key;
        for attempt in 1..=2 {
            let started = Instant::now();
            let storages = adapter.list(key, "/")?;
            writeln!(
                std::io::stdout().lock(),
                "Storage listing {attempt}: {} storages in {:?}; ImageCaptureCore={}",
                storages.len(),
                started.elapsed(),
                adapter.uses_image_capture(key)
            )?;
        }
        if let Ok(path) = std::env::var("ARKEX_MTP_PREVIEW_PATH") {
            preview_probe(&adapter, key, &path)?;
        }
        Ok(())
    })();
    adapter.close_sessions();
    if let Err(error) = result {
        let _ = writeln!(
            std::io::stderr().lock(),
            "MTP latency probe failed: {error}"
        );
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
fn preview_probe(
    adapter: &arke_platform::macos::portable::Mtp,
    key: &str,
    path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    use arke_remote::mtp::Portable as _;
    use std::io::Write as _;
    use std::time::Instant;
    for attempt in 1..=2 {
        let started = Instant::now();
        let entry = adapter.stat(key, path)?;
        writeln!(
            std::io::stdout().lock(),
            "Image stat {attempt}: {} bytes in {:?}",
            entry.size,
            started.elapsed()
        )?;
        let started = Instant::now();
        let thumb = adapter.thumbnail(key, path)?;
        writeln!(
            std::io::stdout().lock(),
            "Thumbnail {attempt}: {} bytes in {:?}",
            thumb.as_ref().map_or(0, Vec::len),
            started.elapsed()
        )?;
        if let Some(bytes) = thumb {
            let started = Instant::now();
            let decoded = arke_core::thumbs::decode_thumbnail(&bytes, 384)?;
            writeln!(
                std::io::stdout().lock(),
                "Thumbnail decode {attempt}: {:?}, pixels={}x{}",
                started.elapsed(),
                decoded.width,
                decoded.height
            )?;
        }
        let started = Instant::now();
        let mut bytes = Vec::new();
        adapter.read(
            key,
            path,
            &mut bytes,
            16 * 1024 * 1024,
            &arke_remote::NoProgress,
        )?;
        writeln!(
            std::io::stdout().lock(),
            "Original read {attempt}: {} bytes in {:?}",
            bytes.len(),
            started.elapsed()
        )?;
        let started = Instant::now();
        let decoded = arke_core::thumbs::decode_photo(&bytes, 1600)?;
        writeln!(
            std::io::stdout().lock(),
            "Original decode {attempt}: {:?}, pixels={}x{}",
            started.elapsed(),
            decoded.width,
            decoded.height
        )?;
    }
    Ok(())
}
