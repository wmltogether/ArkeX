// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS Finder tags extended attribute (`com.apple.metadata:_kMDItemUserTags`) and POSIX
//! file identity (`dev` + `ino`) for ArkeX tags.
//!
//! Finder stores tags as a binary property list array of strings formatted as either `"Name"` or
//! `"Name\n<color>"`, where `<color>` is Finder's label index (`0..=7`). Reading and writing the
//! xattr with `XATTR_NOFOLLOW` never follows symlinks and leaves file content and modification
//! time unchanged.
//!
//! Everything here touches the filesystem: background threads only.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use arke_core::tags::{FileId, Mark, TagColor, clean_name};
use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSArray, NSData, NSPropertyListFormat, NSPropertyListMutabilityOptions,
    NSPropertyListSerialization, NSString,
};

use crate::tag_mark::Whereabouts;

const ATTRIBUTE: &CStr = c"com.apple.metadata:_kMDItemUserTags";
/// Upper bound on an xattr value read into memory (Finder tags are tiny, typically < 1 KiB).
const LONGEST: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FinderTag {
    raw: String,
}

impl FinderTag {
    fn name(&self) -> &str {
        self.raw
            .split_once('\n')
            .map_or(self.raw.as_str(), |(name, _)| name)
    }

    fn to_mark(&self) -> Option<Mark> {
        let name = self.name();
        // Labels outside Arke's domain remain opaque instead of becoming shortened duplicates.
        if name.is_empty() || clean_name(name) != name {
            return None;
        }
        let color = self
            .raw
            .split_once('\n')
            .and_then(|(_, code)| code.trim().parse::<u8>().ok())
            .and_then(finder_code_to_color);
        Some(Mark {
            name: name.to_owned(),
            color,
        })
    }

    fn from_mark(mark: &Mark) -> Option<Self> {
        let name = clean_name(&mark.name);
        if name.is_empty() {
            return None;
        }
        let raw = match mark.color.and_then(color_to_finder_code) {
            Some(code) => format!("{name}\n{code}"),
            None => name,
        };
        Some(Self { raw })
    }
}

/// Maps macOS Finder tag label index (`1..=7`) to ArkeX's tag color palette.
const fn finder_code_to_color(code: u8) -> Option<TagColor> {
    match code {
        1 => Some(TagColor::Gray),
        2 => Some(TagColor::Green),
        3 => Some(TagColor::Purple),
        4 => Some(TagColor::Blue),
        5 => Some(TagColor::Yellow),
        6 => Some(TagColor::Red),
        7 => Some(TagColor::Orange),
        _ => None,
    }
}

/// Maps ArkeX's tag color palette to macOS Finder tag label index (`1..=7`).
const fn color_to_finder_code(color: TagColor) -> Option<u8> {
    match color {
        TagColor::Gray => Some(1),
        TagColor::Green => Some(2),
        TagColor::Purple => Some(3),
        TagColor::Blue | TagColor::Teal => Some(4),
        TagColor::Yellow => Some(5),
        TagColor::Red => Some(6),
        TagColor::Orange => Some(7),
        TagColor::Custom(_) => None,
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn read_raw_xattr(path: &CStr) -> io::Result<Option<Vec<u8>>> {
    // SAFETY: `path` and `ATTRIBUTE` are NUL-terminated; querying size with null buffer is safe.
    let len = unsafe {
        libc::getxattr(
            path.as_ptr(),
            ATTRIBUTE.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    let Ok(len) = usize::try_from(len) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOATTR) => Ok(None),
            _ => Err(error),
        };
    };
    if len > LONGEST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Finder tag metadata exceeds the supported size",
        ));
    }
    if len == 0 {
        return Ok(Some(Vec::new()));
    }
    let mut value = vec![0u8; len];
    // SAFETY: `value` is writable for `len` bytes and `path`/`ATTRIBUTE` are NUL-terminated.
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            ATTRIBUTE.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    let Ok(read) = usize::try_from(read) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOATTR) => Ok(None),
            _ => Err(error),
        };
    };
    value.truncate(read);
    Ok(Some(value))
}

fn decode_plist_tags(bytes: &[u8]) -> io::Result<Vec<FinderTag>> {
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bytes);
        // SAFETY: `data` is a valid `NSData`; format out-pointer is null.
        let plist = unsafe {
            NSPropertyListSerialization::propertyListWithData_options_format_error(
                &data,
                NSPropertyListMutabilityOptions::Immutable,
                std::ptr::null_mut(),
            )
        }
        .map_err(|_invalid_value| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Finder tag property list",
            )
        })?;
        let array = plist.downcast::<NSArray>().map_err(|_invalid_value| {
            io::Error::new(io::ErrorKind::InvalidData, "Finder tags are not an array")
        })?;
        let mut out = Vec::with_capacity(array.count());
        for ix in 0..array.count() {
            let item = array.objectAtIndex(ix);
            let string = item.downcast::<NSString>().map_err(|_invalid_value| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Finder tags contain an unsupported value",
                )
            })?;
            out.push(FinderTag {
                raw: string.to_string(),
            });
        }
        Ok(out)
    })
}

