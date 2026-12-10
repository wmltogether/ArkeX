//! Experimental candidate filter for the macOS search benchmark.

use super::*;
use crate::index_query::Clock;

struct Trigrams<'a> {
    index: &'a Index,
    postings: HashMap<u32, Vec<u32>>,
    unindexed: Vec<u32>,
}

fn grams(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.as_bytes()
        .windows(3)
        .filter(|gram| gram.iter().all(u8::is_ascii_alphanumeric))
        .map(|gram| {
            u32::from_le_bytes([
                gram[0].to_ascii_lowercase(),
                gram[1].to_ascii_lowercase(),
                gram[2].to_ascii_lowercase(),
                0,
            ])
        })
}

impl<'a> Trigrams<'a> {
    fn new(index: &'a Index) -> Self {
        let mut postings: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut unindexed = Vec::new();
        let mut at = 0;
        while at < index.names.len() {
            let entry = pool_entry(&index.names, at).expect("validated name pool");
            let offset = u32::try_from(at).expect("a name pool offset fits in a node");
            if entry.name.is_ascii() {
                for gram in grams(entry.name) {
                    let list = postings.entry(gram).or_default();
                    if list.last() != Some(&offset) {
                        list.push(offset);
                    }
                }
            } else {
                unindexed.push(offset);
            }
            at = entry.next;
        }
        Self {
            index,
            postings,
            unindexed,
        }
    }

    fn candidates(&self, literal: &str, cancelled: &dyn Fn() -> bool) -> Option<Vec<u32>> {
        if literal.len() < 3 || !literal.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return None;
        }
        let mut lists: Vec<_> = grams(literal)
            .map(|gram| self.postings.get(&gram).map_or(&[][..], Vec::as_slice))
            .collect();
        lists.sort_unstable_by_key(|list| list.len());
        let (smallest, rest) = lists.split_first().expect("an eligible literal has a gram");
        if smallest.len() + self.unindexed.len() > self.index.name_count / 8 {
            return None;
        }
        let mut offsets = self.unindexed.clone();
        for chunk in smallest.chunks(1024) {
            if cancelled() {
                return None;
            }
            offsets.extend(
                chunk
                    .iter()
                    .copied()
                    .filter(|offset| rest.iter().all(|list| list.binary_search(offset).is_ok())),
            );
        }
        offsets.sort_unstable();
        Some(offsets)
    }

    fn search(&self, search: &Search<'_>) -> SearchResult {
        let text = search.query.text.trim();
        self.index
            .search_with(search, |matching, threads, cancelled| {
                let offsets = (search.query.names == NameMatch::Exact)
                    .then(|| self.candidates(text, cancelled))
                    .flatten();
                match offsets {
                    Some(offsets) => self.match_candidates(matching, offsets, cancelled),
                    None => self.index.match_names(matching, threads, cancelled),
                }
            })
    }

    fn match_candidates(
        &self,
        matching: &Matching<'_>,
        offsets: Vec<u32>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<NameMatches> {
        let pattern = matching.pattern?;
        let mut hits = Vec::new();
        let mut bits = vec![0; (self.index.names.len() / 4 + 1).div_ceil(64)];
        WORK.with_borrow_mut(|slot| {
            let work = slot.get_or_insert_with(Work::new);
            for chunk in offsets.chunks(1024) {
                if cancelled() {
                    return None;
                }
                for &offset in chunk {
                    let at = offset as usize;
                    let entry = pool_entry(&self.index.names, at).expect("indexed name offset");
                    if let Some(score) = entry_score(matching.needle, pattern, &entry, work) {
                        let slot = at / 4;
                        bits[slot / 64] |= 1 << (slot % 64);
                        hits.push(NameHit {
                            score,
                            len: entry.name.len() as u16,
                            excluded: false,
                        });
                    }
                }
            }
            (!cancelled()).then(|| NameMatches::new(bits, vec![(0, hits)]))
        })
    }
}

fn fixture(count: u32) -> Index {
    let mut index = Index::default();
    let root = index
        .push(super::super::NO_PARENT, "/fixture", FLAG_DIR, 0, 0)
        .unwrap();
    index.roots.push("/fixture".into());
    for i in 0..count {
        let group = ["report", "invoice", "photo", "build", "draft", "slides"][i as usize % 6];
        index.push(root, &format!("{group}-{i:07}.txt"), 0, 1, 0);
    }
    for name in [
        "rarefile.txt",
        "RAREFILE.pdf",
        "rare-filename.txt",
        "rarefílè.txt",
        "季報告.pdf",
        "baogao.txt",
        "🥾rarefile.txt",
    ] {
        index.push(root, name, 0, 1, 0);
    }
    index.push(root, "rarefile-hidden.txt", FLAG_HIDDEN, 1, 0);
    index
}

fn search_request(query: &Query) -> Search<'_> {
    Search {
        query,
        limit: 50,
        show_hidden: false,
        threads: std::thread::available_parallelism().map_or(4, std::num::NonZero::get),
        within: None,
        collect_matched: true,
        cancel: None,
    }
}

