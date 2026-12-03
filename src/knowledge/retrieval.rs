use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Result;

use super::{
    InvalidDocument, KnowledgeDocument, KnowledgeIndex, SearchResult,
    index::{Candidate, candidate_is_adequate},
};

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

/// The single retrieval entry point used by search, ask, explain, and chat.
pub fn retrieve(project: &Path, query: &str) -> Result<RetrievalReport> {
    let language = if query
        .chars()
        .any(|character| ('\u{0E00}'..='\u{0E7F}').contains(&character))
    {
        "th"
    } else {
        "en"
    };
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

/// Validated, fingerprint-checked in-memory store + index session for interactive
/// and long-lived callers (`mcp`, `tui`, `chat`). Automatically reloads if any
/// watched knowledge store or project manifest changes on disk.
pub struct KnowledgeSession {
    project_root: PathBuf,
    scope: RetrievalScope,
    loaded: Option<CachedStore>,
}

struct CachedStore {
    fingerprint: StoreFingerprint,
    project: crate::scanner::ProjectInfo,
    index: KnowledgeIndex,
    invalid: Vec<InvalidDocument>,
    non_effective_ids: HashSet<String>,
}

#[derive(PartialEq, Eq)]
struct StoreFingerprint {
    entries: Vec<FingerprintEntry>,
}

#[derive(PartialEq, Eq)]
struct FingerprintEntry {
    path: PathBuf,
    state: EntryState,
}

#[derive(PartialEq, Eq)]
enum EntryState {
    Absent,
    InvalidOrSymlink,
    Present {
        is_dir: bool,
        len: u64,
        modified: Option<SystemTime>,
        #[cfg(unix)]
        ino: u64,
        #[cfg(unix)]
        ctime: i64,
        #[cfg(unix)]
        ctime_nsec: i64,
        #[cfg(unix)]
        mode: u32,
    },
}

impl StoreFingerprint {
    fn capture(project_root: &Path, scope: RetrievalScope) -> Self {
        let mut entries = Vec::new();
        Self::stat_path(project_root, &mut entries);
        for manifest in [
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
            "bun.lock",
            "bun.lockb",
            "src",
            "app",
            "lib",
            "migrations",
        ] {
            Self::stat_path(&project_root.join(manifest), &mut entries);
        }
        Self::walk_tree(&project_root.join("knowledge"), &mut entries);
        Self::walk_tree(&project_root.join(".lbc/knowledge"), &mut entries);
        if scope == RetrievalScope::All {
            Self::walk_tree(&super::storage::notes_dir(), &mut entries);
            Self::walk_tree(&super::packages::data_dir(), &mut entries);
        }
        Self { entries }
    }

    fn stat_path(path: &Path, entries: &mut Vec<FingerprintEntry>) {
        let state = match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => EntryState::InvalidOrSymlink,
            Ok(meta) => Self::present_state(&meta),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => EntryState::Absent,
            Err(_) => EntryState::InvalidOrSymlink,
        };
        entries.push(FingerprintEntry {
            path: path.to_path_buf(),
            state,
        });
    }

    fn walk_tree(root: &Path, entries: &mut Vec<FingerprintEntry>) {
        match fs::symlink_metadata(root) {
            Ok(meta) if meta.file_type().is_symlink() => {
                entries.push(FingerprintEntry {
                    path: root.to_path_buf(),
                    state: EntryState::InvalidOrSymlink,
                });
                return;
            }
            Ok(meta) if !meta.is_dir() => {
                entries.push(FingerprintEntry {
                    path: root.to_path_buf(),
                    state: Self::present_state(&meta),
                });
                return;
            }
            Ok(meta) => {
                entries.push(FingerprintEntry {
                    path: root.to_path_buf(),
                    state: Self::present_state(&meta),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                entries.push(FingerprintEntry {
                    path: root.to_path_buf(),
                    state: EntryState::Absent,
                });
                return;
            }
            Err(_) => {
                entries.push(FingerprintEntry {
                    path: root.to_path_buf(),
                    state: EntryState::InvalidOrSymlink,
                });
                return;
            }
        }
        for result in walkdir::WalkDir::new(root)
            .follow_links(false)
            .sort_by_file_name()
        {
            match result {
                Ok(entry) => {
                    if entry.depth() == 0 {
                        continue;
                    }
                    let state = match entry.metadata() {
                        Ok(meta) if meta.file_type().is_symlink() => EntryState::InvalidOrSymlink,
                        Ok(meta) => Self::present_state(&meta),
                        Err(_) => EntryState::InvalidOrSymlink,
                    };
                    entries.push(FingerprintEntry {
                        path: entry.into_path(),
                        state,
                    });
                }
                Err(_) => {
                    entries.push(FingerprintEntry {
                        path: root.to_path_buf(),
                        state: EntryState::InvalidOrSymlink,
                    });
                }
            }
        }
    }

    fn present_state(meta: &fs::Metadata) -> EntryState {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        EntryState::Present {
            is_dir: meta.is_dir(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: meta.ctime(),
            #[cfg(unix)]
            ctime_nsec: meta.ctime_nsec(),
            #[cfg(unix)]
            mode: meta.mode(),
        }
    }
}

impl KnowledgeSession {
    pub fn new(project: &Path, scope: RetrievalScope) -> Result<Self> {
        let project_root = crate::scanner::find_project_root(project)?;
        Ok(Self {
            project_root,
            scope,
            loaded: None,
        })
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    pub fn scope(&self) -> RetrievalScope {
        self.scope
    }

    fn ensure_fresh(&mut self) -> Result<&CachedStore> {
        let fingerprint = StoreFingerprint::capture(&self.project_root, self.scope);
        let up_to_date = self
            .loaded
            .as_ref()
            .is_some_and(|cached| cached.fingerprint == fingerprint);
        if !up_to_date {
            let project = crate::scanner::detect_project(&self.project_root)?;
            let loaded = super::loader::load_all_documents_with_scope(&project.root, self.scope)?;
            let mut effective = Vec::with_capacity(loaded.documents.len());
            let mut non_effective_ids = HashSet::new();
            for document in loaded.documents {
                if document.effective {
                    effective.push(document);
                } else {
                    non_effective_ids.insert(document.source_id);
                }
            }
            let index = KnowledgeIndex::build(effective);
            self.loaded = Some(CachedStore {
                fingerprint,
                project,
                index,
                invalid: loaded.invalid,
                non_effective_ids,
            });
        }
        Ok(self.loaded.as_ref().expect("cached store initialized"))
    }

    pub fn retrieve(&mut self, query: &str, language: &str) -> Result<RetrievalReport> {
        validate_query(query)?;
        let cached = self.ensure_fresh()?;
        Ok(RetrievalReport {
            results: search_index(&cached.index, query, language, None, &cached.project)?,
            invalid: cached.invalid.clone(),
        })
    }

    pub fn retrieve_diagnostic(
        &mut self,
        input: &str,
        diagnostic: &crate::diagnostics::Diagnostic,
    ) -> Result<RetrievalReport> {
        let language = if input
            .chars()
            .any(|c| ('\u{0e00}'..='\u{0e7f}').contains(&c))
        {
            "th"
        } else {
            "en"
        };
        let cached = self.ensure_fresh()?;
        Ok(RetrievalReport {
            results: search_index(
                &cached.index,
                input,
                language,
                Some(diagnostic),
                &cached.project,
            )?,
            invalid: cached.invalid.clone(),
        })
    }

    pub fn documents(&mut self) -> Result<(&[KnowledgeDocument], &[InvalidDocument])> {
        let cached = self.ensure_fresh()?;
        Ok((cached.index.documents(), &cached.invalid))
    }

    pub fn inspect(&mut self, reference: &str) -> Result<&KnowledgeDocument> {
        let cached = self.ensure_fresh()?;
        if cached.non_effective_ids.contains(reference) {
            anyhow::bail!(
                "knowledge entry is overridden or invalid; inspect an effective ID returned by search"
            );
        }
        super::storage::resolve_entry(cached.index.documents(), reference)
    }

    pub fn project_info(&mut self) -> Result<&crate::scanner::ProjectInfo> {
        let cached = self.ensure_fresh()?;
        Ok(&cached.project)
    }
}

pub(crate) fn retrieve_diagnostic_for_project(
    project: &crate::scanner::ProjectInfo,
    input: &str,
    diagnostic: &crate::diagnostics::Diagnostic,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    let language = if input
        .chars()
        .any(|c| ('\u{0e00}'..='\u{0e7f}').contains(&c))
    {
        "th"
    } else {
        "en"
    };
    retrieve_documents_for_project(project, input, language, Some(diagnostic), scope)
}

fn retrieve_documents(
    project: &Path,
    query: &str,
    language: &str,
    diagnostic: Option<&crate::diagnostics::Diagnostic>,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    let project = crate::scanner::detect_project(project)?;
    retrieve_documents_for_project(&project, query, language, diagnostic, scope)
}

fn retrieve_documents_for_project(
    project: &crate::scanner::ProjectInfo,
    query: &str,
    language: &str,
    diagnostic: Option<&crate::diagnostics::Diagnostic>,
    scope: RetrievalScope,
) -> Result<RetrievalReport> {
    let loaded = super::loader::load_all_documents_with_scope(&project.root, scope)?;
    let documents = loaded
        .documents
        .into_iter()
        .filter(|document| document.effective)
        .collect();
    Ok(RetrievalReport {
        results: search_index(
            &KnowledgeIndex::build(documents),
            query,
            language,
            diagnostic,
            project,
        )?,
        invalid: loaded.invalid,
    })
}

pub(crate) fn search_index(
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
        return Ok(index.search_with_project(query, language, project, select_candidates));
    }
    let diagnostic_count = diagnostics.len();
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
                    |normalized, idx, mut candidates| {
                        if let Some(code) = diagnostic.code.as_deref() {
                            let code = if diagnostic.source.as_deref() == Some("python") {
                                code.rsplit('.').next().unwrap_or(code)
                            } else {
                                code
                            };
                            // Removing log noise must not turn an unsupported exception into a known fix.
                            if !candidates.iter().any(|candidate| {
                                supports_code_in_doc(idx, candidate.position, code)
                            }) {
                                candidates.retain(|candidate| {
                                    candidate.match_reason
                                        == super::index::PYTHON_ERROR_FALLBACK_REASON
                                });
                            }
                        }
                        select_candidates(normalized, idx, candidates)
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
    if diagnostic_count > 1 && combined.len() > 1 {
        combined.sort_by(|left, right| {
            is_adequate(right)
                .cmp(&is_adequate(left))
                .then_with(|| {
                    (right.match_reason == "exact error code")
                        .cmp(&(left.match_reason == "exact error code"))
                })
                .then_with(|| {
                    (right.match_reason == "exact identifier")
                        .cmp(&(left.match_reason == "exact identifier"))
                })
                .then_with(|| {
                    (right.match_reason == "title match").cmp(&(left.match_reason == "title match"))
                })
                .then_with(|| right.score.cmp(&left.score))
                .then_with(|| left.document.title.cmp(&right.document.title))
                .then_with(|| left.source_id.cmp(&right.source_id))
                .then_with(|| left.source_locator.cmp(&right.source_locator))
        });
    }
    Ok(combined)
}

fn supports_code_in_doc(index: &KnowledgeIndex, position: usize, code: &str) -> bool {
    let code = code.to_lowercase();
    let doc = &index.documents()[position];
    index
        .error_code_lower(position)
        .is_some_and(|value| value == code)
        || doc
            .metadata
            .keywords
            .iter()
            .chain(&doc.metadata.tags)
            .any(|value| super::index::contains_term(&value.to_lowercase(), &code))
        || super::index::contains_term(index.title_lower(position), &code)
        || index
            .title_th_lower(position)
            .is_some_and(|th| super::index::contains_term(th, &code))
        || super::index::contains_term(index.body_lower(position), &code)
}

pub fn is_adequate(result: &SearchResult) -> bool {
    result.match_reason != super::index::PYTHON_ERROR_FALLBACK_REASON
        && (matches!(
            result.match_reason.as_str(),
            "exact error code" | "exact identifier" | "title match"
        ) || (result.query_terms > 0 && result.matched_terms * 3 >= result.query_terms * 2))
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

fn select_candidates(
    normalized: &str,
    index: &KnowledgeIndex,
    mut candidates: Vec<Candidate>,
) -> Vec<Candidate> {
    let docs = index.documents();
    let known_codes: Vec<&str> = candidates
        .iter()
        .filter_map(|candidate| index.error_code_lower(candidate.position))
        .collect();
    let required_codes: Vec<&str> = normalized
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| {
            word.starts_with("err_")
                || known_codes.iter().any(|code| {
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
    let matches_id = |candidate: &Candidate| {
        super::index::contains_identifier(normalized, index.source_id_lower(candidate.position))
            || normalized == index.id_lower(candidate.position)
    };
    let explicit_id = candidates.iter().any(&matches_id);
    let exact_codes: Vec<&str> = candidates
        .iter()
        .filter(|c| c.match_reason == "exact error code")
        .filter_map(|c| index.error_code_lower(c.position))
        .collect();
    candidates.retain(|candidate| {
        if candidate.match_reason == super::index::PYTHON_ERROR_FALLBACK_REASON {
            return true;
        }
        if explicit_id {
            return matches_id(candidate);
        }
        let doc = &docs[candidate.position];
        candidate_is_adequate(candidate)
            && (candidate.match_reason == "exact error code"
                || required_codes.is_empty()
                || required_codes
                    .iter()
                    .any(|code| supports_code_in_doc(index, candidate.position, code)))
            && (exact_codes.is_empty()
                || candidate.match_reason == "exact error code"
                || exact_codes.iter().any(|code| {
                    super::index::contains_term(index.title_lower(candidate.position), code)
                        || index
                            .title_th_lower(candidate.position)
                            .is_some_and(|th| super::index::contains_term(th, code))
                        || (doc.metadata.error_code.is_none()
                            && super::index::contains_term(
                                index.body_lower(candidate.position),
                                code,
                            ))
                })
                // A broad exception class can have a more specific untyped symptom note.
                || (doc.metadata.error_code.is_none()
                    && exact_codes
                        .iter()
                        .any(|code| code.ends_with("error") || code.ends_with("exception"))
                    && doc
                        .metadata
                        .keywords
                        .iter()
                        .chain(&doc.metadata.tags)
                        .any(|phrase| {
                            phrase.split_whitespace().count() > 1
                                && super::index::contains_term(normalized, &phrase.to_lowercase())
                        })))
    });
    if !explicit_id && exact_codes.is_empty() {
        let mut phrases: Vec<String> = candidates
            .iter()
            .filter(|candidate| candidate_is_adequate(candidate))
            .flat_map(|candidate| {
                let doc = &docs[candidate.position];
                doc.metadata.keywords.iter().chain(&doc.metadata.tags)
            })
            .filter(|phrase| {
                phrase.contains(' ')
                    || phrase
                        .chars()
                        .any(|c| ('\u{0E00}'..='\u{0E7F}').contains(&c))
            })
            .filter(|phrase| super::index::contains_term(normalized, &phrase.to_lowercase()))
            .map(|phrase| phrase.to_lowercase())
            .collect();
        let longest_phrase = phrases
            .iter()
            .map(|phrase| phrase.chars().count())
            .max()
            .unwrap_or(0);
        phrases.retain(|phrase| phrase.chars().count() == longest_phrase);
        let tool_is_named =
            |tool: &str| super::index::contains_term(normalized, &tool.to_lowercase());
        let named_runtimes: HashSet<_> = candidates
            .iter()
            .filter(|candidate| {
                longest_phrase == 0 && candidate.query_terms > 1 && candidate_is_adequate(candidate)
            })
            .filter_map(|candidate| {
                let metadata = &docs[candidate.position].metadata;
                let tool = metadata.tool.as_deref()?;
                let language = metadata.language.as_deref()?;
                (language.eq_ignore_ascii_case(tool) && tool_is_named(tool))
                    .then(|| language.to_lowercase())
            })
            .collect();
        let tool_is_supported = |candidate: &Candidate| {
            let metadata = &docs[candidate.position].metadata;
            candidate.match_reason == "title match"
                || named_runtimes.is_empty()
                || !metadata
                    .language
                    .as_ref()
                    .is_some_and(|language| named_runtimes.contains(&language.to_lowercase()))
                || metadata.tool.as_deref().is_none_or(tool_is_named)
        };
        let lexical_score = |candidate: &Candidate| {
            candidate.score - candidate.source_weight - candidate.project_context_weight
        };
        let best_score = candidates
            .iter()
            .filter(|candidate| candidate_is_adequate(candidate) && tool_is_supported(candidate))
            .map(&lexical_score)
            .max()
            .unwrap_or(0);
        candidates.retain(|candidate| {
            let doc = &docs[candidate.position];
            !candidate_is_adequate(candidate)
                || candidate.match_reason == "title match"
                || if longest_phrase > 0 {
                    // A recorded symptom is equally valid in Markdown and metadata.
                    phrases.iter().any(|phrase| {
                        doc.metadata
                            .keywords
                            .iter()
                            .chain(&doc.metadata.tags)
                            .any(|value| value.to_lowercase() == *phrase)
                            || super::index::contains_term(
                                index.title_lower(candidate.position),
                                phrase,
                            )
                            || index
                                .title_th_lower(candidate.position)
                                .is_some_and(|th| super::index::contains_term(th, phrase))
                            || super::index::contains_term(
                                index.body_lower(candidate.position),
                                phrase,
                            )
                    })
                } else {
                    // Broad runtime overlap alone does not support a tool-specific supplement.
                    tool_is_supported(candidate)
                        && (doc.kind == "concept" || lexical_score(candidate) * 3 >= best_score * 2)
                }
        });
    }
    let has_evidence = candidates.iter().any(candidate_is_adequate);
    candidates.retain(|candidate| !has_evidence || candidate_is_adequate(candidate));
    candidates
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
        index.search_with_project(query, "en", &Default::default(), select_candidates)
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

    #[test]
    fn cross_diagnostic_results_rank_exact_code_ahead_of_generic_wrapper() {
        let notes = index(&[
            (
                "cargo.md",
                "---\nid: cargo-compile\nlanguage: rust\ntool: cargo\ntags: [cargo, compile]\n---\n# Cargo build could not compile\n\nCheck cargo compile output.",
            ),
            (
                "e0308.md",
                "---\nid: e0308\nerror_code: E0308\nlanguage: rust\n---\n# Mismatched types\n\nBorrow the value.",
            ),
        ]);
        let input =
            "error: could not compile `app`\nerror[E0308]: mismatched types\n --> src/main.rs:4:5";
        let results = search_index(&notes, input, "en", None, &Default::default()).unwrap();
        assert_eq!(results[0].document.metadata.id, "e0308");
        assert_eq!(results[0].match_reason, "exact error code");
    }

    #[test]
    fn knowledge_session_reuses_cache_and_invalidates_when_store_changes() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join(".lbc/knowledge");
        std::fs::create_dir_all(&store).unwrap();
        let note_path = store.join("alpha.md");
        std::fs::write(
            &note_path,
            "---\nid: alpha\n---\n# Alpha note\n\nOriginal alpha solution.",
        )
        .unwrap();

        let mut session = KnowledgeSession::new(root.path(), RetrievalScope::Project).unwrap();
        let first = session.retrieve("alpha solution", "en").unwrap();
        assert_eq!(first.results.len(), 1);
        assert!(first.results[0].excerpt.contains("Original alpha"));

        // Cached repeat hit
        let second = session.retrieve("alpha solution", "en").unwrap();
        assert_eq!(second.results[0].source_id, "project:alpha");

        // Modify on disk and add another note; fingerprint must invalidate cleanly.
        std::fs::write(
            &note_path,
            "---\nid: alpha\n---\n# Alpha note\n\nUpdated alpha solution with longer text.",
        )
        .unwrap();
        std::fs::write(
            store.join("beta.md"),
            "---\nid: beta\n---\n# Beta note\n\nBeta recovery guide.",
        )
        .unwrap();

        let updated = session.retrieve("alpha solution", "en").unwrap();
        assert!(updated.results[0].excerpt.contains("Updated alpha"));
        let beta = session.retrieve("beta recovery", "en").unwrap();
        assert_eq!(beta.results[0].source_id, "project:beta");
        assert_eq!(session.inspect("project:beta").unwrap().metadata.id, "beta");

        std::fs::remove_file(store.join("beta.md")).unwrap();
        assert!(session.inspect("project:beta").is_err());
    }
}
