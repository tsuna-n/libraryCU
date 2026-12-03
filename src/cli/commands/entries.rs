use std::{
    io::{self, Read},
    path::Path,
};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::{
    cli::args::{AddArgs, EditArgs, IndexArgs, InspectArgs, ListArgs},
    knowledge,
};

const MAX_INPUT_BYTES: u64 = 256 * 1024;

pub fn add(args: AddArgs) -> Result<()> {
    let body = read_input(args.file.as_deref(), args.stdin)?;
    let has_extended_metadata = args.tier.is_some()
        || args.collection.is_some()
        || args.pinned
        || args.supersedes.is_some()
        || args.expires_in_days.is_some()
        || !args.tags.is_empty()
        || !args.references.is_empty()
        || args.language.is_some()
        || args.tool.is_some()
        || args.framework.is_some()
        || args.error_code.is_some();

    let entry = if has_extended_metadata {
        let expires_at_unix = args.expires_in_days.map(|days| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
                .saturating_add(days.saturating_mul(86_400))
        });
        let metadata = knowledge::KnowledgeMetadata {
            memory_tier: args.tier.clone(),
            collection: args.collection.clone(),
            pinned: args.pinned,
            supersedes: args.supersedes.clone(),
            expires_at_unix,
            tags: args.tags.clone(),
            references: args.references.clone(),
            language: args.language.clone(),
            tool: args.tool.clone(),
            framework: args.framework.clone(),
            error_code: args.error_code.clone(),
            source_origin: Some("cli".to_owned()),
            ..knowledge::KnowledgeMetadata::default()
        };
        knowledge::storage::add_entry_with_metadata(
            knowledge::AddEntry {
                id: args.id.as_deref(),
                title: &args.title,
                kind: &args.kind,
                body: &body,
                project: args.project.as_deref(),
                overrides: None,
            },
            metadata,
        )?
    } else {
        knowledge::add_entry(knowledge::AddEntry {
            id: args.id.as_deref(),
            title: &args.title,
            kind: &args.kind,
            body: &body,
            project: args.project.as_deref(),
            overrides: None,
        })?
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entry)?);
    } else {
        println!(
            "Added {}\n  Title: {}\n  Kind: {}\n  Stored at: {}",
            entry.source_id, entry.title, entry.kind, entry.path
        );
    }
    Ok(())
}

pub fn list(args: ListArgs) -> Result<()> {
    let root = crate::scanner::find_project_root(&args.project)?;
    let scope = if args.project_only {
        knowledge::retrieval::RetrievalScope::Project
    } else {
        knowledge::retrieval::RetrievalScope::All
    };
    let report = knowledge::loader::load_all_documents_with_scope(&root, scope)?;
    let documents: Vec<_> = report
        .documents
        .iter()
        .filter(|document| document.effective)
        .filter(|document| {
            args.kind
                .as_deref()
                .is_none_or(|kind| document.kind.eq_ignore_ascii_case(kind))
        })
        .filter(|document| {
            args.collection.as_deref().is_none_or(|col| {
                document
                    .metadata
                    .collection
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(col))
            })
        })
        .filter(|document| !args.pinned || document.metadata.pinned)
        .take(args.limit.map_or(usize::MAX, |limit| limit.get()))
        .collect();
    let entries: Vec<_> = documents
        .iter()
        .map(|document| EntrySummary {
            source_id: &document.source_id,
            id: &document.metadata.id,
            title: &document.title,
            kind: &document.kind,
            source: &document.source,
            source_locator: &document.path,
            verification_status: &document.verification_status,
            overrides: document.metadata.overrides.as_deref(),
            collection: document.metadata.collection.as_deref(),
            memory_tier: document.metadata.memory_tier.as_deref(),
            pinned: document.metadata.pinned,
        })
        .collect();
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        println!("libraryCube entries\n");
        for entry in documents {
            let mut flags = String::new();
            if entry.metadata.pinned {
                flags.push_str("; pinned");
            }
            if let Some(col) = entry.metadata.collection.as_deref() {
                flags.push_str(&format!("; collection:{col}"));
            }
            println!(
                "{}\n  {} [{}; {}{flags}]\n  {}",
                entry.source_id, entry.title, entry.kind, entry.verification_status, entry.path
            );
            if let Some(target) = &entry.metadata.overrides {
                println!("  Overrides: {target}");
            }
            if let Some(target) = &entry.metadata.supersedes {
                println!("  Supersedes: {target}");
            }
        }
    }
    if !report.invalid.is_empty() {
        crate::output::warning(&format!(
            "{} invalid knowledge document(s); run `lbc index` for details",
            report.invalid.len()
        ));
    }
    Ok(())
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Serialize)]
struct EntrySummary<'a> {
    source_id: &'a str,
    id: &'a str,
    title: &'a str,
    kind: &'a str,
    source: &'a str,
    source_locator: &'a str,
    verification_status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    overrides: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collection: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_tier: Option<&'a str>,
    #[serde(skip_serializing_if = "is_false")]
    pinned: bool,
}

