// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Symlinks and junctions: where they point.
//!
//! Reading a link's target is file system I/O (it opens the reparse point), so call these from a
//! background thread. Nothing here follows a link into its target.

use std::io;
use std::path::{Component, Path, PathBuf};

/// The target of the symlink or junction at `link`, as an absolute path without the `\\?\` prefix.
/// Relative symlink targets are resolved against the link's folder (`..` included, without asking
/// the file system). The target may not exist (a dangling link).
///
/// # Errors
/// When `link` is not a link or can't be read.
pub fn link_target(link: &Path) -> io::Result<PathBuf> {
    let raw = std::fs::read_link(link)?;
    Ok(resolve_target(link, &raw))
}

/// Turns the raw target read from `link` into what the user should see and where "Go to link
/// target" goes. Pure: no file system access.
pub fn resolve_target(link: &Path, raw: &Path) -> PathBuf {
    #[cfg(windows)]
    let plain = strip_verbatim(raw);
    #[cfg(not(windows))]
    let plain = raw.to_path_buf();
    let absolute = if plain.has_root() || plain.components().next().is_some_and(is_prefix) {
        plain
    } else {
        link.parent().unwrap_or(link).join(plain)
    };
    crate::path::normalize(&absolute)
}

const fn is_prefix(c: Component<'_>) -> bool {
    matches!(c, Component::Prefix(_))
}

