//! Code-aware tokenization, 4-field BM25F chunk scoring, and identifier
//! character-trigram recall for offline hybrid RAG retrieval.

use std::collections::{HashMap, HashSet};

use crate::knowledge::document::KnowledgeDocument;

use super::chunker::Chunk;

const K1: f32 = 1.2;
const B: f32 = 0.75;

const WEIGHT_CODE_META: f32 = 3.0;
const WEIGHT_HEADING: f32 = 2.5;
const WEIGHT_DOC_META: f32 = 2.0;
const WEIGHT_BODY: f32 = 1.0;

const MIN_TRIGRAM_MATCHES: usize = 2;
const MIN_TRIGRAM_OVERLAP: f32 = 0.25;

#[derive(Debug, Clone)]
pub struct QueryAnalysis {
    pub normalized: String,
    pub language: String,
    pub tokens: Vec<String>,
    pub content_tokens: Vec<String>,
    pub trigrams: Vec<String>,
    pub detected_codes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChunkLexicalScore {
    pub bm25f: f32,
    pub subword: f32,
    pub matched_content_terms: usize,
    pub matched_heading: bool,
    pub matched_metadata: bool,
}

pub fn analyze_query(query: &str) -> QueryAnalysis {
    let normalized = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let language = if query
        .chars()
        .any(|c| ('\u{0E00}'..='\u{0E7F}').contains(&c))
    {
        "th".to_owned()
    } else {
        "en".to_owned()
    };

    let raw_tokens = tokenize_code_aware(query);
    let tokens = dedup_preserve_order(raw_tokens);
    let filtered: Vec<String> = tokens
        .iter()
        .filter(|tok| !is_stopword(tok))
        .cloned()
        .collect();
    let content_tokens = if filtered.is_empty() {
        tokens.clone()
    } else {
        filtered
    };

    let trigrams = extract_identifier_trigrams(&content_tokens);
    let detected_codes = detect_error_codes(query);

    QueryAnalysis {
        normalized,
        language,
        tokens,
        content_tokens,
        trigrams,
        detected_codes,
    }
}

/// Tokenizes text while preserving full identifiers (`snake_case`, `camelCase`,
/// `foo::bar`, `project:id`, `E0308`) AND emitting split sub-tokens.
pub fn tokenize_code_aware(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();

    let flush_segment = |segment: &str, out: &mut Vec<String>| {
        if segment.is_empty() {
            return;
        }
        if segment
            .chars()
            .any(|c| ('\u{0E00}'..='\u{0E7F}').contains(&c))
        {
            tokenize_thai_segment(segment, out);
            return;
        }
        let lowered = segment.to_lowercase();
        let trimmed = lowered.trim_matches(|c: char| !c.is_alphanumeric());
        if trimmed.is_empty() {
            return;
        }
        out.push(trimmed.to_owned());

        // Split on structural code separators (`_`, `-`, `:`, `.`, `/`) and camelCase.
        let mut sub_parts = Vec::new();
        for piece in segment.split(['_', '-', ':', '.', '/']) {
            if piece.is_empty() {
                continue;
            }
            for camel in split_camel_case(piece) {
                let lower_part = camel.to_lowercase();
                if lower_part.len() >= 2 && lower_part != trimmed {
                    sub_parts.push(lower_part);
                }
            }
        }
        for part in dedup_preserve_order(sub_parts) {
            out.push(part);
        }
    };

    for ch in text.chars() {
        let is_token_char = ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.' | '/');
        if is_token_char {
            current.push(ch);
        } else if !current.is_empty() {
            flush_segment(&current, &mut out);
            current.clear();
        }
    }
    if !current.is_empty() {
        flush_segment(&current, &mut out);
    }
    out
}

fn tokenize_thai_segment(segment: &str, out: &mut Vec<String>) {
    let clean: String = segment
        .chars()
        .filter(|c| c.is_alphanumeric() || ('\u{0E00}'..='\u{0E7F}').contains(c))
        .collect();
    if clean.is_empty() {
        return;
    }
    out.push(clean.to_lowercase());
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() >= 4 {
        for window in chars.windows(3) {
            let gram: String = window.iter().collect();
            out.push(gram);
        }
    }
}

fn split_camel_case(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let indices: Vec<(usize, char)> = input.char_indices().collect();
    if indices.is_empty() {
        return parts;
    }
    let mut start = 0usize;
    for i in 1..indices.len() {
        let prev = indices[i - 1].1;
        let curr = indices[i].1;
        let next = indices.get(i + 1).map(|(_, c)| *c);
        let boundary = (prev.is_lowercase() && curr.is_uppercase())
            || (prev.is_uppercase() && curr.is_uppercase() && next.is_some_and(char::is_lowercase));
        if boundary {
            let byte_idx = indices[i].0;
            if byte_idx > start {
                parts.push(&input[start..byte_idx]);
                start = byte_idx;
            }
        }
    }
    if start < input.len() {
        parts.push(&input[start..]);
    }
    parts
}

fn extract_identifier_trigrams(tokens: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for token in tokens {
        if token.len() < 4 || !token.is_ascii() || is_stopword(token) {
            continue;
        }
        let clean: String = token
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        if clean.len() < 4 {
            continue;
        }
        let bytes = clean.as_bytes();
        for win in bytes.windows(3) {
            if let Ok(gram) = std::str::from_utf8(win)
                && seen.insert(gram.to_owned())
            {
                out.push(gram.to_owned());
            }
        }
    }
    out
}

fn detect_error_codes(query: &str) -> Vec<String> {
    let mut codes = Vec::new();
    let mut seen = HashSet::new();
    for raw in query.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        if raw.len() < 3 || raw.len() > 32 {
            continue;
        }
        let upper = raw.to_ascii_uppercase();
        let looks_like_code =
            // Rust/TS/compiler codes: E0308, TS2322, CS0103, W0001
            (upper.len() >= 4
                && upper.len() <= 8
                && upper.chars().take_while(char::is_ascii_alphabetic).count() >= 1
                && upper.chars().take_while(char::is_ascii_alphabetic).count() <= 3
                && upper
                    .chars()
                    .skip_while(char::is_ascii_alphabetic)
                    .all(|c| c.is_ascii_digit())
                && upper.chars().any(|c| c.is_ascii_digit()))
            // POSIX / Node / system error codes: EADDRINUSE, ENOENT, ECONNREFUSED, ERR_MODULE_NOT_FOUND
            || (raw.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && (upper.starts_with("ERR_")
                    || (upper.starts_with('E') && upper.len() >= 5 && upper.chars().all(|c| c.is_ascii_uppercase()))));
        if looks_like_code && seen.insert(upper.clone()) {
            codes.push(upper);
        }
    }
    codes
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "be"
            | "by"
            | "can"
            | "do"
            | "does"
            | "for"
            | "from"
            | "how"
            | "i"
            | "in"
            | "is"
            | "it"
            | "my"
            | "of"
            | "on"
            | "or"
            | "that"
            | "the"
            | "this"
            | "to"
            | "we"
            | "what"
            | "when"
            | "why"
            | "with"
    )
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

