use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Result;

use super::{InvalidDocument, KnowledgeDocument, KnowledgeIndex, SearchResult};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum RetrievalScope {
    #[default]
    All,
    Project,
}

pub const MAX_QUERY_BYTES: usize = 8 * 1024;

pub fn validate_query(query: &str) -> Result<()> {
    if query.trim().is_empty() {
        anyhow::bail!("question/search query is empty; provide some text");
    }
    if query.len() > MAX_QUERY_BYTES {
        anyhow::bail!(
            "question/search query exceeds 8 KB; use a shorter question or diagnostic header"
        );
    }
    Ok(())
}

pub struct RetrievalReport {
    pub results: Vec<SearchResult>,
    pub invalid: Vec<InvalidDocument>,
}

/// Resolve only unambiguous, effective local references, preserving declaration order.
pub fn resolve_related_ids(
    documents: &[KnowledgeDocument],
    doc: &KnowledgeDocument,
) -> Vec<String> {
    let mut seen = HashSet::new();
    doc.metadata
        .references
        .iter()
        .filter_map(|reference| {
            let mut candidates = documents.iter().filter(|target| {
                target.effective
                    && if reference.contains(':') {
                        target.source_id == *reference
                    } else {
                        target.metadata.id == *reference
                    }
            });
            let target = candidates.next()?;
            (candidates.next().is_none()
                && target.source_id != doc.source_id
                && seen.insert(&target.source_id))
            .then(|| target.source_id.clone())
        })
        .collect()
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
    kind: std::fs::FileType,
    #[cfg(unix)]
    change: (i64, i64),
}

