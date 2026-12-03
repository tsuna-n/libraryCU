//! Local-first RAG Core for libraryCube.
//!
//! Layers Markdown-structure-aware chunking, incremental disk caching,
//! multi-signal Reciprocal Rank Fusion (Exact/Anchor, BM25F, Subword Trigrams,
//! and optional Dense Vector), honest abstention, and token-budgeted context
//! packing on top of canonical Markdown knowledge documents.

pub mod bm25;
pub mod cache;
pub mod chunker;
pub mod embeddings;
pub mod packer;

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};

use crate::{
    answer,
    knowledge::{
        KnowledgeDocument, KnowledgeIndex, SearchResult,
        graph::{EdgeKind, KnowledgeGraph},
        loader,
        retrieval::{RetrievalScope, search_index, validate_query},
    },
    scanner,
    security::redact_sensitive_cow,
};

pub use bm25::{
    ChunkBm25Index, ChunkLexicalScore, QueryAnalysis, analyze_query, tokenize_code_aware,
};
pub use cache::{
    CACHE_RELATIVE_PATH, CACHE_SCHEMA_VERSION, CHUNKER_VERSION, CacheOptions, CacheStats,
    SyncedChunks, cache_path_for, document_content_hash, sync_chunks,
};
pub use chunker::{Chunk, ChunkConfig, ChunkKind, chunk_document, estimate_tokens};
pub use embeddings::{EmbeddingProvider, cosine_similarity, normalized_cosine};
pub use packer::{
    CONTEXT_GUIDANCE, ChunkDisposition, ChunkTraceDecision, ContextFormat, ContextPack,
    DEFAULT_BUDGET_TOKENS, DEFAULT_MAX_CHUNKS_PER_DOC, MAX_BUDGET_TOKENS, MAX_CHUNKS_PER_DOC_LIMIT,
    MIN_BUDGET_TOKENS, PackOptions, PackedChunk, RetrievalTrace, SignalBreakdown, format_markdown,
    format_trace_text, format_xml,
};

const RRF_K: f32 = 60.0;
const WEIGHT_ANCHOR: f32 = 2.0;
const WEIGHT_BM25F: f32 = 1.5;
const WEIGHT_SUBWORD: f32 = 0.6;
const WEIGHT_VECTOR: f32 = 1.2;

const MIN_BM25F_ABSTENTION: f32 = 1.5;
const MIN_VECTOR_ABSTENTION: f32 = 0.72;
const BILINGUAL_MATCH_BONUS: f32 = 0.005;
const SUPERSEDED_DECAY_FACTOR: f32 = 0.65;
const PINNED_PRIORITY_SCORE: f32 = 0.12;
const GRAPH_EXPANSION_SCORE: f32 = 0.028;
const MAX_GRAPH_SEEDS: usize = 3;
const MAX_GRAPH_NEIGHBORS: usize = 4;

pub struct ContextRequest<'a> {
    pub query: &'a str,
    pub language: &'a str,
    pub scope: RetrievalScope,
    pub cache: CacheOptions,
    pub pack: PackOptions,
    pub embedder: Option<&'a dyn EmbeddingProvider>,
    pub expand_graph: bool,
    pub include_pinned: bool,
    pub collection: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub include_expired: bool,
}

