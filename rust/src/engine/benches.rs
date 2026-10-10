use std::hint::black_box;
use std::time::{Duration, Instant};

use tantivy::collector::TopDocs;
use tantivy::query::AllQuery;
use tempfile::TempDir;

use super::schema::normalize_exact;
use super::search::id_reader;
use super::{CompleteRequest, Engine, InDoc, SearchRequest};

fn measure(name: &str, mut run: impl FnMut()) {
    let warmup = Instant::now();
    let mut iterations = 0;
    while warmup.elapsed() < Duration::from_millis(100) {
        run();
        iterations += 1;
    }
    let mut samples = [0.0_f64; 7];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..iterations {
            run();
        }
        *sample = start.elapsed().as_secs_f64() * 1_000_000.0 / iterations as f64;
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "{name:30} median {:10.3} us/op  range {:10.3}..{:10.3}  n={iterations}",
        samples[3], samples[0], samples[6]
    );
}

fn legacy_normalize(text: &str) -> String {
    const STOP_WORDS: &[&str] = &["and", "or", "at", "the", "a", "an", "of", "to", "in", "on"];
    text.replace(['&', '\u{FF06}'], " ")
        .split_whitespace()
        .filter(|w| !STOP_WORDS.iter().any(|s| w.eq_ignore_ascii_case(s)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn legacy_ids(searcher: &tantivy::Searcher, addr: tantivy::DocAddress) -> (u64, i64, String) {
    let ff = searcher.segment_reader(addr.segment_ord).fast_fields();
    let page_id = ff.u64("page_id").unwrap().first(addr.doc_id).unwrap();
    let namespace = ff.i64("namespace").unwrap().first(addr.doc_id).unwrap();
    let titles = ff.str("title").unwrap().unwrap();
    let ord = titles.ords().first(addr.doc_id).unwrap();
    let mut title = String::new();
    titles.ord_to_str(ord, &mut title).unwrap();
    (page_id, namespace, title)
}

fn document(id: u64) -> InDoc {
    let name = [
        "Golden Minigunner",
        "Scout",
        "Accelerator",
        "Pokémon",
        "Sun & Moon Crate",
    ][id as usize % 5];
    InDoc {
        page_id: id,
        namespace: if id.is_multiple_of(10) { 1 } else { 0 },
        title: format!("{name} {id}"),
        redirect: vec![format!("Alias {id}"), format!("Alternate {name} {id}")],
        text: format!("{name} fires a rapid stream of bullets at enemies. ").repeat(16),
        opening_text: format!("{name} fires a rapid stream of bullets at enemies."),
        heading: vec!["Strategy and upgrades".into()],
        category: vec!["Towers".into()],
        template: vec!["Infobox tower".into()],
        incoming_links: id % 100,
    }
}

#[test]
#[ignore = "local release benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let titles = [
        "Golden Minigunner",
        "Sun & Moon Crate",
        "  THE Hunt at Dawn  ",
        "Pokémon ＆ Café\u{a0}Map",
        "IT Help Desk",
    ];
    for title in titles {
        assert_eq!(normalize_exact(title), legacy_normalize(title));
    }
    measure("normalize/legacy (5 titles)", || {
        for title in black_box(titles) {
            black_box(legacy_normalize(title));
        }
    });
    measure("normalize/current (5 titles)", || {
        for title in black_box(titles) {
            black_box(normalize_exact(title));
        }
    });

    let dir = TempDir::new().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    engine
        .index_docs((1..=5_000).map(document).collect(), true)
        .unwrap();
    println!(
        "corpus: {} synthetic documents, warm filesystem cache",
        engine.num_docs()
    );
    let searcher = engine.reader.searcher();
    let docs = searcher
        .search(&AllQuery, &TopDocs::with_limit(50).order_by_score())
        .unwrap();
    let mut ids = id_reader(&searcher);
    for &(_, addr) in &docs {
        assert_eq!(ids(addr), legacy_ids(&searcher, addr));
    }
    measure("ids/legacy (50 hits)", || {
        for &(_, addr) in black_box(&docs) {
            black_box(legacy_ids(&searcher, addr));
        }
    });
    measure("ids/current (50 hits)", || {
        let mut ids = id_reader(&searcher);
        for &(_, addr) in black_box(&docs) {
            black_box(ids(addr));
        }
    });
    for (name, query, offset, limit, filtered) in [
        ("search/exact", "Golden Minigunner 1", 0, 20, false),
        ("search/broad", "tower OR bullets", 0, 20, false),
        ("search/50 hits", "bullets", 0, 50, false),
        ("search/filtered", "bullets", 0, 20, true),
        ("search/deep page", "bullets", 1_000, 20, false),
        ("search/OR retry", "minigunner banana", 0, 20, false),
        ("search/fuzzy retry", "minigunr", 0, 20, false),
        ("search/no hits", "xyzzyxyzzy", 0, 20, false),
        ("search/redirect", "Alias 42", 0, 20, false),
    ] {
        measure(name, || {
            black_box(
                engine
                    .search(SearchRequest {
                        query: black_box(query).into(),
                        namespaces: vec![0],
                        incategory: if filtered {
                            vec!["Towers".into()]
                        } else {
                            vec![]
                        },
                        offset,
                        limit,
                        ..Default::default()
                    })
                    .inspect(|response| {
                        assert_eq!(response.total == 0, query == "xyzzyxyzzy");
                    })
                    .unwrap(),
            );
        });
    }
    for (name, prefix) in [
        ("complete/short prefix", "s"),
        ("complete/prefix", "gold"),
        ("complete/typo", "scuot"),
        ("complete/no hits", "xyzzyxyzzy"),
    ] {
        measure(name, || {
            black_box(
                engine
                    .complete(CompleteRequest {
                        prefix: black_box(prefix).into(),
                        namespaces: vec![0],
                        limit: 50,
                    })
                    .inspect(|hits| assert_eq!(hits.is_empty(), prefix == "xyzzyxyzzy"))
                    .unwrap(),
            );
        });
    }
}

#[test]
#[ignore = "local release benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn indexing_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let mut samples = [0.0_f64; 7];
    for sample in &mut samples {
        let dir = TempDir::new().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let docs = (1..=5_000).map(document).collect();
        let start = Instant::now();
        engine.index_docs(docs, true).unwrap();
        *sample = start.elapsed().as_secs_f64();
        assert_eq!(engine.num_docs(), 5_000);
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "index/5000 + commit: median {:.3} s, {:.0} docs/s, range {:.3}..{:.3} s",
        samples[3],
        5_000.0 / samples[3],
        samples[0],
        samples[6]
    );
}
