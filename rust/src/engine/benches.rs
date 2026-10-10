use std::hint::black_box;
use std::time::{Duration, Instant};

use tantivy::collector::{Collector, TopDocs};
use tantivy::query::{
    AllQuery, BooleanQuery, FuzzyTermQuery, Occur, Query, TermQuery, TermSetQuery,
};
use tantivy::schema::{FAST, INDEXED, IndexRecordOption, Schema, TEXT};
use tantivy::{Index, Order, Term};
use tempfile::TempDir;

use super::schema::normalize_exact;
use super::search::{id_reader, incoming_top};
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

fn legacy_incoming_top(
    limit: usize,
    offset: usize,
) -> impl Collector<Fruit = Vec<(f32, tantivy::DocAddress)>> {
    TopDocs::with_limit(limit)
        .and_offset(offset)
        .tweak_score(|segment: &tantivy::SegmentReader| {
            let col = segment
                .fast_fields()
                .u64("incoming_links")
                .unwrap()
                .first_or_default_col(0);
            move |doc, score| score * (2.0 + col.get_val(doc) as f32).log2()
        })
}

fn popularity_index(num_docs: u64) -> Index {
    let mut schema = Schema::builder();
    let raw = schema.add_u64_field("incoming_links", FAST);
    let boost = schema.add_f64_field("incoming_boost", FAST);
    let text = schema.add_text_field("text", TEXT);
    let title_raw = schema.add_text_field("title_raw", tantivy::schema::STRING);
    let namespace = schema.add_i64_field("namespace", INDEXED);
    let index = Index::create_in_ram(schema.build());
    let mut writer = index
        .writer_with_num_threads(1, super::schema::HEAP)
        .unwrap();
    writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
    for id in 0..num_docs {
        let links = match id % 8 {
            0 => 0,
            1 => 1,
            2 => 16_777_216,
            3 => 16_777_217,
            4 => u64::MAX,
            5 => u64::MAX - 1,
            _ => id % 10_000,
        };
        let mut doc = tantivy::TantivyDocument::default();
        doc.add_u64(raw, links);
        doc.add_f64(boost, (2.0 + links as f32).log2() as f64);
        doc.add_i64(namespace, (id % 3) as i64);
        doc.add_text(
            text,
            "tower bullets strategy ".repeat((id % 5 + 1) as usize),
        );
        doc.add_text(title_raw, format!("scout {id}"));
        if id.is_multiple_of(2) {
            doc.add_text(title_raw, format!("scouting alias {id}"));
            doc.add_text(title_raw, format!("scout alternate {id}"));
        }
        writer.add_document(doc).unwrap();
        if id + 1 == num_docs / 2 {
            writer.commit().unwrap();
        }
    }
    writer.commit().unwrap();
    index
}

fn popularity_queries(index: &Index) -> Vec<(String, Box<dyn Query>, Option<f32>)> {
    let schema = index.schema();
    let text = schema.get_field("text").unwrap();
    let namespace = schema.get_field("namespace").unwrap();
    let title_raw = schema.get_field("title_raw").unwrap();
    let mut queries: Vec<(String, Box<dyn Query>, Option<f32>)> = vec![
        ("all".into(), Box::new(AllQuery), None),
        (
            "bm25".into(),
            Box::new(TermQuery::new(
                Term::from_field_text(text, "bullets"),
                IndexRecordOption::WithFreqs,
            )),
            None,
        ),
    ];
    for (prefix, dist) in [("s", 0), ("scout", 0), ("scuot", 1)] {
        for namespaces in [vec![], vec![0], vec![0, 1, 1]] {
            let factor = if namespaces.is_empty() { 1.0 } else { 2.0 };
            let name = format!("prefix/{prefix}/ns{}", namespaces.len());
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
                Occur::Must,
                Box::new(FuzzyTermQuery::new_prefix(
                    Term::from_field_text(title_raw, prefix),
                    dist,
                    true,
                )),
            )];
            if !namespaces.is_empty() {
                clauses.push((
                    Occur::Must,
                    Box::new(TermSetQuery::new(
                        namespaces
                            .into_iter()
                            .map(|ns| Term::from_field_i64(namespace, ns)),
                    )),
                ));
            }
            queries.push((name, Box::new(BooleanQuery::new(clauses)), Some(factor)));
        }
    }
    queries
}