pub fn build_context(project: &Path, request: ContextRequest<'_>) -> Result<ContextPack> {
    validate_query(request.query)?;
    validate_pack_options(&request.pack)?;

    let project_info = scanner::detect_project(project)?;
    let loaded = loader::load_all_documents_with_scope(&project_info.root, request.scope)?;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let all_effective: Vec<KnowledgeDocument> = loaded
        .documents
        .into_iter()
        .filter(|doc| doc.effective)
        .collect();
    let graph = KnowledgeGraph::build(&all_effective);

    let effective_docs: Vec<KnowledgeDocument> = all_effective
        .into_iter()
        .filter(|doc| {
            if !request.include_expired
                && let Some(expires) = doc.metadata.expires_at_unix
                && expires < now_unix
            {
                return false;
            }
            if let Some(collection) = request.collection
                && !doc
                    .metadata
                    .collection
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(collection))
            {
                return false;
            }
            if let Some(kind) = request.kind
                && !doc.kind.eq_ignore_ascii_case(kind)
            {
                return false;
            }
            true
        })
        .collect();

    let synced = sync_chunks(
        &project_info.root,
        &effective_docs,
        ChunkConfig::default(),
        request.embedder,
        request.cache,
    )?;

    let total_documents = effective_docs.len();
    let total_chunks = synced.chunks.len();

    let redacted_query = redact_sensitive_cow(request.query);
    let analysis = analyze_query(redacted_query.as_ref());
    let query_language = if request.language == "auto" || request.language.is_empty() {
        analysis.language.as_str()
    } else {
        request.language
    };

    let index = KnowledgeIndex::build(effective_docs);
    let anchor_results = search_index(
        &index,
        redacted_query.as_ref(),
        query_language,
        None,
        &project_info,
    )?;

    let docs_by_source: HashMap<&str, &KnowledgeDocument> = index
        .documents()
        .iter()
        .map(|doc| (doc.source_id.as_str(), doc))
        .collect();

    let mut scored = score_and_fuse_chunks(
        &synced.chunks,
        &docs_by_source,
        &anchor_results,
        &analysis,
        query_language,
        redacted_query.as_ref(),
        request.embedder,
        &graph,
    )?;

    if request.expand_graph {
        append_graph_neighbors(&mut scored, &synced.chunks, &docs_by_source, &graph);
    }

    if request.include_pinned {
        prepend_pinned_chunks(&mut scored, &synced.chunks, &docs_by_source);
    }

    let trace_ctx = packer::TraceContext {
        query_normalized: analysis.normalized,
        query_language: query_language.to_owned(),
        query_tokens: analysis.content_tokens,
        detected_codes: analysis.detected_codes,
        cache: synced.stats,
        total_documents,
        total_chunks,
    };

    Ok(packer::pack_chunks(
        redacted_query.as_ref(),
        scored,
        loaded.invalid,
        request.pack,
        trace_ctx,
    ))
}

/// Produce a RAG pipeline trace for an existing `lbc search --trace` invocation
/// without modifying the legacy `lbc search` ranking or output.
pub fn trace_search(
    project: &Path,
    query: &str,
    language: &str,
    scope: RetrievalScope,
    cache: CacheOptions,
) -> Result<RetrievalTrace> {
    let pack = build_context(
        project,
        ContextRequest {
            query,
            language,
            scope,
            cache,
            pack: PackOptions {
                include_trace: true,
                ..PackOptions::default()
            },
            embedder: None,
            expand_graph: false,
            include_pinned: false,
            collection: None,
            kind: None,
            include_expired: false,
        },
    )?;
    Ok(pack
        .trace
        .expect("include_trace=true always populates trace"))
}

fn validate_pack_options(pack: &PackOptions) -> Result<()> {
    if !(MIN_BUDGET_TOKENS..=MAX_BUDGET_TOKENS).contains(&pack.max_tokens) {
        bail!(
            "max-tokens must be between {MIN_BUDGET_TOKENS} and {MAX_BUDGET_TOKENS}, got {}",
            pack.max_tokens
        );
    }
    if !(1..=MAX_CHUNKS_PER_DOC_LIMIT).contains(&pack.max_chunks_per_doc) {
        bail!(
            "max-chunks-per-doc must be between 1 and {MAX_CHUNKS_PER_DOC_LIMIT}, got {}",
            pack.max_chunks_per_doc
        );
    }
    if let Some(min) = pack.min_score
        && (!min.is_finite() || min < 0.0)
    {
        bail!("min-score must be a finite non-negative number");
    }
    Ok(())
}

struct AnchorSignal<'a> {
    score: u32,
    exact_tier: u8,
    adequate: bool,
    match_reason: &'a str,
    ranking_reasons: &'a [String],
}

