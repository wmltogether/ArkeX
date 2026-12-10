use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::{Clock, NameMatch, Query, Trigrams, percentiles, search_request};
use crate::fs::RealFs;
use crate::index::{BuildProgress, Index};

const BENCH_ROOT: &str = "ARKEX_TRIGRAM_BENCH_ROOT";
const BENCH_MODE: &str = "ARKEX_TRIGRAM_BENCH_MODE";
const BENCH_SOURCE: &str = "ARKEX_TRIGRAM_BENCH_SOURCE";
const DIRECTORIES: usize = 100;
const FILES_PER_DIRECTORY: usize = 1000;
const EXTRA_FILES: [&str; 3] = [
    "rarefile.txt",
    "rarefílè.txt",
    "\u{5b63}\u{5831}\u{544a}.pdf",
];
const EXPECTED_ITEMS: usize = 1 + DIRECTORIES * (1 + FILES_PER_DIRECTORY) + EXTRA_FILES.len();

fn build_index(root: &Path) -> Index {
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let index = Index::build(
        &RealFs,
        &[root.to_path_buf()],
        (threads / 2).clamp(1, 8),
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    assert_eq!(index.len(), EXPECTED_ITEMS);
    index
}

fn create_fixture(root: &Path) {
    for dir in 0..DIRECTORIES {
        let folder = root.join(format!("folder-{dir:03}"));
        fs::create_dir_all(&folder).unwrap();
        for file in 0..FILES_PER_DIRECTORY {
            let id = dir * FILES_PER_DIRECTORY + file;
            let group = ["report", "invoice", "photo", "build", "draft", "slides"][id % 6];
            File::create_new(folder.join(format!("{group}-{id:07}.txt"))).unwrap();
        }
    }
    for file in EXTRA_FILES {
        fs::write(root.join(file), b"benchmark fixture").unwrap();
    }
}

#[expect(
    clippy::print_stdout,
    reason = "print the manual benchmark measurements"
)]
fn run_sample(root: &Path) {
    let mode = std::env::var(BENCH_MODE).unwrap();
    let source = std::env::var(BENCH_SOURCE).unwrap();
    let started = Instant::now();
    let index = match source.as_str() {
        "walk" => build_index(&root.join("files")),
        "cache" => Index::open(&root.join("index.bin")).unwrap(),
        _ => panic!("unknown benchmark source"),
    };
    let metadata_ms = started.elapsed().as_secs_f64() * 1000.;
    let postings_start = Instant::now();
    let trigrams = match mode.as_str() {
        "scan" => None,
        "trigram" => Some(Trigrams::new(&index)),
        _ => panic!("unknown benchmark mode"),
    };
    let postings_ms = postings_start.elapsed().as_secs_f64() * 1000.;
    print!("{source} {mode}: metadata={metadata_ms:.3} ms postings={postings_ms:.3} ms");
    for (text, names) in [
        ("rarefile", NameMatch::Exact),
        ("report", NameMatch::Exact),
        ("rpt", NameMatch::Any),
    ] {
        let query = Query {
            names,
            ..Query::parse(text, Clock::default())
        };
        let request = search_request(&query);
        let search = || match &trigrams {
            Some(accelerated) => accelerated.search(&request),
            None => index.search(&request),
        };
        let start = Instant::now();
        let initial = search();
        let first_ms = start.elapsed().as_secs_f64() * 1000.;
        assert!(!initial.hits.is_empty() && !initial.cancelled, "{text}");
        let mut samples: Vec<_> = (0..40)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(search());
                start.elapsed().as_secs_f64() * 1000.
            })
            .collect();
        let (p50, p95) = percentiles(&mut samples);
        print!(" {text}={first_ms:.3}/{p50:.3}/{p95:.3} ms");
    }
    println!();
}

#[test]
#[ignore = "filesystem benchmark; run manually in release mode"]
#[expect(
    clippy::print_stdout,
    reason = "print the manual benchmark measurements"
)]
fn macos_trigram_disk_benchmark() {
    if let Some(root) = std::env::var_os(BENCH_ROOT) {
        run_sample(&PathBuf::from(root));
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let files = root.join("files");
    create_fixture(&files);
    let cache = root.join("index.bin");
    build_index(&files)
        .write_to(&mut File::create_new(&cache).unwrap())
        .unwrap();
    println!(
        "{} indexed items, {} snapshot bytes",
        EXPECTED_ITEMS,
        fs::metadata(cache).unwrap().len()
    );

    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::macos_trigram_disk_benchmark");
    let exe = std::env::current_exe().unwrap();
    for source in ["walk", "cache"] {
        for run in 0..5 {
            for mode in if run % 2 == 0 {
                ["scan", "trigram"]
            } else {
                ["trigram", "scan"]
            } {
                let output = Command::new("/usr/bin/time")
                    .arg("-l")
                    .arg(&exe)
                    .args(["--exact", &test, "--ignored", "--nocapture"])
                    .env(BENCH_ROOT, root)
                    .env(BENCH_MODE, mode)
                    .env(BENCH_SOURCE, source)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(output.status.success(), "{stdout}\n{stderr}");
                let prefix = format!("{source} {mode}:");
                let measured = stdout
                    .lines()
                    .find(|line| line.starts_with(&prefix))
                    .unwrap();
                let rss = stderr
                    .lines()
                    .find_map(|line| line.trim().strip_suffix("maximum resident set size"))
                    .unwrap()
                    .trim()
                    .parse::<u64>()
                    .unwrap();
                println!("run {} {measured} peak_rss={rss} B", run + 1);
            }
        }
    }
}
