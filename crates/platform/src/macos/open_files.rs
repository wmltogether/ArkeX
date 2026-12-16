//! Metadata-only detection of the user's visible writable vnode descriptors through libproc.
//! Inaccessible processes and descriptors closed during the snapshot cannot be observed.

use std::ffi::c_int;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

#[repr(C)]
struct WriteTarget {
    dev: u64,
    ino: u64,
}

unsafe extern "C" {
    fn arkex_written_among(targets: *const WriteTarget, count: usize) -> c_int;
}

/// Finds an item still being written, including descendants of directory items and hard links.
/// Background thread. No contents are opened, no processes are stopped, and no locks are taken.
pub fn written_among(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let mut pending = paths.to_vec();
    while let Some(path) = pending.pop() {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                pending.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
            }
        } else if metadata.is_file() {
            candidates.push((path, metadata.dev(), metadata.ino()));
        }
    }
    // A vnode's reported path can switch to a newly created hard link outside the source tree.
    // Match inode identity from non-following listings, never infer containment from that path.
    candidates.sort_unstable_by_key(|(_, dev, ino)| (*dev, *ino));
    candidates.dedup_by_key(|(_, dev, ino)| (*dev, *ino));
    let targets: Vec<_> = candidates
        .iter()
        .map(|(_, dev, ino)| WriteTarget {
            dev: *dev,
            ino: *ino,
        })
        .collect();
    // SAFETY: The sorted array remains alive for this synchronous call. The SDK shim only reads
    // its identities and returns an index, never retains a pointer or accesses file contents.
    let found = unsafe { arkex_written_among(targets.as_ptr(), targets.len()) };
    usize::try_from(found)
        .ok()?
        .checked_sub(1)
        .and_then(|index| candidates.get(index).map(|(path, _, _)| path.clone()))
}

/// Whether this item, or anything inside a directory item, has a visible writer.
pub fn is_being_written(path: &Path) -> bool {
    written_among(&[path.to_path_buf()]).is_some()
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Read as _;
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn writers_readers_hard_links_and_directory_boundaries_are_distinguished() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("files");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("data.bin");
        let writer = File::create(&file).unwrap();
        let link = temp.path().join("same.bin");
        fs::hard_link(&file, &link).unwrap();
        assert!(is_being_written(&file));
        assert!(is_being_written(&link));
        assert!(is_being_written(&folder));
        let lookalike = temp.path().join("file");
        fs::create_dir(&lookalike).unwrap();
        assert!(!is_being_written(&lookalike));
        drop(writer);
        let _reader = File::open(&file).unwrap();
        assert!(!is_being_written(&file));
        assert!(!is_being_written(&folder));

        let outside = temp.path().join("outside.bin");
        let _outside_writer = File::create(&outside).unwrap();
        symlink(&outside, folder.join("linked.bin")).unwrap();
        assert!(!is_being_written(&folder), "symlinks are not followed");

        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "exec 3>\"$1\"; printf ready; read -r done",
                "writer-fixture",
            ])
            .arg(&file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0; 5];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        let external_writer = is_being_written(&file);
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(&ready, b"ready");
        assert!(external_writer, "another process's descriptor is observed");
        assert!(!is_being_written(&file));
    }
}
