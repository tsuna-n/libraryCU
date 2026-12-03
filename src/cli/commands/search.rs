use anyhow::Result;
use serde::Serialize;

use crate::cli::args::SearchArgs;
use crate::{answer, config, knowledge, output, scanner};

#[derive(Serialize)]
struct SearchWithTrace<'a> {
    results: &'a [knowledge::SearchResult],
    trace: knowledge::rag::RetrievalTrace,
}

pub fn run(args: SearchArgs) -> Result<()> {
    let root = scanner::find_project_root(&args.project)?;
    let loaded_config = config::load()?;
    let language = answer::choose_language(&loaded_config.config.output.language, &args.query);
    let scope = if args.project_only {
        knowledge::retrieval::RetrievalScope::Project
    } else {
        knowledge::retrieval::RetrievalScope::All
    };
    let retrieved =
        knowledge::retrieval::retrieve_with_scope(&root, &args.query, &language, scope)?;
    let results: Vec<_> = retrieved
        .results
        .into_iter()
        .filter(answer::is_adequate)
        .take(
            args.limit
                .map_or(if args.json { usize::MAX } else { 10 }, |limit| limit.get()),
        )
        .collect();
    let trace = if args.trace {
        Some(knowledge::rag::trace_search(
            &root,
            &args.query,
            &language,
            scope,
            knowledge::rag::CacheOptions::default(),
        )?)
    } else {
        None
    };
    if args.json {
        if let Some(trace) = trace {
            let wrapped = SearchWithTrace {
                results: &results,
                trace,
            };
            println!("{}", serde_json::to_string_pretty(&wrapped)?);
        } else {
            println!("{}", serde_json::to_string_pretty(&results)?);
        }
    } else {
        output::terminal::print_search_results(
            &crate::security::redact_sensitive(&args.query),
            &results,
            &language,
        );
        if let Some(trace) = &trace {
            eprint!("\n{}", knowledge::rag::format_trace_text(trace));
        }
    }
    for invalid in retrieved.invalid {
        output::warning(&format!(
            "Invalid knowledge document {}: {}; run `lbc index` for details",
            invalid.path, invalid.error
        ));
    }
    Ok(())
}