#[test]
fn macos_trigram_preserves_query_results() {
    let index = fixture(2000);
    let trigrams = Trigrams::new(&index);
    assert!(trigrams.candidates("rarefile", &|| false).is_some());
    assert!(trigrams.candidates("report", &|| false).is_none());
    for text in [
        "rarefile",
        "RAREFILE",
        "rarefile ext:pdf",
        "report",
        "rf",
        "baogao",
        "rpt",
        "rarefílè",
        "季報",
        "/fixture/rarefile",
        "ext:pdf",
        "!rarefile",
        "nonexistent",
    ] {
        for names in [NameMatch::Exact, NameMatch::Any, NameMatch::Similar] {
            let query = Query {
                names,
                ..Query::parse(text, Clock::default())
            };
            let mut request = search_request(&query);
            for show_hidden in [false, true] {
                request.show_hidden = show_hidden;
                let baseline = index.search(&request);
                let accelerated = trigrams.search(&request);
                assert_eq!(baseline.hits, accelerated.hits, "{text}");
                assert_eq!(baseline.matched, accelerated.matched, "{text}");
                assert_eq!(baseline.cancelled, accelerated.cancelled, "{text}");
            }
        }
    }
    let query = Query {
        names: NameMatch::Exact,
        ..Query::parse("rarefile", Clock::default())
    };
    let mut request = search_request(&query);
    let cancel = AtomicBool::new(true);
    request.cancel = Some(&cancel);
    let cancelled = trigrams.search(&request);
    assert!(cancelled.cancelled && cancelled.hits.is_empty() && cancelled.matched.is_none());

    let mut overlay = super::super::Overlay::default();
    overlay.record("/fixture/rarefile.txt".into(), None);
    overlay.record(
        "/fixture/rarefile-new.txt".into(),
        Some(super::super::Seen::of(&crate::entry::Entry::new(
            "rarefile-new.txt",
            crate::entry::EntryKind::File,
            1,
            None,
            0,
        ))),
    );
    request.cancel = None;
    let with_changes = |hits| overlay.apply(hits, &query, request.limit, request.show_hidden);
    assert_eq!(
        with_changes(index.search(&request).hits),
        with_changes(trigrams.search(&request).hits)
    );
    let merged = index
        .merged(
            &overlay,
            &super::super::BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .index;
    let refreshed = Trigrams::new(&merged).search(&request);
    assert_eq!(merged.search(&request).hits, refreshed.hits);
    assert!(
        refreshed
            .hits
            .iter()
            .any(|hit| hit.path.ends_with("rarefile-new.txt"))
    );
    assert!(
        !refreshed
            .hits
            .iter()
            .any(|hit| hit.path.ends_with("rarefile.txt"))
    );
}

#[test]
#[ignore = "benchmark; run manually in release mode"]
#[expect(
    clippy::print_stdout,
    reason = "report timings from the manual benchmark"
)]
fn macos_trigram_benchmark() {
    use std::time::Instant;

    fn percentiles(samples: &mut [f64]) -> (f64, f64) {
        samples.sort_unstable_by(f64::total_cmp);
        (
            samples[samples.len() / 2],
            samples[(samples.len() * 95).div_ceil(100) - 1],
        )
    }

    for count in [100_000, 1_000_000] {
        let start = Instant::now();
        let index = fixture(count);
        let base_build = start.elapsed();
        let start = Instant::now();
        let trigrams = Trigrams::new(&index);
        let trigram_build = start.elapsed();
        let posting_bytes = trigrams
            .postings
            .values()
            .map(|list| list.capacity() * size_of::<u32>())
            .sum::<usize>();
        println!(
            "{count}: fixture {base_build:?}, postings {trigram_build:?}, postings storage {posting_bytes} bytes"
        );
        for (text, names) in [
            ("rarefile", NameMatch::Exact),
            ("042641", NameMatch::Exact),
            ("nonexistent", NameMatch::Exact),
            ("report", NameMatch::Exact),
            ("rpt", NameMatch::Any),
        ] {
            let query = Query {
                names,
                ..Query::parse(text, Clock::default())
            };
            let request = search_request(&query);
            assert_eq!(index.search(&request).hits, trigrams.search(&request).hits);
            let mut baseline = Vec::new();
            let mut accelerated = Vec::new();
            for iteration in 0..60 {
                let mut measure = |with_postings| {
                    let start = Instant::now();
                    if with_postings {
                        std::hint::black_box(trigrams.search(&request));
                        accelerated.push(start.elapsed().as_secs_f64() * 1000.);
                    } else {
                        std::hint::black_box(index.search(&request));
                        baseline.push(start.elapsed().as_secs_f64() * 1000.);
                    }
                };
                measure(iteration % 2 == 0);
                measure(iteration % 2 != 0);
            }
            let (base50, base95) = percentiles(&mut baseline);
            let (tri50, tri95) = percentiles(&mut accelerated);
            println!(
                "{text:12} {names:?}: scan p50/p95 {base50:.3}/{base95:.3} ms, trigram {tri50:.3}/{tri95:.3} ms"
            );
        }
    }
}
