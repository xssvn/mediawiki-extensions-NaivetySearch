use tantivy::Term;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    BooleanQuery, BoostQuery, Occur, Query, QueryParser, RegexQuery, TermQuery, TermSetQuery,
};
use tantivy::schema::{IndexRecordOption, TantivyDocument, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::TextAnalyzer;

use super::schema::{fold_text, folder};
use super::{CompleteHit, CompleteRequest, Engine, Hit, SearchRequest, SearchResponse};

impl Engine {
    fn ns_query(&self, namespaces: &[i64]) -> Option<Box<dyn Query>> {
        if namespaces.is_empty() {
            return None;
        }
        Some(Box::new(TermSetQuery::new(
            namespaces
                .iter()
                .map(|n| Term::from_field_i64(self.fields.namespace, *n)),
        )))
    }

    fn filters(
        &self,
        req: &SearchRequest,
        analyzer: &mut TextAnalyzer,
    ) -> Vec<(Occur, Box<dyn Query>)> {
        let mut out = Vec::new();
        if let Some(q) = self.ns_query(&req.namespaces) {
            out.push((Occur::Must, q));
        }
        if !req.intitle.is_empty() {
            let parser = QueryParser::for_index(&self.index, vec![self.fields.title]);
            for t in &req.intitle {
                let (q, _) = parser.parse_query_lenient(t);
                out.push((Occur::Must, q));
            }
        }
        for c in &req.incategory {
            out.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.category, &fold_text(analyzer, c)),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        for t in &req.hastemplate {
            out.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.template, &fold_text(analyzer, t)),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        out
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
        analyzer: &mut TextAnalyzer,
    ) -> Box<dyn Query> {
        let mut clauses = self.filters(req, analyzer);
        let q = req.query.trim();
        if !q.is_empty() {
            let (parsed, _) = self.query_parser(conjunction, fuzzy).parse_query_lenient(q);
            clauses.push((Occur::Must, parsed));
            let folded = fold_text(analyzer, q);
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
            return Box::new(tantivy::query::EmptyQuery);
        }
        Box::new(BooleanQuery::new(clauses))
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
        let mut analyzer = folder(&self.index);
        let mut query = self.full_query(&req, true, false, &mut analyzer);
        let (mut total, mut docs) = self.collect(&searcher, &*query, limit, offset)?;
        if docs.is_empty() && !req.query.trim().is_empty() {
            let multi = req.query.split_whitespace().nth(1).is_some();
            query = self.full_query(&req, !multi, !multi, &mut analyzer);
            (total, docs) = self.collect(&searcher, &*query, limit, offset)?;
        }
        let mut snippet = SnippetGenerator::create(&searcher, &*query, self.fields.text)?;
        snippet.set_max_num_chars(180);
        let qfold = fold_text(&mut analyzer, req.query.trim());
        let mut hits = Vec::with_capacity(docs.len());
        for (score, addr) in docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let (page_id, namespace, title) = stored(&doc, &self.fields);
            let redirected_from =
                redirected_from(&mut analyzer, &qfold, &title, &doc, self.fields.redirect);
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

    pub fn complete(&self, req: CompleteRequest) -> tantivy::Result<Vec<CompleteHit>> {
        let prefix = req.prefix.trim();
        if prefix.is_empty() {
            return Ok(vec![]);
        }
        let limit = req.limit.max(1).min(50);
        let mut analyzer = folder(&self.index);
        let folded = fold_text(&mut analyzer, prefix);
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if let Some(q) = self.ns_query(&req.namespaces) {
            clauses.push((Occur::Must, q));
        }
        let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if !folded.is_empty() {
            should.push((
                Occur::Should,
                Box::new(RegexQuery::from_pattern(
                    &format!("{}.*", regex_escape(&folded)),
                    self.fields.title_raw,
                )?),
            ));
        }
        let (parsed, _) =
            QueryParser::for_index(&self.index, vec![self.fields.title, self.fields.redirect])
                .parse_query_lenient(prefix);
        should.push((Occur::Should, parsed));
        clauses.push((Occur::Must, Box::new(BooleanQuery::new(should))));
        let searcher = self.reader.searcher();
        let docs = searcher.search(
            &BooleanQuery::new(clauses),
            &TopDocs::with_limit(limit).order_by_score(),
        )?;
        let mut hits = Vec::with_capacity(docs.len());
        for (_score, addr) in docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let (page_id, namespace, title) = stored(&doc, &self.fields);
            hits.push(CompleteHit {
                page_id,
                namespace,
                title,
            });
        }
        Ok(hits)
    }
}

fn stored(doc: &TantivyDocument, fields: &super::schema::Fields) -> (u64, i64, String) {
    (
        doc.get_first(fields.page_id)
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        doc.get_first(fields.namespace)
            .and_then(|v| v.as_i64())
            .unwrap_or(0),
        doc.get_first(fields.title)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
    )
}

fn redirected_from(
    analyzer: &mut TextAnalyzer,
    qfold: &str,
    title: &str,
    doc: &TantivyDocument,
    redirect: tantivy::schema::Field,
) -> Option<String> {
    if qfold.is_empty() || fold_text(analyzer, title).starts_with(qfold) {
        return None;
    }
    doc.get_all(redirect)
        .filter_map(|v| v.as_str().map(str::to_owned))
        .find(|r| fold_text(analyzer, r).starts_with(qfold))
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
