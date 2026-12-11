use std::ffi::CString;
use std::io;
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use arke_core::Fs;
use arke_core::fs::{DirIter, WatchCallback, WatchEvent};

const FINDER_INVISIBLE: u16 = 0x4000;

/// The filesystem view for This Mac. Other searches keep using the original filesystem.
pub fn home_index_fs(fs: Arc<dyn Fs>, home: PathBuf) -> Arc<dyn Fs> {
    Arc::new(HomeIndexFs { fs, home })
}

struct HomeIndexFs {
    fs: Arc<dyn Fs>,
    home: PathBuf,
}

/// Whether a path is lexically inside the home index's scope. Reads no file metadata.
pub fn home_index_includes_path(home: &Path, path: &Path) -> bool {
    path.strip_prefix(home).is_ok_and(|rest| {
        rest.components().all(
            |part| matches!(part, Component::Normal(name) if !name.as_bytes().starts_with(b".")),
        )
    })
}

impl Fs for HomeIndexFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.stat(path)?;
        let dir = path.to_path_buf();
        Ok(Box::new(self.fs.read_dir(path)?.filter_map(move |item| {
            let entry = match item {
                Ok(entry) => entry,
                Err(err) => return Some(Err(err)),
            };
            if entry.name.starts_with('.') || entry.is_hidden() {
                return None;
            }
            match visible(&dir.join(&*entry.name), true) {
                Ok(true) => Some(Ok(entry)),
                Ok(false) => None,
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => Some(Err(err)),
            }
        })))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        if !home_index_includes_path(&self.home, path) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let ancestors: Vec<_> = path.ancestors().take_while(|p| *p != self.home).collect();
        for part in ancestors.into_iter().rev() {
            if !visible(part, part == path)? {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        self.fs.stat(path)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.fs.watch(path, callback)
    }

    fn watch_tree(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        let home = self.home.clone();
        self.fs.watch_tree(
            path,
            Box::new(move |event| match event {
                WatchEvent::Changed(mut paths) => {
                    paths.retain(|path| home_index_includes_path(&home, path));
                    if !paths.is_empty() {
                        callback(WatchEvent::Changed(paths));
                    }
                }
                WatchEvent::Rescan => callback(WatchEvent::Rescan),
            }),
        )
    }

    fn watch_discovers_subtrees(&self) -> bool {
        true
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read_head(path, len)
    }
}