#[allow(clippy::too_many_arguments)]
fn score_and_fuse_chunks(
    chunks: &[Chunk],
    docs_by_source: &HashMap<&str, &KnowledgeDocument>,
    anchor_results: &[SearchResult],
    analysis: &QueryAnalysis,
    query_language: &str,
    redacted_query: &str,
    embedder: Option<&dyn EmbeddingProvider>,
    graph: &KnowledgeGraph,
) -> Result<Vec<packer::ScoredChunk>> {
    if chunks.is_empty() {
        return Ok(Vec::new());
    }

    let mut anchor_by_source: HashMap<&str, AnchorSignal<'_>> =
        HashMap::with_capacity(anchor_results.len());
    for result in anchor_results {
        let exact_tier = if result.match_reason.starts_with("exact error code")
            || result.match_reason.starts_with("exact ")
        {
            2
        } else if answer::is_adequate(result) {
            1
        } else {
            0
        };
        anchor_by_source.insert(
            result.source_id.as_str(),
            AnchorSignal {
                score: result.score,
                exact_tier,
                adequate: answer::is_adequate(result),
                match_reason: result.match_reason.as_str(),
                ranking_reasons: &result.ranking_reasons,
            },
        );
    }

    // Track which documents contain chunks in BOTH languages so bilingual
    // documents prefer chunks in the query language cleanly.
    let mut doc_languages: HashMap<&str, HashSet<&str>> = HashMap::new();
    for chunk in chunks {
        if let Some(lang) = chunk.language_hint.as_deref() {
            doc_languages
                .entry(chunk.source_id.as_str())
                .or_default()
                .insert(lang);
        }
    }

    let bm25_index = ChunkBm25Index::build(chunks, docs_by_source);
    let lexical_scores = bm25_index.score(analysis);

    let query_vector = match embedder {
        Some(provider) => {
            let mut embedded = provider.embed(&[redacted_query])?;
            embedded.pop()
        }
        None => None,
    };

    let vector_scores: Vec<Option<f32>> = chunks
        .iter()
        .map(
            |chunk| match (query_vector.as_deref(), chunk.embedding.as_deref()) {
                (Some(qv), Some(cv)) => normalized_cosine(qv, cv),
                _ => None,
            },
        )
        .collect();

    // Build 1-based RRF rank maps for each signal.
    let anchor_ranks = build_rank_map(
        chunks.len(),
        |i| {
            anchor_by_source
                .get(chunks[i].source_id.as_str())
                .map_or(0.0, |a| a.score as f32)
        },
        chunks,
    );
    let bm25_ranks = build_rank_map(chunks.len(), |i| lexical_scores[i].bm25f, chunks);
    let subword_ranks = build_rank_map(chunks.len(), |i| lexical_scores[i].subword, chunks);
    let vector_ranks = build_rank_map(chunks.len(), |i| vector_scores[i].unwrap_or(0.0), chunks);

    let required_terms = if analysis.content_tokens.len() <= 2 {
        analysis.content_tokens.len().max(1)
    } else {
        analysis.content_tokens.len().div_ceil(2).min(2)
    };

    let mut ranked: Vec<(u8, f32, u8, String, usize, packer::ScoredChunk)> = Vec::new();

    for (idx, chunk) in chunks.iter().enumerate() {
        let Some(doc) = docs_by_source.get(chunk.source_id.as_str()).copied() else {
            continue;
        };

        // If a bilingual document has chunks in the requested language, skip
        // opposite-language chunks of that same document to avoid mixing languages.
        if let Some(chunk_lang) = chunk.language_hint.as_deref()
            && chunk_lang != query_language
            && doc_languages
                .get(chunk.source_id.as_str())
                .is_some_and(|langs| langs.contains(query_language))
        {
            continue;
        }

        let anchor = anchor_by_source.get(chunk.source_id.as_str());
        let anchor_score = anchor.map_or(0, |a| a.score);
        let anchor_adequate = anchor.is_some_and(|a| a.adequate);
        let exact_tier = anchor.map_or(0, |a| a.exact_tier);
        let lex = lexical_scores[idx];
        let vec_score = vector_scores[idx];

        let has_any_signal = anchor_score > 0
            || lex.bm25f > 0.0
            || lex.subword > 0.0
            || vec_score.is_some_and(|v| v > 0.0);
        if !has_any_signal {
            continue;
        }

        let mut rrf = 0.0_f32;
        if let Some(&r) = anchor_ranks.get(&idx) {
            rrf += WEIGHT_ANCHOR / (RRF_K + r as f32);
        }
        if let Some(&r) = bm25_ranks.get(&idx) {
            rrf += WEIGHT_BM25F / (RRF_K + r as f32);
        }
        if let Some(&r) = subword_ranks.get(&idx) {
            rrf += WEIGHT_SUBWORD / (RRF_K + r as f32);
        }
        if let Some(&r) = vector_ranks.get(&idx) {
            rrf += WEIGHT_VECTOR / (RRF_K + r as f32);
        }
        if chunk.language_hint.as_deref() == Some(query_language) {
            rrf += BILINGUAL_MATCH_BONUS;
        }
        let superseded_by = graph.superseded_by(&chunk.source_id);
        if !superseded_by.is_empty() {
            rrf *= SUPERSEDED_DECAY_FACTOR;
        }

        let passed_bm25 =
            lex.bm25f >= MIN_BM25F_ABSTENTION && lex.matched_content_terms >= required_terms;
        let passed_vector = vec_score.is_some_and(|v| v >= MIN_VECTOR_ABSTENTION)
            && (lex.bm25f > 0.0 || lex.subword > 0.0 || anchor_score > 0);
        let passed_abstention = anchor_adequate || passed_bm25 || passed_vector;

        let mut reasons = Vec::new();
        if let Some(a) = anchor {
            if !a.ranking_reasons.is_empty() {
                reasons.extend(a.ranking_reasons.iter().cloned());
            } else if !a.match_reason.is_empty() {
                reasons.push(a.match_reason.to_owned());
            }
        }
        if lex.bm25f > 0.0 {
            if lex.matched_heading {
                reasons.push("chunk heading + bm25f".to_owned());
            } else {
                reasons.push("chunk bm25f".to_owned());
            }
        }
        if lex.subword > 0.0 {
            reasons.push("identifier subword recall".to_owned());
        }
        if vec_score.is_some_and(|v| v > 0.0) {
            reasons.push("local vector similarity".to_owned());
        }
        if !superseded_by.is_empty() {
            reasons.push(format!("superseded by {}", superseded_by.join(", ")));
        }

        let source_priority = source_priority_rank(&doc.source);

        ranked.push((
            exact_tier,
            rrf,
            source_priority,
            chunk.source_id.clone(),
            chunk.chunk_index,
            packer::ScoredChunk {
                chunk: chunk.clone(),
                source: doc.source.clone(),
                title: doc.title.clone(),
                verification_status: doc.verification_status.clone(),
                signals: SignalBreakdown {
                    anchor_score,
                    bm25f_score: lex.bm25f,
                    subword_score: lex.subword,
                    vector_score: vec_score,
                    rrf_score: rrf,
                },
                ranking_reasons: dedup_strings(reasons),
                passed_abstention,
            },
        ));
    }

    ranked.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| right.1.partial_cmp(&left.1).unwrap_or(Ordering::Equal))
            .then_with(|| right.2.cmp(&left.2))
            .then_with(|| left.3.cmp(&right.3))
            .then_with(|| left.4.cmp(&right.4))
    });

    Ok(ranked.into_iter().map(|entry| entry.5).collect())
}

