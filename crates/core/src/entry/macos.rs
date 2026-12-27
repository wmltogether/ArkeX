// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native metadata projected into the entry and index attribute encoding.

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path};

pub(super) fn is_hidden(entry: &super::Entry) -> bool {
    entry.always_concealed() || super::posix::is_hidden(entry)
}

pub(super) const fn dotfile_rule(_: bool) -> bool {
    true
}

pub(crate) fn is_package(path: &Path) -> Option<bool> {
    use objc2_core_foundation::{CFBoolean, CFRetained, CFType, CFURL, kCFURLIsPackageKey};

    // File-manager links such as /Applications/Safari.app are symlinks to the real bundle.
    // Ask native metadata about the target so the link is still presented and opened as a bundle.
    let resolved;
    let path = if std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        resolved = std::fs::canonicalize(path).ok()?;
        resolved.as_path()
    } else {
        path
    };
    let url = CFURL::from_file_path(path)?;
    let mut value = std::ptr::null_mut::<CFType>();
    // SAFETY: The property key is public on every supported macOS version. The output
    // receives a retained CF object; a null error pointer opts out of error details.
    let found = unsafe {
        url.resource_property_for_key(
            kCFURLIsPackageKey,
            (&raw mut value).cast(),
            std::ptr::null_mut(),
        )
    };
    if !found {
        return None;
    }
    // SAFETY: A successful CFURLCopyResourcePropertyForKey follows the Copy ownership rule.
    let value = unsafe { CFRetained::from_raw(std::ptr::NonNull::new(value)?) };
    value
        .downcast::<CFBoolean>()
        .ok()
        .map(|value| value.value())
}

pub(crate) fn is_system_component(name: &str) -> bool {
    super::is_macos_metadata(name)
        || matches!(
            name,
            ".file" | ".vol" | ".nofollow" | ".resolve" | ".Spotlight-V100" | ".fseventsd"
        )
}

pub(crate) fn has_system_component(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str().to_str().is_some_and(is_system_component))
}

/// Per-operation classifications: only positively identified system locations are excluded.
#[derive(Default)]
pub(crate) struct SystemPaths {
    // Native path bytes distinguish /.nofollow from the root alias /.nofollow/.
    locations: HashMap<OsString, bool>,
}

impl SystemPaths {
    pub(crate) fn project(&mut self, mut entry: super::Entry, path: &Path) -> super::Entry {
        entry.system_path_hidden = self.contains(path);
        entry
    }
    pub(crate) fn clear(&mut self) {
        self.locations.clear();
    }