fn visible(path: &Path, allow_symlink: bool) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.st_flags() & libc::UF_HIDDEN != 0
        || (!allow_symlink && metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    let name = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut finder_info = [0; 32];
    // SAFETY: The name is NUL-terminated and the buffer is writable for the supplied length.
    let len = unsafe {
        libc::getxattr(
            name.as_ptr(),
            c"com.apple.FinderInfo".as_ptr(),
            finder_info.as_mut_ptr().cast(),
            finder_info.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if len < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOATTR | libc::ENOTSUP) => Ok(true),
            _ => Err(error),
        };
    }
    Ok(len < 10 || u16::from_be_bytes([finder_info[8], finder_info[9]]) & FINDER_INVISIBLE == 0)
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;
    use std::time::{Duration, Instant};

    use arke_core::index_query::Clock;
    use arke_core::index_service::{IndexOptions, IndexService};
    use parking_lot::Mutex;

    use super::*;

    /// Wraps `RealFs` with a manually driven `watch_tree` so macOS home index tests stay
    /// deterministic without waiting on kernel FSEvents delivery.
    #[derive(Default)]
    struct ControlledWatchFs {
        watchers: Mutex<Vec<Weak<WatchCallback>>>,
    }

    impl ControlledWatchFs {
        fn emit(&self, paths: Vec<PathBuf>) {
            let callbacks: Vec<Arc<WatchCallback>> = {
                let mut watchers = self.watchers.lock();
                watchers.retain(|w| w.strong_count() > 0);
                watchers.iter().filter_map(Weak::upgrade).collect()
            };
            for cb in callbacks {
                cb(WatchEvent::Changed(paths.clone()));
            }
        }
    }

    impl Fs for ControlledWatchFs {
        fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
            arke_core::RealFs.read_dir(path)
        }

        fn stat(&self, path: &Path) -> io::Result<Entry> {
            arke_core::RealFs.stat(path)
        }

        fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
            arke_core::RealFs.watch(path, on_event)
        }

        fn watch_tree(&self, _path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
            let cb = Arc::new(on_event);
            self.watchers.lock().push(Arc::downgrade(&cb));
            Ok(Box::new(cb))
        }

        fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
            arke_core::RealFs.read(path, max_len)
        }

        fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
            arke_core::RealFs.read_head(path, len)
        }
    }

    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(5), "timeout: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn found_paths(service: &IndexService, query: &str) -> Vec<PathBuf> {
        let mut hits: Vec<PathBuf> = service
            .search(query, Clock::default(), 20, false)
            .into_iter()
            .map(|hit| hit.path)
            .collect();
        hits.sort();
        hits
    }

    fn chflags(flag: &str, path: &Path) {
        assert!(
            std::process::Command::new("/usr/bin/chflags")
                .arg(flag)
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    }

    fn set_finder_invisible(path: &Path) {
        assert!(
            std::process::Command::new("/usr/bin/xattr")
                .args([
                    "-wx",
                    "com.apple.FinderInfo",
                    "0000000000000000400000000000000000000000000000000000000000000000",
                ])
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    }

    fn clear_finder_invisible(path: &Path) {
        assert!(
            std::process::Command::new("/usr/bin/xattr")
                .args([
                    "-wx",
                    "com.apple.FinderInfo",
                    "0000000000000000000000000000000000000000000000000000000000000000",
                ])
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn home_view_skips_dot_names_hidden_flags_finder_info_and_symlink_contents() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let outside = root.join("outside");
        std::fs::create_dir_all(home.join(".private")).unwrap();
        std::fs::create_dir_all(home.join("HiddenFolder")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        for path in [
            home.join("visible"),
            home.join(".secret"),
            home.join(".private/note"),
            home.join("HiddenFolder/note"),
            home.join("finder-hidden"),
            outside.join("note"),
        ] {
            std::fs::write(path, "fixture").unwrap();
        }
        std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/chflags")
                .arg("hidden")
                .arg(home.join("HiddenFolder"))
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("/usr/bin/xattr")
                .args([
                    "-wx",
                    "com.apple.FinderInfo",
                    "0000000000000000400000000000000000000000000000000000000000000000"
                ])
                .arg(home.join("finder-hidden"))
                .status()
                .unwrap()
                .success()
        );
        let fs = home_index_fs(Arc::new(arke_core::RealFs), home.clone());
        let mut names: Vec<_> = fs
            .read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().name)
            .collect();
        names.sort_unstable();
        assert_eq!(
            names.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
            ["linked", "visible"]
        );
        for path in [
            ".private/note",
            "HiddenFolder/note",
            "finder-hidden",
            "linked/note",
        ] {
            assert_eq!(
                fs.stat(&home.join(path)).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
    }

    #[test]
    fn home_index_reconciles_unhide_dot_rename_hide_and_visible_move() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let outside = root.join("outside");
        let bsd_hidden = home.join("BsdHidden");
        let finder_hidden = home.join("FinderHidden");
        let dot_hidden = home.join(".dot-hidden");
        let dot_revealed = home.join("DotRevealed");
        let movable = home.join("Movable");
        let moved = home.join("Moved");
        let excluded_dir = dot_revealed.join("Excluded");

        for dir in [
            bsd_hidden.join("sub"),
            finder_hidden.join("sub"),
            dot_hidden.join("sub"),
            dot_hidden.join("Excluded"),
            movable.join("sub"),
            outside.clone(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(bsd_hidden.join("sub/bsd-secret.txt"), "fixture").unwrap();
        std::fs::write(finder_hidden.join("sub/finder-secret.txt"), "fixture").unwrap();
        std::fs::write(dot_hidden.join("sub/dot-secret.txt"), "fixture").unwrap();
        std::fs::write(dot_hidden.join("Excluded/excluded-secret.txt"), "fixture").unwrap();
        std::fs::write(movable.join("sub/movable-note.txt"), "fixture").unwrap();
        std::fs::write(outside.join("outside-target.txt"), "fixture").unwrap();
        std::os::unix::fs::symlink(&outside, bsd_hidden.join("linked")).unwrap();

        chflags("hidden", &bsd_hidden);
        set_finder_invisible(&finder_hidden);

        let controlled = Arc::new(ControlledWatchFs::default());
        let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
        let opts = IndexOptions {
            roots: vec![home.clone()],
            cache: None,
            threads: 2,
            thread_init: Arc::new(|| {}),
            refresh_after: Duration::from_hours(24),
            journal: None,
            can_build: Arc::new(|| true),
            skip_build_dirs: true,
            passive: false,
            excluded: vec![excluded_dir],
            max_items: None,
            incremental: false,
        };
        let service = IndexService::start(fs, opts, || {});
        wait_for("initial home index ready", || {
            let status = service.status();
            status.count.is_some() && status.scanning.is_none()
        });
        assert!(found_paths(&service, "bsd-secret").is_empty());
        assert!(found_paths(&service, "finder-secret").is_empty());
        assert!(found_paths(&service, "dot-secret").is_empty());
        assert_eq!(
            found_paths(&service, "movable-note"),
            vec![movable.join("sub/movable-note.txt")]
        );

        // 1. Clear UF_HIDDEN: only the top directory event arrives. Descendants appear while
        //    symlink targets stay unindexed.
        chflags("nohidden", &bsd_hidden);
        controlled.emit(vec![bsd_hidden.clone()]);
        wait_for("bsd-unhidden descendant found", || {
            found_paths(&service, "bsd-secret") == vec![bsd_hidden.join("sub/bsd-secret.txt")]
        });
        assert_eq!(
            found_paths(&service, "linked"),
            vec![bsd_hidden.join("linked")]
        );
        assert!(found_paths(&service, "outside-target").is_empty());

        // 2. Clear FinderInfo invisible bit: only the top directory event arrives.
        clear_finder_invisible(&finder_hidden);
        controlled.emit(vec![finder_hidden.clone()]);
        wait_for("finder-unhidden descendant found", || {
            found_paths(&service, "finder-secret")
                == vec![finder_hidden.join("sub/finder-secret.txt")]
        });

        // 3. Rename dot-directory into visible scope: old dot path is filtered out lexically and
        //    the newly visible top directory reconciles descendants while preserving exclusions.
        std::fs::rename(&dot_hidden, &dot_revealed).unwrap();
        controlled.emit(vec![dot_hidden, dot_revealed.clone()]);
        wait_for("dot-renamed descendant found", || {
            found_paths(&service, "dot-secret") == vec![dot_revealed.join("sub/dot-secret.txt")]
        });
        assert!(found_paths(&service, "excluded-secret").is_empty());

        // 4. Hide again with UF_HIDDEN (suppresses descendants), mutate while hidden, then unhide.
        chflags("hidden", &bsd_hidden);
        controlled.emit(vec![bsd_hidden.clone()]);
        wait_for("re-hidden descendants suppressed", || {
            found_paths(&service, "bsd-secret").is_empty()
        });
        std::fs::remove_file(bsd_hidden.join("sub/bsd-secret.txt")).unwrap();
        std::fs::write(bsd_hidden.join("sub/bsd-restored.txt"), "fixture").unwrap();
        chflags("nohidden", &bsd_hidden);
        controlled.emit(vec![bsd_hidden.clone()]);
        wait_for("re-unhidden descendants reconciled", || {
            found_paths(&service, "bsd-restored") == vec![bsd_hidden.join("sub/bsd-restored.txt")]
                && found_paths(&service, "bsd-secret").is_empty()
        });

        // 5. Visible-to-visible directory move converges under the new path.
        std::fs::rename(&movable, &moved).unwrap();
        controlled.emit(vec![movable, moved.clone()]);
        wait_for("visible-to-visible move converged", || {
            found_paths(&service, "movable-note") == vec![moved.join("sub/movable-note.txt")]
        });

        // 6. Move out into hidden dot-directory suppresses old descendants.
        let moved_out = home.join(".archived");
        std::fs::rename(&moved, &moved_out).unwrap();
        controlled.emit(vec![moved, moved_out]);
        wait_for("moved-out descendants suppressed", || {
            found_paths(&service, "movable-note").is_empty()
        });
    }

    #[test]
    fn home_index_skips_unreadable_subdir_while_reconciling_readable_siblings() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let revealed = home.join("Revealed");
        let readable = revealed.join("readable");
        let locked = revealed.join("locked");
        std::fs::create_dir_all(&readable).unwrap();
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(readable.join("ok-note.txt"), "fixture").unwrap();
        std::fs::write(locked.join("denied-note.txt"), "fixture").unwrap();
        chflags("hidden", &revealed);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let controlled = Arc::new(ControlledWatchFs::default());
        let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
        let opts = IndexOptions {
            roots: vec![home],
            cache: None,
            threads: 2,
            thread_init: Arc::new(|| {}),
            refresh_after: Duration::from_hours(24),
            journal: None,
            can_build: Arc::new(|| true),
            skip_build_dirs: true,
            passive: false,
            excluded: Vec::new(),
            max_items: None,
            incremental: false,
        };
        let service = IndexService::start(fs, opts, || {});
        wait_for("initial home index ready", || {
            let status = service.status();
            status.count.is_some() && status.scanning.is_none()
        });

        chflags("nohidden", &revealed);
        controlled.emit(vec![revealed]);
        wait_for("readable sibling discovered despite unreadable dir", || {
            found_paths(&service, "ok-note") == vec![readable.join("ok-note.txt")]
        });
        assert!(found_paths(&service, "denied-note").is_empty());

        // Restore permissions so tempfile cleanup succeeds cleanly.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}
