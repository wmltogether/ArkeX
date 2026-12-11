use std::fs::{self, File};
use std::ops::ControlFlow;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use arke_core::fs::{DirIter, Fs, RealFs, WatchCallback};
use arke_core::index::{BuildProgress, Index, Overlay};

use super::*;

#[derive(Default)]
struct BulkFs {
    fallbacks: AtomicUsize,
    cancelled: AtomicBool,
}

impl BulkFs {
    fn finish(&self, path: &Path, result: io::Result<Vec<Entry>>) -> io::Result<DirIter> {
        match result {
            Ok(entries) => Ok(Box::new(entries.into_iter().map(Ok))),
            Err(err) if self.cancelled.load(Ordering::Relaxed) => Err(err),
            Err(_) => {
                self.fallbacks.fetch_add(1, Ordering::Relaxed);
                RealFs.read_dir(path)
            }
        }
    }
}

impl Fs for BulkFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.finish(
            path,
            read_bulk(path, || self.cancelled.load(Ordering::Relaxed)),
        )
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        RealFs.stat(path)
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        RealFs.watch(path, on_event)
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        RealFs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, length: u64) -> io::Result<Vec<u8>> {
        RealFs.read_head(path, length)
    }
}

fn sort(entries: &mut [Entry]) {
    entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
}

fn assert_entries(actual: Vec<Entry>, expected: Vec<Entry>) {
    let mut actual = actual;
    let mut expected = expected;
    sort(&mut actual);
    sort(&mut expected);
    assert_eq!(actual.len(), expected.len());
    for (a, b) in actual.iter().zip(&expected) {
        assert_eq!(
            (&a.name, a.kind, a.size, a.modified, a.created, a.attributes),
            (&b.name, b.kind, b.size, b.modified, b.created, b.attributes)
        );
    }
}

#[test]
fn macos_bulk_listing_matches_native_entries_across_batches() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let file = root.join(r"café\分析.txt");
    fs::write(&file, b"metadata fixture").unwrap();
    fs::hard_link(&file, root.join("hard-link.txt")).unwrap();
    fs::write(root.join(".hidden"), b"hidden").unwrap();
    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let folder = root.join("資料");
    fs::create_dir(&folder).unwrap();
    symlink(&folder, root.join("dir-link")).unwrap();
    symlink("資料", root.join("rel-dir-link")).unwrap();
    symlink("hard-link.txt", root.join("file-link")).unwrap();
    symlink(root.join("missing"), root.join("broken-link")).unwrap();
    symlink("loop-link", root.join("loop-link")).unwrap();
    symlink(".", root.join("self-link")).unwrap();
    let locked = root.join("locked");
    fs::create_dir_all(locked.join("inside")).unwrap();
    symlink("locked/inside", root.join("denied-dir-link")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let restore_locked = RestoreMode(locked);
    assert!(read_bulk(&folder, || false).unwrap().is_empty());
    fs::write(root.join("MiXeD.txt"), b"original spelling").unwrap();
    let alternate = root.join("mixed.txt");
    if !alternate.exists() {
        fs::write(alternate, b"separate file").unwrap();
    }
    File::create_new(root.join("sparse.bin"))
        .unwrap()
        .set_len((1 << 32) + 13)
        .unwrap();

    File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .set_modified(UNIX_EPOCH - Duration::from_millis(1750))
        .unwrap();
    let long = "report".repeat(22);
    for n in 0..1024 {
        File::create_new(root.join(format!("{long}-{n:04}"))).unwrap();
    }
    let bulk_entries = read_bulk(root, || false).unwrap();
    let native_entries: Vec<Entry> = RealFs
        .read_dir(root)
        .unwrap()
        .collect::<io::Result<_>>()
        .unwrap();
    let kind_of = |name: &str| {
        bulk_entries
            .iter()
            .find(|entry| &*entry.name == name)
            .unwrap()
            .kind
    };
    assert_eq!(kind_of("dir-link"), EntryKind::Link { is_dir: true });
    assert_eq!(kind_of("rel-dir-link"), EntryKind::Link { is_dir: true });
    assert_eq!(kind_of("self-link"), EntryKind::Link { is_dir: true });
    assert_eq!(kind_of("file-link"), EntryKind::Link { is_dir: false });
    assert_eq!(kind_of("broken-link"), EntryKind::Link { is_dir: false });
    assert_eq!(kind_of("loop-link"), EntryKind::Link { is_dir: false });
    assert_entries(bulk_entries, native_entries);
    drop(restore_locked);

    // Directory symlinks (including a self-cycle) stay links and are never traversed.
    let bulk_fs = BulkFs::default();
    let bulk_index = indexed_entries(&build(&bulk_fs, root, 2), root);
    let native_index = indexed_entries(&build(&RealFs, root, 2), root);
    assert_eq!(bulk_index, native_index);

    let checks = std::cell::Cell::new(0);
    let cancelled = read_bulk(root, || {
        let count = checks.get() + 1;
        checks.set(count);
        count == 3
    });
    assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
}

fn sample_record() -> Vec<u8> {
    let mut record = Vec::new();
    for word in [REQUIRED, 0, 0, ATTR_FILE_DATALENGTH, 0, 52, 6, VREG] {
        record.extend_from_slice(&word.to_ne_bytes());
    }
    for word in [0_i64, 0, 0, 0, 19] {
        record.extend_from_slice(&word.to_ne_bytes());
    }
    record.extend_from_slice(b"x.txt\0\0\0");
    record
}

