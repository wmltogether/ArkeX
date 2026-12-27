// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Read-only iPhone AFC acceptance; no identifiers, names, pairing material or image content logged.

#[cfg(target_os = "macos")]
fn main() {
    arke_platform::macos::portable::run_with_main_loop(|| {
        if let Err(error) = probe() {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "iPhone AFC acceptance failed: {error}"
            );
            std::process::exit(1);
        }
    });
}
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn probe() -> Result<(), Box<dyn std::error::Error>> {
    use arke_platform::macos::portable::Devices;
    use arke_remote::NoProgress;
    use arke_remote::mtp::Portable as _;
    use std::io::Write as _;
    use std::time::Instant;
    let adapter = Devices::new();
    let started = Instant::now();
    let phones: Vec<_> = adapter
        .devices()?
        .into_iter()
        .filter(|d| d.scheme == arke_core::remote::Scheme::Afc)
        .collect();
    writeln!(
        std::io::stdout().lock(),
        "iPhone discovery: {} devices in {:?}",
        phones.len(),
        started.elapsed()
    )?;
    if phones.len() != 1 {
        return Err("Connect exactly one unlocked, already trusted USB iPhone".into());
    }
    let host = &phones[0].key;
    let root = adapter.list(host, "/")?;
    if root.len() != 1 || root[0].name != "DCIM" {
        return Err("Unexpected photo scope".into());
    }
    let started = Instant::now();
    let dirs = adapter.list(host, "/DCIM")?;
    writeln!(
        std::io::stdout().lock(),
        "DCIM listing: {} entries in {:?}",
        dirs.len(),
        started.elapsed()
    )?;
    let dir = dirs
        .iter()
        .find(|e| e.is_folder)
        .ok_or("No DCIM photo directory")?;
    let path = format!("/DCIM/{}", dir.name);
    let started = Instant::now();
    let entries = adapter.list(host, &path)?;
    writeln!(
        std::io::stdout().lock(),
        "Photo listing: {} entries in {:?}",
        entries.len(),
        started.elapsed()
    )?;
    let photo = entries
        .iter()
        .find(|e| !e.is_folder && e.size <= 32 * 1024 * 1024)
        .ok_or("No bounded photo fixture")?;
    let path = format!("{path}/{}", photo.name);
    let started = Instant::now();
    let head = adapter.read_head(host, &path, 128 * 1024)?;
    writeln!(
        std::io::stdout().lock(),
        "Prefix: {} bytes in {:?}",
        head.len(),
        started.elapsed()
    )?;
    let started = Instant::now();
    if let Some(thumb) = adapter.thumbnail(host, &path)? {
        let decoded = arke_core::thumbs::decode_thumbnail(&thumb, 384)?;
        writeln!(
            std::io::stdout().lock(),
            "Thumbnail: {} bytes, {}x{} in {:?}",
            thumb.len(),
            decoded.width,
            decoded.height,
            started.elapsed()
        )?;
    } else {
        return Err("Sample thumbnail unavailable".into());
    }
    let mut bytes = Vec::new();
    let started = Instant::now();
    let copied = adapter.read(host, &path, &mut bytes, 32 * 1024 * 1024, &NoProgress)?;
    if copied != photo.size || bytes.len() as u64 != photo.size {
        return Err("Incomplete photo".into());
    }
    writeln!(
        std::io::stdout().lock(),
        "Read-only photo: {copied} bytes in {:?}",
        started.elapsed()
    )?;
    verify_read_only(&adapter)?;
    writeln!(
        std::io::stdout().lock(),
        "All mutations refused; iPhone AFC acceptance completed"
    )?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_read_only(
    adapter: &dyn arke_remote::mtp::Portable,
) -> Result<(), Box<dyn std::error::Error>> {
    use arke_remote::{NoProgress, RemoteError};
    // Policy checks use an unattached identity and a synthetic path, never a user's photo.
    let host = "iphone-afc-owned-policy-probe";
    let path = "/DCIM/arkex-policy-probe/photo.jpg";
    if !matches!(adapter.delete(host, path), Err(RemoteError::ReadOnly))
        || !matches!(
            adapter.create_folder(host, "/DCIM/arkex-refused"),
            Err(RemoteError::ReadOnly)
        )
        || !matches!(
            adapter.rename(host, path, "/DCIM/arkex-refused.jpg"),
            Err(RemoteError::ReadOnly)
        )
        || !matches!(
            adapter
                .write(
                    host,
                    "/DCIM/arkex-refused.jpg",
                    &mut std::io::empty(),
                    arke_remote::mtp::NewFile {
                        len: 0,
                        modified: None,
                    },
                    &NoProgress
                )
                .map_err(|failure| failure.error),
            Err(RemoteError::ReadOnly)
        )
    {
        return Err("Read-only policy failure".into());
    }
    Ok(())
}
