// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native system-mount acceptance against an explicitly supplied disposable SMB share.

#[cfg(target_os = "macos")]
fn main() {
    arke_platform::macos::portable::run_with_main_loop(|| {
        use std::io::Write as _;
        if let Err(error) = acceptance::run() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "SMB mount acceptance failed: {error}"
            );
            std::process::exit(1);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod acceptance {
    use arke_platform::macos::{network_mount::mount_smb, volumes};
    use std::io::Write as _;
    use std::sync::atomic::AtomicBool;

    pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
        let input = std::env::var("ARKEX_SMB_MOUNT_URL")?;
        let password = std::env::var("ARKEX_SMB_MOUNT_PASSWORD")?;
        let target =
            arke_core::remote::RemoteUrl::parse_input(&input).ok_or("invalid test share URL")?;
        let cancelled = AtomicBool::new(false);
        let root = mount_smb(&target, &password, &cancelled)?;
        assert_eq!(mount_smb(&target, &password, &cancelled)?, root);
        let native = volumes::desktop_volume(&root)?;
        assert!(!native.local);
        assert_eq!(native.info.file_system, "SMBFS");
        let folder = tempfile::Builder::new()
            .prefix("ArkeX-Native-Mount-Test-")
            .tempdir_in(&root)?;
        let unicode = folder.path().join("資料 100%.txt");
        let bytes = b"ArkeX native SMB round trip";
        std::fs::write(&unicode, bytes)?;
        assert_eq!(std::fs::read(&unicode)?, bytes);
        let renamed = folder.path().join("renamed.txt");
        std::fs::rename(&unicode, &renamed)?;
        assert_eq!(std::fs::read(&renamed)?, bytes);
        let large: Vec<_> = (0..12 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        std::fs::write(folder.path().join("large.bin"), &large)?;
        assert_eq!(std::fs::read(folder.path().join("large.bin"))?, large);
        std::fs::write(folder.path().join("empty.txt"), [])?;
        assert_eq!(std::fs::metadata(folder.path().join("empty.txt"))?.len(), 0);
        folder.close()?;
        if std::env::var_os("ARKEX_SMB_UNMOUNT").is_some() {
            volumes::desktop_volumes()?;
            assert!(volumes::is_ejectable(&native.root));
            volumes::disconnect_network_drive(&native.root)?;
            assert!(!volumes::mount_points()?.contains(&native.root));
        }
        let _ = writeln!(
            std::io::stdout().lock(),
            "native SMB mount: repeated connection, Unicode, rename, 12 MiB integrity, empty file and owned cleanup passed; ejectable={}",
            native.ejectable
        );
        Ok(())
    }
}
