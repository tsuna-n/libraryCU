use serde::{Deserialize, Serialize};

pub const VALID_KINDS: &[&str] = &[
    "note",
    "concept",
    "troubleshooting",
    "decision",
    "fact",
    "preference",
    "pattern",
    "incident",
    "architecture",
];

pub const VALID_MEMORY_TIERS: &[&str] = &["working", "project", "long-term"];

pub fn is_valid_kind(kind: &str) -> bool {
    VALID_KINDS.contains(&kind)
}

pub fn is_valid_memory_tier(tier: &str) -> bool {
    VALID_MEMORY_TIERS.contains(&tier)
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(default)]
pub struct KnowledgeMetadata {
    pub id: String,
    pub kind: Option<String>,
    /// A source-qualified ID intentionally replaced by this document.
    pub overrides: Option<String>,
    /// Local knowledge IDs or source-qualified IDs; never fetched from the network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    pub language: Option<String>,
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    pub category: Option<String>,
    pub error_code: Option<String>,
    pub title: Option<String>,
    /// Optional Thai display title. `title` remains the canonical English title.
    pub title_th: Option<String>,
    pub tags: Vec<String>,
    pub keywords: Vec<String>,
    /// `unverified`, `user-reported`, or `recorded-check`.
    pub verification_status: Option<String>,
    /// Optional memory tier: `working`, `project`, or `long-term`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_tier: Option<String>,
    /// Optional collection/namespace (e.g. `adr`, `docs`, `runbooks`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    /// Pinned memories can be surfaced directly as core project context.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// Optional author/agent confidence score (0..=100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// Optional expiry timestamp in UTC Unix seconds; expired entries remain on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<u64>,
    /// Source-qualified ID superseded in timeline by this memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// Audit provenance (e.g. `cli`, `mcp:agent`, `ingest:docs/arch.md`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    /// UTC timestamps in seconds since the Unix epoch; absent in older notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at_unix: Option<u64>,
    /// Keep arbitrary YAML for edits; its map keys may not be JSON-compatible.
    #[serde(flatten, skip_serializing)]
    pub extra: std::collections::BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KnowledgeDocument {
    pub metadata: KnowledgeMetadata,
    pub title: String,
    pub body: String,
    /// Backward-compatible, human-readable source locator.
    pub path: String,
    /// `builtin`, `user`, `project`, or `package:<name>`.
    pub source: String,
    pub source_id: String,
    pub kind: String,
    pub verification_status: String,
    pub writable: bool,
    pub effective: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overridden_by: Option<String>,
}

/// Optional views of ordinary Markdown sections, not a second storage format.
#[derive(Debug, Clone, Serialize)]
pub struct TroubleshootingDetails {
    pub problem: String,
    pub solution: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_verification: Option<String>,
}

impl KnowledgeDocument {
    pub fn qualified_id(&self) -> &str {
        &self.source_id
    }

    pub fn troubleshooting_details(&self) -> Option<TroubleshootingDetails> {
        if self.kind != "troubleshooting" {
            return None;
        }
        let body = crate::security::redact_sensitive_cow(&self.body);
        let mut problem = String::new();
        let mut solution = String::new();
        let mut verification = String::new();
        #[derive(Copy, Clone, Eq, PartialEq)]
        enum Section {
            None,
            Problem,
            Solution,
            Verification,
            Done,
        }
        let mut current = Section::None;
        let mut found_problem = false;
        let mut found_solution = false;
        let mut found_verification = false;
        let mut fence: Option<(char, usize)> = None;

        for line in body.lines() {
            let trimmed = line.trim_start();
            if fence.is_none() {
                if trimmed.eq_ignore_ascii_case("## Problem") {
                    current = Section::Problem;
                    found_problem = true;
                    continue;
                }
                if trimmed.eq_ignore_ascii_case("## Solution") {
                    current = Section::Solution;
                    found_solution = true;
                    continue;
                }
                if trimmed.eq_ignore_ascii_case("## Verification") {
                    current = Section::Verification;
                    found_verification = true;
                    continue;
                }
                if current != Section::None
                    && (trimmed.starts_with("# ") || trimmed.starts_with("## "))
                {
                    current = Section::Done;
                }
            }
            match current {
                Section::Problem => {
                    if !problem.is_empty() {
                        problem.push('\n');
                    }
                    problem.push_str(line);
                }
                Section::Solution => {
                    if !solution.is_empty() {
                        solution.push('\n');
                    }
                    solution.push_str(line);
                }
                Section::Verification => {
                    if !verification.is_empty() {
                        verification.push('\n');
                    }
                    verification.push_str(line);
                }
                Section::None | Section::Done => {}
            }
            if let Some(marker @ ('`' | '~')) = trimmed.chars().next() {
                let length = trimmed.chars().take_while(|c| *c == marker).count();
                if length >= 3 {
                    match fence {
                        None => fence = Some((marker, length)),
                        Some((open, count))
                            if marker == open
                                && length >= count
                                && trimmed[length..].trim().is_empty() =>
                        {
                            fence = None
                        }
                        _ => {}
                    }
                }
            }
        }
        let finish = |found: bool, text: String| -> Option<String> {
            if !found {
                return None;
            }
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            for (count, (idx, _)) in trimmed.char_indices().enumerate() {
                if count == 1_000 {
                    let mut bounded = trimmed[..idx].to_owned();
                    bounded.push('…');
                    return Some(bounded);
                }
            }
            Some(trimmed.to_owned())
        };
        Some(TroubleshootingDetails {
            problem: finish(found_problem, problem)?,
            solution: finish(found_solution, solution)?,
            recorded_verification: finish(found_verification, verification),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::loader::parse_document;

    #[test]
    fn markdown_details_ignore_fenced_headings_redact_and_bound_sections() {
        let text = format!(
            "---\nid: capture\nkind: troubleshooting\n---\n## Problem\n\nA diagnostic example:\n````text\n## Solution\nNot the actual solution\n```\n````\n\n## Solution\n\npassword=fixture-secret\n{}\n\n## Verification\n\ncargo test\n",
            "borrow ".repeat(200)
        );
        let document = parse_document("capture.md", &text).unwrap();
        let details = document.troubleshooting_details().unwrap();
        assert!(details.problem.contains("Not the actual solution"));
        assert!(!details.solution.contains("fixture-secret"));
        assert!(details.solution.contains("borrow"));
        assert!(details.solution.chars().count() <= 1_001);
        assert_eq!(details.recorded_verification.as_deref(), Some("cargo test"));
        let plain = parse_document("old.md", "---\nid: old\n---\nPlain older Markdown.").unwrap();
        assert!(plain.troubleshooting_details().is_none());
    }
}