#[test]
fn macos_bulk_record_validation_rejects_incomplete_results() {
    let mut record = sample_record();
    assert_eq!(decode_entry(&record).unwrap().size, 19);
    assert_eq!(
        decode_entry(&record[..record.len() - 4])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    record[20..24].copy_from_slice(&(-20_i32).to_ne_bytes());
    assert_eq!(
        decode_entry(&record).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    record[0..4].copy_from_slice(&(REQUIRED & !ATTR_CMN_MODTIME).to_ne_bytes());
    assert_eq!(
        decode_entry(&record).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    record[0..4].copy_from_slice(&ATTR_CMN_ERROR.to_ne_bytes());
    record[20..24].copy_from_slice(&libc::EACCES.to_ne_bytes());
    assert_eq!(
        decode_entry(&record).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        next_entry(&mut &u32::MAX.to_ne_bytes()[..])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn macos_bulk_fallback_restarts_only_the_failed_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let folder = fixture.path().join("failed");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("fixture.txt"), b"fallback").unwrap();
    let bulk = BulkFs::default();
    let entries = bulk
        .finish(&folder, Err(io::ErrorKind::Unsupported.into()))
        .unwrap()
        .collect::<io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(&*entries[0].name, "fixture.txt");
    assert_eq!(entries[0].size, 8);
    assert_eq!(bulk.fallbacks.load(Ordering::Relaxed), 1);

    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
    let baseline = RealFs
        .read_dir(&folder)
        .and_then(Iterator::collect::<io::Result<Vec<_>>>);
    let denied = bulk
        .read_dir(&folder)
        .and_then(Iterator::collect::<io::Result<Vec<_>>>);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    // CI can run with privileges that permit enumeration despite the mode bits.
    match baseline {
        Ok(entries) => assert_entries(denied.unwrap(), entries),
        Err(err) => assert_eq!(denied.unwrap_err().kind(), err.kind()),
    }
    let fallbacks = bulk.fallbacks.load(Ordering::Relaxed);
    bulk.cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(bulk.read_dir(&folder), Err(err) if err.kind() == io::ErrorKind::Interrupted));
    assert_eq!(bulk.fallbacks.load(Ordering::Relaxed), fallbacks);
}

#[test]
#[expect(
    clippy::print_stdout,
    reason = "identify the branch when testing a mounted fixture"
)]
fn macos_bulk_matches_listing_on_fixture_volume() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(root.join("café.txt"), b"metadata").unwrap();
    fs::create_dir(root.join("subfolder")).unwrap();
    let bulk = BulkFs::default();
    assert_entries(
        bulk.read_dir(root)
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap(),
        RealFs
            .read_dir(root)
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap(),
    );
    println!(
        "Directory fallback count: {}",
        bulk.fallbacks.load(Ordering::Relaxed)
    );
}

fn build(fs: &dyn Fs, root: &Path, threads: usize) -> Index {
    let progress = BuildProgress::default();
    let index = Index::build(
        fs,
        &[root.to_path_buf()],
        threads,
        &AtomicBool::new(false),
        &progress,
        &|| {},
        false,
    );
    assert!(!Index::roots_failed(&progress));
    index
}

fn indexed_entries(
    index: &Index,
    root: &Path,
) -> Vec<(PathBuf, EntryKind, u64, Option<SystemTime>)> {
    let mut entries = Vec::new();
    let coverage = index
        .items_under(
            root,
            &Overlay::default(),
            true,
            &AtomicBool::new(false),
            &mut |rel, entry| {
                entries.push((PathBuf::from(rel), entry.kind, entry.size, entry.modified));
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    assert!(coverage.unindexed.is_empty());
    entries.sort_unstable();
    entries
}

#[test]
#[ignore = "release-mode APFS filesystem benchmark"]
#[expect(
    clippy::print_stdout,
    reason = "report measurements from the manual benchmark"
)]
fn macos_bulk_index_benchmark() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    for folder in 0..100 {
        let dir = root.join(format!("folder-{folder:03}"));
        fs::create_dir(&dir).unwrap();
        for file in 0..1000 {
            File::create_new(dir.join(format!("report-{file:04}.txt"))).unwrap();
        }
    }
    let native = BulkFs::default();
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let production_threads = (threads / 2).clamp(1, 8);
    let oracle = indexed_entries(&build(&RealFs, root, production_threads), root);
    assert_eq!(oracle.len(), 100_100);
    assert_eq!(
        oracle,
        indexed_entries(&build(&native, root, production_threads), root)
    );
    assert_eq!(native.fallbacks.load(Ordering::Relaxed), 0);

    for threads in [1, production_threads] {
        let mut scan = Vec::new();
        let mut bulk = Vec::new();
        for run in 0..7 {
            let mut measure = |use_bulk| {
                let fs: &dyn Fs = if use_bulk { &native } else { &RealFs };
                let start = Instant::now();
                let index = build(fs, root, threads);
                let elapsed = start.elapsed().as_secs_f64() * 1000.;
                assert_eq!(index.len(), oracle.len() + 1);
                if use_bulk {
                    bulk.push(elapsed);
                } else {
                    scan.push(elapsed);
                }
            };
            measure(run % 2 == 0);
            measure(run % 2 != 0);
        }
        scan.sort_unstable_by(f64::total_cmp);
        bulk.sort_unstable_by(f64::total_cmp);
        println!(
            "{threads} threads, {} entries, median scan {:.3} ms, bulk {:.3} ms",
            oracle.len(),
            scan[3],
            bulk[3]
        );
        println!(
            "scan range {:.3}–{:.3} ms, bulk range {:.3}–{:.3} ms",
            scan[0], scan[6], bulk[0], bulk[6]
        );
    }
    assert_eq!(native.fallbacks.load(Ordering::Relaxed), 0);
}