pub fn inspect(args: InspectArgs) -> Result<()> {
    let root = crate::scanner::find_project_root(&args.project)?;
    let entry = knowledge::inspect_entry(&args.source_id, &root)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entry)?);
    } else {
        println!(
            "{}\nTitle: {}\nKind: {}\nSource: {}\nLocator: {}\nVerification status: {}\nWritable: {}\nEffective: {}\n\n{}",
            entry.source_id,
            entry.title,
            entry.kind,
            entry.source,
            entry.path,
            entry.verification_status,
            entry.writable,
            entry.effective,
            entry.body
        );
    }
    Ok(())
}

pub fn edit(args: EditArgs) -> Result<()> {
    let root = crate::scanner::find_project_root(&args.project)?;
    let replacement = args.file.as_deref().map(read_file).transpose()?;
    let entry = knowledge::edit_entry(knowledge::EditEntry {
        reference: &args.source_id,
        replacement: replacement.as_deref(),
        project: &root,
        create_override: args.r#override,
    })?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entry)?);
    } else {
        println!("Updated {}\n  {}", entry.source_id, entry.path);
    }
    Ok(())
}

#[derive(Serialize)]
struct IndexReport<'a> {
    status: &'static str,
    documents: usize,
    effective_documents: usize,
    invalid_documents: usize,
    invalid: &'a [knowledge::InvalidDocument],
    persistent_cache: bool,
    chunks: usize,
    total_tokens: usize,
    avg_chunk_tokens: usize,
    cache: knowledge::rag::CacheStats,
}

pub fn index(args: IndexArgs) -> Result<()> {
    let root = crate::scanner::find_project_root(&args.project)?;
    let mut report = knowledge::load_all_documents(&root)?;
    for invalid in &mut report.invalid {
        invalid.path = crate::security::redact_sensitive(&invalid.path);
        invalid.error = crate::security::redact_sensitive(&invalid.error);
    }
    let effective_docs: Vec<_> = report
        .documents
        .iter()
        .filter(|document| document.effective)
        .cloned()
        .collect();
    let synced = knowledge::rag::sync_chunks(
        &root,
        &effective_docs,
        knowledge::rag::ChunkConfig::default(),
        None,
        knowledge::rag::CacheOptions {
            allow_disk: !args.no_cache,
            force_rebuild: args.rebuild,
            create_dir_if_missing: args.rebuild,
        },
    )?;
    let chunk_count = synced.chunks.len();
    let total_tokens: usize = synced.chunks.iter().map(|c| c.token_estimate).sum();
    let avg_chunk_tokens = total_tokens.checked_div(chunk_count).unwrap_or(0);
    let persistent_cache = synced.stats.persistent_cache;

    let output = IndexReport {
        status: if report.invalid.is_empty() {
            "valid"
        } else {
            "invalid_documents_found"
        },
        documents: report.documents.len(),
        effective_documents: effective_docs.len(),
        invalid_documents: report.invalid.len(),
        invalid: &report.invalid,
        persistent_cache,
        chunks: chunk_count,
        total_tokens,
        avg_chunk_tokens,
        cache: synced.stats,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        let state_summary = if output.persistent_cache {
            format!("incremental cache ({})", output.cache.status)
        } else {
            "rebuilt in memory (no persistent cache)".to_owned()
        };
        println!(
            "Knowledge index\n  Documents: {}\n  Effective: {}\n  Invalid: {}\n  Chunks: {}\n  Retrieval state: {}",
            output.documents,
            output.effective_documents,
            output.invalid_documents,
            output.chunks,
            state_summary
        );
        if args.stats {
            println!(
                "  Tokens: {} total (avg ~{} per chunk)\n  Cache sync: {} cached, {} rechunked, {} pruned",
                output.total_tokens,
                output.avg_chunk_tokens,
                output.cache.cached_docs,
                output.cache.rechunked_docs,
                output.cache.pruned_docs
            );
            if let Some(path) = &output.cache.cache_path {
                let bytes = output.cache.cache_bytes.unwrap_or(0);
                println!("  Cache file: {path} ({bytes} bytes)");
            }
        }
        for invalid in output.invalid {
            eprintln!(
                "lbc: invalid knowledge document {}\n  {}",
                invalid.path, invalid.error
            );
        }
    }
    if report.invalid.is_empty() {
        Ok(())
    } else {
        bail!(
            "knowledge validation found {} invalid document(s)",
            report.invalid.len()
        )
    }
}

fn read_input(file: Option<&Path>, stdin: bool) -> Result<String> {
    if let Some(file) = file {
        return read_file(file);
    }
    if stdin {
        let mut value = String::new();
        io::stdin()
            .lock()
            .take(MAX_INPUT_BYTES + 1)
            .read_to_string(&mut value)?;
        if value.len() as u64 > MAX_INPUT_BYTES {
            bail!("input is larger than 256 KB");
        }
        return Ok(value);
    }
    bail!("provide --file or --stdin")
}
fn read_file(path: &Path) -> Result<String> {
    crate::security::files::read_text(path, MAX_INPUT_BYTES)
}