fn append_graph_neighbors(
    scored: &mut Vec<packer::ScoredChunk>,
    chunks: &[Chunk],
    docs_by_source: &HashMap<&str, &KnowledgeDocument>,
    graph: &KnowledgeGraph,
) {
    let mut seeds: Vec<String> = Vec::new();
    let mut existing_chunks: HashSet<String> = HashSet::new();
    for entry in scored.iter() {
        existing_chunks.insert(entry.chunk.chunk_id.clone());
        if entry.passed_abstention
            && seeds.len() < MAX_GRAPH_SEEDS
            && !seeds.iter().any(|s| s == &entry.chunk.source_id)
        {
            seeds.push(entry.chunk.source_id.clone());
        }
    }
    if seeds.is_empty() {
        return;
    }
    let seed_refs: Vec<&str> = seeds.iter().map(String::as_str).collect();
    let neighbors = graph.expand_seeds(&seed_refs, MAX_GRAPH_NEIGHBORS);
    for (neighbor_id, via_seed, edge_kind) in neighbors {
        let Some(doc) = docs_by_source.get(neighbor_id.as_str()).copied() else {
            continue;
        };
        let Some(first_chunk) = chunks.iter().find(|c| c.source_id == neighbor_id) else {
            continue;
        };
        if !existing_chunks.insert(first_chunk.chunk_id.clone()) {
            continue;
        }
        let edge_label = match edge_kind {
            EdgeKind::References => "reference",
            EdgeKind::Overrides => "override",
            EdgeKind::Supersedes => "supersedes",
            EdgeKind::RelatedTag => "related",
        };
        scored.push(packer::ScoredChunk {
            chunk: first_chunk.clone(),
            source: doc.source.clone(),
            title: doc.title.clone(),
            verification_status: doc.verification_status.clone(),
            signals: SignalBreakdown {
                anchor_score: 0,
                bm25f_score: 0.0,
                subword_score: 0.0,
                vector_score: None,
                rrf_score: GRAPH_EXPANSION_SCORE,
            },
            ranking_reasons: vec![format!("graph {edge_label} neighbor of {via_seed}")],
            passed_abstention: true,
        });
    }
}

