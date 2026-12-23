mod schema;
mod search;

#[cfg(test)]
mod benches;
#[cfg(test)]
mod tests;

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
    pub auxiliary_text: Vec<String>,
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
        for a in &self.auxiliary_text {
            doc.add_text(fields.auxiliary_text, a);
        }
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