    pub(crate) fn contains(&mut self, path: &Path) -> bool {
        if !has_system_component(path) {
            return false;
        }
        // Resolve parent traversal with filesystem semantics, without following the final link.
        let normalized;
        let path = if path.components().any(|part| part == Component::ParentDir) {
            let resolved = match path.file_name() {
                Some(name) => path
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .map(|parent| parent.join(name)),
                None => path.canonicalize().ok(),
            };
            let Some(resolved) = resolved else {
                return false;
            };
            normalized = resolved;
            &normalized
        } else {
            path
        };
        path.ancestors().any(|entry| {
            let Some(name) = entry.file_name().and_then(OsStr::to_str) else {
                return false;
            };
            if super::is_macos_metadata(name) {
                return true;
            }
            if !is_system_component(name) {
                return false;
            }
            if matches!(name, ".nofollow" | ".resolve") && entry != path {
                return false;
            }
            *self
                .locations
                .entry(entry.as_os_str().to_owned())
                .or_insert_with(|| {
                    let parent = entry
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    match name {
                        ".file" | ".vol" => {
                            parent == Path::new("/") || same_directory(parent, Path::new("/"))
                        }
                        ".nofollow" | ".resolve" => match (
                            std::fs::symlink_metadata(path),
                            std::fs::symlink_metadata(Path::new("/").join(name)),
                        ) {
                            (Ok(found), Ok(system)) => {
                                found.is_dir()
                                    && found.dev() == system.dev()
                                    && found.ino() == system.ino()
                            }
                            _ => false,
                        },
                        ".Spotlight-V100" | ".fseventsd" => volume_root(parent),
                        _ => false,
                    }
                })
        })
    }
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn volume_root(path: &Path) -> bool {
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut record = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: name is NUL-terminated and record has writable storage for Darwin statfs.
    if unsafe { libc::statfs(name.as_ptr(), record.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: statfs succeeded and initialized record.
    let record = unsafe { record.assume_init() };
    let bytes = record.f_mntonname.map(|byte| byte.to_ne_bytes()[0]);
    let Ok(mount) = CStr::from_bytes_until_nul(&bytes) else {
        return false;
    };
    let mount = Path::new(OsStr::from_bytes(mount.to_bytes()));
    mount.is_absolute() && same_directory(path, mount)
}

pub(crate) fn attributes(metadata: &std::fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt as _;

    attributes_from_flags(metadata.st_flags())
}

pub(crate) fn attributes_from_flags(flags: u32) -> u32 {
    // SF_DATALESS is public in Darwin's sys/stat.h but is not exposed by libc.
    const SF_DATALESS: u32 = 0x4000_0000;
    let mut attributes = 0;
    if flags & libc::UF_HIDDEN != 0 {
        attributes |= crate::entry::FILE_ATTRIBUTE_HIDDEN;
    }
    if flags & SF_DATALESS != 0 {
        attributes |= crate::entry::FILE_ATTRIBUTE_OFFLINE;
    }
    if flags & libc::UF_COMPRESSED != 0 {
        attributes |= 0x800;
    }
    attributes
}

#[cfg(test)]
thread_local! {
    pub(crate) static INDEX_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static FINDER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[repr(C)]
struct ScalarAttrs<const N: usize> {
    length: u32,
    returned: [u32; 5],
    fields: [u8; N],
}

fn scalar_attrs<const N: usize>(
    path: &Path,
    common: u32,
    options: u32,
) -> io::Result<ScalarAttrs<N>> {
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buffer = ScalarAttrs {
        length: 0,
        returned: [0; 5],
        fields: [0; N],
    };
    // FinderInfo is metadata here: getxattr requires extra access and can trigger TCC
    // when a passive listing encounters Desktop, Documents or Downloads.
    // SAFETY: The path is NUL-terminated; attrlist and the packed result have valid storage.
    // FSOPT_NOFOLLOW reads the link's metadata rather than its target's.
    let result = unsafe {
        libc::getattrlist(
            name.as_ptr(),
            (&raw mut attrs).cast(),
            (&raw mut buffer).cast(),
            std::mem::size_of_val(&buffer),
            libc::FSOPT_NOFOLLOW | options,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

pub(crate) fn finder_invisible(info: &[u8; 32]) -> bool {
    u16::from_be_bytes([info[8], info[9]]) & 0x4000 != 0
}

fn unsupported_finder(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOATTR | libc::ENOTSUP))
}

pub(crate) fn finder_hidden(path: &Path) -> io::Result<bool> {
    #[cfg(test)]
    FINDER_READS.update(|n| n + 1);
    let buffer = match scalar_attrs(
        path,
        libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_FNDRINFO,
        0,
    ) {
        Err(error) if unsupported_finder(&error) => return Ok(false),
        result => result?,
    };
    if buffer.returned[0] & libc::ATTR_CMN_FNDRINFO == 0 {
        return Ok(false);
    }
    if buffer.length as usize != size_of_val(&buffer) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid FinderInfo metadata length",
        ));
    }
    Ok(finder_invisible(&buffer.fields))
}

const INDEX_ATTRS: u32 = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_FNDRINFO
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;

#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexMetadata {
    pub(crate) id: (u64, u64),
    pub(crate) is_dir: bool,
    pub(crate) is_symlink: bool,
    pub(crate) hidden: bool,
}

impl IndexMetadata {
    pub(crate) fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::macos::fs::MetadataExt as _;
        Self {
            id: (metadata.dev(), metadata.ino()),
            is_dir: metadata.is_dir(),
            is_symlink: metadata.is_symlink(),
            hidden: metadata.st_flags() & libc::UF_HIDDEN != 0,
        }
    }

    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        #[cfg(test)]
        INDEX_READS.update(|n| n + 1);
        // APFS otherwise omits empty FinderInfo and shifts the remaining fields.
        match scalar_attrs(path, INDEX_ATTRS, libc::FSOPT_PACK_INVAL_ATTRS) {
            Ok(attrs) => Self::decode(attrs),
            // Retry the original pair only on volumes without the combined request.
            Err(error) if unsupported_finder(&error) => {
                let mut metadata = Self::from_metadata(&std::fs::symlink_metadata(path)?);
                metadata.hidden = metadata.hidden || finder_hidden(path)?;
                Ok(metadata)
            }
            Err(error) => Err(error),
        }
    }

    fn decode(attrs: ScalarAttrs<52>) -> io::Result<Self> {
        // getattrlist(2) packs even the 64-bit file ID on a four-byte boundary.
        // Packed defaults cannot substitute for a missing returned bit.
        if attrs.length as usize != size_of_val(&attrs)
            || attrs.returned != [INDEX_ATTRS, 0, 0, 0, 0]
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut fields = &attrs.fields[..];
        let device = i32::from_ne_bytes(take_attribute(&mut fields)?);
        let kind = u32::from_ne_bytes(take_attribute(&mut fields)?);
        let finder = take_attribute(&mut fields)?;
        let flags = u32::from_ne_bytes(take_attribute(&mut fields)?);
        let inode = u64::from_ne_bytes(take_attribute(&mut fields)?);
        // sys/vnode.h vtype: VREG through VFIFO, including VDIR and VLNK.
        if inode == 0 || !(1..=7).contains(&kind) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            id: (i64::from(device).cast_unsigned(), inode),
            is_dir: kind == 2,
            is_symlink: kind == 5,
            hidden: flags & libc::UF_HIDDEN != 0 || finder_invisible(&finder),
        })
    }
}

