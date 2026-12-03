use anyhow::{Result, bail};

use crate::{
    cli::args::EvalArgs,
    knowledge::{
        eval::{EvalOptions, run_eval},
        retrieval::RetrievalScope,
    },
};

pub fn run(args: EvalArgs) -> Result<()> {
    if let Some(min_mrr) = args.min_mrr
        && (!min_mrr.is_finite() || !(0.0..=1.0).contains(&min_mrr))
    {
        bail!("--min-mrr must be between 0.0 and 1.0");
    }

    let scope = if args.project_only {
        RetrievalScope::Project
    } else {
        RetrievalScope::All
    };

    let report = run_eval(EvalOptions {
        dataset_path: &args.dataset,
        project: &args.project,
        scope,
        default_max_tokens: args.max_tokens,
        expand_graph: args.expand_graph,
        include_pinned: args.include_pinned,
        collection: args.collection.as_deref(),
    })?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let s = &report.summary;
        println!(
            "libraryCube RAG Eval\n  Cases: {}/{} passed ({} positive, {} no-match)\n  Top-1 Hit Rate: {:.1}%\n  Recall:         {:.1}%\n  Precision:      {:.1}%\n  MRR:            {:.4}\n  No-Match Acc:   {:.1}%\n  Avg Tokens:     {:.0}\n  Latency:        p50 {:.2} ms | p95 {:.2} ms",
            s.passed_cases,
            s.total_cases,
            s.positive_cases,
            s.no_match_cases,
            s.top1_hit_rate * 100.0,
            s.recall * 100.0,
            s.precision * 100.0,
            s.mrr,
            s.no_match_accuracy * 100.0,
            s.avg_used_tokens,
            s.p50_latency_ms,
            s.p95_latency_ms
        );
        for case in &report.cases {
            let mark = if case.passed { "PASS" } else { "FAIL" };
            println!(
                "  [{mark}] {} (rr={:.2}, recall={:.2}, tokens={}, {:.2}ms) retrieved=[{}]",
                case.id,
                case.reciprocal_rank,
                case.recall,
                case.used_tokens,
                case.latency_ms,
                case.retrieved_sources.join(", ")
            );
            if !case.missing_sources.is_empty() {
                println!("         missing: [{}]", case.missing_sources.join(", "));
            }
        }
    }

    if let Some(min_mrr) = args.min_mrr
        && report.summary.mrr < min_mrr
    {
        bail!(
            "RAG eval MRR {:.4} is below required --min-mrr {:.4}",
            report.summary.mrr,
            min_mrr
        );
    }

    Ok(())
}
