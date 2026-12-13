use super::*;
use crate::index_query::NameMatch;

fn candidates_fixture() -> Index {
    let mut index = Index {
        roots: vec!["/fixture".into()],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, "/fixture", FLAG_DIR, 0, 0).unwrap();
    for i in 0..5000 {
        index.push(root, &format!("report-{i:05}.txt"), 0, 1, 0);
    }
    for (name, flags) in [
        ("rarefile.txt", 0),
        ("RAREFILE.pdf", 0),
        ("🥾rarefile.txt", 0),
        ("rarefílè.txt", 0),
        ("报告.txt", 0),
        ("季度报告.txt", 0),
        ("季度報告.txt", 0),
        ("ΑΛΦΑbeta.txt", 0),
        ("Отчёт.txt", 0),
        ("cafe\u{301}.txt", 0),
        ("👩‍💻-draft.txt", 0),
        ("rarefile-hidden.txt", FLAG_HIDDEN),
    ] {
        index.push(root, name, flags, 1, 0);
    }
    index
}

#[test]
fn production_candidates_preserve_scan_results_and_narrowing() {
    let index = candidates_fixture();
    for text in [
        "rarefile",
        "RAREFILE",
        "rarefile ext:pdf",
        "report",
        "ra",
        "baogao",
        "rpt",
        "rarefílè",
        "报告",
        "季度报告",
        "季度報告",
        "jidubaogao",
        "jdbg",
        "αλφα",
        "отчёт",
        "отчет",
        "cafe",
        "café",
        "cafe\u{301}",
        "🥾",
        "👩",
        "👩‍💻",
        "fixture/rarefile",
        "ext:pdf",
        "!rarefile",
        "missing",
    ] {
        for names in [NameMatch::Exact, NameMatch::Any, NameMatch::Similar] {
            let query = Query { names, ..q(text) };
            for hidden in [false, true] {
                same_both_ways(&index, &query, hidden);
            }
        }
    }
    assert!(
        index.trigrams.get().is_some(),
        "production search builds candidates"
    );
    assert_eq!(
        index
            .find(
                &Query {
                    names: NameMatch::Exact,
                    ..q("rarefile")
                },
                50,
                false,
                3
            )
            .len(),
        4
    );
}

#[test]
fn fallback_queries_and_cancelled_queries_do_not_build_candidates() {
    let index = candidates_fixture();
    for (text, names) in [
        ("ra", NameMatch::Exact),
        ("rpt", NameMatch::Any),
        ("rare-filename", NameMatch::Exact),
    ] {
        let query = Query { names, ..q(text) };
        same_both_ways(&index, &query, false);
    }
    let cancel = AtomicBool::new(true);
    let query = Query {
        names: NameMatch::Exact,
        ..q("rarefile")
    };
    let result = index.search(&Search {
        query: &query,
        limit: 50,
        show_hidden: false,
        threads: 3,
        within: None,
        collect_matched: true,
        cancel: Some(&cancel),
    });
    assert!(result.cancelled && result.hits.is_empty() && result.matched.is_none());
    assert!(index.trigrams.get().is_none());
    assert!(!index.find(&query, 50, false, 3).is_empty());
    assert!(index.trigrams.get().is_some());
}

#[test]
fn candidates_follow_cache_reopen_merge_append_and_truncation() {
    let mut index = candidates_fixture();
    let query = Query {
        names: NameMatch::Exact,
        ..q("rarefile")
    };
    let expected = index.find(&query, 50, false, 3);
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.bin");
    std::fs::write(&path, &bytes).unwrap();
    let mapped = Index::open(&path).unwrap();
    for reopened in [&copied, &mapped] {
        let before = reopened.heap_bytes();
        assert!(reopened.trigrams.get().is_none());
        assert_eq!(reopened.find(&query, 50, false, 3), expected);
        assert!(reopened.heap_bytes() > before);
    }

    let mut overlay = Overlay::default();
    overlay.record("/fixture/rarefile.txt".into(), None);
    overlay.record(
        "/fixture/rarefile-new.txt".into(),
        Some(Seen::of(&file("rarefile-new.txt"))),
    );
    let merged = index
        .merged(&overlay, &BuildRules::default(), &AtomicBool::new(false))
        .unwrap()
        .index;
    assert!(merged.trigrams.get().is_none());
    let hits = same_both_ways(&merged, &query, false);
    assert!(
        hits.iter()
            .any(|hit| hit.path.ends_with("rarefile-new.txt"))
    );
    assert!(!hits.iter().any(|hit| hit.path.ends_with("rarefile.txt")));

    let (nodes, names) = (index.len(), index.names.len());
    index.push(0, "rarefile-appended.txt", 0, 1, 0).unwrap();
    assert!(index.trigrams.get().is_none());
    assert!(
        same_both_ways(&index, &query, false)
            .iter()
            .any(|hit| hit.path.ends_with("rarefile-appended.txt"))
    );
    index.truncate(nodes, names);
    assert!(index.trigrams.get().is_none());
    assert_eq!(index.find(&query, 50, false, 3), expected);
}

#[test]
fn concurrent_first_queries_share_a_complete_candidate_index() {
    let index = candidates_fixture();
    let query = Query {
        names: NameMatch::Exact,
        ..q("rarefile")
    };
    let results = std::thread::scope(|scope| {
        (0..4)
            .map(|_| scope.spawn(|| index.find(&query, 50, false, 3)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    for hits in &results {
        assert_eq!(hits, &results[0]);
        assert_eq!(hits.len(), 4);
    }
    assert!(index.trigrams.get().is_some());
}

#[test]
fn refreshed_names_build_candidates_for_the_new_snapshot() {
    let index = candidates_fixture();
    let query = Query {
        names: NameMatch::Exact,
        ..q("rarefile")
    };
    assert!(!index.find(&query, 50, false, 3).is_empty());
    let fs = FakeFs::new();
    let entries = (0..5000)
        .map(|i| file(&format!("report-{i:05}.txt")))
        .chain([file("freshneedle.txt")])
        .collect();
    fs.insert_dir("/fixture", entries);
    let refreshed = Index::refresh(
        fs.as_ref(),
        &index,
        &["/fixture".into()],
        3,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        &BuildRules::default(),
    );
    assert!(refreshed.trigrams.get().is_none());
    let query = Query {
        names: NameMatch::Exact,
        ..q("freshneedle")
    };
    let hits = same_both_ways(&refreshed, &query, false);
    assert_eq!(paths(&hits), [PathBuf::from("/fixture/freshneedle.txt")]);
    assert!(refreshed.trigrams.get().is_some());
}
