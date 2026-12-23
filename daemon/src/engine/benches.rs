use std::fs;
use std::hint::black_box;
use std::time::{Duration, Instant};

use tantivy::collector::{Collector, Count, TopDocs};
use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::{
    AllQuery, BooleanQuery, FuzzyTermQuery, Occur, Query, TermQuery, TermSetQuery,
};
use tantivy::schema::{FAST, INDEXED, IndexRecordOption, Schema, TEXT, TantivyDocument, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::{TextAnalyzer, TokenStream};
use tantivy::{DocAddress, Index, IndexReader, Order, ReloadPolicy, Searcher, TantivyError, Term};
use tempfile::TempDir;

use super::schema::{
    Fields, HEAP, build_schema, fold_text, folder, normalize_exact, register_tokenizers,
};
use super::search::{id_reader, incoming_top, redirected_from};
use super::{CompleteRequest, Engine, Hit, InDoc, SCHEMA_VERSION, SearchRequest, SearchResponse};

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

pub(super) fn legacy_normalize(text: &str) -> String {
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
        auxiliary_text: vec![],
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

pub(super) fn popularity_index(num_docs: u64) -> Index {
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

pub(super) fn popularity_queries(index: &Index) -> Vec<(String, Box<dyn Query>, Option<f32>)> {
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

pub(super) fn assert_popularity_collectors(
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

fn elapsed(iterations: usize, run: &mut impl FnMut()) -> f64 {
    let start = Instant::now();
    for _ in 0..iterations {
        run();
    }
    start.elapsed().as_secs_f64()
}

fn measure_pair(
    name: &str,
    items_per_iteration: usize,
    mut before: impl FnMut(),
    mut after: impl FnMut(),
) {
    let warmup = Instant::now();
    let mut iterations = 0;
    while warmup.elapsed() < Duration::from_millis(100) {
        before();
        after();
        iterations += 1;
    }
    let mut old = [0.0_f64; 9];
    let mut new = [0.0_f64; 9];
    let mut gain = [0.0_f64; 9];
    for i in 0..old.len() {
        let (b, a) = if i % 2 == 0 {
            (
                elapsed(iterations, &mut before),
                elapsed(iterations, &mut after),
            )
        } else {
            let a = elapsed(iterations, &mut after);
            (elapsed(iterations, &mut before), a)
        };
        old[i] = b * 1e6 / (iterations * items_per_iteration) as f64;
        new[i] = a * 1e6 / (iterations * items_per_iteration) as f64;
        gain[i] = (1.0 - a / b) * 100.0;
    }
    old.sort_by(f64::total_cmp);
    new.sort_by(f64::total_cmp);
    gain.sort_by(f64::total_cmp);
    println!(
        "{name:24} before {:9.2} after {:9.2} us/item; paired gain {:6.1}% ({:.1}..{:.1}%), n={iterations}",
        old[4], new[4], gain[4], gain[0], gain[8]
    );
}

fn baseline_normalize(text: &str) -> String {
    const STOP_WORDS: &[&str] = &["and", "or", "at", "the", "a", "an", "of", "to", "in", "on"];
    let mut normalized = String::with_capacity(text.len());
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '&' | '\u{FF06}')) {
        if word.is_empty() || STOP_WORDS.iter().any(|s| word.eq_ignore_ascii_case(s)) {
            continue;
        }
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

fn baseline_fold(analyzer: &mut TextAnalyzer, text: &str) -> String {
    let norm = baseline_normalize(text);
    let mut stream = analyzer.token_stream(&norm);
    if stream.advance() {
        stream.token().text.clone()
    } else {
        String::new()
    }
}

pub(super) fn fold_analyzer() -> TextAnalyzer {
    let index = Index::create_in_ram(build_schema());
    register_tokenizers(&index);
    folder(&index)
}

pub(super) fn assert_matches_baseline(
    before: &mut TextAnalyzer,
    after: &mut TextAnalyzer,
    text: &str,
) {
    assert_eq!(normalize_exact(text), baseline_normalize(text), "{text:?}");
    assert_eq!(
        fold_text(after, text),
        baseline_fold(before, text),
        "{text:?}"
    );
}

#[test]
#[ignore = "paired local benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn text_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let long = "Golden MINIGUNNER: Strategy, Upgrades & Abilities ".repeat(16);
    let ascii = [
        "Golden Minigunner",
        "Sun & Moon Crate",
        "  THE Hunt at Dawn  ",
        "IT Help Desk",
        "A,B! C++ [THE] a_b /X:2?",
        "\x0bScout\x0bTower\0",
    ];
    let unicode = [
        "Pokémon ＆ Café\u{a0}Map",
        "ＣＡＦÉ Ａ ＴＨＥ",
        "ΟΣ İ",
        "Cafe\u{301} 東京 🦀",
        "Straße Æsir Łódź",
        "Café\u{2003}THE\u{3000}Map",
    ];
    let mixed: Vec<_> = ascii
        .into_iter()
        .zip(unicode)
        .flat_map(|(a, u)| [a, u])
        .collect();
    for (name, texts) in [
        ("short", &["Scout", "SCOUT", "scout", "IT", "X"] as &[&str]),
        ("ascii", ascii.as_slice()),
        ("long-ascii", &[long.as_str()]),
        ("removed", &["", "THE", "and & of ＆ a", " \t\x0b\x0c\r\n "]),
        ("unicode", unicode.as_slice()),
        ("mixed", mixed.as_slice()),
    ] {
        let mut before = fold_analyzer();
        let mut after = before.clone();
        for text in texts {
            assert_matches_baseline(&mut before, &mut after, text);
        }
        measure_pair(
            &format!("normalize/{name}"),
            texts.len(),
            || {
                for text in black_box(texts) {
                    black_box(baseline_normalize(black_box(text)));
                }
            },
            || {
                for text in black_box(texts) {
                    black_box(normalize_exact(black_box(text)));
                }
            },
        );
        measure_pair(
            &format!("fold/{name}"),
            texts.len(),
            || {
                for text in black_box(texts) {
                    black_box(baseline_fold(&mut before, black_box(text)));
                }
            },
            || {
                for text in black_box(texts) {
                    black_box(fold_text(&mut after, black_box(text)));
                }
            },
        );
    }
}

const METADATA: [&str; 3] = ["page_id", "namespace", "title"];
type Scored = (f32, DocAddress);
type Metadata = (u64, i64, String);

fn fixture_schema(stored: bool) -> Schema {
    let mut json = serde_json::to_value(build_schema()).unwrap();
    let mut changed = 0;
    for field in json.as_array_mut().unwrap() {
        if METADATA.contains(&field["name"].as_str().unwrap()) {
            field["options"]["stored"] = stored.into();
            changed += 1;
        }
    }
    assert_eq!(changed, METADATA.len());
    let schema: Schema = serde_json::from_value(json).unwrap();
    for name in METADATA {
        let entry = schema.get_field_entry(schema.get_field(name).unwrap());
        assert!(entry.is_indexed() && entry.is_fast());
        assert_eq!(entry.is_stored(), stored);
    }
    schema
}

pub(super) fn hydration_input(n: usize) -> InDoc {
    let page_id = [0, 1, 16_777_216, 16_777_217, u64::MAX - 1, u64::MAX]
        .get(n)
        .copied()
        .unwrap_or(n as u64);
    let name = [
        "Scout",
        "Pokémon ＆ Café",
        "Cafe\u{301} 東京 🦀",
        "Straße Æsir Łódź",
        "Golden Minigunner",
        "ΟΣ İ ＣＡＦÉ",
    ][n % 6];
    let title = if n == 0 {
        String::new()
    } else {
        format!(
            "{name} {n}{}",
            if n.is_multiple_of(101) {
                name.repeat(32)
            } else {
                String::new()
            }
        )
    };
    InDoc {
        page_id,
        namespace: [i64::MIN, i64::MAX, -2, -1, 0, 1, 2, 3, 6, 14][n % 10],
        title,
        redirect: (0..n % 3)
            .map(|r| format!("Alias {r}: {name} {n}"))
            .collect(),
        text: format!("tower bullets strategy upgrades {name} {n}. ").repeat(n % 7 + 1),
        opening_text: if n.is_multiple_of(11) {
            String::new()
        } else {
            format!(
                "{name} {n} fires bullets at enemies. Upgrade {} changes range and strategy; 東京 Café. ",
                n % 37
            )
            .repeat(n % 19 + 1)
        },
        auxiliary_text: vec![],
        heading: vec![format!("Strategy and upgrade {}", n % 37)],
        category: vec![format!("Towers {}", n % 9)],
        template: vec!["Infobox tower".into()],
        incoming_links: (n % 100) as u64,
    }
}

pub(super) struct HydrationFixture {
    pub(super) index: Index,
    pub(super) fields: Fields,
    dir: TempDir,
}

impl HydrationFixture {
    pub(super) fn new(stored: bool, num_docs: usize) -> Self {
        let dir = TempDir::new().unwrap();
        let index = Index::create_in_dir(dir.path(), fixture_schema(stored)).unwrap();
        register_tokenizers(&index);
        let fields = Fields::from_schema(&index.schema()).unwrap();
        {
            let mut writer = index.writer_with_num_threads(1, HEAP).unwrap();
            writer.set_merge_policy(Box::new(NoMergePolicy));
            for n in 0..num_docs {
                writer
                    .add_document(hydration_input(n).document(&fields))
                    .unwrap();
                if n + 1 == num_docs * 2 / 3 {
                    writer.commit().unwrap();
                }
            }
            writer.commit().unwrap();
        }
        let fixture = Self { index, fields, dir };
        assert_eq!(fixture.index.searchable_segment_metas().unwrap().len(), 2);
        fixture
    }

    pub(super) fn reader(&self, cache_blocks: usize) -> IndexReader {
        self.index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .doc_store_cache_num_blocks(cache_blocks)
            .try_into()
            .unwrap()
    }

    fn bytes(&self) -> (u64, u64, u64) {
        let (mut total, mut store, mut fast) = (0, 0, 0);
        for entry in fs::read_dir(self.dir.path()).unwrap() {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if metadata.is_file() {
                let bytes = metadata.len();
                total += bytes;
                match entry.path().extension().and_then(|s| s.to_str()) {
                    Some("store") => store += bytes,
                    Some("fast") => fast += bytes,
                    _ => {}
                }
            }
        }
        (total, store, fast)
    }
}

pub(super) struct Hydrated {
    score: f32,
    address: DocAddress,
    pub(super) metadata: Metadata,
    pub(super) doc: TantivyDocument,
}

fn fast_hydrate(searcher: &Searcher, docs: &[Scored]) -> Vec<Hydrated> {
    let mut ids = id_reader(searcher);
    docs.iter()
        .map(|&(score, address)| {
            let metadata = ids(address);
            let doc = searcher.doc(address).unwrap();
            Hydrated {
                score,
                address,
                metadata,
                doc,
            }
        })
        .collect()
}

fn stored_hydrate(searcher: &Searcher, fields: Fields, docs: &[Scored]) -> Vec<Hydrated> {
    docs.iter()
        .map(|&(score, address)| {
            let doc: TantivyDocument = searcher.doc(address).unwrap();
            let metadata = (
                doc.get_first(fields.page_id).unwrap().as_u64().unwrap(),
                doc.get_first(fields.namespace).unwrap().as_i64().unwrap(),
                doc.get_first(fields.title)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            Hydrated {
                score,
                address,
                metadata,
                doc,
            }
        })
        .collect()
}

fn ranked(searcher: &Searcher, fields: Fields) -> Vec<Scored> {
    let query = TermQuery::new(
        Term::from_field_text(fields.text, "tower"),
        IndexRecordOption::WithFreqs,
    );
    searcher
        .search(&query, &incoming_top(searcher.num_docs() as usize, 0))
        .unwrap()
}

pub(super) fn assert_hydration_pair(
    before: &Searcher,
    after: &Searcher,
    fields: Fields,
) -> Vec<Hydrated> {
    let old = ranked(before, fields);
    let new = ranked(after, fields);
    assert_eq!(old.len() as u64, before.num_docs());
    assert_eq!(old.len(), new.len());
    for (&(old_score, old_addr), &(new_score, new_addr)) in old.iter().zip(&new) {
        assert_eq!(old_score.to_bits(), new_score.to_bits());
        assert_eq!(old_addr, new_addr);
    }
    let old = fast_hydrate(before, &old);
    let new = stored_hydrate(after, fields, &new);
    let mut ids = id_reader(after);
    let schema = before.schema();
    for (old, new) in old.iter().zip(&new) {
        assert_eq!(old.score.to_bits(), new.score.to_bits());
        assert_eq!(old.address, new.address);
        assert_eq!(old.metadata, new.metadata);
        assert_eq!(new.metadata, ids(new.address));
        for (field, entry) in schema.fields() {
            if METADATA.contains(&entry.name()) {
                assert!(old.doc.get_first(field).is_none());
                assert_eq!(new.doc.get_all(field).count(), 1);
            } else {
                assert_eq!(
                    old.doc.get_all(field).collect::<Vec<_>>(),
                    new.doc.get_all(field).collect::<Vec<_>>()
                );
            }
        }
    }
    old
}

#[test]
#[ignore = "paired on-disk hydration benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn hydration_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    const DOCS: usize = 6_000;
    let before = HydrationFixture::new(false, DOCS);
    let after = HydrationFixture::new(true, DOCS);
    let fields = before.fields;
    let old_reader = before.reader(100);
    let new_reader = after.reader(100);
    let old_searcher = old_reader.searcher();
    let new_searcher = new_reader.searcher();
    assert_eq!(old_searcher.segment_readers().len(), 2);
    assert_eq!(new_searcher.segment_readers().len(), 2);
    assert_hydration_pair(&old_searcher, &new_searcher, fields);
    let pool = ranked(&old_searcher, fields);
    let (old_total, old_store, old_fast) = before.bytes();
    let (new_total, new_store, new_fast) = after.bytes();
    assert_eq!(old_fast, new_fast);
    println!("corpus: {DOCS} varied synthetic documents, two on-disk segments (4000/2000)");
    for (name, old, new) in [
        ("directory (includes metadata/locks)", old_total, new_total),
        ("compressed *.store", old_store, new_store),
        ("*.fast (unchanged)", old_fast, new_fast),
    ] {
        println!(
            "{name}: {old} -> {new} bytes; delta {:+} ({:+.1}%), {:+.1} bytes/doc",
            new as i64 - old as i64,
            (new as f64 / old as f64 - 1.0) * 100.0,
            (new as f64 - old as f64) / DOCS as f64
        );
    }
    println!(
        "exact score bits, addresses, metadata and shared stored-field parity verified for all hits"
    );
    println!(
        "timed: per-batch lazy id_reader + doc vs doc + stored metadata; includes owned title, output allocation/drop"
    );
    println!(
        "excluded: query/collectors, snippets, redirect matching, HTTP, index creation; OS/filesystem cache stays warm"
    );
    println!("cache capacities are decompressed blocks PER SEGMENT; uncached is not cold-disk I/O");

    for (name, hits, cache_blocks, churn) in [
        ("warm/20", 20, 100, false),
        ("warm/50", 50, 100, false),
        ("uncached/50", 50, 0, false),
        ("LRU-churn/50", 50, 8, true),
    ] {
        let batches: Vec<Vec<Scored>> = if churn {
            (0..DOCS / hits)
                .map(|batch| {
                    (0..hits)
                        .map(|hit| pool[((batch * hits + hit) * 1_879) % DOCS])
                        .collect()
                })
                .collect()
        } else {
            let mut counts = [0; 2];
            let docs = pool
                .iter()
                .copied()
                .filter(|&(_, addr)| {
                    let count = &mut counts[addr.segment_ord as usize];
                    if *count == hits / 2 {
                        false
                    } else {
                        *count += 1;
                        true
                    }
                })
                .collect();
            vec![docs]
        };
        assert!(batches.iter().all(|batch| batch.len() == hits));
        let old_reader = before.reader(cache_blocks);
        let new_reader = after.reader(cache_blocks);
        let old_searcher = old_reader.searcher();
        let new_searcher = new_reader.searcher();
        black_box(fast_hydrate(&old_searcher, &batches[0]));
        black_box(stored_hydrate(&new_searcher, fields, &batches[0]));
        let old_start = old_searcher.doc_store_cache_stats();
        let new_start = new_searcher.doc_store_cache_stats();
        let (mut old_cursor, mut new_cursor) = (0, 0);
        measure_pair(
            name,
            1,
            || {
                black_box(fast_hydrate(&old_searcher, black_box(&batches[old_cursor])));
                old_cursor = (old_cursor + 1) % batches.len();
            },
            || {
                black_box(stored_hydrate(
                    &new_searcher,
                    fields,
                    black_box(&batches[new_cursor]),
                ));
                new_cursor = (new_cursor + 1) % batches.len();
            },
        );
        let old_stats = old_searcher.doc_store_cache_stats();
        let new_stats = new_searcher.doc_store_cache_stats();
        for (side, start, stats) in [
            ("fast", old_start, old_stats),
            ("stored", new_start, new_stats),
        ] {
            let hits = stats.cache_hits - start.cache_hits;
            let misses = stats.cache_misses - start.cache_misses;
            println!(
                "  {side}: cache hits={hits}, misses={misses}, resident blocks={}",
                stats.num_entries
            );
            if cache_blocks == 0 {
                assert_eq!(hits, 0);
                assert_eq!(stats.num_entries, 0);
            } else if !churn {
                assert_eq!(misses, 0, "warm working set must fit the store cache");
            } else {
                assert!(misses > 0, "rotating requests must exercise cache misses");
            }
        }
    }
}

fn baseline_search(engine: &Engine, req: SearchRequest) -> tantivy::Result<SearchResponse> {
    let limit = req.limit.max(1);
    let offset = req.offset;
    if limit > 500 {
        return Err(TantivyError::InvalidArgument(
            "search limit must not exceed 500".into(),
        ));
    }
    let window = offset.checked_add(limit).ok_or_else(|| {
        TantivyError::InvalidArgument("search offset + limit overflows usize".into())
    })?;
    if window > 10_000 {
        return Err(TantivyError::InvalidArgument(
            "search offset + limit must not exceed 10000".into(),
        ));
    }
    let searcher = engine.reader.searcher();
    let mut analyzer = folder(&engine.index);
    let q_empty = req.query.trim().is_empty();
    let qfold = fold_text(&mut analyzer, req.query.trim());
    let mut query = engine.full_query(&req, true, false, &mut analyzer, &qfold);
    let (mut total, mut docs) = searcher.search(&*query, &(Count, incoming_top(limit, offset)))?;
    if total == 0 && !q_empty {
        let multi = req.query.split_whitespace().nth(1).is_some();
        query = engine.full_query(&req, !multi, !multi, &mut analyzer, &qfold);
        (total, docs) = searcher.search(&*query, &(Count, incoming_top(limit, offset)))?;
    }
    if docs.is_empty() {
        return Ok(SearchResponse {
            hits: vec![],
            total,
        });
    }
    let mut snippet = SnippetGenerator::create(&searcher, &*query, engine.fields.opening_text)?;
    snippet.set_max_num_chars(180);
    let mut ids = id_reader(&searcher);
    let mut hits = Vec::with_capacity(docs.len());
    for (score, addr) in docs {
        let (page_id, namespace, title) = ids(addr);
        let doc: TantivyDocument = searcher.doc(addr)?;
        let redirected_from =
            redirected_from(&mut analyzer, &qfold, &title, &doc, engine.fields.redirect);
        hits.push(Hit {
            page_id,
            namespace,
            title,
            score,
            snippet: snippet.snippet_from_doc(&doc).to_html(),
            redirected_from,
        });
    }
    Ok(SearchResponse { hits, total })
}

pub(super) fn search_document(id: u64) -> InDoc {
    let name = [
        "Golden Minigunner",
        "Scout",
        "Accelerator",
        "Pokémon",
        "Sun & Moon Crate",
    ][(id % 5) as usize];
    let opening =
        format!("{name} {id} fires \"quoted\" <tag> & bullets at enemies. Strategy and upgrades.");
    InDoc {
        page_id: id,
        namespace: if id.is_multiple_of(10) { 1 } else { 0 },
        title: if id == 3 {
            "Pokémon ＆ Cafe\u{301} 東京 🦀 3".into()
        } else {
            format!("{name} {id}")
        },
        redirect: vec![
            format!("Unrelated {id}"),
            format!("Alias {id}"),
            format!("Alias {id} alternate"),
        ],
        text: opening.repeat(16),
        opening_text: if id.is_multiple_of(11) {
            String::new()
        } else {
            format!(
                " \u{2003}{}\u{2003} ",
                opening.repeat(if id.is_multiple_of(7) { 12 } else { 1 })
            )
        },
        auxiliary_text: vec![],
        heading: vec!["Strategy and upgrades".into()],
        category: vec![
            if id.is_multiple_of(3) {
                "Enemies"
            } else {
                "Towers"
            }
            .into(),
        ],
        template: vec![
            if id.is_multiple_of(4) {
                "Infobox enemy"
            } else {
                "Infobox tower"
            }
            .into(),
        ],
        incoming_links: id % 100,
    }
}

pub(super) fn search_fixture(num_docs: u64) -> (TempDir, Engine) {
    let dir = TempDir::new().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(SCHEMA_VERSION, "5", "requires stored hit metadata");
    let schema = engine.index.schema();
    for field in [
        engine.fields.page_id,
        engine.fields.namespace,
        engine.fields.title,
    ] {
        let entry = schema.get_field_entry(field);
        assert!(entry.is_stored() && entry.is_fast() && entry.is_indexed());
    }
    engine
        .writer
        .lock()
        .unwrap()
        .set_merge_policy(Box::new(NoMergePolicy));
    let split = num_docs * 2 / 3;
    engine
        .index_docs((1..=split).map(search_document).collect(), true)
        .unwrap();
    engine
        .index_docs((split + 1..=num_docs).map(search_document).collect(), true)
        .unwrap();
    assert_eq!(engine.reader.searcher().segment_readers().len(), 2);
    (dir, engine)
}

type Case = (&'static str, &'static str, usize, usize, bool);
type ResponseSnapshot = (Vec<u8>, Vec<u32>);

fn workloads() -> [Case; 6] {
    [
        ("body/20", "bullets", 20, 0, false),
        ("body/50", "bullets", 50, 0, false),
        ("filtered", "bullets", 20, 0, true),
        ("redirect", "Alias 42", 20, 0, false),
        ("fuzzy retry", "minigunr", 20, 0, false),
        ("OR retry", "minigunner banana", 20, 0, false),
    ]
}

fn request(case: Case) -> SearchRequest {
    let (_, query, limit, offset, filtered) = case;
    SearchRequest {
        query: query.into(),
        namespaces: if filtered { vec![0] } else { vec![] },
        intitle: if filtered {
            vec!["scout".into()]
        } else {
            vec![]
        },
        incategory: if filtered {
            vec!["Towers".into()]
        } else {
            vec![]
        },
        hastemplate: if filtered {
            vec!["Infobox tower".into()]
        } else {
            vec![]
        },
        limit,
        offset,
    }
}

fn response_snapshot(response: &SearchResponse) -> ResponseSnapshot {
    (
        serde_json::to_vec(response).unwrap(),
        response
            .hits
            .iter()
            .map(|hit| hit.score.to_bits())
            .collect(),
    )
}

fn check_case(engine: &Engine, case: Case, num_docs: usize, mutated: bool) -> SearchResponse {
    let before = baseline_search(engine, request(case)).unwrap();
    let after = engine.search(request(case)).unwrap();
    assert_eq!(
        response_snapshot(&before),
        response_snapshot(&after),
        "{}",
        case.0
    );
    if matches!(case.0, "fuzzy retry" | "OR retry") {
        let req = request(case);
        let mut analyzer = folder(&engine.index);
        let qfold = fold_text(&mut analyzer, req.query.trim());
        let query = engine.full_query(&req, true, false, &mut analyzer, &qfold);
        assert_eq!(
            engine.reader.searcher().search(&*query, &Count).unwrap(),
            0,
            "{} must retry",
            case.0
        );
    }
    match case.0 {
        "no hits" => {
            assert_eq!(after.total, 0);
            assert!(after.hits.is_empty());
        }
        "past page" => {
            assert_eq!(after.total, 1);
            assert!(after.hits.is_empty());
        }
        "deleted" | "inserted" => {
            let present = if case.0 == "deleted" {
                !mutated
            } else {
                mutated
            };
            assert_eq!(after.total, usize::from(present));
            assert_eq!(after.hits.len(), usize::from(present));
            if present {
                assert_eq!(
                    after.hits[0].page_id,
                    if case.0 == "deleted" { 71 } else { 1_001 }
                );
            }
        }
        _ => {
            assert!(
                after.total > 0 && !after.hits.is_empty(),
                "{} must hit",
                case.0
            );
            match case.0 {
                "body/20" | "body/50" | "page" => {
                    assert_eq!(after.total, num_docs);
                    assert_eq!(after.hits.len(), case.2);
                    assert!(
                        after
                            .hits
                            .iter()
                            .any(|hit| hit.snippet.contains("<b>bullets</b>"))
                    );
                    assert!(
                        after
                            .hits
                            .iter()
                            .any(|hit| hit.snippet.contains("&lt;tag&gt;")
                                && hit.snippet.contains("&amp;"))
                    );
                }
                "filtered" | "filter only" => {
                    assert!(after.hits.iter().all(|hit| {
                        hit.namespace == 0
                            && hit.title.starts_with("Scout ")
                            && !hit.page_id.is_multiple_of(3)
                            && !hit.page_id.is_multiple_of(4)
                    }));
                }
                "canonical" => {
                    assert_eq!(after.total, 1);
                    assert_eq!(after.hits[0].page_id, 5);
                    assert_eq!(after.hits[0].title, "Golden Minigunner 5");
                    assert!(after.hits[0].redirected_from.is_none());
                }
                "redirect" => {
                    assert_eq!(after.total, 1);
                    let hit = &after.hits[0];
                    assert_eq!(hit.page_id, 42);
                    assert_eq!(hit.namespace, if mutated { -2 } else { 0 });
                    assert_eq!(
                        hit.title,
                        if mutated {
                            "Updated Cafe\u{301} 東京 🦀"
                        } else {
                            "Accelerator 42"
                        }
                    );
                    assert_eq!(
                        hit.redirected_from.as_deref(),
                        Some(if mutated {
                            "Alias 42 renamed"
                        } else {
                            "Alias 42"
                        })
                    );
                }
                "unicode" => {
                    assert_eq!(after.total, 1);
                    assert_eq!(after.hits[0].page_id, 3);
                    assert_eq!(after.hits[0].title, "Pokémon ＆ Cafe\u{301} 東京 🦀 3");
                }
                "empty opening" => {
                    assert_eq!(after.total, 1);
                    assert_eq!(after.hits[0].page_id, 11);
                    assert!(after.hits[0].snippet.is_empty());
                }
                _ => {}
            }
        }
    }
    after
}

pub(super) fn check_suite(engine: &Engine, mutated: bool) -> Vec<ResponseSnapshot> {
    workloads()
        .into_iter()
        .chain([
            ("canonical", "Golden Minigunner 5", 20, 0, false),
            ("unicode", "Pokemon 3", 20, 0, false),
            ("filter only", "", 20, 0, true),
            ("page", "bullets", 20, 20, false),
            ("past page", "Golden Minigunner 5", 20, 1, false),
            ("empty opening", "Alias 11", 20, 0, false),
            ("no hits", "xyzzyxyzzy", 20, 0, false),
            ("deleted", "\"Alias 71\"", 20, 0, false),
            ("inserted", "\"Alias 1001\"", 20, 0, false),
        ])
        .map(|case| response_snapshot(&check_case(engine, case, 72, mutated)))
        .collect()
}

#[test]
#[ignore = "paired snippet benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn snippet_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let (_dir, engine) = search_fixture(72);
    let searcher = engine.reader.searcher();
    let query = TermQuery::new(
        Term::from_field_text(engine.fields.opening_text, "bullet"),
        IndexRecordOption::WithFreqs,
    );
    let mut generator =
        SnippetGenerator::create(&searcher, &query, engine.fields.opening_text).unwrap();
    generator.set_max_num_chars(180);
    println!(
        "snippet generation + HTML only; same document, includes field lookup, excludes hydration/query/HTTP"
    );
    for repeats in [1, 16, 128] {
        let text = format!(
            " \u{2003}{}\u{2003} ",
            "Golden Scout <tag> & bullets at enemies. ".repeat(repeats)
        );
        let mut doc = TantivyDocument::default();
        doc.add_text(engine.fields.opening_text, &text);
        assert_eq!(
            generator.snippet_from_doc(&doc).to_html(),
            generator.snippet(text.trim()).to_html()
        );
        measure_pair(
            &format!("snippet/{}B", text.len()),
            1,
            || {
                black_box(generator.snippet_from_doc(black_box(&doc)).to_html());
            },
            || {
                let text = black_box(&doc)
                    .get_first(engine.fields.opening_text)
                    .unwrap()
                    .as_str()
                    .unwrap();
                black_box(generator.snippet(text.trim()).to_html());
            },
        );
    }
}

#[test]
#[ignore = "paired full-search benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn full_search_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let (_dir, engine) = search_fixture(5_000);
    println!(
        "corpus: 5000 synthetic documents, two on-disk stored-metadata segments, warm shared store/filesystem cache"
    );
    println!(
        "both paths use the larger stored-metadata store; baseline uses cached-per-segment fast metadata + snippet_from_doc"
    );
    println!(
        "timed: request construction, query/collectors/retries, hydration, snippets, redirects, response allocation/drop"
    );
    println!(
        "excluded: index creation, parity assertions, JSON serialization and HTTP; nine alternating paired samples"
    );
    for case in workloads() {
        check_case(&engine, case, 5_000, false);
        measure_pair(
            case.0,
            1,
            || {
                black_box(baseline_search(&engine, request(black_box(case))).unwrap());
            },
            || {
                black_box(engine.search(request(black_box(case))).unwrap());
            },
        );
    }
}