struct IndexedChunk {
    weighted_tf: HashMap<String, f32>,
    heading_terms: HashSet<String>,
    metadata_terms: HashSet<String>,
    trigrams: HashSet<String>,
    weighted_len: f32,
}

pub struct ChunkBm25Index {
    chunks: Vec<IndexedChunk>,
    doc_freq: HashMap<String, usize>,
    avg_weighted_len: f32,
}

impl ChunkBm25Index {
    pub fn build(chunks: &[Chunk], docs_by_source: &HashMap<&str, &KnowledgeDocument>) -> Self {
        let mut indexed = Vec::with_capacity(chunks.len());
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        let mut total_len = 0.0_f32;

        for chunk in chunks {
            let doc = docs_by_source.get(chunk.source_id.as_str()).copied();
            let mut weighted_tf: HashMap<String, f32> = HashMap::new();
            let mut heading_terms = HashSet::new();
            let mut metadata_terms = HashSet::new();
            let mut trigram_tokens = Vec::new();
            let mut weighted_len = 0.0_f32;

            let mut add_tokens =
                |tokens: Vec<String>, weight: f32, record_heading: bool, record_meta: bool| {
                    weighted_len += (tokens.len() as f32) * weight;
                    for tok in tokens {
                        if record_heading {
                            heading_terms.insert(tok.clone());
                        }
                        if record_meta {
                            metadata_terms.insert(tok.clone());
                        }
                        trigram_tokens.push(tok.clone());
                        *weighted_tf.entry(tok).or_insert(0.0) += weight;
                    }
                };

            // Field 1: error_code / tool / framework / language
            if let Some(doc) = doc {
                let mut code_meta = Vec::new();
                for val in [
                    doc.metadata.error_code.as_deref(),
                    doc.metadata.tool.as_deref(),
                    doc.metadata.framework.as_deref(),
                    doc.metadata.language.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    code_meta.extend(tokenize_code_aware(val));
                }
                add_tokens(code_meta, WEIGHT_CODE_META, false, true);

                // Field 3: doc title, title_th, tags, keywords, category
                let mut doc_meta = tokenize_code_aware(&doc.title);
                if let Some(title_th) = doc.metadata.title_th.as_deref() {
                    doc_meta.extend(tokenize_code_aware(title_th));
                }
                if let Some(category) = doc.metadata.category.as_deref() {
                    doc_meta.extend(tokenize_code_aware(category));
                }
                for tag in &doc.metadata.tags {
                    doc_meta.extend(tokenize_code_aware(tag));
                }
                for kw in &doc.metadata.keywords {
                    doc_meta.extend(tokenize_code_aware(kw));
                }
                add_tokens(doc_meta, WEIGHT_DOC_META, false, true);
            }

            // Field 2: heading_path
            let mut heading_tokens = Vec::new();
            for heading in &chunk.heading_path {
                heading_tokens.extend(tokenize_code_aware(heading));
            }
            add_tokens(heading_tokens, WEIGHT_HEADING, true, false);

            // Field 4: chunk body text
            let body_tokens = tokenize_code_aware(&chunk.text);
            add_tokens(body_tokens, WEIGHT_BODY, false, false);

            for term in weighted_tf.keys() {
                *doc_freq.entry(term.clone()).or_insert(0) += 1;
            }

            let trigrams: HashSet<String> = extract_identifier_trigrams(&trigram_tokens)
                .into_iter()
                .collect();
            total_len += weighted_len;

            indexed.push(IndexedChunk {
                weighted_tf,
                heading_terms,
                metadata_terms,
                trigrams,
                weighted_len,
            });
        }

        let avg_weighted_len = if indexed.is_empty() {
            1.0
        } else {
            (total_len / indexed.len() as f32).max(1.0)
        };

        Self {
            chunks: indexed,
            doc_freq,
            avg_weighted_len,
        }
    }