pub(crate) fn take_attribute<const N: usize>(data: &mut &[u8]) -> io::Result<[u8; N]> {
    let (value, rest) = data
        .split_first_chunk::<N>()
        .ok_or(io::ErrorKind::InvalidData)?;
    *data = rest;
    Ok(*value)
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use crate::{Entry, EntryKind, Fs, RealFs};

    #[test]
    fn index_metadata_rejects_incomplete_records_and_checks_independent_hidden_bits() {
        use super::{IndexMetadata, ScalarAttrs};
        let record = || {
            let mut fields = [0; 52];
            fields[..4].copy_from_slice(&42_i32.to_ne_bytes());
            fields[4..8].copy_from_slice(&2_u32.to_ne_bytes());
            fields[44..].copy_from_slice(&0x1234_5678_9abc_def0_u64.to_ne_bytes());
            ScalarAttrs {
                length: 76,
                returned: [0x8204_400a, 0, 0, 0, 0],
                fields,
            }
        };
        let dir = IndexMetadata::decode(record()).unwrap();
        assert_eq!(dir.id, (42, 0x1234_5678_9abc_def0));
        assert!(dir.is_dir && !dir.hidden);
        let mut finder = record();
        finder.fields[16] = 0x40;
        assert!(IndexMetadata::decode(finder).unwrap().hidden);
        let mut bsd = record();
        bsd.fields[40..44].copy_from_slice(&libc::UF_HIDDEN.to_ne_bytes());
        assert!(IndexMetadata::decode(bsd).unwrap().hidden);
        for missing in [
            libc::ATTR_CMN_FNDRINFO,
            libc::ATTR_CMN_FLAGS,
            libc::ATTR_CMN_FILEID,
            libc::ATTR_CMN_DEVID,
            libc::ATTR_CMN_OBJTYPE,
        ] {
            let mut partial = record();
            partial.returned[0] &= !missing;
            assert!(IndexMetadata::decode(partial).is_err());
        }
        let mut short = record();
        short.length = 72;
        assert!(IndexMetadata::decode(short).is_err());
        let mut unknown = record();
        unknown.fields[4..8].fill(0);
        assert!(IndexMetadata::decode(unknown).is_err());
        let mut empty_id = record();
        empty_id.fields[44..].fill(0);
        assert!(IndexMetadata::decode(empty_id).is_err());
        let mut extra = record();
        extra.returned[3] = 1;
        assert!(IndexMetadata::decode(extra).is_err());
    }

    #[test]
    fn system_paths_are_scoped_to_system_and_verified_volume_roots() {
        let volume = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
            .map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let ordinary = if volume == Path::new("/") {
            tempfile::tempdir()
        } else {
            tempfile::tempdir_in(&volume)
        }
        .unwrap();
        let mut paths = super::SystemPaths::default();
        for path in [
            PathBuf::from("/.file"),
            PathBuf::from("/.vol/child"),
            volume.join(".Spotlight-V100"),
            volume.join(".fseventsd/child"),
        ] {
            assert!(paths.contains(&path), "{}", path.display());
        }
        if volume != Path::new("/") {
            assert!(!paths.contains(&volume.join(".file")));
            assert!(!paths.contains(&volume.join(".vol")));
        }
        for name in [".Spotlight-V100", ".fseventsd"] {
            let path = volume.join(name);
            if path.exists() {
                let entry = RealFs.stat(&path).unwrap();
                assert!(entry.is_hidden());
                assert!(entry.concealed_with(true, false, true));
                assert!(RealFs.read_dir(&path).unwrap().next().is_none());
            }
        }
        for name in [
            ".file",
            ".vol",
            ".nofollow",
            ".resolve",
            ".Spotlight-V100",
            ".fseventsd",
        ] {
            let path = ordinary.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("child"), b"fixture").unwrap();
            assert!(!paths.contains(&path));
            assert!(!paths.contains(&path.join("child")));
            let entry = RealFs.stat(&path).unwrap();
            assert!(!entry.always_concealed());
            assert!(!entry.concealed_with(true, false, true));
        }
        symlink("/", ordinary.path().join("system-root")).unwrap();
        assert!(paths.contains(&ordinary.path().join("system-root/.file")));
        assert!(!paths.contains(Path::new("/.vol/../Users")));
        assert!(!paths.contains(Path::new("/Users/.Spotlight-V100")));
        let marker = RealFs.stat(Path::new("/.file")).unwrap();
        assert!(marker.is_hidden());
        assert!(marker.concealed_with(true, false, true));
    }

    #[test]
    fn root_stubs_do_not_conceal_security_prefixed_paths() {
        use std::os::unix::fs::MetadataExt as _;

        let mut paths = super::SystemPaths::default();
        let root = std::fs::metadata("/").unwrap();
        for (stub, prefix) in [("/.nofollow", "/.nofollow/"), ("/.resolve", "/.resolve/1/")] {
            if !Path::new(stub).is_dir() {
                continue;
            }
            assert!(paths.contains(Path::new(stub)));
            let entry = RealFs.stat(Path::new(stub)).unwrap();
            assert!(entry.concealed_with(true, false, true));
            assert!(RealFs.read_dir(Path::new(stub)).unwrap().next().is_none());
            let Ok(alias) = std::fs::metadata(prefix) else {
                continue;
            };
            if alias.dev() == root.dev() && alias.ino() == root.ino() {
                assert!(!paths.contains(Path::new(prefix)));
                assert!(!paths.contains(&Path::new(prefix).join("Applications")));
                assert!(!RealFs.stat(Path::new(prefix)).unwrap().always_concealed());
                assert!(RealFs.read_dir(Path::new(prefix)).unwrap().any(|entry| {
                    entry.is_ok_and(|entry| entry.name.as_ref() == "Applications")
                }));
            }
            assert!(paths.contains(Path::new(stub)));
        }
    }

    #[test]
    fn listings_and_stat_preserve_native_visibility_without_following_links() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
            .map_or_else(tempfile::tempdir, tempfile::tempdir_in)
            .unwrap();
        for name in ["bsd-hidden", "finder-hidden", ".dotfile", "ordinary"] {
            std::fs::write(dir.path().join(name), b"fixture").unwrap();
        }
        for name in ["directory", "finder-directory"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let bsd = CString::new(dir.path().join("bsd-hidden").as_os_str().as_bytes()).unwrap();
        // SAFETY: bsd is a NUL-terminated path to an owned temporary fixture.
        assert_eq!(unsafe { libc::chflags(bsd.as_ptr(), libc::UF_HIDDEN) }, 0);
        let mut info = [0_u8; 32];
        info[8] = 0x40;
        for name in ["finder-hidden", "finder-directory"] {
            let finder = CString::new(dir.path().join(name).as_os_str().as_bytes()).unwrap();
            assert_eq!(
                // SAFETY: finder is NUL-terminated and info provides the supplied readable bytes.
                unsafe {
                    libc::setxattr(
                        finder.as_ptr(),
                        c"com.apple.FinderInfo".as_ptr(),
                        info.as_ptr().cast(),
                        info.len(),
                        0,
                        libc::XATTR_NOFOLLOW,
                    )
                },
                0
            );
        }
        symlink("bsd-hidden", dir.path().join("bsd-link")).unwrap();
        symlink("finder-hidden", dir.path().join("finder-link")).unwrap();
        symlink("missing", dir.path().join("dangling")).unwrap();

        for item in RealFs.read_dir(dir.path()).unwrap() {
            let entry = item.unwrap();
            let path = dir.path().join(&*entry.name);
            let stat = RealFs.stat(&path).unwrap();
            let snapshot = super::IndexMetadata::read(&path).unwrap();
            let native = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!(snapshot.id, (native.dev(), native.ino()));
            assert_eq!(snapshot.is_symlink, native.is_symlink());
            assert_eq!(snapshot.is_dir, native.is_dir());
            let finder_hidden = matches!(&*entry.name, "finder-hidden" | "finder-directory");
            let expected = &*entry.name == "bsd-hidden" || finder_hidden;
            assert_eq!(snapshot.hidden, expected);
            // HFS+ synchronizes UF_HIDDEN into FinderInfo; APFS need not do so.
            if &*entry.name != "bsd-hidden" {
                assert_eq!(
                    super::finder_hidden(&dir.path().join(&*entry.name)).unwrap(),
                    finder_hidden,
                    "{}",
                    entry.name
                );
            }
            assert_eq!(entry.has_hidden_attribute(), expected, "{}", entry.name);
            assert_eq!(entry.is_hidden(), expected || &*entry.name == ".dotfile");
            assert_eq!(stat.attributes, entry.attributes);
            if entry.name.ends_with("link") || &*entry.name == "dangling" {
                assert_eq!(entry.kind, EntryKind::Link { is_dir: false });
            }
            if &*entry.name == ".dotfile" {
                assert!(entry.concealed_with(false, true, false));
                assert!(entry.concealed_with(false, false, false));
                assert!(!entry.concealed_with(true, true, false));
            }
        }
        for item in std::fs::read_dir(dir.path()).unwrap() {
            let item = item.unwrap();
            let entry = Entry::from_dir_entry(&item).unwrap();
            assert_eq!(
                entry.has_hidden_attribute(),
                matches!(
                    &*entry.name,
                    "bsd-hidden" | "finder-hidden" | "finder-directory"
                )
            );
        }
    }
}
