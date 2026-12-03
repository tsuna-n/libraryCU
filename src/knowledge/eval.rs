//! Native offline RAG evaluation harness (`lbc eval`).
//!
//! Runs local JSON/JSONL evaluation suites directly against `rag::build_context`
//! and computes Top-1, Recall@K, MRR, Precision, No-Match Abstention Accuracy,
//! token usage, and latency percentiles with zero external tooling.

use std::{collections::HashSet, path::Path, time::Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    answer,
    knowledge::{
        rag::{CacheOptions, ContextRequest, PackOptions, build_context},
        retrieval::RetrievalScope,
    },
    security::files,
};

const MAX_DATASET_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct EvalCase {
    pub id: String,
    pub query: String,
    #[serde(default)]
    pub expected_sources: Vec<String>,
    #[serde(default)]
    pub expect_no_match: bool,
    pub max_tokens: Option<usize>,
    pub collection: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EvalOptions<'a> {
    pub dataset_path: &'a Path,
    pub project: &'a Path,
    pub scope: RetrievalScope,
    pub default_max_tokens: usize,
    pub expand_graph: bool,
    pub include_pinned: bool,
    pub collection: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalCaseResult {
    pub id: String,
    pub passed: bool,
    pub status: String,
    pub expected_sources: Vec<String>,
    pub retrieved_sources: Vec<String>,
    pub missing_sources: Vec<String>,
    pub reciprocal_rank: f64,
    pub recall: f64,
    pub precision: f64,
    pub used_tokens: usize,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalSummary {
    pub total_cases: usize,
    pub passed_cases: usize,
    pub positive_cases: usize,
    pub no_match_cases: usize,
    pub top1_hit_rate: f64,
    pub recall: f64,
    pub precision: f64,
    pub mrr: f64,
    pub no_match_accuracy: f64,
    pub avg_used_tokens: f64,
    pub p50_latency_ms: f64,
    pub p95_latency_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalReport {
    pub summary: EvalSummary,
    pub cases: Vec<EvalCaseResult>,
}

pub fn load_dataset(path: &Path) -> Result<Vec<EvalCase>> {
    let raw = files::read_text(path, MAX_DATASET_BYTES)
        .with_context(|| format!("failed to read eval dataset {}", path.display()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("eval dataset is empty");
    }
    let cases: Vec<EvalCase> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).context("invalid JSON array eval dataset")?
    } else {
        let mut parsed = Vec::new();
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let case: EvalCase = serde_json::from_str(line)
                .with_context(|| format!("invalid JSONL eval case at line {}", idx + 1))?;
            parsed.push(case);
        }
        parsed
    };
    if cases.is_empty() {
        bail!("eval dataset contains zero cases");
    }
    Ok(cases)
}

pub fn run_eval(options: EvalOptions<'_>) -> Result<EvalReport> {
    let project_root = crate::scanner::find_project_root(options.project)?;
    let cases = load_dataset(options.dataset_path)?;

    let mut results = Vec::with_capacity(cases.len());
    let mut latencies = Vec::with_capacity(cases.len());
    let mut total_tokens = 0usize;

    let mut positive_cases = 0usize;
    let mut top1_hits = 0usize;
    let mut recall_sum = 0.0_f64;
    let mut precision_sum = 0.0_f64;
    let mut mrr_sum = 0.0_f64;

    let mut no_match_cases = 0usize;
    let mut no_match_hits = 0usize;
    let mut passed_cases = 0usize;

    for case in cases {
        let started = Instant::now();
        let language = answer::choose_language("auto", &case.query);
        let pack = build_context(
            &project_root,
            ContextRequest {
                query: &case.query,
                language: &language,
                scope: options.scope,
                cache: CacheOptions::default(),
                pack: PackOptions {
                    max_tokens: case.max_tokens.unwrap_or(options.default_max_tokens),
                    include_trace: false,
                    ..PackOptions::default()
                },
                embedder: None,
                expand_graph: options.expand_graph,
                include_pinned: options.include_pinned,
                collection: case.collection.as_deref().or(options.collection),
                kind: case.kind.as_deref(),
                include_expired: false,
            },
        )?;
        let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
        latencies.push(latency_ms);
        total_tokens += pack.used_tokens;

        // Deduplicated retrieved source_ids in rank order.
        let mut seen = HashSet::new();
        let mut retrieved_sources = Vec::new();
        for chunk in &pack.chunks {
            if seen.insert(chunk.source_id.clone()) {
                retrieved_sources.push(chunk.source_id.clone());
            }
        }

        let (passed, rr, recall, precision, missing) = if case.expect_no_match {
            no_match_cases += 1;
            let ok = pack.status == "no_match" && retrieved_sources.is_empty();
            if ok {
                no_match_hits += 1;
            }
            (
                ok,
                if ok { 1.0 } else { 0.0 },
                if ok { 1.0 } else { 0.0 },
                if ok { 1.0 } else { 0.0 },
                Vec::new(),
            )
        } else {
            positive_cases += 1;
            let expected_set: HashSet<&str> =
                case.expected_sources.iter().map(String::as_str).collect();
            let first_match_rank = retrieved_sources
                .iter()
                .position(|src| expected_set.contains(src.as_str()));
            let rr = first_match_rank.map_or(0.0, |pos| 1.0 / (pos + 1) as f64);
            if first_match_rank == Some(0) {
                top1_hits += 1;
            }
            let retrieved_set: HashSet<&str> =
                retrieved_sources.iter().map(String::as_str).collect();
            let matched = expected_set
                .iter()
                .filter(|src| retrieved_set.contains(**src))
                .count();
            let recall = if expected_set.is_empty() {
                1.0
            } else {
                matched as f64 / expected_set.len() as f64
            };
            let precision = if retrieved_sources.is_empty() {
                0.0
            } else {
                let rel = retrieved_sources
                    .iter()
                    .filter(|src| expected_set.contains(src.as_str()))
                    .count();
                rel as f64 / retrieved_sources.len() as f64
            };
            let missing: Vec<String> = case
                .expected_sources
                .iter()
                .filter(|src| !retrieved_set.contains(src.as_str()))
                .cloned()
                .collect();
            recall_sum += recall;
            precision_sum += precision;
            mrr_sum += rr;
            let ok = matched > 0 && missing.is_empty();
            (ok, rr, recall, precision, missing)
        };

        if passed {
            passed_cases += 1;
        }

        results.push(EvalCaseResult {
            id: case.id,
            passed,
            status: pack.status.to_owned(),
            expected_sources: case.expected_sources,
            retrieved_sources,
            missing_sources: missing,
            reciprocal_rank: rr,
            recall,
            precision,
            used_tokens: pack.used_tokens,
            latency_ms,
        });
    }

    let total_cases = results.len();
    let ratio = |num: f64, den: usize| -> f64 { if den == 0 { 1.0 } else { num / den as f64 } };

    latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50_latency_ms = percentile(&latencies, 0.50);
    let p95_latency_ms = percentile(&latencies, 0.95);

    Ok(EvalReport {
        summary: EvalSummary {
            total_cases,
            passed_cases,
            positive_cases,
            no_match_cases,
            top1_hit_rate: ratio(top1_hits as f64, positive_cases),
            recall: ratio(recall_sum, positive_cases),
            precision: ratio(precision_sum, positive_cases),
            mrr: ratio(mrr_sum, positive_cases),
            no_match_accuracy: ratio(no_match_hits as f64, no_match_cases),
            avg_used_tokens: total_tokens as f64 / total_cases as f64,
            p50_latency_ms,
            p95_latency_ms,
        },
        cases: results,
    })
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn evaluates_positive_and_no_match_cases_with_mrr_and_recall() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("repo");
        fs::create_dir_all(project.join(".lbc/knowledge")).unwrap();
        fs::write(
            project.join(".lbc/knowledge/borrow.md"),
            "---\nid: borrow-fix\ntitle: Rust E0308 Borrow\nerror_code: E0308\n---\n## Solution\nBorrow with &value.\n",
        )
        .unwrap();

        let dataset = dir.path().join("eval.json");
        fs::write(
            &dataset,
            r#"[
              {"id": "c1", "query": "E0308 borrow", "expected_sources": ["project:borrow-fix"]},
              {"id": "c2", "query": "intergalactic purple pineapple", "expect_no_match": true}
            ]"#,
        )
        .unwrap();

        let report = run_eval(EvalOptions {
            dataset_path: &dataset,
            project: &project,
            scope: RetrievalScope::Project,
            default_max_tokens: 1000,
            expand_graph: false,
            include_pinned: false,
            collection: None,
        })
        .unwrap();

        assert_eq!(report.summary.total_cases, 2);
        assert_eq!(report.summary.passed_cases, 2);
        assert!((report.summary.top1_hit_rate - 1.0).abs() < 1e-6);
        assert!((report.summary.mrr - 1.0).abs() < 1e-6);
        assert!((report.summary.no_match_accuracy - 1.0).abs() < 1e-6);
    }
}
