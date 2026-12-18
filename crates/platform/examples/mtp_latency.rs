//! Read-only timing of discovery and storage enumeration through the native adapter.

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
