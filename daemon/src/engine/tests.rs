use std::fs;

use tantivy::collector::TopDocs;
use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::{BooleanQuery, FuzzyTermQuery, Occur, Query, TermQuery};
use tantivy::schema::{IndexRecordOption, TantivyDocument, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::{TantivyError, Term};
use tempfile::TempDir;

use super::benches::{
    Hydrated, HydrationFixture, assert_hydration_pair, assert_matches_baseline,
    assert_popularity_collectors, check_suite, fold_analyzer, hydration_input, legacy_normalize,
    popularity_index, popularity_queries, search_document, search_fixture,
};
use super::schema::{HEAP, fold_text, normalize_exact};
use super::search::{id_reader, incoming_top};
use super::{CompleteHit, CompleteRequest, Engine, InDoc, SearchRequest, SearchResponse};

fn engine() -> (TempDir, Engine) {
    let dir = TempDir::new().unwrap();
    let e = Engine::open(dir.path()).unwrap();
    (dir, e)
}

fn tower(id: u64, title: &str, text: &str, links: u64) -> InDoc {
    InDoc {
        page_id: id,
        namespace: 0,
        title: title.into(),
        redirect: vec![],
        text: text.into(),
        opening_text: text.into(),
        auxiliary_text: vec![],
        heading: vec![],
        category: vec!["Towers".into()],
        template: vec!["Infobox tower".into()],
        incoming_links: links,
    }
}

fn search(e: &Engine, query: &str) -> SearchResponse {
    e.search(SearchRequest {
        query: query.into(),
        limit: 10,
        ..Default::default()
    })
    .unwrap()
}

fn complete(e: &Engine, prefix: &str) -> Vec<CompleteHit> {
    e.complete(CompleteRequest {
        prefix: prefix.into(),
        namespaces: vec![0],
        limit: 10,
    })
    .unwrap()
}

#[test]
fn previous_schema_requires_reindex() {
    let (dir, e) = engine();
    drop(e);
    assert_eq!(
        fs::read_to_string(dir.path().join("SCHEMA_VERSION")).unwrap(),
        "5"
    );
    fs::write(dir.path().join("SCHEMA_VERSION"), "4").unwrap();
    assert!(matches!(
        Engine::open(dir.path()),
        Err(tantivy::TantivyError::InvalidArgument(error))
            if error.contains("index schema 4 != 5") && error.contains("reindex")
    ));
}

#[test]
fn search_and_delete() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(
                1,
                "Golden Minigunner",
                "A golden tower that fires miniguns.",
                10,
            ),
            tower(2, "Scout", "A starter tower.", 50),
        ],
        true,
    )
    .unwrap();
    assert_eq!(
        search(&e, "golden minigunner").hits[0].title,
        "Golden Minigunner"
    );
    e.delete(&[1], true).unwrap();
    assert!(search(&e, "golden").hits.is_empty());
}

#[test]
fn pagination_does_not_retry_matching_query() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(1, "Golden Minigunner", "A tower.", 1),
            tower(2, "Golden Scout", "A tower.", 1),
        ],
        true,
    )
    .unwrap();
    let response = e
        .search(SearchRequest {
            query: "golden minigunner".into(),
            offset: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(response.total, 1);
    assert!(response.hits.is_empty());
}

#[test]
fn ids_across_segments_and_reload() {
    let (_dir, e) = engine();
    for batch in 0..3 {
        e.index_docs(
            (1 + batch * 3..=3 + batch * 3)
                .map(|id| InDoc {
                    namespace: (id % 2) as i64,
                    ..tower(id, &format!("Tower {id}"), "A tower.", id)
                })
                .collect(),
            true,
        )
        .unwrap();
    }
    assert!(e.reader.searcher().segment_readers().len() > 1);
    let response = search(&e, "tower");
    assert_eq!(response.hits.len(), 9);
    for hit in response.hits {
        assert_eq!(hit.namespace, (hit.page_id % 2) as i64);
        assert_eq!(hit.title, format!("Tower {}", hit.page_id));
    }
    let hits = e
        .complete(CompleteRequest {
            prefix: "tower".into(),
            namespaces: vec![],
            limit: 10,
        })
        .unwrap();
    assert_eq!(hits.len(), 9);
    for hit in hits {
        assert_eq!(hit.namespace, (hit.page_id % 2) as i64);
        assert_eq!(hit.title, format!("Tower {}", hit.page_id));
    }
    e.index_docs(
        vec![InDoc {
            namespace: 12,
            ..tower(1, "Tower Updated", "A tower.", 1)
        }],
        true,
    )
    .unwrap();
    let hit = &search(&e, "updated").hits[0];
    assert_eq!((hit.page_id, hit.namespace), (1, 12));
    assert_eq!(hit.title, "Tower Updated");
    assert_eq!(e.num_docs(), 9);
}

#[test]
fn zero_hit_or_retry() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![tower(1, "Accelerator", "Fires a laser beam at enemies.", 3)],
        true,
    )
    .unwrap();
    assert_eq!(
        search(&e, "accelerator banana").hits[0].title,
        "Accelerator"
    );
}

