mod schema;
mod search;

#[cfg(test)]
mod benches;
#[cfg(test)]
mod hydration_benches;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use tantivy::schema::TantivyDocument;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, Term};

use schema::{Fields, HEAP, build_schema, normalize_exact, register_tokenizers};

pub use schema::SCHEMA_VERSION;

pub struct Engine {
    index: Index,
    fields: Fields,
    writer: Mutex<IndexWriter>,
    reader: IndexReader,
    dirty: AtomicBool,
}

#[derive(Debug, Deserialize)]
pub struct InDoc {
    pub page_id: u64,
    pub namespace: i64,
    pub title: String,
    #[serde(default)]
    pub redirect: Vec<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub opening_text: String,
    #[serde(default)]
    pub heading: Vec<String>,
    #[serde(default)]
    pub category: Vec<String>,
    #[serde(default)]
    pub template: Vec<String>,
    #[serde(default)]
    pub incoming_links: u64,
}

#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub namespaces: Vec<i64>,
    #[serde(default)]
    pub intitle: Vec<String>,
    #[serde(default)]
    pub incategory: Vec<String>,
    #[serde(default)]
    pub hastemplate: Vec<String>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    20
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            namespaces: Vec::new(),
            intitle: Vec::new(),
            incategory: Vec::new(),
            hastemplate: Vec::new(),
            offset: 0,
            limit: default_limit(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub page_id: u64,
    pub namespace: i64,
    pub title: String,
    pub score: f32,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub hits: Vec<Hit>,
    pub total: usize,
}

#[derive(Debug, Deserialize)]
pub struct CompleteRequest {
    pub prefix: String,
    #[serde(default)]
    pub namespaces: Vec<i64>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Serialize)]
pub struct CompleteHit {
    pub page_id: u64,
    pub namespace: i64,
    pub title: String,
}

impl InDoc {
    fn document(self, fields: &Fields) -> TantivyDocument {
        let mut doc = TantivyDocument::default();
        doc.add_u64(fields.page_id, self.page_id);
        doc.add_i64(fields.namespace, self.namespace);
        doc.add_text(fields.title, &self.title);
        doc.add_text(fields.title_raw, normalize_exact(&self.title));
        for r in &self.redirect {
            doc.add_text(fields.redirect, r);
            doc.add_text(fields.title_raw, normalize_exact(r));
        }
        doc.add_text(fields.text, &self.text);
        doc.add_text(fields.opening_text, &self.opening_text);
        for h in &self.heading {
            doc.add_text(fields.heading, h);
        }
        for c in &self.category {
            doc.add_text(fields.category, normalize_exact(c));
        }
        for t in &self.template {
            doc.add_text(fields.template, normalize_exact(t));
        }
        doc.add_f64(
            fields.incoming_boost,
            (2.0 + self.incoming_links as f32).log2() as f64,
        );
        doc
    }
}

impl Engine {
    pub fn open(path: &Path) -> tantivy::Result<Self> {
        let version_file = path.join("SCHEMA_VERSION");
        let index = if version_file.exists() {
            let got = fs::read_to_string(&version_file)?;
            let got = got.trim();
            if got != SCHEMA_VERSION {
                return Err(tantivy::TantivyError::InvalidArgument(format!(
                    "index schema {got} != {SCHEMA_VERSION}, delete {} and reindex",
                    path.display()
                )));
            }
            Index::open_in_dir(path)?
        } else if path.join("meta.json").exists() {
            return Err(tantivy::TantivyError::InvalidArgument(format!(
                "index at {} has no SCHEMA_VERSION {SCHEMA_VERSION}, delete it and reindex",
                path.display()
            )));
        } else {
            fs::create_dir_all(path)?;
            let index = Index::create_in_dir(path, build_schema())?;
            fs::write(&version_file, SCHEMA_VERSION)?;
            index
        };
        register_tokenizers(&index);
        let writer = index.writer_with_num_threads(1, HEAP)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            fields: Fields::from_schema(&index.schema())?,
            index,
            writer: Mutex::new(writer),
            reader,
            dirty: AtomicBool::new(false),
        })
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }

    fn finish(&self, mut writer: MutexGuard<'_, IndexWriter>, commit: bool) -> tantivy::Result<()> {
        self.dirty.store(true, Ordering::Relaxed);
        if !commit {
            return Ok(());
        }
        writer.commit()?;
        self.reader.reload()?;
        self.dirty.store(false, Ordering::Relaxed);
        Ok(())
    }

    pub fn index_docs(&self, docs: Vec<InDoc>, commit: bool) -> tantivy::Result<()> {
        let writer = self.writer.lock().expect("writer");
        if !docs.is_empty() {
            self.dirty.store(true, Ordering::Relaxed);
        }
        for d in docs {
            writer.delete_term(Term::from_field_u64(self.fields.page_id, d.page_id));
            writer.add_document(d.document(&self.fields))?;
        }
        self.finish(writer, commit)
    }

    pub fn delete(&self, page_ids: &[u64], commit: bool) -> tantivy::Result<()> {
        let writer = self.writer.lock().expect("writer");
        for id in page_ids {
            writer.delete_term(Term::from_field_u64(self.fields.page_id, *id));
        }
        self.finish(writer, commit)
    }

    pub fn commit_if_dirty(&self) -> tantivy::Result<()> {
        if !self.dirty.load(Ordering::Relaxed) {
            return Ok(());
        }
        let writer = self.writer.lock().expect("writer");
        if !self.dirty.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.finish(writer, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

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
            "4"
        );
        fs::write(dir.path().join("SCHEMA_VERSION"), "3").unwrap();
        assert!(matches!(
            Engine::open(dir.path()),
            Err(tantivy::TantivyError::InvalidArgument(error))
                if error.contains("index schema 3 != 4") && error.contains("reindex")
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
}
