//! Multi-source local data ingestion into canonical `.lbc/knowledge/` Markdown.
//!
//! Supports Markdown files, directory trees (docs/ADRs/runbooks), and JSON/JSONL
//! datasets with deterministic IDs, collection tagging, secret redaction,
//! `--dry-run`, and safe `--update` that never overwrites hand-authored notes.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::{
    knowledge::{
        document::{KnowledgeMetadata, VALID_KINDS, is_valid_kind},
        loader::{parse_document_for_source, validate_id},
        storage,
    },
    security::{files, redact_sensitive},
};

const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NOTE_BODY_BYTES: usize = 200 * 1024;

#[derive(Debug, Clone)]
pub struct IngestOptions<'a> {
    pub source: &'a Path,
    pub project: &'a Path,
    pub collection: &'a str,
    pub default_kind: &'a str,
    pub memory_tier: Option<&'a str>,
    pub update: bool,
    pub dry_run: bool,
    pub max_items: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestAction {
    Created,
    Updated,
    Unchanged,
    SkippedConflict,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct IngestItemReport {
    pub id: String,
    pub source_id: String,
    pub title: String,
    pub origin: String,
    pub action: IngestAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IngestReport {
    pub dry_run: bool,
    pub collection: String,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped_conflicts: usize,
    pub errors: usize,
    pub items: Vec<IngestItemReport>,
}

struct PreparedRecord {
    id: String,
    title: String,
    kind: String,
    body: String,
    metadata: KnowledgeMetadata,
    origin: String,
}

#[derive(Deserialize)]
struct JsonIngestRecord {
    id: Option<String>,
    title: String,
    #[serde(alias = "content")]
    body: String,
    kind: Option<String>,
    collection: Option<String>,
    memory_tier: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    references: Vec<String>,
    supersedes: Option<String>,
    language: Option<String>,
    tool: Option<String>,
    framework: Option<String>,
    error_code: Option<String>,
}

pub fn ingest(options: IngestOptions<'_>) -> Result<IngestReport> {
    if !is_valid_kind(options.default_kind) {
        bail!("kind must be one of: {}", VALID_KINDS.join(", "));
    }
    let collection = sanitize_slug(options.collection);
    if collection.is_empty() {
        bail!("collection name must contain at least one alphanumeric character");
    }

    let project_root = crate::scanner::find_project_root(options.project)?;
    files::reject_symlinks(options.source)?;
    let meta = fs::symlink_metadata(options.source)
        .with_context(|| format!("source path does not exist: {}", options.source.display()))?;
    if meta.file_type().is_symlink() {
        bail!(
            "refusing to ingest symlinked source {}",
            options.source.display()
        );
    }

    let mut prepared = Vec::new();
    let mut pre_errors = Vec::new();

    if meta.is_dir() {
        collect_markdown_dir(
            options.source,
            &collection,
            options.default_kind,
            options.memory_tier,
            options.max_items,
            &mut prepared,
            &mut pre_errors,
        )?;
    } else if meta.is_file() {
        let ext = options
            .source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "jsonl" => collect_jsonl(
                options.source,
                &collection,
                options.default_kind,
                options.memory_tier,
                options.max_items,
                &mut prepared,
                &mut pre_errors,
            )?,
            "json" => collect_json_array(
                options.source,
                &collection,
                options.default_kind,
                options.memory_tier,
                options.max_items,
                &mut prepared,
                &mut pre_errors,
            )?,
            "md" | "markdown" | "txt" => collect_single_markdown(
                options.source,
                options
                    .source
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("document.md"),
                &collection,
                options.default_kind,
                options.memory_tier,
                &mut prepared,
                &mut pre_errors,
            ),
            _ => bail!(
                "unsupported source file extension .{ext}; use .md, .markdown, .jsonl, .json, or a directory"
            ),
        }
    } else {
        bail!("source must be a regular file or directory");
    }

    let mut items = pre_errors;
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut unchanged = 0usize;
    let mut skipped_conflicts = 0usize;
    let mut errors = items.len();

    let knowledge_dir = project_root.join(".lbc/knowledge");

    for record in prepared {
        let target = knowledge_dir.join(format!("{}.md", record.id));
        let source_id = format!("project:{}", record.id);

        if target.exists() {
            let existing = files::read_text(&target, MAX_SOURCE_BYTES)
                .ok()
                .and_then(|raw| {
                    parse_document_for_source(
                        &format!("{}.md", record.id),
                        &raw,
                        "project",
                        &target.display().to_string(),
                        true,
                    )
                    .ok()
                });

            let is_ingested_origin = existing.as_ref().is_some_and(|doc| {
                doc.metadata
                    .source_origin
                    .as_deref()
                    .is_some_and(|o| o.starts_with("ingest:"))
            });

            if !is_ingested_origin {
                skipped_conflicts += 1;
                items.push(IngestItemReport {
                    id: record.id,
                    source_id,
                    title: record.title,
                    origin: record.origin,
                    action: IngestAction::SkippedConflict,
                    detail: Some(
                        "existing manual note with same ID was preserved untouched".to_owned(),
                    ),
                });
                continue;
            }

            if let Some(prev) = existing
                && prev.title.trim() == record.title.trim()
                && prev.body.trim() == record.body.trim()
                && prev.kind == record.kind
                && prev.metadata.collection == record.metadata.collection
            {
                unchanged += 1;
                items.push(IngestItemReport {
                    id: record.id,
                    source_id,
                    title: record.title,
                    origin: record.origin,
                    action: IngestAction::Unchanged,
                    detail: None,
                });
                continue;
            }

            if !options.update {
                skipped_conflicts += 1;
                items.push(IngestItemReport {
                    id: record.id,
                    source_id,
                    title: record.title,
                    origin: record.origin,
                    action: IngestAction::SkippedConflict,
                    detail: Some("changed source exists; pass --update to refresh it".to_owned()),
                });
                continue;
            }

            if options.dry_run {
                updated += 1;
                items.push(IngestItemReport {
                    id: record.id,
                    source_id,
                    title: record.title,
                    origin: record.origin,
                    action: IngestAction::Updated,
                    detail: Some("dry-run".to_owned()),
                });
                continue;
            }

            match storage::upsert_project_entry(
                &record.id,
                &record.title,
                &record.kind,
                &record.body,
                record.metadata,
                &project_root,
            ) {
                Ok((doc, _)) => {
                    updated += 1;
                    items.push(IngestItemReport {
                        id: record.id,
                        source_id: doc.source_id,
                        title: doc.title,
                        origin: record.origin,
                        action: IngestAction::Updated,
                        detail: None,
                    });
                }
                Err(err) => {
                    errors += 1;
                    items.push(IngestItemReport {
                        id: record.id,
                        source_id,
                        title: record.title,
                        origin: record.origin,
                        action: IngestAction::Error,
                        detail: Some(redact_sensitive(&err.to_string())),
                    });
                }
            }
        } else {
            if options.dry_run {
                created += 1;
                items.push(IngestItemReport {
                    id: record.id,
                    source_id,
                    title: record.title,
                    origin: record.origin,
                    action: IngestAction::Created,
                    detail: Some("dry-run".to_owned()),
                });
                continue;
            }

            match storage::upsert_project_entry(
                &record.id,
                &record.title,
                &record.kind,
                &record.body,
                record.metadata,
                &project_root,
            ) {
                Ok((doc, _)) => {
                    created += 1;
                    items.push(IngestItemReport {
                        id: record.id,
                        source_id: doc.source_id,
                        title: doc.title,
                        origin: record.origin,
                        action: IngestAction::Created,
                        detail: None,
                    });
                }
                Err(err) => {
                    errors += 1;
                    items.push(IngestItemReport {
                        id: record.id,
                        source_id,
                        title: record.title,
                        origin: record.origin,
                        action: IngestAction::Error,
                        detail: Some(redact_sensitive(&err.to_string())),
                    });
                }
            }
        }
    }

    Ok(IngestReport {
        dry_run: options.dry_run,
        collection,
        created,
        updated,
        unchanged,
        skipped_conflicts,
        errors,
        items,
    })
}

fn collect_markdown_dir(
    root: &Path,
    collection: &str,
    default_kind: &str,
    memory_tier: Option<&str>,
    max_items: usize,
    out: &mut Vec<PreparedRecord>,
    errors: &mut Vec<IngestItemReport>,
) -> Result<()> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            !matches!(name, ".git" | ".lbc" | "target" | "node_modules" | ".venv")
        })
    {
        let Ok(entry) = entry else {
            continue;
        };
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("md" | "markdown")) {
            paths.push(entry.into_path());
            if paths.len() >= max_items {
                break;
            }
        }
    }

    for path in paths {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        collect_single_markdown(
            &path,
            &rel,
            collection,
            default_kind,
            memory_tier,
            out,
            errors,
        );
    }
    Ok(())
}

