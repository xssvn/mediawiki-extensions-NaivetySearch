use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    BooleanQuery, BoostQuery, Occur, Query, QueryParser, RegexQuery, TermQuery, TermSetQuery,
};
use tantivy::schema::{
    Field, IndexRecordOption, NumericOptions, Schema, TantivyDocument, TextFieldIndexing,
    TextOptions, Value, FAST, INDEXED, STORED,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RawTokenizer, RemoveLongFilter, SimpleTokenizer,
    Stemmer, TextAnalyzer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, Term};

pub const SCHEMA_VERSION: &str = "2";

const HEAP: usize = 32_000_000;

#[derive(Clone, Copy)]
struct Fields {
    page_id: Field,
    namespace: Field,
    title: Field,
    title_raw: Field,
    redirect: Field,
    text: Field,
    opening_text: Field,
    heading: Field,
    category: Field,
    template: Field,
    incoming_links: Field,
}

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

fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let wiki = TextFieldIndexing::default()
        .set_tokenizer("wiki")
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    let fold_idx = TextFieldIndexing::default()
        .set_tokenizer("fold")
        .set_index_option(IndexRecordOption::Basic);
    let stored = TextOptions::default()
        .set_indexing_options(wiki.clone())
        .set_stored();
    let indexed = TextOptions::default().set_indexing_options(wiki);
    let keyword = TextOptions::default().set_indexing_options(fold_idx);
    let num = NumericOptions::default().set_indexed().set_fast().set_stored();
    let fields = Fields {
        page_id: b.add_u64_field("page_id", INDEXED | FAST | STORED),
        namespace: b.add_i64_field("namespace", num),
        title: b.add_text_field("title", stored.clone()),
        title_raw: b.add_text_field("title_raw", keyword.clone()),
        redirect: b.add_text_field("redirect", stored.clone()),
        text: b.add_text_field("text", stored),
        opening_text: b.add_text_field("opening_text", indexed.clone()),
        heading: b.add_text_field("heading", indexed),
        category: b.add_text_field("category", keyword.clone()),
        template: b.add_text_field("template", keyword),
        incoming_links: b.add_u64_field("incoming_links", FAST),
    };
    (b.build(), fields)
}

fn register_tokenizers(index: &Index) {
    index.tokenizers().register(
        "wiki",
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(40))
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .filter(Stemmer::new(Language::English))
            .build(),
    );
    index.tokenizers().register(
        "fold",
        TextAnalyzer::builder(RawTokenizer::default())
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build(),
    );
}

fn fold(index: &Index, text: &str) -> String {
    let mut analyzer = index.tokenizers().get("fold").expect("fold tokenizer");
    let mut stream = analyzer.token_stream(text);
    if stream.advance() {
        stream.token().text.clone()
    } else {
        String::new()
    }
}