impl Stamp {
    fn new(path: PathBuf, meta: std::fs::Metadata) -> Result<Self> {
        Ok(Self {
            path,
            modified: meta.modified()?,
            len: meta.len(),
            kind: meta.file_type(),
            #[cfg(unix)]
            change: {
                use std::os::unix::fs::MetadataExt;
                (meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

// A sorted vector includes the entry count and avoids fingerprint hash collisions.
// An unreadable tree disables reuse so the loader can report invalid sources.
fn fingerprint(root: &Path, scope: RetrievalScope) -> Result<Vec<Stamp>> {
    let mut dirs = vec![root.join("knowledge"), root.join(".lbc/knowledge")];
    if scope == RetrievalScope::All {
        dirs.extend([super::storage::notes_dir(), super::packages::data_dir()]);
    }
    let mut stamps = Vec::new();
    for dir in dirs {
        crate::security::files::reject_symlinks(&dir)?;
        if !dir.try_exists()? {
            continue;
        }
        for entry in walkdir::WalkDir::new(dir)
            .follow_root_links(false)
            .sort_by_file_name()
        {
            let entry = entry?;
            let meta = entry.metadata()?;
            stamps.push(Stamp::new(entry.into_path(), meta)?);
        }
    }
    // Project detection also affects ranking, even when the notes haven't changed.
    for marker in [
        "Cargo.toml",
        "package.json",
        "tsconfig.json",
        "pyproject.toml",
        "requirements.txt",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "Dockerfile",
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
        "pnpm-lock.yaml",
        "yarn.lock",
        "package-lock.json",
        "src",
        "app",
        "lib",
        "migrations",
    ] {
        let path = root.join(marker);
        match path.symlink_metadata() {
            Ok(meta) => stamps.push(Stamp::new(path, meta)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(stamps)
}

/// Session-local snapshot. No persistent cache or watcher thread.
pub struct CachedRetrievalStore {
    scope: RetrievalScope,
    project: crate::scanner::ProjectInfo,
    loaded: super::LoadReport,
    index: KnowledgeIndex,
    stamps: Option<Vec<Stamp>>,
}

impl CachedRetrievalStore {
    pub fn new(project: &Path, scope: RetrievalScope) -> Result<Self> {
        let root = crate::scanner::find_project_root(project)?;
        let stamps = fingerprint(&root, scope).ok();
        Self::load(&root, scope, stamps)
    }

    fn load(root: &Path, scope: RetrievalScope, stamps: Option<Vec<Stamp>>) -> Result<Self> {
        let project = crate::scanner::detect_project(root)?;
        let loaded = super::loader::load_all_documents_with_scope(root, scope)?;
        let index = KnowledgeIndex::build(
            loaded
                .documents
                .iter()
                .filter(|d| d.effective)
                .cloned()
                .collect(),
        );
        Ok(Self {
            scope,
            project,
            loaded,
            index,
            stamps,
        })
    }

    fn refresh(&mut self) -> Result<()> {
        let root = &self.project.root;
        let stamps = fingerprint(root, self.scope).ok();
        if stamps.is_none() || self.stamps != stamps {
            *self = Self::load(root, self.scope, stamps)?;
        }
        Ok(())
    }

    pub fn invalidate(&mut self) {
        self.stamps = None;
    }

    pub fn all_documents(&mut self) -> Result<&[KnowledgeDocument]> {
        self.refresh()?;
        Ok(&self.loaded.documents)
    }

    pub fn invalid_documents(&self) -> &[InvalidDocument] {
        &self.loaded.invalid
    }

    pub fn effective_documents(&mut self) -> Result<Vec<&KnowledgeDocument>> {
        Ok(self
            .all_documents()?
            .iter()
            .filter(|d| d.effective)
            .collect())
    }

    pub fn project_info(&mut self) -> Result<&crate::scanner::ProjectInfo> {
        self.refresh()?;
        Ok(&self.project)
    }

    pub fn retrieve(&mut self, query: &str, language: &str) -> Result<RetrievalReport> {
        validate_query(query)?;
        self.search(query, language, None)
    }

    pub fn retrieve_diagnostic(
        &mut self,
        input: &str,
        diagnostic: &crate::diagnostics::Diagnostic,
    ) -> Result<RetrievalReport> {
        self.search(input, query_locale(input), Some(diagnostic))
    }

    fn search(
        &mut self,
        query: &str,
        language: &str,
        diagnostic: Option<&crate::diagnostics::Diagnostic>,
    ) -> Result<RetrievalReport> {
        self.refresh()?;
        Ok(RetrievalReport {
            results: search_index(&self.index, query, language, diagnostic, &self.project)?,
            invalid: self.loaded.invalid.clone(),
        })
    }
}

fn query_locale(input: &str) -> &'static str {
    if input
        .chars()
        .any(|c| ('\u{0e00}'..='\u{0e7f}').contains(&c))
    {
        "th"
    } else {
        "en"
    }
}

/// The single retrieval entry point used by search, ask, explain, and chat.
pub fn retrieve(project: &Path, query: &str) -> Result<RetrievalReport> {
    let language = query_locale(query);
    retrieve_with_language(project, query, language)
}

/// Retrieve knowledge and render localized built-in passages in `language`.
pub fn retrieve_with_language(
    project: &Path,
    query: &str,
    language: &str,
) -> Result<RetrievalReport> {
    retrieve_with_scope(project, query, language, RetrievalScope::All)
}

pub fn retrieve_with_scope(
    project: &Path,
    query: &str,
    language: &str,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    validate_query(query)?;
    retrieve_documents(project, query, language, None, scope)
}

/// Explain's reader already bounds the log; retain its larger input contract.
pub(crate) fn retrieve_diagnostic(
    project: &Path,
    input: &str,
    diagnostic: &crate::diagnostics::Diagnostic,
) -> Result<RetrievalReport> {
    retrieve_diagnostic_with_scope(project, input, diagnostic, RetrievalScope::All)
}

pub(crate) fn retrieve_diagnostic_with_scope(
    project: &Path,
    input: &str,
    diagnostic: &crate::diagnostics::Diagnostic,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    let language = query_locale(input);
    retrieve_documents(project, input, language, Some(diagnostic), scope)
}

fn retrieve_documents(
    project: &Path,
    query: &str,
    language: &str,
    diagnostic: Option<&crate::diagnostics::Diagnostic>,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    let project = crate::scanner::detect_project(project)?;
    let loaded = super::loader::load_all_documents_with_scope(&project.root, scope)?;
    let documents = loaded
        .documents
        .into_iter()
        .filter(|document| document.effective)
        .collect();
    Ok(RetrievalReport {
        results: search_index(
            &KnowledgeIndex::metadata_index(documents, diagnostic.is_none() && query.is_ascii()),
            query,
            language,
            diagnostic,
            &project,
        )?,
        invalid: loaded.invalid,
    })
}

fn search_index(
    index: &KnowledgeIndex,
    query: &str,
    language: &str,
    diagnostic: Option<&crate::diagnostics::Diagnostic>,
    project: &crate::scanner::ProjectInfo,
) -> Result<Vec<SearchResult>> {
    let parsed = if diagnostic.is_none() {
        crate::diagnostics::parse_diagnostics(query)
    } else {
        Vec::new()
    };
    let diagnostics: Vec<_> = if let Some(diagnostic) = diagnostic {
        vec![diagnostic]
    } else {
        parsed
            .iter()
            .filter(|diagnostic| {
                diagnostic.source.is_some()
                    || diagnostic.code.is_some()
                    || diagnostic.file.is_some()
            })
            .collect()
    };
    if diagnostics.is_empty() || (diagnostic.is_none() && index.has_explicit_identifier(query)) {
        validate_query(query)?;
        return Ok(index.search_with_project(query, language, project, false, select_results));
    }
    let mut combined = Vec::new();
    let mut seen = HashSet::new();
    for diagnostic in diagnostics {
        let source = match diagnostic.source.as_deref() {
            Some("go") => "Go",
            Some(source) => source,
            None => "",
        };
        let focused = format!(
            "{} {source} {}",
            diagnostic.code.as_deref().unwrap_or_default(),
            diagnostic.message
        );
        validate_query(&focused)?;
        combined.extend(
            index
                .search_with_project(
                    &focused,
                    language,
                    project,
                    true,
                    |index, normalized, mut results| {
                        if let Some(code) = diagnostic.code.as_deref() {
                            let code = if diagnostic.source.as_deref() == Some("python") {
                                code.rsplit('.').next().unwrap_or(code)
                            } else {
                                code
                            };
                            // Removing log noise must not turn an unsupported exception into a known fix.
                            let code = code.to_lowercase();
                            if !results
                                .iter()
                                .any(|result| supports_code(index.fields(result), &code))
                            {
                                results.retain(|result| {
                                    result.match_reason
                                        == super::index::PYTHON_ERROR_FALLBACK_REASON
                                });
                            }
                        }
                        select_results(index, normalized, results)
                    },
                )
                .into_iter()
                .map(|mut result| {
                    result.ranking_reasons.push("diagnostic message".to_owned());
                    result
                })
                .filter(|result| seen.insert(result.source_id.clone())),
        );
    }
    Ok(combined)
}

fn supports_code(fields: &super::index::Fields, code: &str) -> bool {
    fields.code.as_deref() == Some(code)
        || fields
            .keywords
            .iter()
            .any(|v| super::index::contains_term(v, code))
        || super::index::contains_term(&fields.title, code)
        || super::index::contains_term(&fields.body, code)
}

pub fn is_adequate(result: &SearchResult) -> bool {
    result.match_reason != super::index::PYTHON_ERROR_FALLBACK_REASON
        && (matches!(
            result.match_reason.as_str(),
            "exact error code" | "exact identifier" | "title match"
        ) || result.complete_symptom
            || (result.query_terms > 0 && result.matched_terms * 3 >= result.query_terms * 2))
}

pub(crate) fn supporting_results(results: &[SearchResult]) -> impl Iterator<Item = &SearchResult> {
    let mut bodies = HashSet::new();
    results.iter().filter(move |result| {
        is_adequate(result)
            && !result.excerpt.is_empty()
            && (bodies.insert(result.document.body.as_str())
                || result.match_reason == "exact identifier")
    })
}

fn select_results(
    index: &KnowledgeIndex,
    normalized: &str,
    mut results: Vec<SearchResult>,
) -> Vec<SearchResult> {
    let known_codes: Vec<_> = results
        .iter()
        .filter_map(|result| index.fields(result).code.as_deref())
        .collect();
    let required_codes: Vec<_> = normalized
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| {
            word.starts_with("err_")
                || known_codes.iter().any(|&code| {
                    word.strip_prefix(code)
                        .is_some_and(|suffix| suffix.starts_with('_'))
                })
                || ["e", "ts"].iter().any(|prefix| {
                    word.strip_prefix(prefix).is_some_and(|digits| {
                        digits.len() >= 4 && digits.bytes().all(|c| c.is_ascii_digit())
                    })
                })
        })
        .collect();
    let matches_id = |result: &SearchResult| index.fields(result).matches_id(normalized);
    let explicit_id = results.iter().any(&matches_id);
    let exact_codes: Vec<_> = results
        .iter()
        .filter(|r| r.match_reason == "exact error code")
        .filter_map(|r| index.fields(r).code.as_deref())
        .collect();
    results.retain(|result| {
        if result.match_reason == super::index::PYTHON_ERROR_FALLBACK_REASON {
            return true;
        }
        if explicit_id {
            return matches_id(result);
        }
        is_adequate(result)
            && (result.match_reason == "exact error code"
                || required_codes.is_empty()
                || required_codes
                    .iter()
                    .any(|code| supports_code(index.fields(result), code)))
            && (exact_codes.is_empty()
                || result.match_reason == "exact error code"
                || exact_codes.iter().any(|code| {
                    super::index::contains_term(&index.fields(result).title, code)
                        || (result.document.metadata.error_code.is_none()
                            && super::index::contains_term(&index.fields(result).body, code))
                })
                // A broad exception class can have a more specific untyped symptom note.
                || (result.document.metadata.error_code.is_none()
                    && exact_codes
                        .iter()
                        .any(|code| code.ends_with("error") || code.ends_with("exception"))
                    && index.fields(result).phrases.iter()
                        .any(|phrase| {
                            phrase.split_whitespace().count() > 1
                                && super::index::contains_term(normalized, phrase)
                        })))
    });
    if !explicit_id && exact_codes.is_empty() {
        let mut phrases: Vec<_> = results
            .iter()
            .filter(|result| is_adequate(result))
            .flat_map(|result| index.fields(result).phrases.iter())
            .filter(|phrase| super::index::contains_term(normalized, phrase))
            .collect();
        phrases.sort_unstable();
        phrases.dedup();
        let spans: Vec<_> = phrases
            .iter()
            .flat_map(|phrase| {
                super::index::term_matches(normalized, phrase)
                    .map(|(start, text)| (start, start + text.len(), text))
            })
            .collect();
        // A longer symptom suppresses only overlapping occurrences. A causal
        // complement ("... from ...") belongs to the same diagnostic.
        phrases.retain(|phrase| {
            spans.iter().any(|&(start, end, text)| {
                text == *phrase
                    && !spans.iter().any(|&(a, b, long)| {
                        long.chars().count() > text.chars().count()
                            && ((a < end && start < b)
                                || (a >= end && normalized[end..a].trim() == "from"))
                    })
            })
        });
        let tool_is_named = |tool: &str| super::index::contains_term(normalized, tool);
        let named_runtimes: HashSet<_> = results
            .iter()
            .filter(|result| phrases.is_empty() && result.query_terms > 1 && is_adequate(result))
            .filter_map(|result| {
                let metadata = index.fields(result);
                let tool = metadata.tool.as_deref()?;
                let language = metadata.language.as_deref()?;
                (language.eq_ignore_ascii_case(tool) && tool_is_named(tool)).then_some(language)
            })
            .collect();
        let tool_is_supported = |result: &SearchResult| {
            let metadata = index.fields(result);
            result.match_reason == "title match"
                || named_runtimes.is_empty()
                || !metadata
                    .language
                    .as_ref()
                    .is_some_and(|language| named_runtimes.contains(language.as_str()))
                || metadata.tool.as_deref().is_none_or(tool_is_named)
        };
        let lexical_score = |result: &SearchResult| {
            result.score
                - super::index::source_weight(&result.document.source)
                - super::index::project_context_weight(result)
        };
        let best_score = results
            .iter()
            .filter(|result| is_adequate(result) && tool_is_supported(result))
            .map(&lexical_score)
            .max()
            .unwrap_or(0);
        results.retain(|result| {
            !is_adequate(result)
                || result.match_reason == "title match"
                || if !phrases.is_empty() {
                    // A recorded symptom is equally valid in Markdown and metadata.
                    phrases.iter().any(|phrase| {
                        index.fields(result).phrases.contains(phrase)
                            || super::index::contains_term(&index.fields(result).title, phrase)
                            || super::index::contains_term(&index.fields(result).body, phrase)
                    })
                } else {
                    // Broad runtime overlap alone does not support a tool-specific supplement.
                    tool_is_supported(result)
                        && ((result.kind == "concept"
                            && result.matched_terms == result.query_terms)
                            || lexical_score(result) * 3 >= best_score * 2)
                }
        });
    }
    let has_evidence = results.iter().any(is_adequate);
    results.retain(|result| !has_evidence || is_adequate(result));
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::loader::parse_document;

    fn index(notes: &[(&str, &str)]) -> KnowledgeIndex {
        KnowledgeIndex::build(
            notes
                .iter()
                .map(|(id, text)| parse_document(id, text).unwrap())
                .collect(),
        )
    }

    fn selected(index: &KnowledgeIndex, query: &str) -> Vec<SearchResult> {
        index.search_with_project(query, "en", &Default::default(), false, select_results)
    }

    #[test]
    fn disjoint_symptoms_survive_noise_and_overlap_is_local() {
        let notes = index(&[
            (
                "a",
                "---\nid: alpha\nkeywords: [lease expired]\n---\n# Token\n\nRenew session.",
            ),
            (
                "b",
                "---\nid: beta\nkeywords: [worker lease expired]\n---\n# Worker\n\nRestart worker.",
            ),
            (
                "c",
                "---\nid: gamma\nkeywords: [socket closed]\n---\n# Transport\n\nRestart transport.",
            ),
        ]);
        let ids = |q| {
            selected(&notes, q)
                .into_iter()
                .map(|r| r.document.metadata.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids("logs: worker lease expired; then socket closed after several retries"),
            ["beta", "gamma"]
        );
        assert_eq!(
            ids("worker lease expired; socket closed; lease expired").len(),
            3
        );
        assert!(ids("TS9999 logs: worker lease expired after many retries").is_empty());
    }

    #[test]
    fn shared_code_respects_stack_and_retains_unclassified_notes() {
        let notes = index(&[
            (
                "a",
                "---\nid: alpha\ntool: uvicorn\nerror_code: EPIPE\n---\n# Server\n\nRetry.",
            ),
            (
                "b",
                "---\nid: beta\nlanguage: node\nerror_code: EPIPE\n---\n# Server\n\nRetry.",
            ),
            (
                "c",
                "---\nid: gamma\nerror_code: EPIPE\n---\n# Server\n\nRetry.",
            ),
        ]);
        assert_eq!(selected(&notes, "EPIPE").len(), 3);
        let results = selected(&notes, "FastAPI EPIPE");
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.document.metadata.id != "beta"));
    }

    #[test]
    fn variants_require_independent_exact_evidence() {
        let notes = index(&[(
            "a",
            "---\nid: alpha\n---\n# Build\n\ncompiler pipeline resolved conflict version",
        )]);
        assert_eq!(
            selected(
                &notes,
                "compiler pipeline resolving conflicting versions timeout"
            )
            .len(),
            1
        );
        assert!(selected(&notes, "resolving conflicting versions timeout").is_empty());
    }

    #[test]
    fn one_shot_matches_session_scores_order_and_evidence() -> Result<()> {
        let docs = [
            "---\nid: alpha\ntags: [async_trait, แก้ปัญหาไฟล์หาย]\nupdated_at_unix: 99\n---\n# HTTPServer\n\nFooFooFoo std::io::Error, socket.close and ConnectionRefused.\n\nfoo_bar foo FooFoo foo",
            "---\nid: beta\nerror_code: E0382\nverification_status: recorded-check\n---\n# Rust\n\nMoved value. std::io::Error. FooBar.\n\nİstanbul Kernel café ΣΟΣ",
            "---\nid: gamma\nkeywords: [socket closed, หาไฟล์ไม่เจอ]\n---\n# Socket\n\nHTTPServer HTTPServer socket closed foofoo ฟังก์ชัน",
        ].iter().map(|text|parse_document("test.md",text)).collect::<Result<Vec<_>>>()?;
        let session = KnowledgeIndex::build(docs.clone());
        let project = Default::default();
        for query in [
            "foo",
            "foofoo",
            "foo bar",
            "http server",
            "HTTPServer",
            "std.io.Error",
            "socket.close",
            "connection_refused",
            "asyncTrait",
            "socket closed",
            "E0382",
            "unknown:beta",
            "แก้ปัญหาไฟล์หาย",
            "หาไฟล์ไม่เจอ",
            "kernel",
            "café",
            "ΣΟΣ",
            "nonexistent",
            "foo bar io error moved value http server socket closed test text alpha beta",
            "error[E0382]: use of moved value\nerror[E0433]: unresolved import",
        ] {
            let single = KnowledgeIndex::metadata_index(docs.clone(), query.is_ascii());
            let run = |index: &KnowledgeIndex| -> Result<_> {
                Ok(serde_json::to_value(search_index(
                    index, query, "en", None, &project,
                )?)?)
            };
            assert_eq!(run(&single)?, run(&session)?, "{query}");
        }
        Ok(())
    }

    #[test]
    fn diagnostic_variable_does_not_dilute_compiler_evidence() {
        let notes = index(&[(
            "compiler.md",
            "---\nid: compiler\n---\n# Go compiler\n\nUndefined identifier",
        )]);
        let found = notes.search_with_project(
            "Go undefined requestCount",
            "en",
            &Default::default(),
            true,
            select_results,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].query_terms, 3);
        assert_eq!(found[0].matched_terms, 2);
    }

    #[test]
    fn session_refreshes_after_external_edits_moves_and_deletion() -> Result<()> {
        use std::fs;
        let root = tempfile::tempdir()?;
        let mut store = CachedRetrievalStore::new(root.path(), RetrievalScope::Project)?;
        assert!(store.all_documents()?.is_empty());
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        let dir = root.path().join(".lbc/knowledge");
        fs::create_dir_all(&dir)?;
        let path = dir.join("topic.md");
        fs::write(&path, "---\nid: topic\n---\n# Note\n\ncedar")?;
        assert_eq!(store.retrieve("cedar", "en")?.results.len(), 1);
        let pointer = store.all_documents()?.as_ptr();
        assert_eq!(pointer, store.all_documents()?.as_ptr());
        fs::write(&path, "---\nid: topic\n---\n# Note\n\nmaple")?;
        fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000000000))?;
        assert!(store.retrieve("cedar", "en")?.results.is_empty());
        assert_eq!(store.retrieve("maple", "en")?.results.len(), 1);
        fs::create_dir(root.path().join("knowledge"))?;
        let moved = root.path().join("knowledge/moved.md");
        fs::rename(path, &moved)?;
        assert!(store.effective_documents()?[0].path.ends_with("moved.md"));
        fs::remove_file(moved)?;
        assert!(store.all_documents()?.is_empty());
        fs::write(root.path().join("Cargo.toml"), "")?;
        assert!(store.project_info()?.languages.iter().any(|v| v == "Rust"));
        store.invalidate();
        assert!(store.stamps.is_none());
        assert!(store.all_documents()?.is_empty());
        assert!(store.stamps.is_some());
        Ok(())
    }

    #[test]
    fn related_ids_skip_hidden_missing_ambiguous_self_and_repeated_targets() -> Result<()> {
        let mut doc = parse_document("a.md", "---\nid: alpha\n---\nA")?;
        let beta = parse_document("b.md", "---\nid: beta\n---\nB")?;
        let mut other = beta.clone();
        other.source_id = "project:beta".into();
        let mut hidden = parse_document("c.md", "---\nid: gamma\n---\nC")?;
        hidden.effective = false;
        let delta = parse_document("d.md", "---\nid: delta\n---\nD")?;
        doc.metadata.references = [
            "alpha",
            "missing",
            "beta",
            "project:beta",
            "gamma",
            "delta",
            "unknown:delta",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            resolve_related_ids(&[doc.clone(), beta, other, hidden, delta], &doc),
            ["project:beta", "unknown:delta"]
        );
        Ok(())
    }

    #[test]
    fn symbols_match_across_spellings_without_namespace_only_hits() {
        let notes = index(&[(
            "topic.md",
            "---\nid: topic\ntags: [async_trait]\n---\n# Network\n\nConnectionRefused std::io::Error pending_request socket.close",
        )]);
        for query in [
            "connection refused",
            "connection_refused",
            "asyncTrait",
            "std.io.Error",
            "pendingRequest",
            "socket close",
            "io error",
        ] {
            assert_eq!(selected(&notes, query).len(), 1, "{query}");
        }
        for query in [
            "std.io.Unsupported",
            "socketOpen",
            "connectionRefusedUnknown",
            "ERR_UNKNOWN_SOCKET",
        ] {
            assert!(selected(&notes, query).is_empty(), "{query}");
        }
    }

    #[test]
    fn rare_term_breaks_equal_coverage_tie() {
        let notes = index(&[
            ("a.md", "---\nid: alpha\n---\n# Alpha\n\nserver retry"),
            ("z.md", "---\nid: zulu\n---\n# Zulu\n\nserver quic"),
            ("b.md", "---\nid: beta\n---\n# Beta\n\nserver retry"),
        ]);
        let results = selected(&notes, "server retry quic");
        assert_eq!(results[0].document.metadata.id, "zulu");
        assert!(results[0].score > results[1].score);
    }

    #[test]
    fn verification_then_recency_break_equal_relevance_ties() {
        let notes = index(&[
            (
                "a.md",
                "---\nid: alpha\nupdated_at_unix: 400\n---\n# Note\n\ncedar",
            ),
            (
                "b.md",
                "---\nid: beta\nverification_status: user-reported\nupdated_at_unix: 300\n---\n# Note\n\ncedar",
            ),
            (
                "c.md",
                "---\nid: gamma\nverification_status: recorded-check\nupdated_at_unix: 100\n---\n# Note\n\ncedar",
            ),
            (
                "d.md",
                "---\nid: delta\nverification_status: recorded-check\nupdated_at_unix: 200\n---\n# Note\n\ncedar",
            ),
        ]);
        let results = selected(&notes, "cedar");
        assert_eq!(
            results
                .iter()
                .map(|r| r.document.metadata.id.as_str())
                .collect::<Vec<_>>(),
            ["delta", "gamma", "beta", "alpha"]
        );
    }

    #[test]
    fn citations_keep_the_highest_ranked_copy_of_identical_support() {
        let notes = index(&[
            (
                "alpha.md",
                "---\nid: alpha\nerror_code: E0308\n---\n# Alpha\n\nBorrow the value.",
            ),
            (
                "beta.md",
                "---\nid: beta\nerror_code: E0308\n---\n# Beta\n\nBorrow the value.",
            ),
            (
                "gamma.md",
                "---\nid: gamma\nerror_code: E0308\n---\n# Alpha\n\nBorrow the value.",
            ),
        ]);
        let results = selected(&notes, "E0308");
        assert_eq!(results.len(), 3);
        let cited = supporting_results(&results).collect::<Vec<_>>();
        assert_eq!(cited.len(), 2);
        assert_eq!(cited[0].source_id, "unknown:alpha");
        assert_eq!(cited[0].excerpt, "Borrow the value.");
        assert_eq!(cited[1].source_id, "unknown:beta");
    }

    #[test]
    fn same_problem_excerpt_can_support_distinct_recorded_solutions() {
        let notes = index(&[
            (
                "first.md",
                "---\nid: first\nerror_code: E0308\n---\n# First\n\n## Problem\n\nE0308 on argument conversion.\n\n## Solution\n\nBorrow the value.",
            ),
            (
                "second.md",
                "---\nid: second\nerror_code: E0308\n---\n# Second\n\n## Problem\n\nE0308 on argument conversion.\n\n## Solution\n\nUse the existing owned binding.",
            ),
        ]);
        let results = selected(&notes, "E0308");
        assert_eq!(results[0].excerpt, results[1].excerpt);
        assert_eq!(supporting_results(&results).count(), 2);
    }

    #[test]
    fn complete_symptom_phrase_excludes_broad_overlap() {
        let index = index(&[
            (
                "specific.md",
                "---\nid: specific\nkeywords: [partially initialized module]\n---\n# Circular import\n\nCannot import from a partially initialized module.",
            ),
            (
                "broad.md",
                "---\nid: broad\nkeywords: [cannot import name]\n---\n# Missing module\n\nCannot import name from module.",
            ),
        ]);
        let query = "cannot import name from partially initialized module";
        let results = selected(&index, query);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.metadata.id, "specific");
    }

    #[test]
    fn unknown_codes_cannot_borrow_a_known_errors_message() {
        let index = index(&[(
            "known.md",
            "---\nid: known\nerror_code: ERR_MODULE_NOT_FOUND\n---\n# Node module\n\nCannot find package.",
        )]);
        for query in [
            "ERR_MODULE_NOT_FOUND_EXTRA cannot find package",
            "TS9999 cannot find package",
            "E03080 cannot find package",
            "EADDRINUSE_EXTRA cannot find package",
            "eaddrinuse_extra cannot find package",
        ] {
            assert!(selected(&index, query).is_empty(), "{query}");
        }
    }

    #[test]
    fn code_titled_notes_and_multiple_exact_codes_remain_available() {
        let index = index(&[
            (
                "first.md",
                "---\nid: first\nerror_code: E0308\n---\n# Mismatched types\n\nBorrow a string.",
            ),
            (
                "second.md",
                "---\nid: second\nerror_code: E0382\n---\n# Moved value\n\nBorrow the value.",
            ),
            (
                "local.md",
                "---\nid: local\n---\n# E0308 local solution\n\nBorrow a string.",
            ),
        ]);
        let query = "E0308 E0382";
        let results = selected(&index, query);
        assert_eq!(results.len(), 2);
        assert!(
            selected(&index, "E0308")
                .iter()
                .any(|r| r.document.metadata.id == "local")
        );
    }

    #[test]
    fn weak_supplements_are_removed_but_body_only_knowledge_still_works() {
        let notes = index(&[
            (
                "strong.md",
                "---\nid: strong\nkeywords: [recovery, cedar]\n---\n# Cedar recovery\n\nUse cedar recovery.",
            ),
            (
                "weak.md",
                "---\nid: weak\n---\n# Other workflow\n\nAn example mentions cedar recovery.",
            ),
        ]);
        let query = "cedar recovery";
        let results = selected(&notes, query);
        assert_eq!(results.len(), 1);
        let body_only = index(&[(
            "body.md",
            "---\nid: body\n---\n# Local note\n\nUse cedar recovery.",
        )]);
        assert_eq!(selected(&body_only, query).len(), 1);
    }

    #[test]
    fn broad_language_queries_require_evidence_for_tool_specific_supplements() {
        let notes = index(&[
            (
                "runtime.md",
                "---\nid: runtime\nlanguage: javascript\ntool: javascript\ntags: [javascript, bundling]\n---\n# JavaScript module bundling\n\nBundling groups modules.",
            ),
            (
                "webpack.md",
                "---\nid: webpack\nlanguage: javascript\ntool: webpack\ntags: [javascript, bundling]\nkeywords: [chunk lookup]\n---\n# Webpack module bundling\n\nBundling JavaScript enables runtime chunk lookup.",
            ),
            (
                "vite.md",
                "---\nid: vite\nkind: concept\nlanguage: javascript\ntool: vite\ntags: [javascript, bundling]\n---\n# Vite development server\n\nIt includes a bundling example.",
            ),
            (
                "local.md",
                "---\nid: local\ntags: [javascript, bundling]\n---\n# Local bundling workflow\n\nBundling produces the deployment archive.",
            ),
        ]);
        let query = "JavaScript bundling";
        let results = selected(&notes, query);
        let ids: HashSet<_> = results
            .iter()
            .map(|result| result.document.metadata.id.as_str())
            .collect();
        assert_eq!(ids, HashSet::from(["runtime", "local"]));

        for query in [
            "JavaScript webpack bundling",
            "JavaScript bundling chunk lookup",
        ] {
            assert!(
                selected(&notes, query)
                    .iter()
                    .any(|result| result.document.metadata.id == "webpack"),
                "{query}"
            );
        }
    }

    #[test]
    fn symptom_phrases_in_the_body_are_equal_evidence_to_metadata() {
        let notes = index(&[
            (
                "specific.md",
                "---\nid: specific\n---\n# Cedar recovery after crash\n\nCedar recovery after crash requires clearing the stale lock.",
            ),
            (
                "generic.md",
                "---\nid: generic\nkeywords: [after crash]\n---\n# Other workflow\n\nAn example mentions cedar recovery after crash.",
            ),
        ]);
        let query = "how to cedar recovery after crash";
        let results = selected(&notes, query);
        assert_eq!(results[0].document.metadata.id, "specific");
    }

    #[test]
    fn explicit_ids_survive_a_stronger_primary_code_signal() {
        let notes = index(&[
            (
                "first.md",
                "---\nid: first\nerror_code: E0308\n---\n# Local mismatch\n\nBorrow a string.",
            ),
            (
                "second.md",
                "---\nid: second\n---\n# Other note\n\nOther workflow.",
            ),
        ]);
        let query = "unknown:first unknown:second E0308";
        assert_eq!(selected(&notes, query).len(), 2);
    }

    #[test]
    fn code_in_a_note_body_and_comparable_concepts_remain_searchable() {
        let notes = index(&[
            (
                "code.md",
                "---\nid: code\nerror_code: E0308\n---\n# Mismatched types\n\nBorrow a string.",
            ),
            (
                "body.md",
                "---\nid: body\n---\n# Local workaround\n\nE0308 requires borrowing this database value.",
            ),
            (
                "concept.md",
                "---\nid: concept\nkind: concept\ncategory: ownership\n---\n# Ownership basics\n\nOwnership lets you borrow a value.",
            ),
            (
                "details.md",
                "---\nid: details\nkeywords: [ownership, borrow]\n---\n# Ownership and borrow\n\nUse ownership and borrow a value.",
            ),
        ]);
        assert_eq!(selected(&notes, "E0308").len(), 2);
        assert!(
            selected(&notes, "ownership borrow")
                .iter()
                .any(|r| r.document.metadata.id == "concept")
        );
    }

    #[test]
    fn ordinary_uppercase_words_are_not_error_codes() {
        let notes = index(&[(
            "moved.md",
            "---\nid: moved\nerror_code: E0382\n---\n# Use of moved value\n\nBorrow of moved value can be fixed by borrowing.",
        )]);
        for query in [
            "explain: borrow of moved value",
            "EXPLAIN: borrow of moved value",
            "ERRORS: borrow of moved value",
            "E0382 in my_module.rs",
        ] {
            assert_eq!(selected(&notes, query).len(), 1, "{query}");
        }
    }

    #[test]
    fn python_variable_names_do_not_become_required_error_codes() {
        let notes = index(&[(
            "name.md",
            "---\nid: name\nkeywords: [NameError, is not defined]\n---\n# Python NameError\n\nA name is not defined. Declare the name before using it.",
        )]);
        let query = "NameError python name 'missing_name' is not defined";
        assert_eq!(selected(&notes, query).len(), 1);
    }

    #[test]
    fn structured_diagnostics_ignore_wrappers_but_require_the_actual_code() {
        let notes = index(&[
            (
                "db.md",
                "---\nid: db\nlanguage: python\nkeywords: [driver.StorageError, transaction is busy]\n---\n# Transaction busy\n\nA driver.StorageError means the transaction is busy.",
            ),
            (
                "go.md",
                "---\nid: go\nlanguage: go\nkeywords: [undefined identifier]\n---\n# Go undefined identifier\n\nDeclare the identifier before use.",
            ),
        ]);
        for query in [
            "driver.StorageError: transaction is busy\n  File \"somewhere/task_queue.py\", line 324, in dispatch_request",
            "Traceback (most recent call last):\n  File \"D:\\jobs\\task_queue.py\", line 88, in dispatch\ndriver.StorageError: transaction is busy",
            "go build ./internal/dispatcher\ninternal/dispatcher/handler.go:242:12: undefined identifier",
        ] {
            assert_eq!(
                search_index(&notes, query, "en", None, &Default::default())
                    .unwrap()
                    .len(),
                1,
                "{query}"
            );
        }
        let unsupported = "Traceback (most recent call last):\n  File \"task_queue.py\", line 88\nMysteryError: transaction is busy";
        assert!(
            search_index(&notes, unsupported, "en", None, &Default::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn git_conflict_logs_retrieve_the_merge_guidance() {
        let notes = index(&[(
            "merge.md",
            "---\nid: merge\nlanguage: git\ntool: git\nkeywords: [merge conflict]\n---\n# Git - Resolve a merge conflict\n\nResolve the conflict and stage the merge.",
        )]);
        let log = "Auto-merging checkout settings.toml\nCONFLICT (add/add): Merge conflict in checkout settings.toml\nAutomatic merge failed; fix conflicts and then commit the result.";
        let results = search_index(&notes, log, "en", None, &Default::default()).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.metadata.id, "merge");
    }

    #[test]
    fn thai_complete_body_support_survives_without_partial_symptom_citations() {
        let notes = index(&[
            (
                "primary.md",
                "---\nid: primary\nlanguage: node\nkeywords: [หาไฟล์]\n---\n# Node หาไฟล์ไม่เจอ\n\nหาไฟล์ไม่เจอ ให้ตรวจ directory.",
            ),
            (
                "support.md",
                "---\nid: support\n---\n# Local workaround\n\nหาไฟล์ไม่เจอ ให้ตรวจ working directory.",
            ),
            (
                "other.md",
                "---\nid: other\nlanguage: linux\n---\n# Command lookup\n\nหาไฟล์ executable ที่ใช้ได้ แล้วลองตรวจ log เจอข้อผิดพลาดอื่น.",
            ),
        ]);
        let results =
            search_index(&notes, "Node หาไฟล์ไม่เจอ", "th", None, &Default::default()).unwrap();
        assert!(results.iter().any(|r| r.document.metadata.id == "primary"));
        assert!(results.iter().any(|r| r.document.metadata.id == "support"));
        assert!(!results.iter().any(|r| r.document.metadata.id == "other"));
    }

    #[test]
    fn short_english_body_support_and_unqualified_shared_codes_remain_eligible() {
        let notes = index(&[
            (
                "primary.md",
                "---\nid: primary\nlanguage: node\nkeywords: [missing file]\n---\n# Node missing file\n\nA missing file needs the correct directory.",
            ),
            (
                "support.md",
                "---\nid: support\n---\n# Local workaround\n\nFor a missing file, check the working directory.",
            ),
            (
                "node.md",
                "---\nid: node\nlanguage: node\nerror_code: EADDRINUSE\n---\n# Node port\n\nAddress already in use.",
            ),
            (
                "python.md",
                "---\nid: python\nlanguage: python\nerror_code: EADDRINUSE\n---\n# Python port\n\nAddress already in use.",
            ),
        ]);
        assert_eq!(
            search_index(&notes, "Node missing file", "en", None, &Default::default())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            search_index(
                &notes,
                "EADDRINUSE address already in use",
                "en",
                None,
                &Default::default()
            )
            .unwrap()
            .len(),
            2
        );
    }

    #[test]
    fn qualified_python_exceptions_reuse_short_class_aliases() {
        let notes = index(&[(
            "decode.md",
            "---\nid: decode\nlanguage: python\nerror_code: DecodeError\n---\n# Decode input\n\nDecodeError means the input cannot be decoded.",
        )]);
        let query = "Traceback (most recent call last):\n  File \"decoder.py\", line 19\ncodec.parser.DecodeError: input cannot be decoded";
        let results = search_index(&notes, query, "en", None, &Default::default()).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.metadata.id, "decode");
    }

    #[test]
    fn explicit_ids_and_unstructured_multiline_questions_keep_their_context() {
        let notes = index(&[(
            "manual.md",
            "---\nid: manual\n---\n# Local recipe\n\nRotate the token to recover the widget.",
        )]);
        let query = "error[E9999]: unknown error\nSee unknown:manual";
        assert_eq!(
            search_index(&notes, query, "en", None, &Default::default())
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            search_index(
                &notes,
                "rotate token\nrecover widget",
                "en",
                None,
                &Default::default()
            )
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn recognized_exception_classes_allow_specific_supporting_symptom_notes() {
        let notes = index(&[
            (
                "class.md",
                "---\nid: class\nlanguage: python\nerror_code: ImportError\n---\n# Python ImportError\n\nCheck the import.",
            ),
            (
                "specific.md",
                "---\nid: specific\nlanguage: python\ntags: [python]\nkeywords: [dependency initialization cycle]\n---\n# Dependency initialization cycle\n\nBreak the dependency initialization cycle.",
            ),
            (
                "different.md",
                "---\nid: different\nlanguage: python\nerror_code: 422\ntags: [python]\nkeywords: [dependency initialization cycle]\n---\n# Different diagnostic\n\nA dependency initialization cycle can occur here too.",
            ),
        ]);
        let input = "Traceback (most recent call last):\n  File \"startup.py\", line 12\nImportError: dependency initialization cycle";
        let results = search_index(&notes, input, "en", None, &Default::default()).unwrap();
        assert!(results.iter().any(|r| r.document.metadata.id == "specific"));
        assert!(
            !results
                .iter()
                .any(|r| r.document.metadata.id == "different")
        );
        assert!(
            search_index(
                &notes,
                &input.replace("ImportError", "UnknownCustomError"),
                "en",
                None,
                &Default::default(),
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn search_retains_evidence_for_each_diagnostic_and_explain_can_focus_the_primary() {
        let notes = index(&[
            (
                "first.md",
                "---\nid: first\nerror_code: E0308\n---\n# Mismatched types\n\nBorrow a string.",
            ),
            (
                "second.md",
                "---\nid: second\nerror_code: E0382\n---\n# Moved value\n\nBorrow the value.",
            ),
        ]);
        let input = "error[E0308]: mismatched types\n --> first.rs:2:3\nerror[E0382]: borrow of moved value\n --> second.rs:8:4";
        assert_eq!(
            search_index(&notes, input, "en", None, &Default::default())
                .unwrap()
                .len(),
            2
        );
        let primary = crate::diagnostics::parse_primary(input).unwrap();
        assert_eq!(
            search_index(&notes, input, "en", Some(&primary), &Default::default())
                .unwrap()
                .len(),
            1
        );
    }
}