/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\server\share` becomes `\\server\share` (and the NT form
/// `\??\` that junctions store the same way). Other paths are returned unchanged.
#[cfg(windows)]
pub fn strip_verbatim(path: &Path) -> PathBuf {
    use std::path::Prefix;
    if let Some(stripped) = strip_lead(path) {
        return stripped;
    }
    // A verbatim prefix std already parsed (e.g. built from components).
    if let Some(Component::Prefix(p)) = path.components().next()
        && let Prefix::VerbatimDisk(letter) = p.kind()
    {
        let rest: PathBuf = path.components().skip(1).collect();
        return Path::new(&format!("{}:\\", char::from(letter))).join(rest);
    }
    path.to_path_buf()
}

/// `path` without a leading `\\?\` or `\??\` (and `UNC\` after it), compared as UTF-16 so a
/// target that isn't valid Unicode keeps every unit (a lossy string would turn them into U+FFFD
/// and "Go to link target" would look for a path that doesn't exist).
#[cfg(windows)]
fn strip_lead(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let rest = [r"\\?\", r"\??\"]
        .into_iter()
        .find_map(|lead| wide.strip_prefix(units(lead).as_slice()))?;
    let out = match rest.strip_prefix(units(r"UNC\").as_slice()) {
        Some(unc) => [units(r"\\").as_slice(), unc].concat(),
        None => rest.to_vec(),
    };
    Some(PathBuf::from(OsString::from_wide(&out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A target whose name isn't valid Unicode (a lone surrogate, allowed on NTFS) keeps it.
    #[cfg(windows)]
    #[test]
    fn a_target_that_isnt_unicode_keeps_its_name() {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        let tail: Vec<u16> = [u16::from(b'x'), 0xDC00].to_vec();
        let raw: Vec<u16> = [
            r"\\?\D:\data\".encode_utf16().collect::<Vec<u16>>(),
            tail.clone(),
        ]
        .concat();
        let target = resolve_target(Path::new(r"C:\link"), Path::new(&OsString::from_wide(&raw)));
        let want: Vec<u16> = [r"D:\data\".encode_utf16().collect::<Vec<u16>>(), tail].concat();
        assert_eq!(target.as_os_str().encode_wide().collect::<Vec<u16>>(), want);
    }

    #[cfg(windows)]
    #[test]
    fn targets_lose_the_verbatim_prefix() {
        let link = Path::new(r"C:\work\link");
        assert_eq!(
            resolve_target(link, Path::new(r"\\?\D:\data\proj")),
            PathBuf::from(r"D:\data\proj")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"\??\D:\data")),
            PathBuf::from(r"D:\data")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"\\?\UNC\nas\share\x")),
            PathBuf::from(r"\\nas\share\x")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"E:\plain")),
            PathBuf::from(r"E:\plain")
        );
    }

    /// Relative symlinks point from the link's own folder.
    #[cfg(windows)]
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn relative_targets_resolve_from_the_link_folder() {
        let link = Path::new(r"C:\work\sub\link");
        assert_eq!(
            resolve_target(link, Path::new(r"..\other\file.txt")),
            PathBuf::from(r"C:\work\other\file.txt")
        );
        assert_eq!(
            resolve_target(link, Path::new("sibling")),
            PathBuf::from(r"C:\work\sub\sibling")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlinks_resolve_relative_dangling_and_windows_like_targets() {
        let link = Path::new("/work/sub/link");
        assert_eq!(
            resolve_target(link, Path::new("../other/file.txt")),
            PathBuf::from("/work/other/file.txt")
        );
        assert_eq!(
            resolve_target(link, Path::new("sibling")),
            PathBuf::from("/work/sub/sibling")
        );
        assert_eq!(
            resolve_target(link, Path::new("/var/data/../file.txt")),
            PathBuf::from("/var/file.txt")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"\\?\D:\data\proj")),
            PathBuf::from(r"/work/sub/\\?\D:\data\proj")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"\??\D:\data")),
            PathBuf::from(r"/work/sub/\??\D:\data")
        );
        assert_eq!(
            resolve_target(link, Path::new(r"\\?\UNC\nas\share\x")),
            PathBuf::from(r"/work/sub/\\?\UNC\nas\share\x")
        );

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        let other = dir.path().join("other");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let real_target = other.join("file.txt");
        std::fs::write(&real_target, "x").unwrap();
        let rel_link = sub.join("rel-link");
        std::os::unix::fs::symlink("../other/file.txt", &rel_link).unwrap();
        assert_eq!(link_target(&rel_link).unwrap(), real_target);
        assert!(link_target(&real_target).is_err());

        let dangling_link = sub.join("dangling-link");
        std::os::unix::fs::symlink("../missing/gone.txt", &dangling_link).unwrap();
        assert_eq!(
            link_target(&dangling_link).unwrap(),
            dir.path().join("missing/gone.txt")
        );

        let literal_name = Path::new(r"\\?\D:\data\proj");
        assert!(literal_name.is_relative());
        let literal_target = sub.join(literal_name);
        std::fs::write(&literal_target, "x").unwrap();
        let literal_link = sub.join("win-prefix-link");
        std::os::unix::fs::symlink(literal_name, &literal_link).unwrap();
        assert_eq!(link_target(&literal_link).unwrap(), literal_target);
    }

    #[cfg(unix)]
    #[test]
    fn unix_directory_links_are_browsable_and_remain_links() {
        use crate::fs::{Fs as _, RealFs};

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        let link = temp.path().join("linked-folder");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink("folder", &link).unwrap();

        let listed = RealFs
            .read_dir(temp.path())
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| &*entry.name == "linked-folder")
            .unwrap();
        assert_eq!(listed.kind, crate::EntryKind::Link { is_dir: true });
        assert_eq!(RealFs.stat(&link).unwrap().kind, listed.kind);
        std::fs::remove_dir(folder).unwrap();
        assert_eq!(
            RealFs.stat(&link).unwrap().kind,
            crate::EntryKind::Link { is_dir: false }
        );
    }

    /// Temp folder for link tests, removed afterwards.
    #[cfg(windows)]
    struct Sandbox(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    #[cfg(windows)]
    impl Sandbox {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-link-{tag}-"))
                .tempdir()
                .unwrap();
            Self(guard.path().to_path_buf(), guard)
        }
    }

    /// A real junction (`mklink /J` needs no admin rights) reads back as its target, listed as a
    /// folder link.
    #[cfg(windows)]
    #[test]
    fn junction_target_is_read_without_following() {
        let sb = Sandbox::new("junction");
        let target = sb.0.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("inside.txt"), "x").unwrap();
        let link = sb.0.join("link");
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "failed to create junction");
        let same = |a: &Path, b: &Path| {
            std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
        };
        assert!(same(&link_target(&link).unwrap(), &target));
        let meta = std::fs::symlink_metadata(&link).unwrap();
        let entry = crate::Entry::from_metadata("link", &meta, || link.clone());
        assert_eq!(entry.kind, crate::EntryKind::Link { is_dir: true });
        // Not a link: an error, not a guess.
        assert!(link_target(&target).is_err());
    }

    /// File symlinks need Developer Mode or admin rights; skipped when Windows refuses.
    #[cfg(windows)]
    #[test]
    fn file_symlink_target_when_allowed() {
        let sb = Sandbox::new("symlink");
        let target = sb.0.join("real.txt");
        std::fs::write(&target, "x").unwrap();
        let link = sb.0.join("link.txt");
        if std::os::windows::fs::symlink_file("real.txt", &link).is_err() {
            // No symlink privilege on this machine: nothing to check.
            return;
        }
        let same = |a: &Path, b: &Path| {
            std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
        };
        assert!(same(&link_target(&link).unwrap(), &target));
        let meta = std::fs::symlink_metadata(&link).unwrap();
        let entry = crate::Entry::from_metadata("link.txt", &meta, || link.clone());
        assert_eq!(entry.kind, crate::EntryKind::Link { is_dir: false });
    }
}