fn encode_plist_tags(tags: &[FinderTag]) -> io::Result<Vec<u8>> {
    autoreleasepool(|_| {
        let strings: Vec<_> = tags
            .iter()
            .map(|tag| NSString::from_str(&tag.raw))
            .collect();
        let array = NSArray::from_retained_slice(&strings);
        // SAFETY: `array` is a valid plist array of `NSString` values.
        let data = unsafe {
            NSPropertyListSerialization::dataWithPropertyList_format_options_error(
                &array,
                NSPropertyListFormat::BinaryFormat_v1_0,
                0,
            )
        }
        .map_err(|err| io::Error::other(err.localizedDescription().to_string()))?;
        Ok(data.to_vec())
    })
}

fn read_finder_tags(path: &CStr) -> io::Result<Vec<FinderTag>> {
    let Some(bytes) = read_raw_xattr(path)? else {
        return Ok(Vec::new());
    };
    decode_plist_tags(&bytes)
}

/// Reads Finder tags stored on `path`; returns empty if none exist or the item cannot be read.
pub fn read(path: &Path) -> Vec<Mark> {
    c_path(path)
        .and_then(|path| read_finder_tags(&path))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|tag| tag.to_mark())
        .collect()
}

/// Writes `now` tags to `path`'s Finder tag xattr while preserving existing tags not in `ours`.
pub fn write(path: &Path, now: &[Mark], ours: &dyn Fn(&str) -> bool) -> io::Result<()> {
    let path = c_path(path)?;
    let existing = read_finder_tags(&path)?;
    let mut merged: Vec<FinderTag> = existing
        .iter()
        .filter(|tag| !ours(tag.name()))
        .cloned()
        .collect();
    for mark in now {
        let Some(tag) = FinderTag::from_mark(mark) else {
            continue;
        };
        if !merged
            .iter()
            .any(|seen| arke_core::tags::same_name(seen.name(), tag.name()))
        {
            merged.push(tag);
        }
    }
    if merged == existing {
        return Ok(());
    }
    let done = if merged.is_empty() {
        // SAFETY: `path` and `ATTRIBUTE` are NUL-terminated.
        unsafe { libc::removexattr(path.as_ptr(), ATTRIBUTE.as_ptr(), libc::XATTR_NOFOLLOW) }
    } else {
        let bytes = encode_plist_tags(&merged)?;
        // SAFETY: `path` and `ATTRIBUTE` are NUL-terminated and `bytes` is valid for its length.
        unsafe {
            libc::setxattr(
                path.as_ptr(),
                ATTRIBUTE.as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        }
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// POSIX/APFS file identity (`st_dev`, `st_ino`) without following symlinks.
pub fn file_id(path: &Path) -> Option<FileId> {
    let metadata = path.symlink_metadata().ok()?;
    Some(FileId {
        volume: metadata.dev(),
        item: metadata.ino().into(),
    })
}

/// Locating an arbitrary item by inode without elevated directory traversal is not supported.
pub const fn locate(_id: FileId, _last: &Path) -> Whereabouts {
    Whereabouts::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_xattr(file: &Path, bytes: &[u8]) {
        let path = c_path(file).unwrap();
        // SAFETY: Both strings are NUL-terminated and bytes is readable for its length.
        let result = unsafe {
            libc::setxattr(
                path.as_ptr(),
                ATTRIBUTE.as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
    }

    fn stored_strings(file: &Path) -> Vec<String> {
        let bytes = read_raw_xattr(&c_path(file).unwrap()).unwrap().unwrap();
        autoreleasepool(|_| {
            let data = NSData::with_bytes(&bytes);
            // SAFETY: data is valid and the optional format pointer is null.
            let plist = unsafe {
                NSPropertyListSerialization::propertyListWithData_options_format_error(
                    &data,
                    NSPropertyListMutabilityOptions::Immutable,
                    std::ptr::null_mut(),
                )
            }
            .unwrap();
            let array = plist.downcast::<NSArray>().unwrap();
            (0..array.count())
                .map(|ix| {
                    array
                        .objectAtIndex(ix)
                        .downcast::<NSString>()
                        .unwrap()
                        .to_string()
                })
                .collect()
        })
    }

    fn own_mark() -> Mark {
        Mark {
            name: "Arke".to_owned(),
            color: Some(TagColor::Blue),
        }
    }

    #[test]
    fn writing_own_tags_preserves_raw_foreign_labels() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("foreign.txt");
        std::fs::write(&file, b"owned fixture").unwrap();
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        seed_xattr(
            &file,
            r#"<?xml version="1.0"?><plist version="1.0"><array>
<string>Foreign label longer than twenty characters&#10;6</string>
<string>Client, &quot;quoted&quot; agreement&#10;0</string>
<string>Future&#10;9</string>
<string>  外部のタグ  &#10;2</string>
</array></plist>"#
                .as_bytes(),
        );

        write(&file, &[own_mark()], &|name| name == "Arke").unwrap();
        let foreign: Vec<_> = stored_strings(&file)
            .into_iter()
            .filter(|value| value != "Arke\n4")
            .collect();
        assert_eq!(
            foreign,
            [
                "Foreign label longer than twenty characters\n6",
                "Client, \"quoted\" agreement\n0",
                "Future\n9",
                "  外部のタグ  \n2",
            ]
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"owned fixture");
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            modified
        );
    }

    fn rejected_xattr_is_unchanged(bytes: &[u8]) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unsupported.txt");
        std::fs::write(&file, b"owned fixture").unwrap();
        seed_xattr(&file, bytes);
        assert!(write(&file, &[own_mark()], &|name| name == "Arke").is_err());
        let path = c_path(&file).unwrap();
        let mut stored = vec![0; bytes.len()];
        // SAFETY: Strings are NUL-terminated and stored is writable for its length.
        let count = unsafe {
            libc::getxattr(
                path.as_ptr(),
                ATTRIBUTE.as_ptr(),
                stored.as_mut_ptr().cast(),
                stored.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        assert_eq!(usize::try_from(count).unwrap(), bytes.len());
        assert_eq!(stored, bytes);
    }

    #[test]
    fn writing_own_tags_does_not_replace_malformed_xattr() {
        rejected_xattr_is_unchanged(b"not a property list");
    }

    #[test]
    fn writing_own_tags_does_not_replace_an_empty_xattr() {
        rejected_xattr_is_unchanged(b"");
    }

    #[test]
    fn writing_own_tags_does_not_replace_an_unsupported_plist() {
        rejected_xattr_is_unchanged(
            br#"<plist version="1.0"><array><integer>3</integer></array></plist>"#,
        );
    }

    #[test]
    fn writing_own_tags_does_not_replace_an_oversized_plist() {
        let text = format!(
            "<plist version=\"1.0\"><array><string>{}</string></array></plist>",
            "x".repeat(65_536)
        );
        rejected_xattr_is_unchanged(text.as_bytes());
    }

    #[test]
    fn writing_tags_on_a_symlink_leaves_its_target_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link");
        std::fs::write(&target, b"owned target").unwrap();
        let raw = br#"<plist version="1.0"><array><string>External</string></array></plist>"#;
        seed_xattr(&target, raw);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let modified = std::fs::metadata(&target).unwrap().modified().unwrap();
        if let Err(error) = write(&link, &[own_mark()], &|_| true) {
            assert!(matches!(
                error.raw_os_error(),
                Some(libc::EPERM | libc::ENOTSUP)
            ));
        }
        assert_eq!(
            read_raw_xattr(&c_path(&target).unwrap()).unwrap().unwrap(),
            raw
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"owned target");
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            modified
        );
    }

    #[test]
    fn finder_tag_xattr_round_trips_and_preserves_external_tags() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tagged.txt");
        std::fs::write(&file, b"hello").unwrap();

        assert!(read(&file).is_empty());

        let initial = vec![
            Mark {
                name: "Work".to_owned(),
                color: Some(TagColor::Blue),
            },
            Mark {
                name: "External".to_owned(),
                color: Some(TagColor::Red),
            },
        ];
        write(&file, &initial, &|_| true).unwrap();
        assert_eq!(read(&file), initial);

        // Replacing only tags recognized as `ours` keeps `"External"` untouched.
        let updated = vec![Mark {
            name: "Urgent".to_owned(),
            color: Some(TagColor::Orange),
        }];
        write(&file, &updated, &|name| name != "External").unwrap();
        assert_eq!(
            read(&file),
            vec![
                Mark {
                    name: "External".to_owned(),
                    color: Some(TagColor::Red),
                },
                Mark {
                    name: "Urgent".to_owned(),
                    color: Some(TagColor::Orange),
                },
            ]
        );

        // Clearing all tags removes the xattr cleanly.
        write(&file, &[], &|_| true).unwrap();
        assert!(read(&file).is_empty());
        assert!(read_raw_xattr(&c_path(&file).unwrap()).unwrap().is_none());
    }

    #[test]
    fn file_id_survives_rename_on_same_volume() {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("a.txt");
        let after = dir.path().join("b.txt");
        std::fs::write(&before, b"id").unwrap();
        let id_before = file_id(&before).expect("file id before rename");
        std::fs::rename(&before, &after).unwrap();
        let id_after = file_id(&after).expect("file id after rename");
        assert_eq!(id_before, id_after);
    }
}