#[test]
fn auxiliary_text_ranks_below_text() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            InDoc {
                auxiliary_text: vec!["Level Damage".into(), "Railgun 9001".into()],
                ..tower(1, "Scout", "A starter tower.", 1)
            },
            InDoc {
                opening_text: String::new(),
                ..tower(2, "Accelerator", "Fires a railgun.", 1)
            },
        ],
        true,
    )
    .unwrap();
    assert_eq!(search(&e, "9001").hits[0].title, "Scout");
    assert_eq!(search(&e, "\"railgun 9001\"").hits[0].title, "Scout");
    let titles: Vec<_> = search(&e, "railgun")
        .hits
        .into_iter()
        .map(|h| h.title)
        .collect();
    assert_eq!(titles, ["Accelerator", "Scout"]);
}

#[test]
fn namespace_and_category() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(1, "Scout", "A tower.", 1),
            InDoc {
                namespace: 1,
                title: "Talk:Scout".into(),
                category: vec![],
                ..tower(2, "Talk:Scout", "Talk page.", 0)
            },
        ],
        true,
    )
    .unwrap();
    let r = e
        .search(SearchRequest {
            query: "scout".into(),
            namespaces: vec![0],
            incategory: vec!["Towers".into()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].page_id, 1);
}

#[test]
fn incoming_links_order() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(1, "Rare Tower", "A tower used rarely.", 1),
            tower(2, "Common Tower", "A tower used commonly.", 80),
        ],
        true,
    )
    .unwrap();
    assert_eq!(search(&e, "tower").hits[0].title, "Common Tower");
}

#[test]
fn redirect_alias() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![InDoc {
            redirect: vec!["Unrelated".into(), "GM".into(), "Minigunner Gold".into()],
            ..tower(
                1,
                "Golden Minigunner",
                "A golden tower that fires miniguns.",
                10,
            )
        }],
        true,
    )
    .unwrap();
    let r = search(&e, "GM");
    assert_eq!(r.hits[0].title, "Golden Minigunner");
    assert_eq!(r.hits[0].redirected_from.as_deref(), Some("GM"));
    assert_eq!(search(&e, "fires").hits[0].redirected_from, None);
    assert_eq!(
        search(&e, "Golden Minigunner").hits[0].redirected_from,
        None
    );
    let hits = e
        .complete(CompleteRequest {
            prefix: "gm".into(),
            namespaces: vec![0],
            limit: 10,
        })
        .unwrap();
    assert_eq!(hits[0].title, "Golden Minigunner");
}

#[test]
fn prefix_complete() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![tower(1, "Golden Minigunner", "Minigun tower.", 1)],
        true,
    )
    .unwrap();
    assert_eq!(complete(&e, "gold")[0].title, "Golden Minigunner");
}

#[test]
fn complete_typo() {
    let (_dir, e) = engine();
    e.index_docs(vec![tower(1, "Minigunner", "A tower.", 1)], true)
        .unwrap();
    assert_eq!(complete(&e, "minigunr")[0].title, "Minigunner");
}

#[test]
fn ascii_fold() {
    let (_dir, e) = engine();
    e.index_docs(vec![tower(1, "Pokémon", "Gotta catch the tower.", 1)], true)
        .unwrap();
    assert_eq!(search(&e, "Pokemon").hits[0].title, "Pokémon");
}

#[test]
fn ampersand_and_equivalence() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![tower(1, "Sun & Moon Crate", "A crate from the event.", 1)],
        true,
    )
    .unwrap();
    for q in [
        "sun & moon crate",
        "sun and moon crate",
        "sun moon crate",
        "Sun Mo",
        "sun m",
    ] {
        assert_eq!(
            search(&e, q).hits[0].title,
            "Sun & Moon Crate",
            "query {q:?}"
        );
    }
    for p in ["sun mo", "sun m", "sun and moon", "sun moon"] {
        assert!(
            complete(&e, p)
                .iter()
                .any(|h| h.title == "Sun & Moon Crate"),
            "prefix {p:?}"
        );
    }
}