fn prepend_pinned_chunks(
    scored: &mut Vec<packer::ScoredChunk>,
    chunks: &[Chunk],
    docs_by_source: &HashMap<&str, &KnowledgeDocument>,
) {
    let mut existing_chunks: HashSet<String> =
        scored.iter().map(|s| s.chunk.chunk_id.clone()).collect();
    let mut pinned_entries = Vec::new();
    for chunk in chunks {
        let Some(doc) = docs_by_source.get(chunk.source_id.as_str()).copied() else {
            continue;
        };
        if !doc.metadata.pinned || chunk.chunk_index != 0 {
            continue;
        }
        if existing_chunks.contains(&chunk.chunk_id) {
            if let Some(entry) = scored
                .iter_mut()
                .find(|s| s.chunk.chunk_id == chunk.chunk_id)
            {
                entry.passed_abstention = true;
                entry.signals.rrf_score = entry.signals.rrf_score.max(PINNED_PRIORITY_SCORE);
                if !entry
                    .ranking_reasons
                    .iter()
                    .any(|r| r == "pinned project memory")
                {
                    entry
                        .ranking_reasons
                        .insert(0, "pinned project memory".to_owned());
                }
            }
            continue;
        }
        existing_chunks.insert(chunk.chunk_id.clone());
        pinned_entries.push(packer::ScoredChunk {
            chunk: chunk.clone(),
            source: doc.source.clone(),
            title: doc.title.clone(),
            verification_status: doc.verification_status.clone(),
            signals: SignalBreakdown {
                anchor_score: 0,
                bm25f_score: 0.0,
                subword_score: 0.0,
                vector_score: None,
                rrf_score: PINNED_PRIORITY_SCORE,
            },
            ranking_reasons: vec!["pinned project memory".to_owned()],
            passed_abstention: true,
        });
    }
    if !pinned_entries.is_empty() {
        pinned_entries.extend(std::mem::take(scored));
        *scored = pinned_entries;
    }
}

fn build_rank_map(
    count: usize,
    score_fn: impl Fn(usize) -> f32,
    chunks: &[Chunk],
) -> HashMap<usize, usize> {
    let mut items: Vec<(usize, f32)> = (0..count)
        .filter_map(|i| {
            let s = score_fn(i);
            (s > 0.0 && s.is_finite()).then_some((i, s))
        })
        .collect();
    items.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| chunks[a.0].source_id.cmp(&chunks[b.0].source_id))
            .then_with(|| chunks[a.0].chunk_index.cmp(&chunks[b.0].chunk_index))
    });
    let mut ranks = HashMap::with_capacity(items.len());
    for (pos, (idx, _)) in items.into_iter().enumerate() {
        ranks.insert(idx, pos + 1);
    }
    ranks
}

fn source_priority_rank(source: &str) -> u8 {
    if source == "project" {
        4
    } else if source == "user" {
        3
    } else if source.starts_with("package:") {
        2
    } else {
        1
    }
}