impl Engine {
    pub fn open(path: &Path) -> tantivy::Result<Self> {
        let version_file = path.join("SCHEMA_VERSION");
        let (schema, fields) = schema();
        let index = if version_file.exists() {
            let got = fs::read_to_string(&version_file)?;
            if got.trim() != SCHEMA_VERSION {
                return Err(tantivy::TantivyError::InvalidArgument(format!(
                    "index schema {} != {SCHEMA_VERSION}, delete {} and reindex",
                    got.trim(),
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
            let index = Index::create_in_dir(path, schema)?;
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
            index,
            fields,
            writer: Mutex::new(writer),
            reader,
            dirty: AtomicBool::new(false),
        })
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    pub fn index_docs(&self, docs: Vec<InDoc>, commit: bool) -> tantivy::Result<()> {
        let mut writer = self.writer.lock().expect("writer");
        for d in docs {
            writer.delete_term(Term::from_field_u64(self.fields.page_id, d.page_id));
            let mut doc = TantivyDocument::default();
            doc.add_u64(self.fields.page_id, d.page_id);
            doc.add_i64(self.fields.namespace, d.namespace);
            doc.add_text(self.fields.title, &d.title);
            doc.add_text(self.fields.title_raw, &d.title);
            for r in &d.redirect {
                doc.add_text(self.fields.redirect, r);
                doc.add_text(self.fields.title_raw, r);
            }
            doc.add_text(self.fields.text, &d.text);
            doc.add_text(self.fields.opening_text, &d.opening_text);
            for h in &d.heading {
                doc.add_text(self.fields.heading, h);
            }
            for c in &d.category {
                doc.add_text(self.fields.category, c);
            }
            for t in &d.template {
                doc.add_text(self.fields.template, t);
            }
            doc.add_u64(self.fields.incoming_links, d.incoming_links);
            writer.add_document(doc)?;
        }
        if commit {
            writer.commit()?;
            self.dirty.store(false, Ordering::Relaxed);
            drop(writer);
            self.reader.reload()?;
        } else {
            self.dirty.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn delete(&self, page_ids: &[u64], commit: bool) -> tantivy::Result<()> {
        let mut writer = self.writer.lock().expect("writer");
        for id in page_ids {
            writer.delete_term(Term::from_field_u64(self.fields.page_id, *id));
        }
        if commit {
            writer.commit()?;
            self.dirty.store(false, Ordering::Relaxed);
            drop(writer);
            self.reader.reload()?;
        } else {
            self.dirty.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn commit_if_dirty(&self) -> tantivy::Result<()> {
        let mut writer = self.writer.lock().expect("writer");
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        if let Err(e) = writer.commit() {
            self.dirty.store(true, Ordering::Relaxed);
            return Err(e);
        }
        drop(writer);
        self.reader.reload()
    }

    fn filters(&self, req: &SearchRequest) -> tantivy::Result<Vec<(Occur, Box<dyn Query>)>> {
        let mut out: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if !req.namespaces.is_empty() {
            out.push((
                Occur::Must,
                Box::new(TermSetQuery::new(
                    req.namespaces
                        .iter()
                        .map(|n| Term::from_field_i64(self.fields.namespace, *n)),
                )),
            ));
        }
        for t in &req.intitle {
            let (q, _) = QueryParser::for_index(&self.index, vec![self.fields.title])
                .parse_query_lenient(t);
            out.push((Occur::Must, q));
        }
        for c in &req.incategory {
            out.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.category, &fold(&self.index, c)),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        for t in &req.hastemplate {
            out.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.template, &fold(&self.index, t)),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        Ok(out)
    }

    fn query_parser(&self, conjunction: bool, fuzzy: bool) -> QueryParser {
        let mut p = QueryParser::for_index(
            &self.index,
            vec![
                self.fields.title,
                self.fields.redirect,
                self.fields.opening_text,
                self.fields.heading,
                self.fields.text,
            ],
        );
        if conjunction {
            p.set_conjunction_by_default();
        }
        p.set_field_boost(self.fields.title, 8.0);
        p.set_field_boost(self.fields.redirect, 4.0);
        p.set_field_boost(self.fields.opening_text, 2.0);
        p.set_field_boost(self.fields.heading, 1.5);
        if fuzzy {
            p.set_field_fuzzy(self.fields.title, true, 1, true);
        }
        p
    }

    fn full_query(
        &self,
        req: &SearchRequest,
        conjunction: bool,
        fuzzy: bool,
    ) -> tantivy::Result<Box<dyn Query>> {
        let mut clauses = self.filters(req)?;
        let q = req.query.trim();
        if !q.is_empty() {
            let (parsed, _) = self.query_parser(conjunction, fuzzy).parse_query_lenient(q);
            clauses.push((Occur::Must, parsed));
            let folded = fold(&self.index, q);
            if !folded.is_empty() {
                clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.title_raw, &folded),
                            IndexRecordOption::Basic,
                        )),
                        4.0,
                    )),
                ));
            }
        } else if clauses.is_empty() {
            return Ok(Box::new(tantivy::query::EmptyQuery));
        }
        Ok(Box::new(BooleanQuery::new(clauses)))
    }

    fn collect(
        &self,
        searcher: &tantivy::Searcher,
        query: &dyn Query,
        limit: usize,
        offset: usize,
    ) -> tantivy::Result<(usize, Vec<(f32, tantivy::DocAddress)>)> {
        let top = TopDocs::with_limit(limit).and_offset(offset).tweak_score(
            move |segment_reader: &tantivy::SegmentReader| {
                let col = segment_reader
                    .fast_fields()
                    .u64("incoming_links")
                    .expect("incoming_links")
                    .first_or_default_col(0);
                move |doc, score| score * (2u64.saturating_add(col.get_val(doc)) as f32).log2()
            },
        );
        searcher.search(query, &(Count, top))
    }

    pub fn search(&self, req: SearchRequest) -> tantivy::Result<SearchResponse> {
        let limit = req.limit.max(1).min(100);
        let offset = req.offset;
        let searcher = self.reader.searcher();
        let mut query = self.full_query(&req, true, false)?;
        let (mut total, mut docs) = self.collect(&searcher, &*query, limit, offset)?;
        if docs.is_empty() && !req.query.trim().is_empty() {
            let multi = req.query.split_whitespace().nth(1).is_some();
            query = self.full_query(&req, !multi, !multi)?;
            (total, docs) = self.collect(&searcher, &*query, limit, offset)?;
        }
        let mut snippet = SnippetGenerator::create(&searcher, &*query, self.fields.text)?;
        snippet.set_max_num_chars(180);
        let qfold = fold(&self.index, req.query.trim());
        let mut hits = Vec::with_capacity(docs.len());
        for (score, addr) in docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let title = doc
                .get_first(self.fields.title)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let redirects: Vec<String> = doc
                .get_all(self.fields.redirect)
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            hits.push(Hit {
                page_id: doc.get_first(self.fields.page_id).and_then(|v| v.as_u64()).unwrap_or(0),
                namespace: doc.get_first(self.fields.namespace).and_then(|v| v.as_i64()).unwrap_or(0),
                redirected_from: redirected_from(&self.index, &qfold, &title, &redirects),
                title,
                score,
                snippet: snippet.snippet_from_doc(&doc).to_html(),
            });
        }
        Ok(SearchResponse { hits, total })
    }