#[test]
fn stop_words_equivalence() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(1, "The Hunt", "A seasonal event.", 1),
            tower(2, "Battle at Dawn", "A morning map.", 1),
            tower(3, "IT Help Desk", "Get help here.", 1),
        ],
        true,
    )
    .unwrap();
    for (q, title) in [
        ("hunt", "The Hunt"),
        ("the hunt", "The Hunt"),
        ("battle dawn", "Battle at Dawn"),
        ("battle at dawn", "Battle at Dawn"),
        ("it help", "IT Help Desk"),
        ("it help desk", "IT Help Desk"),
    ] {
        assert_eq!(search(&e, q).hits[0].title, title, "query {q:?}");
    }
    for (p, title) in [("the hun", "The Hunt"), ("it h", "IT Help Desk")] {
        assert!(
            complete(&e, p).iter().any(|h| h.title == title),
            "prefix {p:?}"
        );
    }
}

#[test]
fn intitle_and_template() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![
            tower(1, "Scout", "A starter tower.", 1),
            InDoc {
                title: "Golden Minigunner".into(),
                template: vec!["Infobox enemy".into()],
                category: vec![],
                ..tower(2, "Golden Minigunner", "An enemy.", 1)
            },
        ],
        true,
    )
    .unwrap();
    let r = e
        .search(SearchRequest {
            query: String::new(),
            intitle: vec!["scout".into()],
            hastemplate: vec!["Infobox tower".into()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].page_id, 1);
    let r = e
        .search(SearchRequest {
            query: String::new(),
            intitle: vec!["golden".into()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r.hits[0].page_id, 2);
}

#[test]
fn title_typo() {
    let (_dir, e) = engine();
    e.index_docs(vec![tower(1, "Minigunner", "A tower.", 1)], true)
        .unwrap();
    assert_eq!(search(&e, "minigunr").hits[0].title, "Minigunner");
}

#[test]
fn no_hits() {
    let (_dir, e) = engine();
    e.index_docs(vec![tower(1, "Scout", "A tower.", 1)], true)
        .unwrap();
    let r = search(&e, "xyzzyxyzzy");
    assert!(r.hits.is_empty());
    assert_eq!(r.total, 0);
}

#[test]
fn uncommitted_then_commit() {
    let (_dir, e) = engine();
    e.index_docs(vec![tower(1, "Scout", "A tower.", 1)], false)
        .unwrap();
    assert!(e.is_dirty());
    e.commit_if_dirty().unwrap();
    assert!(!e.is_dirty());
    assert_eq!(search(&e, "scout").hits[0].title, "Scout");
}

#[test]
fn commit_state_and_reopen() {
    let (dir, e) = engine();
    assert!(!e.is_dirty());
    e.commit_if_dirty().unwrap();
    e.index_docs(vec![tower(1, "Scout", "A tower.", 1)], true)
        .unwrap();
    assert!(!e.is_dirty());
    assert_eq!(e.num_docs(), 1);

    e.delete(&[1], false).unwrap();
    assert!(e.is_dirty());
    assert_eq!(e.num_docs(), 1);
    e.commit_if_dirty().unwrap();
    assert!(!e.is_dirty());
    assert_eq!(e.num_docs(), 0);

    e.index_docs(vec![tower(2, "Sniper", "A tower.", 1)], false)
        .unwrap();
    e.commit_if_dirty().unwrap();
    e.commit_if_dirty().unwrap();
    assert!(!e.is_dirty());
    drop(e);
    let reopened = Engine::open(dir.path()).unwrap();
    assert_eq!(reopened.num_docs(), 1);
    assert_eq!(search(&reopened, "sniper").hits[0].page_id, 2);
}

#[test]
fn reload_failure_keeps_dirty_for_retry() {
    for commit in [false, true] {
        let (_dir, mut e) = engine();
        let (broken_dir, broken) = engine();
        let reader = e.reader.clone();
        // separate metadata lets commit succeed while only reload fails
        e.reader = broken.reader.clone();
        fs::write(broken_dir.path().join("meta.json"), b"invalid json").unwrap();

        let result = e.index_docs(vec![tower(1, "Scout", "A tower.", 1)], commit);
        if commit {
            assert!(result.is_err());
        } else {
            result.unwrap();
            assert!(e.commit_if_dirty().is_err());
        }
        assert!(e.is_dirty());
        assert!(e.commit_if_dirty().is_err());
        assert!(e.is_dirty());

        e.reader = reader;
        e.commit_if_dirty().unwrap();
        assert!(!e.is_dirty());
        assert_eq!(e.num_docs(), 1);
        assert_eq!(search(&e, "scout").hits[0].page_id, 1);
    }
}

#[test]
fn concurrent_writes_and_commits() {
    use std::sync::Barrier;
    use std::thread;

    let (dir, e) = engine();
    let barrier = Barrier::new(3);
    thread::scope(|scope| {
        for commit in [false, true] {
            let e = &e;
            let barrier = &barrier;
            scope.spawn(move || {
                for round in 0..16 {
                    barrier.wait();
                    let id = round * 2 + u64::from(commit);
                    e.index_docs(vec![tower(id, "Scout", "A tower.", 1)], commit)
                        .unwrap();
                    barrier.wait();
                }
            });
        }
        for round in 0..16 {
            barrier.wait();
            e.commit_if_dirty().unwrap();
            barrier.wait();
            e.commit_if_dirty().unwrap();
            assert!(!e.is_dirty());
            assert_eq!(e.num_docs(), (round + 1) * 2);
        }
    });
    assert_eq!(e.num_docs(), 32);
    drop(e);
    assert_eq!(Engine::open(dir.path()).unwrap().num_docs(), 32);
}

#[test]
fn snippet() {
    let (_dir, e) = engine();
    e.index_docs(
        vec![tower(
            1,
            "Minigunner",
            "The minigunner fires a rapid stream of bullets at enemies.",
            1,
        )],
        true,
    )
    .unwrap();
    let snippet = &search(&e, "bullets").hits[0].snippet;
    assert!(snippet.contains("bullets") || snippet.contains("<b>"));
}

#[test]
fn normalization_preserves_exact_terms() {
    let words = [
        "", "Scout", "THE", "and", "IT", "Pokémon", "Ｃafé", "a&b", "AT&T",
    ];
    let separators = [
        "", " ", "  ", "\t\n", "&", "＆", "\u{a0}", "\u{2003}", "\u{3000}",
    ];
    for left in words {
        for right in words {
            for separator in separators {
                let text = format!(" {left}{separator}{right} ");
                let expected = legacy_normalize(&text);
                assert_eq!(normalize_exact(&text), expected, "{text:?}");
            }
        }
    }
}

fn completion_fixture() -> (TempDir, Engine) {
    let dir = TempDir::new().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let docs = [16_777_216, 16_777_217, u64::MAX - 1, u64::MAX, 0, 1]
        .into_iter()
        .enumerate()
        .map(|(id, links)| {
            serde_json::from_value::<InDoc>(serde_json::json!({
                "page_id": id,
                "namespace": id % 2,
                "title": format!("Scout {id}"),
                "redirect": if id % 2 == 0 {
                    vec![format!("Scouting {id}"), format!("Scout alias {id}")]
                } else {
                    vec![]
                },
                "incoming_links": links,
            }))
            .unwrap()
        })
        .collect();
    engine.index_docs(docs, true).unwrap();
    (dir, engine)
}

#[test]
fn pagination_boundaries_and_zero_limit() {
    let (_dir, engine) = completion_fixture();
    for (limit, offset) in [(500, 0), (500, 9_500), (1, 9_999), (0, 9_999), (0, 0)] {
        let result = engine
            .search(SearchRequest {
                query: "scout".into(),
                limit,
                offset,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(result.total, 6);
        assert_eq!(
            result.hits.len(),
            limit.max(1).min(6usize.saturating_sub(offset))
        );
    }
}

#[test]
fn pagination_rejects_excessive_limits_windows_and_overflow() {
    let (_dir, engine) = completion_fixture();
    for (limit, offset, message) in [
        (501, 0, "limit must not exceed 500"),
        (usize::MAX, 0, "limit must not exceed 500"),
        (1, 10_000, "offset + limit must not exceed 10000"),
        (0, 10_000, "offset + limit must not exceed 10000"),
        (500, 9_501, "offset + limit must not exceed 10000"),
        (1, usize::MAX, "offset + limit overflows usize"),
        (0, usize::MAX, "offset + limit overflows usize"),
        (500, usize::MAX - 499, "offset + limit overflows usize"),
    ] {
        let result = engine.search(SearchRequest {
            limit,
            offset,
            ..Default::default()
        });
        assert!(
            matches!(result, Err(TantivyError::InvalidArgument(ref error)) if error.contains(message)),
            "limit={limit}, offset={offset}: {result:?}"
        );
    }
}

#[test]
fn completion_preserves_uniform_scores_aliases_and_popularity_ties() {
    let (_dir, engine) = completion_fixture();
    assert!(engine.index.schema().get_field("incoming_links").is_err());
    let searcher = engine.reader.searcher();
    let mut ids = id_reader(&searcher);
    for segment in searcher.segment_readers() {
        let boosts = segment.fast_fields().f64("incoming_boost").unwrap();
        for (id, links) in [16_777_216, 16_777_217, u64::MAX - 1, u64::MAX, 0, 1]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                boosts.first(id as u32).unwrap(),
                (2.0 + links as f32).log2() as f64
            );
        }
    }
    for (prefix, dist) in [("s", 0), ("scout", 0), ("scuot", 1)] {
        for namespaces in [vec![], vec![0], vec![0, 1, 1]] {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
                Occur::Must,
                Box::new(FuzzyTermQuery::new_prefix(
                    Term::from_field_text(engine.fields.title_raw, prefix),
                    dist,
                    true,
                )),
            )];
            if let Some(ns) = engine.ns_query(&namespaces) {
                clauses.push((Occur::Must, ns));
            }
            let query = BooleanQuery::new(clauses);
            let scored = searcher
                .search(&query, &TopDocs::with_limit(50).order_by_score())
                .unwrap();
            let factor = if namespaces.is_empty() { 1.0 } else { 2.0 };
            assert!(scored.iter().all(|(score, _)| *score == factor));
            let expected = searcher
                .search(&query, &incoming_top(50, 0))
                .unwrap()
                .into_iter()
                .map(|(_, addr)| ids(addr).0)
                .collect::<Vec<_>>();
            let actual = engine
                .complete(CompleteRequest {
                    prefix: prefix.into(),
                    namespaces,
                    limit: 50,
                })
                .unwrap()
                .into_iter()
                .map(|hit| hit.page_id)
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
            if actual.len() == 6 {
                assert_eq!(actual, [2, 3, 0, 1, 5, 4]);
            }
        }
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
fn folding_preserves_exact_outputs() {
    let cases = [
        ("", "", ""),
        (" THE & a AND or at an of to in on ＆ ", "", ""),
        ("  THE Hunt at Dawn  ", "Hunt Dawn", "hunt dawn"),
        ("AT&T", "T", "t"),
        ("IT Help Desk", "IT Help Desk", "it help desk"),
        ("A Café", "Café", "cafe"),
        (
            "Pokémon ＆ Café\u{a0}Map",
            "Pokémon Café Map",
            "pokemon cafe map",
        ),
        ("ＣＡＦÉ Ａ ＴＨＥ", "ＣＡＦÉ Ａ ＴＨＥ", "cafe a the"),
        ("Á ſ K", "Á ſ K", "a s k"),
        ("ΟΣ İ", "ΟΣ İ", "οσ i\u{307}"),
        (
            "Cafe\u{301} 東京 🦀",
            "Cafe\u{301} 東京 🦀",
            "cafe\u{301} 東京 🦀",
        ),
        (
            "A,B! C++ [THE] a_b /X:2?",
            "A,B! C++ [THE] a_b /X:2?",
            "a,b! c++ [the] a_b /x:2?",
        ),
        (
            "\0ABC\x01\x1f\x7f",
            "\0ABC\x01\x1f\x7f",
            "\0abc\x01\x1f\x7f",
        ),
        (
            "\x0bScout\x0bTHE\x0bTower\x0b",
            "Scout Tower",
            "scout tower",
        ),
        ("Scout＆Tower", "Scout Tower", "scout tower"),
    ];
    let mut before = fold_analyzer();
    let mut after = before.clone();
    for _ in 0..2 {
        for (text, normalized, folded) in cases {
            assert_eq!(normalize_exact(text), normalized, "{text:?}");
            assert_eq!(fold_text(&mut after, text), folded, "{text:?}");
            assert_matches_baseline(&mut before, &mut after, text);
        }
    }
    for separator in [
        '\t', '\n', '\x0b', '\x0c', '\r', ' ', '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}',
        '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}',
        '\u{2008}', '\u{2009}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}',
        '\u{3000}', '&', '＆',
    ] {
        let text = format!("{separator}Scout{separator}THE{separator}Café{separator}");
        assert_eq!(normalize_exact(&text), "Scout Café", "{text:?}");
        assert_eq!(fold_text(&mut after, &text), "scout cafe", "{text:?}");
        assert_matches_baseline(&mut before, &mut after, &text);
    }
}

#[test]
fn folding_matches_all_ascii_bytes() {
    let mut before = fold_analyzer();
    let mut after = before.clone();
    for byte in 0..=127_u8 {
        let c = char::from(byte);
        let text = format!("LEFT{c}RIGHT");
        let normalized = if matches!(byte, b'\t'..=b'\r' | b' ' | b'&') {
            "LEFT RIGHT".to_string()
        } else {
            text.clone()
        };
        assert_eq!(normalize_exact(&text), normalized, "byte={byte}");
        assert_eq!(
            fold_text(&mut after, &text),
            normalized.to_ascii_lowercase(),
            "byte={byte}"
        );
        assert_matches_baseline(&mut before, &mut after, &text);
        assert_matches_baseline(&mut before, &mut after, &c.to_string());
        for right in 0..=127_u8 {
            assert_matches_baseline(
                &mut before,
                &mut after,
                &format!("X{c}{}{c}Y", char::from(right)),
            );
        }
    }
    let ascii: String = (0..=127_u8).map(char::from).collect();
    assert_matches_baseline(&mut before, &mut after, &ascii.repeat(4));
    for len in [0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 65, 127, 128, 129, 255] {
        let text = "Z".repeat(len);
        assert_eq!(fold_text(&mut after, &text), "z".repeat(len));
        assert_matches_baseline(&mut before, &mut after, &text);
        assert_matches_baseline(&mut before, &mut after, &format!("{text}É"));
    }
}

#[test]
fn hydration_parity_updates_deletes_and_reloads() {
    let fixtures = [
        HydrationFixture::new(false, 24),
        HydrationFixture::new(true, 24),
    ];
    let fields = fixtures[0].fields;
    let readers = [fixtures[0].reader(100), fixtures[1].reader(100)];
    let snapshots = [readers[0].searcher(), readers[1].searcher()];
    assert!(snapshots.iter().all(|s| s.segment_readers().len() == 2));
    let mut expected: Vec<_> = (0..24).map(hydration_input).collect();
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
    assert_expected(
        assert_hydration_pair(&snapshots[0], &snapshots[1], fields),
        &expected,
    );
    let replacement = || {
        let mut doc = hydration_input(5);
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
        writer
            .add_document(hydration_input(1_000).document(&fields))
            .unwrap();
        writer.commit().unwrap();
    }
    assert!(readers.iter().all(|r| r.searcher().num_docs() == 24));
    for reader in &readers {
        reader.reload().unwrap();
    }
    assert_expected(
        assert_hydration_pair(&snapshots[0], &snapshots[1], fields),
        &expected,
    );
    expected.retain(|d| ![0, 16_777_217].contains(&d.page_id));
    *expected.iter_mut().find(|d| d.page_id == u64::MAX).unwrap() = replacement();
    expected.push(hydration_input(1_000));
    let reloaded = [readers[0].searcher(), readers[1].searcher()];
    assert!(reloaded.iter().all(|s| s.segment_readers().len() == 3));
    assert_expected(
        assert_hydration_pair(&reloaded[0], &reloaded[1], fields),
        &expected,
    );
}

#[test]
fn full_search_parity_updates_deletes_reloads_and_reopen() {
    let (dir, engine) = search_fixture(72);
    let initial = check_suite(&engine, false);
    let mut replacement = search_document(42);
    replacement.namespace = -2;
    replacement.title = "Updated Cafe\u{301} 東京 🦀".into();
    replacement.redirect = vec![
        "Unrelated".into(),
        "Alias 42 renamed".into(),
        "Alias 42".into(),
    ];
    replacement.opening_text = " \u{2003}Updated <tag> & bullets in 東京.\u{2003} ".into();
    engine
        .index_docs(vec![replacement, search_document(1_001)], false)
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

#[test]
fn borrowed_snippets_preserve_outputs() {
    let (_dir, engine) = search_fixture(72);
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