    pub fn score(&self, analysis: &QueryAnalysis) -> Vec<ChunkLexicalScore> {
        let n = self.chunks.len() as f32;
        if self.chunks.is_empty() {
            return Vec::new();
        }

        let mut scores = Vec::with_capacity(self.chunks.len());
        let query_terms = &analysis.content_tokens;

        for chunk in &self.chunks {
            let mut bm25f = 0.0_f32;
            let mut matched_content_terms = 0usize;
            let mut matched_heading = false;
            let mut matched_metadata = false;

            for term in query_terms {
                let Some(&tf) = chunk.weighted_tf.get(term) else {
                    continue;
                };
                matched_content_terms += 1;
                if chunk.heading_terms.contains(term) {
                    matched_heading = true;
                }
                if chunk.metadata_terms.contains(term) {
                    matched_metadata = true;
                }
                let df = *self.doc_freq.get(term).unwrap_or(&0) as f32;
                let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln().max(0.0);
                let norm = 1.0 - B + B * (chunk.weighted_len / self.avg_weighted_len);
                let tf_component = (tf * (K1 + 1.0)) / (tf + K1 * norm);
                bm25f += idf * tf_component;
            }

            let subword = if analysis.trigrams.is_empty() {
                0.0
            } else {
                let hits = analysis
                    .trigrams
                    .iter()
                    .filter(|gram| chunk.trigrams.contains(gram.as_str()))
                    .count();
                let ratio = hits as f32 / analysis.trigrams.len() as f32;
                if hits >= MIN_TRIGRAM_MATCHES && ratio >= MIN_TRIGRAM_OVERLAP {
                    ratio
                } else {
                    0.0
                }
            };

            scores.push(ChunkLexicalScore {
                bm25f,
                subword,
                matched_content_terms,
                matched_heading,
                matched_metadata,
            });
        }

        scores
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::{
        loader::parse_document_for_source,
        rag::chunker::{ChunkConfig, chunk_document},
    };

    fn make_doc(id: &str, extra_yaml: &str, body: &str) -> KnowledgeDocument {
        let raw = format!("---\nid: {id}\ntitle: Guide {id}\n{extra_yaml}---\n{body}");
        parse_document_for_source(
            &format!("{id}.md"),
            &raw,
            "project",
            &format!("{id}.md"),
            true,
        )
        .unwrap()
    }

    #[test]
    fn code_aware_tokenizer_splits_camel_snake_and_namespace_identifiers() {
        let tokens = tokenize_code_aware("tokio::spawn parseJsonResponse snake_case_token");
        assert!(tokens.contains(&"tokio::spawn".to_owned()));
        assert!(tokens.contains(&"tokio".to_owned()));
        assert!(tokens.contains(&"spawn".to_owned()));
        assert!(tokens.contains(&"parsejsonresponse".to_owned()));
        assert!(tokens.contains(&"parse".to_owned()));
        assert!(tokens.contains(&"json".to_owned()));
        assert!(tokens.contains(&"response".to_owned()));
        assert!(tokens.contains(&"snake_case_token".to_owned()));
        assert!(tokens.contains(&"snake".to_owned()));
        assert!(tokens.contains(&"case".to_owned()));
        assert!(tokens.contains(&"token".to_owned()));
    }

    #[test]
    fn bm25f_prioritizes_heading_and_error_code_matches_over_body_mentions() {
        let doc_a = make_doc(
            "exact",
            "error_code: E0308\ntool: cargo\n",
            "## Borrowing\nConvert String to &str using &value.\n",
        );
        let doc_b = make_doc(
            "body-only",
            "",
            "## Notes\nSometimes people mention E0308 briefly in passing while talking about unrelated builds and logs.\n",
        );
        let docs = vec![doc_a, doc_b];
        let mut chunks = Vec::new();
        let mut by_source = HashMap::new();
        for doc in &docs {
            by_source.insert(doc.source_id.as_str(), doc);
            chunks.extend(chunk_document(doc, ChunkConfig::default()));
        }

        let index = ChunkBm25Index::build(&chunks, &by_source);
        let analysis = analyze_query("E0308 borrowing");
        assert!(analysis.detected_codes.contains(&"E0308".to_owned()));
        let scores = index.score(&analysis);
        assert_eq!(scores.len(), 2);
        assert!(scores[0].bm25f > scores[1].bm25f);
        assert!(scores[0].matched_heading);
        assert!(scores[0].matched_metadata);
    }

    #[test]
    fn trigram_recall_recovers_partial_identifiers_without_short_word_noise() {
        let doc = make_doc(
            "conn",
            "tags:\n  - postgres\n",
            "## ConnectionPoolTimeout\nIncrease pool_acquire_timeout when database traffic spikes.\n",
        );
        let chunks = chunk_document(&doc, ChunkConfig::default());
        let mut by_source = HashMap::new();
        by_source.insert(doc.source_id.as_str(), &doc);
        let index = ChunkBm25Index::build(&chunks, &by_source);

        // Partial/misspelled identifier still yields subword recall.
        let typo_query = analyze_query("ConnectionPoolTimeot");
        let typo_scores = index.score(&typo_query);
        assert!(typo_scores[0].subword >= 0.5);

        // Unrelated short query gets zero subword score.
        let noise_query = analyze_query("how to fix");
        let noise_scores = index.score(&noise_query);
        assert_eq!(noise_scores[0].subword, 0.0);
    }

    #[test]
    fn thai_queries_match_unspaced_thai_chunks() {
        let doc = make_doc(
            "thai-borrow",
            "",
            "## การแก้ปัญหา\nใช้การยืมค่าด้วยเครื่องหมาย & แทนการย้ายความเป็นเจ้าของ\n",
        );
        let chunks = chunk_document(&doc, ChunkConfig::default());
        let mut by_source = HashMap::new();
        by_source.insert(doc.source_id.as_str(), &doc);
        let index = ChunkBm25Index::build(&chunks, &by_source);

        let query = analyze_query("การยืมค่า");
        assert_eq!(query.language, "th");
        let scores = index.score(&query);
        assert!(scores[0].bm25f > 0.0);
    }
}