fn assert_popularity_collectors(
    searcher: &tantivy::Searcher,
    query: &dyn Query,
    limit: usize,
    offset: usize,
    completion_factor: Option<f32>,
) {
    let legacy = searcher
        .search(query, &legacy_incoming_top(limit, offset))
        .unwrap();
    let current = searcher
        .search(query, &incoming_top(limit, offset))
        .unwrap();
    let bits = |docs: Vec<(f32, tantivy::DocAddress)>| {
        docs.into_iter()
            .map(|(score, addr)| (score.to_bits(), addr))
            .collect::<Vec<_>>()
    };
    assert_eq!(bits(legacy.clone()), bits(current));
    if let Some(factor) = completion_factor {
        let unboosted = searcher
            .search(
                query,
                &TopDocs::with_limit(limit)
                    .and_offset(offset)
                    .order_by_score(),
            )
            .unwrap();
        assert!(unboosted.iter().all(|(score, _)| *score == factor));
        let sorted = searcher
            .search(
                query,
                &TopDocs::with_limit(limit)
                    .and_offset(offset)
                    .order_by_fast_field::<f64>("incoming_boost", Order::Desc),
            )
            .unwrap();
        let sorted = sorted
            .into_iter()
            .map(|(boost, addr)| (factor * boost.unwrap() as f32, addr))
            .collect();
        assert_eq!(bits(legacy), bits(sorted));
    }
}

#[test]
fn popularity_collectors_match() {
    let index = popularity_index(256);
    let reader = index.reader().unwrap();
    let searcher = reader.searcher();
    assert_eq!(searcher.segment_readers().len(), 2);
    for (_, query, factor) in popularity_queries(&index) {
        for (limit, offset) in [(256, 0), (1, 0), (20, 17), (50, 200), (20, 256)] {
            assert_popularity_collectors(&searcher, &*query, limit, offset, factor);
        }
    }
}

#[test]
#[ignore = "local release collector benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn popularity_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let index = popularity_index(50_000);
    let reader = index.reader().unwrap();
    let searcher = reader.searcher();
    println!(
        "collector corpus: 50000 RAM documents, {} segments; dual columns only in this synthetic index",
        searcher.segment_readers().len()
    );
    println!(
        "timings include query execution + TopDocs; exclude Count, hydration, snippets and HTTP"
    );
    for (name, query, factor) in popularity_queries(&index) {
        for (limit, offset) in [(20, 0), (50, 0), (20, 1_000)] {
            assert_popularity_collectors(&searcher, &*query, limit, offset, factor);
        }
        println!("{name}: exact score bits/address parity verified");
        for (limit, offset) in [(20, 0), (20, 1_000)] {
            let legacy = legacy_incoming_top(limit, offset);
            let current = incoming_top(limit, offset);
            measure(&format!("{name}/{offset}/legacy"), || {
                black_box(searcher.search(black_box(&*query), &legacy).unwrap());
            });
            measure(&format!("{name}/{offset}/boost"), || {
                black_box(searcher.search(black_box(&*query), &current).unwrap());
            });
            if factor.is_some() {
                let sorted = TopDocs::with_limit(limit)
                    .and_offset(offset)
                    .order_by_fast_field::<f64>("incoming_boost", Order::Desc);
                assert!(!sorted.requires_scoring());
                measure(&format!("{name}/{offset}/sort"), || {
                    black_box(searcher.search(black_box(&*query), &sorted).unwrap());
                });
            }
        }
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
