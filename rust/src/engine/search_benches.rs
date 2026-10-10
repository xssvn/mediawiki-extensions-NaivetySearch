use std::hint::black_box;
use std::time::{Duration, Instant};

use tantivy::merge_policy::NoMergePolicy;
use tempfile::TempDir;

use super::super::{InDoc, SCHEMA_VERSION};
use super::*;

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

fn document(id: u64) -> InDoc {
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

fn fixture(num_docs: u64) -> (TempDir, Engine) {
    let dir = TempDir::new().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    assert_eq!(SCHEMA_VERSION, "4", "requires stored hit metadata");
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
        .index_docs((1..=split).map(document).collect(), true)
        .unwrap();
    engine
        .index_docs((split + 1..=num_docs).map(document).collect(), true)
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

fn check_suite(engine: &Engine, mutated: bool) -> Vec<ResponseSnapshot> {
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
fn full_search_parity_updates_deletes_reloads_and_reopen() {
    let (dir, engine) = fixture(72);
    let initial = check_suite(&engine, false);
    let mut replacement = document(42);
    replacement.namespace = -2;
    replacement.title = "Updated Cafe\u{301} 東京 🦀".into();
    replacement.redirect = vec![
        "Unrelated".into(),
        "Alias 42 renamed".into(),
        "Alias 42".into(),
    ];
    replacement.opening_text = " \u{2003}Updated <tag> & bullets in 東京.\u{2003} ".into();
    engine
        .index_docs(vec![replacement, document(1_001)], false)
        .unwrap();
    engine.delete(&[71], false).unwrap();
    assert_eq!(check_suite(&engine, false), initial);

    engine.writer.lock().unwrap().commit().unwrap();
    assert_eq!(check_suite(&engine, false), initial);
    engine.reader.reload().unwrap();
    assert_eq!(engine.num_docs(), 72);
    assert_eq!(engine.reader.searcher().segment_readers().len(), 3);
    let updated = check_suite(&engine, true);
    assert_ne!(updated, initial);
    drop(engine);

    let reopened = Engine::open(dir.path()).unwrap();
    assert_eq!(reopened.num_docs(), 72);
    assert_eq!(check_suite(&reopened, true), updated);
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
        "{name:14} before {:9.2} after {:9.2} us/op; paired gain {:6.1}% ({:.1}..{:.1}%), n={iterations}",
        old[4], new[4], gain[4], gain[0], gain[8]
    );
}

#[test]
fn borrowed_snippets_preserve_outputs() {
    let (_dir, engine) = fixture(72);
    let searcher = engine.reader.searcher();
    let query = TermQuery::new(
        Term::from_field_text(engine.fields.opening_text, "bullet"),
        IndexRecordOption::WithFreqs,
    );
    let mut generator =
        SnippetGenerator::create(&searcher, &query, engine.fields.opening_text).unwrap();
    generator.set_max_num_chars(180);
    assert_eq!(generator.snippet("bullets").to_html(), "<b>bullets</b>");
    let long = "Café 東京 🦀 <tag> & bullets at enemies. ".repeat(256);
    for text in [
        "",
        " \t\n\u{2003}\u{3000}",
        " \u{2003}<tag> & \"quoted\" bullets\u{3000} ",
        "\0bullets\0",
        "Cafe\u{301} 東京 🦀 bullets",
        "No matching words.",
        long.as_str(),
    ] {
        let mut doc = TantivyDocument::default();
        doc.add_text(engine.fields.opening_text, text);
        assert_eq!(
            generator.snippet_from_doc(&doc).to_html(),
            generator.snippet(text.trim()).to_html(),
            "{text:?}"
        );
    }
}

#[test]
#[ignore = "paired snippet benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn snippet_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let (_dir, engine) = fixture(72);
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
    let (_dir, engine) = fixture(5_000);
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
            || {
                black_box(baseline_search(&engine, request(black_box(case))).unwrap());
            },
            || {
                black_box(engine.search(request(black_box(case))).unwrap());
            },
        );
    }
}
