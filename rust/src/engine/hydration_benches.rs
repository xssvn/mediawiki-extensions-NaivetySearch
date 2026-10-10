use std::fs;
use std::hint::black_box;
use std::time::{Duration, Instant};

use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::TermQuery;
use tantivy::schema::{IndexRecordOption, Schema, TantivyDocument, Value};
use tantivy::{DocAddress, Index, IndexReader, ReloadPolicy, Searcher, Term};
use tempfile::TempDir;

use super::InDoc;
use super::schema::{Fields, HEAP, build_schema, register_tokenizers};
use super::search::{id_reader, incoming_top};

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

fn input(n: usize) -> InDoc {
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
        heading: vec![format!("Strategy and upgrade {}", n % 37)],
        category: vec![format!("Towers {}", n % 9)],
        template: vec!["Infobox tower".into()],
        incoming_links: (n % 100) as u64,
    }
}

struct Fixture {
    index: Index,
    fields: Fields,
    dir: TempDir,
}

impl Fixture {
    fn new(stored: bool, num_docs: usize) -> Self {
        let dir = TempDir::new().unwrap();
        let index = Index::create_in_dir(dir.path(), fixture_schema(stored)).unwrap();
        register_tokenizers(&index);
        let fields = Fields::from_schema(&index.schema()).unwrap();
        {
            let mut writer = index.writer_with_num_threads(1, HEAP).unwrap();
            writer.set_merge_policy(Box::new(NoMergePolicy));
            for n in 0..num_docs {
                writer.add_document(input(n).document(&fields)).unwrap();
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

    fn reader(&self, cache_blocks: usize) -> IndexReader {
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

struct Hydrated {
    score: f32,
    address: DocAddress,
    metadata: Metadata,
    doc: TantivyDocument,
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

fn assert_pair(before: &Searcher, after: &Searcher, fields: Fields) -> Vec<Hydrated> {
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
fn hydration_parity_updates_deletes_and_reloads() {
    let fixtures = [Fixture::new(false, 24), Fixture::new(true, 24)];
    let fields = fixtures[0].fields;
    let readers = [fixtures[0].reader(100), fixtures[1].reader(100)];
    let snapshots = [readers[0].searcher(), readers[1].searcher()];
    assert!(snapshots.iter().all(|s| s.segment_readers().len() == 2));
    let mut expected: Vec<_> = (0..24).map(input).collect();
    let assert_expected = |hits: Vec<Hydrated>, expected: &[InDoc]| {
        assert_eq!(hits.len(), expected.len());
        for hit in hits {
            let doc = expected
                .iter()
                .find(|d| d.page_id == hit.metadata.0)
                .unwrap();
            assert_eq!(
                hit.metadata,
                (doc.page_id, doc.namespace, doc.title.clone())
            );
            assert_eq!(
                hit.doc
                    .get_all(fields.redirect)
                    .map(|v| v.as_str().unwrap())
                    .collect::<Vec<_>>(),
                doc.redirect.iter().map(String::as_str).collect::<Vec<_>>()
            );
            assert_eq!(
                hit.doc
                    .get_first(fields.opening_text)
                    .unwrap()
                    .as_str()
                    .unwrap(),
                doc.opening_text
            );
        }
    };
    assert_expected(assert_pair(&snapshots[0], &snapshots[1], fields), &expected);
    let replacement = || {
        let mut doc = input(5);
        doc.namespace = i64::MIN;
        doc.title = "Updated\0 Cafe\u{301} 東京 🦀".repeat(32);
        doc.redirect = vec![String::new(), "Updated alias 🦀".into()];
        doc.opening_text = String::new();
        doc
    };
    for fixture in &fixtures {
        let mut writer = fixture.index.writer_with_num_threads(1, HEAP).unwrap();
        writer.set_merge_policy(Box::new(NoMergePolicy));
        for id in [0, 16_777_217, u64::MAX] {
            writer.delete_term(Term::from_field_u64(fields.page_id, id));
        }
        writer
            .add_document(replacement().document(&fields))
            .unwrap();
        writer.add_document(input(1_000).document(&fields)).unwrap();
        writer.commit().unwrap();
    }
    assert!(readers.iter().all(|r| r.searcher().num_docs() == 24));
    for reader in &readers {
        reader.reload().unwrap();
    }
    assert_expected(assert_pair(&snapshots[0], &snapshots[1], fields), &expected);
    expected.retain(|d| ![0, 16_777_217].contains(&d.page_id));
    *expected.iter_mut().find(|d| d.page_id == u64::MAX).unwrap() = replacement();
    expected.push(input(1_000));
    let reloaded = [readers[0].searcher(), readers[1].searcher()];
    assert!(reloaded.iter().all(|s| s.segment_readers().len() == 3));
    assert_expected(assert_pair(&reloaded[0], &reloaded[1], fields), &expected);
}

fn elapsed(iterations: usize, run: &mut impl FnMut()) -> f64 {
    let start = Instant::now();
    for _ in 0..iterations {
        run();
    }
    start.elapsed().as_secs_f64()
}

fn measure_pair(name: &str, mut before: impl FnMut(), mut after: impl FnMut()) {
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
        old[i] = b * 1e6 / iterations as f64;
        new[i] = a * 1e6 / iterations as f64;
        gain[i] = (1.0 - a / b) * 100.0;
    }
    old.sort_by(f64::total_cmp);
    new.sort_by(f64::total_cmp);
    gain.sort_by(f64::total_cmp);
    println!(
        "{name:18} fast+doc {:9.2} stored+doc {:9.2} us/batch; paired gain {:6.1}% ({:.1}..{:.1}%), n={iterations}",
        old[4], new[4], gain[4], gain[0], gain[8]
    );
}

#[test]
#[ignore = "paired on-disk hydration benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn hydration_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    const DOCS: usize = 6_000;
    let before = Fixture::new(false, DOCS);
    let after = Fixture::new(true, DOCS);
    let fields = before.fields;
    let old_reader = before.reader(100);
    let new_reader = after.reader(100);
    let old_searcher = old_reader.searcher();
    let new_searcher = new_reader.searcher();
    assert_eq!(old_searcher.segment_readers().len(), 2);
    assert_eq!(new_searcher.segment_readers().len(), 2);
    assert_pair(&old_searcher, &new_searcher, fields);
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