fn dedup_strings(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TopicMockEmbedder;

    impl EmbeddingProvider for TopicMockEmbedder {
        fn model_id(&self) -> &str {
            "topic-mock-v1"
        }

        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|text| {
                    let low = text.to_lowercase();
                    let db = if low.contains("postgres")
                        || low.contains("deadlock")
                        || low.contains("transaction")
                    {
                        1.0
                    } else {
                        0.0
                    };
                    let net = if low.contains("socket") || low.contains("port") {
                        1.0
                    } else {
                        0.0
                    };
                    vec![db, net, 0.05]
                })
                .collect())
        }
    }

    fn write_note(project: &Path, filename: &str, content: &str) {
        let dir = project.join(".lbc/knowledge");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(filename), content).unwrap();
    }

    #[test]
    fn build_context_ranks_exact_project_match_and_writes_incremental_cache() {
        let dir = tempfile::tempdir().unwrap();
        write_note(
            dir.path(),
            "borrow.md",
            "---\nid: rust-borrow-local\ntitle: Project E0308 String Borrow\nkind: troubleshooting\nerror_code: E0308\nlanguage: Rust\nverification_status: recorded-check\n---\n## Problem\nCompiler reports E0308 when passing String to &str.\n\n## Solution\nBorrow the String with `&value` instead of cloning.\n",
        );

        let first = build_context(
            dir.path(),
            ContextRequest {
                query: "E0308 String to &str",
                language: "en",
                scope: RetrievalScope::Project,
                cache: CacheOptions::default(),
                pack: PackOptions {
                    include_trace: true,
                    ..PackOptions::default()
                },
                embedder: None,
                expand_graph: false,
                include_pinned: false,
                collection: None,
                kind: None,
                include_expired: false,
            },
        )
        .unwrap();

        assert_eq!(first.status, "ok");
        assert!(!first.chunks.is_empty());
        assert_eq!(first.chunks[0].source_id, "project:rust-borrow-local");
        let trace1 = first.trace.unwrap();
        assert!(trace1.cache.persistent_cache);
        assert_eq!(trace1.cache.status, "rebuilt");

        // Second call hits persistent cache cleanly.
        let second = build_context(
            dir.path(),
            ContextRequest {
                query: "E0308",
                language: "en",
                scope: RetrievalScope::Project,
                cache: CacheOptions::default(),
                pack: PackOptions {
                    include_trace: true,
                    ..PackOptions::default()
                },
                embedder: None,
                expand_graph: false,
                include_pinned: false,
                collection: None,
                kind: None,
                include_expired: false,
            },
        )
        .unwrap();
        let trace2 = second.trace.unwrap();
        assert_eq!(trace2.cache.status, "hit");
        assert_eq!(trace2.cache.rechunked_docs, 0);
    }

    #[test]
    fn pluggable_embedding_provider_contributes_to_rrf_when_supplied() {
        let dir = tempfile::tempdir().unwrap();
        write_note(
            dir.path(),
            "pg.md",
            "---\nid: pg-tx\ntitle: Transaction Ordering\n---\n## Fix\nLock Postgres rows in deterministic primary-key order to prevent transaction stalls.\n",
        );
        write_note(
            dir.path(),
            "net.md",
            "---\nid: net-port\ntitle: Socket Binding\n---\n## Fix\nBind the socket to an ephemeral port in tests.\n",
        );

        let embedder = TopicMockEmbedder;
        let pack = build_context(
            dir.path(),
            ContextRequest {
                query: "postgres deadlock transaction",
                language: "en",
                scope: RetrievalScope::Project,
                cache: CacheOptions {
                    allow_disk: false,
                    ..CacheOptions::default()
                },
                pack: PackOptions {
                    include_trace: true,
                    ..PackOptions::default()
                },
                embedder: Some(&embedder),
                expand_graph: false,
                include_pinned: false,
                collection: None,
                kind: None,
                include_expired: false,
            },
        )
        .unwrap();

        assert_eq!(pack.status, "ok");
        assert_eq!(pack.chunks[0].source_id, "project:pg-tx");
        let trace = pack.trace.unwrap();
        let pg_decision = trace
            .decisions
            .iter()
            .find(|d| d.source_id == "project:pg-tx")
            .unwrap();
        assert!(pg_decision.signals.vector_score.unwrap() > 0.9);
    }

    #[test]
    fn unrelated_query_abstains_in_build_context() {
        let dir = tempfile::tempdir().unwrap();
        write_note(
            dir.path(),
            "borrow.md",
            "---\nid: rust-borrow-local\ntitle: Rust E0308\nerror_code: E0308\n---\n## Solution\nBorrow with &value.\n",
        );

        let pack = build_context(
            dir.path(),
            ContextRequest {
                query: "xylophone nebula recipe",
                language: "en",
                scope: RetrievalScope::Project,
                cache: CacheOptions {
                    allow_disk: false,
                    ..CacheOptions::default()
                },
                pack: PackOptions {
                    include_trace: true,
                    ..PackOptions::default()
                },
                embedder: None,
                expand_graph: false,
                include_pinned: false,
                collection: None,
                kind: None,
                include_expired: false,
            },
        )
        .unwrap();

        assert_eq!(pack.status, "no_match");
        assert!(pack.chunks.is_empty());
    }
}
