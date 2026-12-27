// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Public Foundation metadata for Finder packages. Never loads executable code.

use std::path::Path;

use arke_core::fs::{Fs as _, RealFs};
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSArray, NSBundle, NSString, NSURL, NSURLLocalizedTypeDescriptionKey};

use crate::types::BundleInfo;

/// Reads package metadata on a background thread; cloud placeholders are left untouched.
pub fn info(path: &Path) -> Option<BundleInfo> {
    if !path.is_absolute() {
        return None;
    }
    let entry = RealFs.stat(path).ok()?;
    if !entry.is_dir_like() || entry.is_cloud_placeholder() {
        return None;
    }
    entry.read_package(|| path.to_path_buf());
    if !entry.is_package() {
        return None;
    }
    // Foundation may read Info.plist while constructing the bundle.
    for relative in ["Contents/Info.plist", "Info.plist"] {
        if RealFs
            .stat(&path.join(relative))
            .is_ok_and(|item| item.is_cloud_placeholder())
        {
            return None;
        }
    }
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        // SAFETY: This public immutable Foundation key is available on supported macOS versions.
        let key = unsafe { NSURLLocalizedTypeDescriptionKey };
        let kind = url
            .resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
            .ok()
            .and_then(|values| values.objectForKey(key))
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|text| text.to_string());
        let Some(bundle) = NSBundle::bundleWithURL(&url) else {
            return Some(BundleInfo {
                kind,
                ..Default::default()
            });
        };
        let text = |key: &str| {
            bundle
                .objectForInfoDictionaryKey(&NSString::from_str(key))
                .and_then(|value| value.downcast::<NSString>().ok())
                .map(|value| value.to_string())
                .filter(|text| !text.trim().is_empty())
        };
        let executable = bundle
            .executableURL()
            .and_then(|url| url.path())
            .map(|p| std::path::PathBuf::from(p.to_string()));
        let resident = executable.as_ref().is_some_and(|path| {
            RealFs
                .stat(path)
                .is_ok_and(|item| !item.is_cloud_placeholder() && !item.is_dir_like())
        });
        let mut architectures: Vec<_> = if resident {
            bundle
                .executableArchitectures()
                .into_iter()
                .flat_map(|values| values.to_vec())
                .map(|value| architecture(value.unsignedIntValue()))
                .collect()
        } else {
            Vec::new()
        };
        architectures.sort();
        architectures.dedup();
        Some(BundleInfo {
            kind,
            name: text("CFBundleDisplayName").or_else(|| text("CFBundleName")),
            identifier: bundle.bundleIdentifier().map(|value| value.to_string()),
            version: text("CFBundleShortVersionString"),
            build: text("CFBundleVersion"),
            copyright: text("NSHumanReadableCopyright"),
            architectures,
        })
    })
}

fn architecture(cpu: u32) -> String {
    use objc2_foundation::{
        NSBundleExecutableArchitectureARM64 as ARM64, NSBundleExecutableArchitectureI386 as I386,
        NSBundleExecutableArchitecturePPC as PPC, NSBundleExecutableArchitecturePPC64 as PPC64,
        NSBundleExecutableArchitectureX86_64 as X86_64,
    };
    match cpu {
        ARM64 => "arm64".into(),
        X86_64 => "x86_64".into(),
        I386 => "i386".into(),
        PPC => "ppc".into(),
        PPC64 => "ppc64".into(),
        other => format!("CPU {other:#x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_metadata_reads_declared_values_and_architectures_without_loading_code() {
        let root = tempfile::tempdir().unwrap();
        for suffix in ["app", "bundle"] {
            let path = root.path().join(format!("Sample.{suffix}"));
            let contents = path.join("Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::write(
                contents.join("Info.plist"),
                br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Metadata fixture</string>
<key>CFBundleIdentifier</key><string>com.arkex.metadata-fixture</string>
<key>CFBundleExecutable</key><string>fixture</string>
<key>CFBundleShortVersionString</key><string>2.3.4</string>
<key>CFBundleVersion</key><string>234</string>
<key>NSHumanReadableCopyright</key><string>Owned test copyright</string>
</dict></plist>"#,
            )
            .unwrap();
            std::fs::hard_link(
                std::env::current_exe().unwrap(),
                contents.join("MacOS/fixture"),
            )
            .unwrap();
            let metadata = info(&path).unwrap();
            assert_eq!(metadata.name.as_deref(), Some("Metadata fixture"));
            assert_eq!(
                metadata.identifier.as_deref(),
                Some("com.arkex.metadata-fixture")
            );
            assert_eq!(metadata.version.as_deref(), Some("2.3.4"));
            assert_eq!(metadata.build.as_deref(), Some("234"));
            assert_eq!(metadata.copyright.as_deref(), Some("Owned test copyright"));
            assert!(metadata.kind.is_some());
            assert!(!metadata.architectures.is_empty());
            let bundle =
                NSBundle::bundleWithPath(&NSString::from_str(path.to_str().unwrap())).unwrap();
            assert!(!bundle.isLoaded());
        }
    }

    #[test]
    fn ordinary_files_and_directories_are_not_bundle_metadata_sources() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Pretend.app"), b"ordinary file").unwrap();
        assert!(info(&root.path().join("Pretend.app")).is_none());
        assert!(info(root.path()).is_none());
        assert!(info(&root.path().join("missing.bundle")).is_none());
    }
}
