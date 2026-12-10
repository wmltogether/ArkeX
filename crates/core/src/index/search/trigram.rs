//! Experimental candidate filter for the macOS search benchmark.

use super::*;
use crate::index_query::Clock;

mod disk_bench;

struct Trigrams<'a> {
    index: &'a Index,
    ids: Box<[u16]>,
    postings: Vec<PostingList>,
    unindexed: Vec<u32>,
}

const GRAM_RADIX: usize = 36;
const GRAM_TAIL: usize = GRAM_RADIX * GRAM_RADIX;
const GRAM_COUNT: usize = GRAM_TAIL * GRAM_RADIX;

#[derive(Default)]
struct PostingList {
    deltas: Vec<u8>,
    last_slot: u32,
    len: u32,
}

impl PostingList {
    fn push(&mut self, offset: u32) {
        // The name pool is four-byte aligned. Most adjacent postings then fit in one byte.
        let slot = offset / 4;
        if self.len != 0 && slot == self.last_slot {
            return;
        }
        let mut delta = slot - self.last_slot;
        while delta >= 128 {
            self.deltas.push((delta as u8 & 127) | 128);
            delta >>= 7;
        }
        self.deltas.push(delta as u8);
        self.last_slot = slot;
        self.len += 1;
    }

    fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        let mut bytes = self.deltas.iter().copied();
        let mut slot = 0;
        std::iter::from_fn(move || {
            let mut byte = bytes.next()?;
            let mut delta = u32::from(byte & 127);
            let mut shift = 7;
            while byte & 128 != 0 {
                byte = bytes.next().expect("posting delta ends in the same list");
                delta |= u32::from(byte & 127) << shift;
                shift += 7;
            }
            slot += delta;
            Some(slot * 4)
        })
    }
}

fn grams(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.as_bytes()
        .iter()
        .scan((0, 0), |(tail, run), byte| {
            let digit = match byte.to_ascii_lowercase() {
                b @ b'a'..=b'z' => usize::from(b - b'a'),
                b @ b'0'..=b'9' => usize::from(b - b'0') + 26,
                _ => {
                    *tail = 0;
                    *run = 0;
                    return Some(None);
                }
            };
            let gram = *tail * GRAM_RADIX + digit;
            *tail = gram % GRAM_TAIL;
            *run = (*run + 1).min(3);
            Some((*run == 3).then_some(gram))
        })
        .flatten()
}

impl<'a> Trigrams<'a> {
    fn new(index: &'a Index) -> Self {
        let mut ids = vec![u16::MAX; GRAM_COUNT].into_boxed_slice();
        let mut postings = Vec::new();
        let mut unindexed = Vec::new();
        let mut at = 0;
        while at < index.names.len() {
            let entry = pool_entry(&index.names, at).expect("validated name pool");
            let offset = u32::try_from(at).expect("a name pool offset fits in a node");
            if entry.name.is_ascii() {
                for gram in grams(entry.name) {
                    let id = &mut ids[gram];
                    if *id == u16::MAX {
                        *id = u16::try_from(postings.len())
                            .expect("the ASCII gram table fits in u16");
                        postings.push(PostingList::default());
                    }
                    postings[usize::from(*id)].push(offset);
                }
            } else {
                unindexed.push(offset);
            }
            at = entry.next;
        }
        Self {
            index,
            ids,
            postings,
            unindexed,
        }
    }

    fn candidates(&self, literal: &str, cancelled: &dyn Fn() -> bool) -> Option<Vec<u32>> {
        if literal.len() < 3 || !literal.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return None;
        }
        let empty = PostingList::default();
        let smallest = grams(literal)
            .map(|gram| {
                self.postings
                    .get(usize::from(self.ids[gram]))
                    .unwrap_or(&empty)
            })
            .min_by_key(|list| list.len)
            .expect("an eligible literal has a gram");
        if smallest.len as usize + self.unindexed.len() > self.index.name_count / 8 {
            return None;
        }
        let mut offsets = self.unindexed.clone();
        // One gram suffices as a necessary condition. The matcher verifies the full literal.
        for (i, offset) in smallest.offsets().enumerate() {
            if i.is_multiple_of(1024) && cancelled() {
                return None;
            }
            offsets.push(offset);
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
        "\u{5b63}\u{5831}\u{544a}.pdf",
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

fn percentiles(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_unstable_by(f64::total_cmp);
    (
        samples[samples.len() / 2],
        samples[(samples.len() * 95).div_ceil(100) - 1],
    )
}

#[test]
fn macos_trigram_deltas_keep_sorted_offsets() {
    let mut postings = PostingList::default();
    for offset in [0, 12, 12, 524, 2_097_152, u32::MAX - 3] {
        postings.push(offset);
    }
    assert_eq!(
        postings.offsets().collect::<Vec<_>>(),
        [0, 12, 524, 2_097_152, u32::MAX - 3]
    );
    assert_eq!(postings.len, 5);
    assert_eq!(
        grams("ABC-001").collect::<Vec<_>>(),
        grams("abc").chain(grams("001")).collect::<Vec<_>>()
    );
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
        "\u{5b63}\u{5831}",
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

    for count in [100_000, 1_000_000] {
        let start = Instant::now();
        let index = fixture(count);
        let base_build = start.elapsed();
        let start = Instant::now();
        let trigrams = Trigrams::new(&index);
        let trigram_build = start.elapsed();
        let posting_bytes = size_of_val(&*trigrams.ids)
            + trigrams.postings.capacity() * size_of::<PostingList>()
            + trigrams
                .postings
                .iter()
                .map(|list| list.deltas.capacity())
                .sum::<usize>()
            + trigrams.unindexed.capacity() * size_of::<u32>();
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