    pub fn complete(&self, req: CompleteRequest) -> tantivy::Result<Vec<CompleteHit>> {
        let prefix = req.prefix.trim();
        if prefix.is_empty() {
            return Ok(vec![]);
        }
        let limit = req.limit.max(1).min(50);
        let folded = fold(&self.index, prefix);
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if !req.namespaces.is_empty() {
            clauses.push((
                Occur::Must,
                Box::new(TermSetQuery::new(
                    req.namespaces
                        .iter()
                        .map(|n| Term::from_field_i64(self.fields.namespace, *n)),
                )),
            ));
        }
        let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if !folded.is_empty() {
            let pattern = format!("{}.*", regex_escape(&folded));
            should.push((
                Occur::Should,
                Box::new(RegexQuery::from_pattern(&pattern, self.fields.title_raw)?),
            ));
        }
        let (parsed, _) = QueryParser::for_index(
            &self.index,
            vec![self.fields.title, self.fields.redirect],
        )
        .parse_query_lenient(prefix);
        should.push((Occur::Should, parsed));
        clauses.push((Occur::Must, Box::new(BooleanQuery::new(should))));
        let query = BooleanQuery::new(clauses);
        let searcher = self.reader.searcher();
        let docs = searcher.search(&query, &TopDocs::with_limit(limit).order_by_score())?;
        let mut hits = Vec::with_capacity(docs.len());
        for (_score, addr) in docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            hits.push(CompleteHit {
                page_id: doc.get_first(self.fields.page_id).and_then(|v| v.as_u64()).unwrap_or(0),
                namespace: doc.get_first(self.fields.namespace).and_then(|v| v.as_i64()).unwrap_or(0),
                title: doc
                    .get_first(self.fields.title)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned(),
            });
        }
        Ok(hits)
    }
}

fn redirected_from(index: &Index, qfold: &str, title: &str, redirects: &[String]) -> Option<String> {
    if qfold.is_empty() || fold(index, title).starts_with(qfold) {
        return None;
    }
    redirects
        .iter()
        .find(|r| fold(index, r).starts_with(qfold))
        .cloned()
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(
            c,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    impl Default for SearchRequest {
        fn default() -> Self {
            Self {
                query: String::new(),
                namespaces: vec![],
                intitle: vec![],
                incategory: vec![],
                hastemplate: vec![],
                offset: 0,
                limit: 20,
            }
        }
    }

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

    #[test]
    fn search_and_delete() {
        let (_dir, e) = engine();
        e.index_docs(
            vec![
                tower(1, "Golden Minigunner", "A golden tower that fires miniguns.", 10),
                tower(2, "Scout", "A starter tower.", 50),
            ],
            true,
        )
        .unwrap();
        let r = e
            .search(SearchRequest {
                query: "golden minigunner".into(),
                ..SearchRequest {
                    limit: 10,
                    ..Default::default()
                }
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Golden Minigunner");
        e.delete(&[1], true).unwrap();
        let r = e
            .search(SearchRequest {
                query: "golden".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert!(r.hits.is_empty());
    }

    #[test]
    fn zero_hit_or_retry() {
        let (_dir, e) = engine();
        e.index_docs(
            vec![tower(1, "Accelerator", "Fires a laser beam at enemies.", 3)],
            true,
        )
        .unwrap();
        let r = e
            .search(SearchRequest {
                query: "accelerator banana".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Accelerator");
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
        let r = e
            .search(SearchRequest {
                query: "tower".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Common Tower");
    }

    #[test]
    fn redirect_alias() {
        let (_dir, e) = engine();
        e.index_docs(
            vec![InDoc {
                redirect: vec!["GM".into(), "Minigunner Gold".into()],
                ..tower(1, "Golden Minigunner", "A golden tower that fires miniguns.", 10)
            }],
            true,
        )
        .unwrap();
        let r = e
            .search(SearchRequest {
                query: "GM".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Golden Minigunner");
        assert_eq!(r.hits[0].redirected_from.as_deref(), Some("GM"));
        let r = e
            .search(SearchRequest {
                query: "Golden Minigunner".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].redirected_from, None);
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
        e.index_docs(vec![tower(1, "Golden Minigunner", "Minigun tower.", 1)], true)
            .unwrap();
        let hits = e
            .complete(CompleteRequest {
                prefix: "gold".into(),
                namespaces: vec![0],
                limit: 10,
            })
            .unwrap();
        assert_eq!(hits[0].title, "Golden Minigunner");
    }

    #[test]
    fn ascii_fold() {
        let (_dir, e) = engine();
        e.index_docs(
            vec![tower(1, "Pokémon", "Gotta catch the tower.", 1)],
            true,
        )
        .unwrap();
        let r = e
            .search(SearchRequest {
                query: "Pokemon".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Pokémon");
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
        let r = e
            .search(SearchRequest {
                query: "minigunr".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.hits[0].title, "Minigunner");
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
        let r = e
            .search(SearchRequest {
                query: "bullets".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert!(r.hits[0].snippet.contains("bullets") || r.hits[0].snippet.contains("<b>"));
    }
}