fn collect_single_markdown(
    path: &Path,
    rel_label: &str,
    collection: &str,
    default_kind: &str,
    memory_tier: Option<&str>,
    out: &mut Vec<PreparedRecord>,
    errors: &mut Vec<IngestItemReport>,
) {
    let raw = match files::read_text(path, MAX_NOTE_BODY_BYTES as u64) {
        Ok(text) => text,
        Err(err) => {
            errors.push(IngestItemReport {
                id: String::new(),
                source_id: String::new(),
                title: rel_label.to_owned(),
                origin: format!("ingest:{rel_label}"),
                action: IngestAction::Error,
                detail: Some(redact_sensitive(&err.to_string())),
            });
            return;
        }
    };

    let normalized = raw.replace("\r\n", "\n");
    let (parsed_meta, body_raw) = if let Some(after) = normalized.strip_prefix("---\n")
        && let Some((fm, rest)) = after.split_once("\n---\n")
    {
        (serde_yaml::from_str::<KnowledgeMetadata>(fm).ok(), rest)
    } else {
        (None, normalized.as_str())
    };

    let body = redact_sensitive(body_raw.trim());
    if body.is_empty() {
        return;
    }

    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("note")
        .replace(['-', '_'], " ");
    let h1_title = body
        .lines()
        .find_map(|line| line.trim().strip_prefix("# "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title = parsed_meta
        .as_ref()
        .and_then(|m| m.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or(h1_title)
        .unwrap_or(fallback_title);
    let safe_title = redact_sensitive(title.trim());

    let id = deterministic_id(collection, rel_label);
    let kind = parsed_meta
        .as_ref()
        .and_then(|m| m.kind.as_deref())
        .filter(|k| is_valid_kind(k))
        .unwrap_or(default_kind)
        .to_owned();

    let mut metadata = parsed_meta.unwrap_or_default();
    metadata.collection = Some(collection.to_owned());
    if memory_tier.is_some() {
        metadata.memory_tier = memory_tier.map(str::to_owned);
    }
    metadata.source_origin = Some(format!("ingest:{rel_label}"));
    if metadata.verification_status.is_none() {
        metadata.verification_status = Some("unverified".to_owned());
    }

    out.push(PreparedRecord {
        id,
        title: safe_title,
        kind,
        body,
        metadata,
        origin: format!("ingest:{rel_label}"),
    });
}

fn collect_jsonl(
    path: &Path,
    collection: &str,
    default_kind: &str,
    memory_tier: Option<&str>,
    max_items: usize,
    out: &mut Vec<PreparedRecord>,
    errors: &mut Vec<IngestItemReport>,
) -> Result<()> {
    let raw = files::read_text(path, MAX_SOURCE_BYTES)?;
    let file_label = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dataset.jsonl");
    for (idx, line) in raw.lines().enumerate() {
        if out.len() + errors.len() >= max_items {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        match serde_json::from_str::<JsonIngestRecord>(trimmed) {
            Ok(rec) => push_json_record(
                rec,
                &format!("{file_label}:{line_no}"),
                collection,
                default_kind,
                memory_tier,
                out,
                errors,
            ),
            Err(err) => errors.push(IngestItemReport {
                id: String::new(),
                source_id: String::new(),
                title: format!("{file_label}:{line_no}"),
                origin: format!("ingest:{file_label}:{line_no}"),
                action: IngestAction::Error,
                detail: Some(format!("invalid JSONL record at line {line_no}: {err}")),
            }),
        }
    }
    Ok(())
}

fn collect_json_array(
    path: &Path,
    collection: &str,
    default_kind: &str,
    memory_tier: Option<&str>,
    max_items: usize,
    out: &mut Vec<PreparedRecord>,
    errors: &mut Vec<IngestItemReport>,
) -> Result<()> {
    let raw = files::read_text(path, MAX_SOURCE_BYTES)?;
    let records: Vec<JsonIngestRecord> = serde_json::from_str(&raw)
        .with_context(|| format!("expected a JSON array of objects in {}", path.display()))?;
    let file_label = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dataset.json");
    for (idx, rec) in records.into_iter().take(max_items).enumerate() {
        push_json_record(
            rec,
            &format!("{file_label}[{idx}]"),
            collection,
            default_kind,
            memory_tier,
            out,
            errors,
        );
    }
    Ok(())
}

fn push_json_record(
    rec: JsonIngestRecord,
    origin_suffix: &str,
    collection: &str,
    default_kind: &str,
    memory_tier: Option<&str>,
    out: &mut Vec<PreparedRecord>,
    errors: &mut Vec<IngestItemReport>,
) {
    let origin = format!("ingest:{origin_suffix}");
    let title = redact_sensitive(rec.title.trim());
    let body = redact_sensitive(rec.body.trim());
    if title.is_empty() || body.is_empty() || body.len() > MAX_NOTE_BODY_BYTES {
        errors.push(IngestItemReport {
            id: String::new(),
            source_id: String::new(),
            title: origin_suffix.to_owned(),
            origin,
            action: IngestAction::Error,
            detail: Some("record requires non-empty title and body <= 200 KB".to_owned()),
        });
        return;
    }
    let kind = rec.kind.as_deref().unwrap_or(default_kind);
    if !is_valid_kind(kind) {
        errors.push(IngestItemReport {
            id: String::new(),
            source_id: String::new(),
            title,
            origin,
            action: IngestAction::Error,
            detail: Some(format!("unsupported kind {kind:?}")),
        });
        return;
    }
    let col = rec
        .collection
        .as_deref()
        .map(sanitize_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| collection.to_owned());
    let id = match rec.id.as_deref() {
        Some(custom) => {
            if validate_id(custom).is_ok() {
                custom.to_owned()
            } else {
                deterministic_id(&col, custom)
            }
        }
        None => deterministic_id(&col, &format!("{origin_suffix}-{title}")),
    };

    let metadata = KnowledgeMetadata {
        memory_tier: rec.memory_tier.or_else(|| memory_tier.map(str::to_owned)),
        collection: Some(col),
        pinned: rec.pinned,
        tags: rec.tags,
        references: rec.references,
        supersedes: rec.supersedes,
        language: rec.language,
        tool: rec.tool,
        framework: rec.framework,
        error_code: rec.error_code,
        verification_status: Some("unverified".to_owned()),
        source_origin: Some(origin.clone()),
        ..KnowledgeMetadata::default()
    };

    out.push(PreparedRecord {
        id,
        title,
        kind: kind.to_owned(),
        body,
        metadata,
        origin,
    });
}

fn deterministic_id(collection: &str, key: &str) -> String {
    let base = sanitize_slug(key);
    let mut hasher = Sha256::new();
    hasher.update(collection.as_bytes());
    hasher.update(b":");
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let short_hash = format!("{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2]);
    let prefix = format!("ingest-{collection}-");
    let max_base = 64usize.saturating_sub(prefix.len() + short_hash.len() + 1);
    let clipped: String = base.chars().take(max_base).collect();
    let clipped = clipped.trim_matches('-');
    if clipped.is_empty() {
        format!("{prefix}{short_hash}")
    } else {
        format!("{prefix}{clipped}-{short_hash}")
    }
}

fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingests_markdown_tree_and_jsonl_with_dry_run_update_and_manual_protection() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let docs = dir.path().join("docs");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(docs.join("adr")).unwrap();
        fs::write(
            docs.join("adr/001-cache.md"),
            "# Cache Strategy\n\nUse local incremental JSON cache with password=fixture-secret.\n",
        )
        .unwrap();

        // Dry run creates nothing
        let dry = ingest(IngestOptions {
            source: &docs,
            project: &project,
            collection: "adr",
            default_kind: "decision",
            memory_tier: Some("project"),
            update: false,
            dry_run: true,
            max_items: 50,
        })
        .unwrap();
        assert_eq!(dry.created, 1);
        assert!(!project.join(".lbc").exists());

        // Real ingest creates redacted note
        let first = ingest(IngestOptions {
            source: &docs,
            project: &project,
            collection: "adr",
            default_kind: "decision",
            memory_tier: Some("project"),
            update: false,
            dry_run: false,
            max_items: 50,
        })
        .unwrap();
        assert_eq!(first.created, 1);
        let note_id = &first.items[0].id;
        let saved =
            fs::read_to_string(project.join(format!(".lbc/knowledge/{note_id}.md"))).unwrap();
        assert!(!saved.contains("fixture-secret"));
        assert!(saved.contains("collection: adr"));

        // Second run -> unchanged
        let second = ingest(IngestOptions {
            source: &docs,
            project: &project,
            collection: "adr",
            default_kind: "decision",
            memory_tier: Some("project"),
            update: true,
            dry_run: false,
            max_items: 50,
        })
        .unwrap();
        assert_eq!(second.unchanged, 1);

        // Modify source + --update -> updates cleanly
        fs::write(
            docs.join("adr/001-cache.md"),
            "# Cache Strategy\n\nUpdated cache strategy v2.\n",
        )
        .unwrap();
        let third = ingest(IngestOptions {
            source: &docs,
            project: &project,
            collection: "adr",
            default_kind: "decision",
            memory_tier: Some("project"),
            update: true,
            dry_run: false,
            max_items: 50,
        })
        .unwrap();
        assert_eq!(third.updated, 1);

        // JSONL ingest
        let jsonl = dir.path().join("facts.jsonl");
        fs::write(
            &jsonl,
            "{\"id\":\"manual-clash\",\"title\":\"From JSONL\",\"content\":\"Fact body\",\"kind\":\"fact\"}\n",
        )
        .unwrap();
        // Pre-create a manual note with same ID to verify it is NEVER overwritten
        fs::write(
            project.join(".lbc/knowledge/manual-clash.md"),
            "---\nid: manual-clash\ntitle: Hand Written\n---\nKeep me safe.\n",
        )
        .unwrap();
        let jsonl_report = ingest(IngestOptions {
            source: &jsonl,
            project: &project,
            collection: "facts",
            default_kind: "fact",
            memory_tier: None,
            update: true,
            dry_run: false,
            max_items: 50,
        })
        .unwrap();
        assert_eq!(jsonl_report.skipped_conflicts, 1);
        let preserved = fs::read_to_string(project.join(".lbc/knowledge/manual-clash.md")).unwrap();
        assert!(preserved.contains("Keep me safe."));
    }
}
