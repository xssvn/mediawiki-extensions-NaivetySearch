use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    BooleanQuery, BoostQuery, EmptyQuery, FuzzyTermQuery, Occur, Query, QueryParser, TermQuery,
    TermSetQuery,
};
use tantivy::schema::{IndexRecordOption, TantivyDocument, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::TextAnalyzer;
use tantivy::{Order, TantivyError, Term};

use super::schema::{fold_text, folder};
use super::{CompleteHit, CompleteRequest, Engine, Hit, SearchRequest, SearchResponse};

impl Engine {
    pub(super) fn ns_query(&self, namespaces: &[i64]) -> Option<Box<dyn Query>> {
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
                self.fields.auxiliary_text,
            ],
        );
        if conjunction {
            p.set_conjunction_by_default();
        }
        p.set_field_boost(self.fields.title, 8.0);
        p.set_field_boost(self.fields.redirect, 4.0);
        p.set_field_boost(self.fields.opening_text, 2.0);
        p.set_field_boost(self.fields.heading, 1.5);
        p.set_field_boost(self.fields.auxiliary_text, 0.5);
        if fuzzy {
            p.set_field_fuzzy(self.fields.title, true, 1, true);
        }
        p
    }

    pub(super) fn full_query(
        &self,
        req: &SearchRequest,
        conjunction: bool,
        fuzzy: bool,
        analyzer: &mut TextAnalyzer,
        qfold: &str,
    ) -> Box<dyn Query> {
        let mut clauses = self.filters(req, analyzer);
        let q = req.query.trim();
        if !q.is_empty() {
            let (parsed, _) = self.query_parser(conjunction, fuzzy).parse_query_lenient(q);
            clauses.push((Occur::Must, parsed));
            if !qfold.is_empty() {
                clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.title_raw, qfold),
                            IndexRecordOption::Basic,
                        )),
                        4.0,
                    )),
                ));
            }
        } else if clauses.is_empty() {
            return Box::new(EmptyQuery);
        }
        Box::new(BooleanQuery::new(clauses))
    }

    pub fn search(&self, req: SearchRequest) -> tantivy::Result<SearchResponse> {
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
        let searcher = self.reader.searcher();
        let mut analyzer = folder(&self.index);
        let q_empty = req.query.trim().is_empty();
        let qfold = fold_text(&mut analyzer, req.query.trim());
        let mut query = self.full_query(&req, true, false, &mut analyzer, &qfold);
        let (mut total, mut docs) =
            searcher.search(&*query, &(Count, incoming_top(limit, offset)))?;
        if total == 0 && !q_empty {
            let multi = req.query.split_whitespace().nth(1).is_some();
            query = self.full_query(&req, !multi, !multi, &mut analyzer, &qfold);
            (total, docs) = searcher.search(&*query, &(Count, incoming_top(limit, offset)))?;
        }
        if docs.is_empty() {
            return Ok(SearchResponse {
                hits: vec![],
                total,
            });
        }
        let mut snippet = SnippetGenerator::create(&searcher, &*query, self.fields.opening_text)?;
        snippet.set_max_num_chars(180);
        let mut hits = Vec::with_capacity(docs.len());
        for (score, addr) in docs {
            let doc: TantivyDocument = searcher.doc(addr)?;
            let page_id = doc
                .get_first(self.fields.page_id)
                .and_then(|v| v.as_u64())
                .expect("page_id");
            let namespace = doc
                .get_first(self.fields.namespace)
                .and_then(|v| v.as_i64())
                .expect("namespace");
            let title = doc
                .get_first(self.fields.title)
                .and_then(|v| v.as_str())
                .expect("title");
            let opening_text = doc
                .get_first(self.fields.opening_text)
                .and_then(|v| v.as_str())
                .expect("opening_text");
            let redirected_from =
                redirected_from(&mut analyzer, &qfold, title, &doc, self.fields.redirect);
            hits.push(Hit {
                page_id,
                namespace,
                title: title.to_owned(),
                score,
                snippet: snippet.snippet(opening_text.trim()).to_html(),
                redirected_from,
            });
        }
        Ok(SearchResponse { hits, total })
    }

    pub fn complete(&self, req: CompleteRequest) -> tantivy::Result<Vec<CompleteHit>> {
        let mut analyzer = folder(&self.index);
        let folded = fold_text(&mut analyzer, req.prefix.trim());
        if folded.is_empty() {
            return Ok(vec![]);
        }
        let limit = req.limit.clamp(1, 50);
        let searcher = self.reader.searcher();
        let term = Term::from_field_text(self.fields.title_raw, &folded);
        let run = |dist: u8| {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            if let Some(ns) = self.ns_query(&req.namespaces) {
                clauses.push((Occur::Must, ns));
            }
            clauses.push((
                Occur::Must,
                Box::new(FuzzyTermQuery::new_prefix(term.clone(), dist, true)),
            ));
            searcher.search(
                &BooleanQuery::new(clauses),
                &TopDocs::with_limit(limit)
                    .order_by_fast_field::<f64>("incoming_boost", Order::Desc),
            )
        };
        let mut docs = run(0)?;
        if docs.is_empty() && folded.chars().nth(2).is_some() {
            docs = run(1)?;
        }
        let mut ids = id_reader(&searcher);
        let mut hits = Vec::with_capacity(docs.len());
        for (_score, addr) in docs {
            let (page_id, namespace, title) = ids(addr);
            hits.push(CompleteHit {
                page_id,
                namespace,
                title,
            });
        }
        Ok(hits)
    }
}

pub(super) fn incoming_top(
    limit: usize,
    offset: usize,
) -> impl tantivy::collector::Collector<Fruit = Vec<(f32, tantivy::DocAddress)>> {
    TopDocs::with_limit(limit).and_offset(offset).tweak_score(
        move |segment_reader: &tantivy::SegmentReader| {
            let col = segment_reader
                .fast_fields()
                .f64("incoming_boost")
                .expect("incoming_boost")
                .first_or_default_col(1.0);
            move |doc, score| score * col.get_val(doc) as f32
        },
    )
}

pub(super) fn id_reader(
    searcher: &tantivy::Searcher,
) -> impl FnMut(tantivy::DocAddress) -> (u64, i64, String) {
    let mut columns = vec![None; searcher.segment_readers().len()];
    move |addr| {
        let (page_ids, namespaces, titles) =
            columns[addr.segment_ord as usize].get_or_insert_with(|| {
                let ff = searcher.segment_reader(addr.segment_ord).fast_fields();
                (
                    ff.u64("page_id").expect("page_id"),
                    ff.i64("namespace").expect("namespace"),
                    ff.str("title").expect("title").expect("title"),
                )
            });
        let page_id = page_ids.first(addr.doc_id).expect("page_id");
        let namespace = namespaces.first(addr.doc_id).expect("namespace");
        let ord = titles.ords().first(addr.doc_id).expect("title");
        let mut title = String::new();
        titles.ord_to_str(ord, &mut title).expect("title");
        (page_id, namespace, title)
    }
}

pub(super) fn redirected_from(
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
        .filter_map(|v| v.as_str())
        .find(|r| fold_text(analyzer, r).starts_with(qfold))
        .map(str::to_owned)
}
