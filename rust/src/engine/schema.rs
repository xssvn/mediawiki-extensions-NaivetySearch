use tantivy::Index;
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, NumericOptions, STORED, Schema, TextFieldIndexing,
    TextOptions,
};
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RawTokenizer, RemoveLongFilter, SimpleTokenizer,
    Stemmer, StopWordFilter, TextAnalyzer, TokenStream,
};

pub const SCHEMA_VERSION: &str = "4";

const STOP_WORDS: &[&str] = &["and", "or", "at", "the", "a", "an", "of", "to", "in", "on"];
pub const HEAP: usize = 32_000_000;

#[derive(Clone, Copy)]
pub struct Fields {
    pub page_id: Field,
    pub namespace: Field,
    pub title: Field,
    pub title_raw: Field,
    pub redirect: Field,
    pub text: Field,
    pub opening_text: Field,
    pub heading: Field,
    pub category: Field,
    pub template: Field,
    pub incoming_boost: Field,
}

impl Fields {
    pub fn from_schema(schema: &Schema) -> tantivy::Result<Self> {
        Ok(Self {
            page_id: schema.get_field("page_id")?,
            namespace: schema.get_field("namespace")?,
            title: schema.get_field("title")?,
            title_raw: schema.get_field("title_raw")?,
            redirect: schema.get_field("redirect")?,
            text: schema.get_field("text")?,
            opening_text: schema.get_field("opening_text")?,
            heading: schema.get_field("heading")?,
            category: schema.get_field("category")?,
            template: schema.get_field("template")?,
            incoming_boost: schema.get_field("incoming_boost")?,
        })
    }
}

pub fn build_schema() -> Schema {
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
    let indexed = TextOptions::default().set_indexing_options(wiki.clone());
    let keyword = TextOptions::default().set_indexing_options(fold_idx);
    let num = NumericOptions::default()
        .set_indexed()
        .set_fast()
        .set_stored();
    b.add_u64_field("page_id", INDEXED | FAST | STORED);
    b.add_i64_field("namespace", num);
    b.add_text_field(
        "title",
        TextOptions::default()
            .set_indexing_options(wiki)
            .set_fast(None)
            .set_stored(),
    );
    b.add_text_field("title_raw", keyword.clone());
    b.add_text_field("redirect", stored.clone());
    b.add_text_field("text", indexed.clone());
    b.add_text_field("opening_text", stored);
    b.add_text_field("heading", indexed);
    b.add_text_field("category", keyword.clone());
    b.add_text_field("template", keyword);
    b.add_f64_field("incoming_boost", FAST);
    b.build()
}

pub fn register_tokenizers(index: &Index) {
    index.tokenizers().register(
        "wiki",
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(40))
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .filter(StopWordFilter::remove(
                STOP_WORDS.iter().map(|s| s.to_string()),
            ))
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

pub fn folder(index: &Index) -> TextAnalyzer {
    index.tokenizers().get("fold").expect("fold tokenizer")
}

pub fn fold_text(analyzer: &mut TextAnalyzer, text: &str) -> String {
    let mut norm = normalize_exact(text);
    if norm.is_ascii() {
        norm.make_ascii_lowercase();
        return norm;
    }
    let mut stream = analyzer.token_stream(&norm);
    if stream.advance() {
        stream.token().text.clone()
    } else {
        String::new()
    }
}

pub fn normalize_exact(text: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    mod text_benches {
        include!("text_benches.rs");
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
                    let expected = text
                        .replace(['&', '\u{FF06}'], " ")
                        .split_whitespace()
                        .filter(|w| !STOP_WORDS.iter().any(|s| w.eq_ignore_ascii_case(s)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    assert_eq!(normalize_exact(&text), expected, "{text:?}");
                }
            }
        }
    }
}
