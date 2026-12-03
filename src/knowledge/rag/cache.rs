//! Versioned, rebuildable incremental chunk cache stored under
//! `<project>/.lbc/cache/rag-index-v1.json`.
//!
//! Canonical Markdown + YAML remains the sole source of truth. Any missing,
//! corrupt, oversized, or schema-mismatched cache file is safely discarded and
//! rebuilt. Read-only or uninitialized directories degrade cleanly to in-memory
//! chunking without mutating the workspace.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    knowledge::document::KnowledgeDocument,
    security::{files, git, permissions, storage},
};

use super::{
    chunker::{Chunk, ChunkConfig, chunk_document},
    embeddings::EmbeddingProvider,
};

pub const CACHE_SCHEMA_VERSION: u32 = 1;
pub const CHUNKER_VERSION: u32 = 1;
pub const CACHE_RELATIVE_PATH: &str = ".lbc/cache/rag-index-v1.json";
const LOCK_RELATIVE_PATH: &str = ".lbc/cache/rag-index-v1.lock";
const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheOptions {
    pub allow_disk: bool,
    pub force_rebuild: bool,
    pub create_dir_if_missing: bool,
}

impl Default for CacheOptions {
    fn default() -> Self {
        Self {
            allow_disk: true,
            force_rebuild: false,
            create_dir_if_missing: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    pub status: String,
    pub persistent_cache: bool,
    pub cached_docs: usize,
    pub rechunked_docs: usize,
    pub pruned_docs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct SyncedChunks {
    pub chunks: Vec<Chunk>,
    pub stats: CacheStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RagCacheFile {
    schema_version: u32,
    chunker_version: u32,
    chunk_target_tokens: usize,
    chunk_max_tokens: usize,
    chunk_overlap_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    embedding_model: Option<String>,
    entries: BTreeMap<String, CachedDocument>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedDocument {
    content_sha256: String,
    chunks: Vec<Chunk>,
}

/// Deterministic SHA-256 fingerprint of a document's retrieval-relevant fields.
pub fn document_content_hash(doc: &KnowledgeDocument) -> String {
    let mut hasher = Sha256::new();
    let mut push_field = |tag: &str, value: &str| {
        hasher.update(tag.as_bytes());
        hasher.update(b":");
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
        hasher.update(b"\n");
    };

    push_field("source_id", &doc.source_id);
    push_field("title", &doc.title);
    push_field("kind", &doc.kind);
    push_field("verification", &doc.verification_status);
    if let Some(code) = doc.metadata.error_code.as_deref() {
        push_field("error_code", code);
    }
    if let Some(lang) = doc.metadata.language.as_deref() {
        push_field("language", lang);
    }
    if let Some(tool) = doc.metadata.tool.as_deref() {
        push_field("tool", tool);
    }
    if let Some(fw) = doc.metadata.framework.as_deref() {
        push_field("framework", fw);
    }
    if let Some(cat) = doc.metadata.category.as_deref() {
        push_field("category", cat);
    }
    if let Some(title_th) = doc.metadata.title_th.as_deref() {
        push_field("title_th", title_th);
    }
    if let Some(tier) = doc.metadata.memory_tier.as_deref() {
        push_field("memory_tier", tier);
    }
    if let Some(collection) = doc.metadata.collection.as_deref() {
        push_field("collection", collection);
    }
    if doc.metadata.pinned {
        push_field("pinned", "true");
    }
    if let Some(supersedes) = doc.metadata.supersedes.as_deref() {
        push_field("supersedes", supersedes);
    }
    if let Some(expires) = doc.metadata.expires_at_unix {
        push_field("expires_at_unix", &expires.to_string());
    }
    for tag in &doc.metadata.tags {
        push_field("tag", tag);
    }
    for kw in &doc.metadata.keywords {
        push_field("keyword", kw);
    }
    push_field("body", &doc.body);

    let digest = hasher.finalize();
    hex_encode(&digest)
}

pub fn sync_chunks(
    project_root: &Path,
    documents: &[KnowledgeDocument],
    config: ChunkConfig,
    embedder: Option<&dyn EmbeddingProvider>,
    options: CacheOptions,
) -> Result<SyncedChunks> {
    if !options.allow_disk {
        return build_in_memory(documents, config, embedder);
    }

    let lbc_dir = project_root.join(".lbc");
    if !lbc_dir.exists() && !options.create_dir_if_missing {
        return build_in_memory(documents, config, embedder);
    }

    let cache_dir = lbc_dir.join("cache");
    let cache_path = project_root.join(CACHE_RELATIVE_PATH);
    let lock_path = project_root.join(LOCK_RELATIVE_PATH);

    if options.create_dir_if_missing {
        prepare_cache_dir_strict(project_root, &lbc_dir, &cache_dir, &cache_path, &lock_path)?;
    } else if prepare_cache_dir_best_effort(&lbc_dir, &cache_dir, &cache_path, &lock_path).is_err()
    {
        return build_in_memory(documents, config, embedder);
    }

    let requested_model = embedder.map(|provider| provider.model_id().to_owned());
    let (existing_entries, cache_existed, mut was_rebuilt) = if options.force_rebuild {
        (BTreeMap::new(), cache_path.exists(), true)
    } else {
        load_compatible_cache(&cache_path, config, requested_model.as_deref())
    };

    let mut next_entries = BTreeMap::new();
    let mut all_chunks = Vec::new();
    let mut active_ids = HashSet::with_capacity(documents.len());
    let mut cached_docs = 0usize;
    let mut rechunked_docs = 0usize;

    for doc in documents {
        active_ids.insert(doc.source_id.as_str());
        let hash = document_content_hash(doc);
        let reusable = existing_entries.get(&doc.source_id).filter(|entry| {
            entry.content_sha256 == hash
                && (embedder.is_none() || entry.chunks.iter().all(|c| c.embedding.is_some()))
        });

        let chunks = if let Some(entry) = reusable {
            cached_docs += 1;
            entry.chunks.clone()
        } else {
            rechunked_docs += 1;
            let mut produced = chunk_document(doc, config);
            attach_embeddings(&mut produced, embedder)?;
            produced
        };

        all_chunks.extend(chunks.iter().cloned());
        next_entries.insert(
            doc.source_id.clone(),
            CachedDocument {
                content_sha256: hash,
                chunks,
            },
        );
    }

    let pruned_docs = existing_entries
        .keys()
        .filter(|id| !active_ids.contains(id.as_str()))
        .count();

    let needs_write = rechunked_docs > 0
        || pruned_docs > 0
        || was_rebuilt
        || options.force_rebuild
        || !cache_existed;

    let mut cache_bytes = fs::metadata(&cache_path).ok().map(|meta| meta.len());

    if needs_write {
        let file = RagCacheFile {
            schema_version: CACHE_SCHEMA_VERSION,
            chunker_version: CHUNKER_VERSION,
            chunk_target_tokens: config.target_tokens,
            chunk_max_tokens: config.max_tokens,
            chunk_overlap_tokens: config.overlap_tokens,
            embedding_model: requested_model,
            entries: next_entries,
        };
        let write_result = persist_cache(&lock_path, &cache_path, &file);
        match write_result {
            Ok(bytes_written) => {
                cache_bytes = Some(bytes_written);
            }
            Err(error) => {
                if options.create_dir_if_missing {
                    return Err(error);
                }
                return Ok(SyncedChunks {
                    chunks: all_chunks,
                    stats: CacheStats {
                        status: "in_memory".to_owned(),
                        persistent_cache: false,
                        cached_docs,
                        rechunked_docs,
                        pruned_docs,
                        cache_path: None,
                        cache_bytes: None,
                    },
                });
            }
        }
    }

    if !cache_existed || options.force_rebuild {
        was_rebuilt = true;
    }

    let status = if was_rebuilt {
        "rebuilt"
    } else if rechunked_docs == 0 && pruned_docs == 0 {
        "hit"
    } else {
        "updated"
    };

    Ok(SyncedChunks {
        chunks: all_chunks,
        stats: CacheStats {
            status: status.to_owned(),
            persistent_cache: true,
            cached_docs,
            rechunked_docs,
            pruned_docs,
            cache_path: Some(cache_path.display().to_string()),
            cache_bytes,
        },
    })
}

fn build_in_memory(
    documents: &[KnowledgeDocument],
    config: ChunkConfig,
    embedder: Option<&dyn EmbeddingProvider>,
) -> Result<SyncedChunks> {
    let mut chunks = Vec::new();
    for doc in documents {
        let mut produced = chunk_document(doc, config);
        attach_embeddings(&mut produced, embedder)?;
        chunks.extend(produced);
    }
    Ok(SyncedChunks {
        chunks,
        stats: CacheStats {
            status: "in_memory".to_owned(),
            persistent_cache: false,
            cached_docs: 0,
            rechunked_docs: documents.len(),
            pruned_docs: 0,
            cache_path: None,
            cache_bytes: None,
        },
    })
}

fn attach_embeddings(chunks: &mut [Chunk], embedder: Option<&dyn EmbeddingProvider>) -> Result<()> {
    let Some(provider) = embedder else {
        return Ok(());
    };
    if chunks.is_empty() {
        return Ok(());
    }
    let texts: Vec<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
    let vectors = provider.embed(&texts)?;
    if vectors.len() != chunks.len() {
        bail!(
            "embedding provider {} returned {} vectors for {} chunks",
            provider.model_id(),
            vectors.len(),
            chunks.len()
        );
    }
    for (chunk, vector) in chunks.iter_mut().zip(vectors) {
        chunk.embedding = Some(vector);
    }
    Ok(())
}

fn prepare_cache_dir_strict(
    project_root: &Path,
    lbc_dir: &Path,
    cache_dir: &Path,
    cache_path: &Path,
    lock_path: &Path,
) -> Result<()> {
    files::reject_symlinks(lbc_dir)?;
    git::ensure_gitignore(project_root)?;
    files::reject_symlinks(cache_dir)?;
    permissions::validate_directory(lbc_dir)?;
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("failed to create cache directory {}", cache_dir.display()))?;
    files::reject_symlinks(cache_dir)?;
    permissions::validate_directory(cache_dir)?;
    files::reject_symlinks(cache_path)?;
    files::reject_symlinks(lock_path)?;
    Ok(())
}

fn prepare_cache_dir_best_effort(
    lbc_dir: &Path,
    cache_dir: &Path,
    cache_path: &Path,
    lock_path: &Path,
) -> Result<()> {
    files::reject_symlinks(lbc_dir)?;
    permissions::validate_directory(lbc_dir)?;
    files::reject_symlinks(cache_dir)?;
    if !cache_dir.exists() {
        fs::create_dir_all(cache_dir)?;
    }
    files::reject_symlinks(cache_dir)?;
    permissions::validate_directory(cache_dir)?;
    files::reject_symlinks(cache_path)?;
    files::reject_symlinks(lock_path)?;
    Ok(())
}

fn load_compatible_cache(
    cache_path: &Path,
    config: ChunkConfig,
    requested_model: Option<&str>,
) -> (BTreeMap<String, CachedDocument>, bool, bool) {
    let existed = cache_path.exists();
    if !existed {
        return (BTreeMap::new(), false, true);
    }
    let Ok(raw) = files::read_text(cache_path, MAX_CACHE_BYTES) else {
        return (BTreeMap::new(), true, true);
    };
    let Ok(parsed) = serde_json::from_str::<RagCacheFile>(&raw) else {
        return (BTreeMap::new(), true, true);
    };
    let config_matches = parsed.schema_version == CACHE_SCHEMA_VERSION
        && parsed.chunker_version == CHUNKER_VERSION
        && parsed.chunk_target_tokens == config.target_tokens
        && parsed.chunk_max_tokens == config.max_tokens
        && parsed.chunk_overlap_tokens == config.overlap_tokens;
    let model_matches = match requested_model {
        None => parsed.embedding_model.is_none(),
        Some(model) => parsed.embedding_model.as_deref() == Some(model),
    };
    if !config_matches || !model_matches {
        return (BTreeMap::new(), true, true);
    }
    (parsed.entries, true, false)
}

fn persist_cache(lock_path: &Path, cache_path: &Path, file: &RagCacheFile) -> Result<u64> {
    let _lock = storage::lock_exclusive(lock_path)?;
    let bytes = serde_json::to_vec(file).context("failed to serialize RAG cache")?;
    storage::atomic_replace(cache_path, &bytes, true)
        .with_context(|| format!("failed to write RAG cache at {}", cache_path.display()))?;
    Ok(bytes.len() as u64)
}

pub fn cache_path_for(project_root: &Path) -> PathBuf {
    project_root.join(CACHE_RELATIVE_PATH)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::loader::parse_document_for_source;

    fn make_doc(id: &str, body: &str) -> KnowledgeDocument {
        let raw = format!("---\nid: {id}\ntitle: Title {id}\n---\n{body}");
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
    fn uninitialized_project_runs_in_memory_without_creating_dot_lbc() {
        let dir = tempfile::tempdir().unwrap();
        let docs = vec![make_doc("one", "## Problem\nMismatch error.")];
        let synced = sync_chunks(
            dir.path(),
            &docs,
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert!(!synced.stats.persistent_cache);
        assert_eq!(synced.stats.status, "in_memory");
        assert_eq!(synced.chunks.len(), 1);
        assert!(!dir.path().join(".lbc").exists());
    }

    #[test]
    fn incremental_sync_hits_updates_and_prunes_accurately() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".lbc")).unwrap();

        let doc_a = make_doc("alpha", "## Problem\nAlpha issue.");
        let doc_b = make_doc("beta", "## Problem\nBeta issue.");

        // 1. Initial build
        let first = sync_chunks(
            dir.path(),
            &[doc_a.clone(), doc_b.clone()],
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert!(first.stats.persistent_cache);
        assert_eq!(first.stats.status, "rebuilt");
        assert_eq!(first.stats.rechunked_docs, 2);
        assert_eq!(first.stats.cached_docs, 0);
        assert!(cache_path_for(dir.path()).exists());

        // 2. Unchanged -> cache hit
        let second = sync_chunks(
            dir.path(),
            &[doc_a.clone(), doc_b.clone()],
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert_eq!(second.stats.status, "hit");
        assert_eq!(second.stats.cached_docs, 2);
        assert_eq!(second.stats.rechunked_docs, 0);

        // 3. Edit one doc -> only that doc rechunked
        let doc_b_v2 = make_doc("beta", "## Problem\nBeta updated solution.");
        let third = sync_chunks(
            dir.path(),
            &[doc_a.clone(), doc_b_v2],
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert_eq!(third.stats.status, "updated");
        assert_eq!(third.stats.cached_docs, 1);
        assert_eq!(third.stats.rechunked_docs, 1);
        assert_eq!(third.stats.pruned_docs, 0);

        // 4. Delete one doc -> pruned cleanly
        let fourth = sync_chunks(
            dir.path(),
            &[doc_a],
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert_eq!(fourth.stats.status, "updated");
        assert_eq!(fourth.stats.cached_docs, 1);
        assert_eq!(fourth.stats.rechunked_docs, 0);
        assert_eq!(fourth.stats.pruned_docs, 1);
    }

    #[test]
    fn corrupt_cache_file_recovers_by_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let cache_file = cache_path_for(dir.path());
        fs::create_dir_all(cache_file.parent().unwrap()).unwrap();
        fs::write(&cache_file, "{not valid json!!!").unwrap();

        let docs = vec![make_doc("alpha", "## Fix\nUse borrowing.")];
        let synced = sync_chunks(
            dir.path(),
            &docs,
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert!(synced.stats.persistent_cache);
        assert_eq!(synced.stats.status, "rebuilt");
        assert_eq!(synced.chunks.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cache_falls_back_to_in_memory_without_following() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.json");
        fs::write(&outside, "secret-outside").unwrap();
        let cache_dir = dir.path().join(".lbc/cache");
        fs::create_dir_all(&cache_dir).unwrap();
        symlink(&outside, cache_path_for(dir.path())).unwrap();

        let docs = vec![make_doc("alpha", "## Fix\nUse borrowing.")];
        let synced = sync_chunks(
            dir.path(),
            &docs,
            ChunkConfig::default(),
            None,
            CacheOptions::default(),
        )
        .unwrap();
        assert!(!synced.stats.persistent_cache);
        assert_eq!(synced.stats.status, "in_memory");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "secret-outside");
    }

    #[test]
    fn explicit_rebuild_initializes_gitignore_and_cache_dir() {
        let dir = tempfile::tempdir().unwrap();
        let docs = vec![make_doc("alpha", "## Fix\nBorrow with &value.")];
        let synced = sync_chunks(
            dir.path(),
            &docs,
            ChunkConfig::default(),
            None,
            CacheOptions {
                allow_disk: true,
                force_rebuild: true,
                create_dir_if_missing: true,
            },
        )
        .unwrap();
        assert!(synced.stats.persistent_cache);
        assert_eq!(synced.stats.status, "rebuilt");
        assert!(dir.path().join(".lbc/.gitignore").exists());
        assert!(cache_path_for(dir.path()).exists());
    }
}
