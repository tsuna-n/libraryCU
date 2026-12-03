use anyhow::Result;

use crate::{
    answer,
    cli::args::{ContextArgs, ContextFormatArg},
    config,
    knowledge::{
        rag::{
            CacheOptions, ContextRequest, PackOptions, build_context, format_markdown,
            format_trace_text, format_xml,
        },
        retrieval::RetrievalScope,
    },
    output, scanner,
};

pub fn run(args: ContextArgs) -> Result<()> {
    let root = scanner::find_project_root(&args.project)?;
    let loaded_config = config::load()?;
    let language = answer::choose_language(&loaded_config.config.output.language, &args.query);
    let scope = if args.project_only {
        RetrievalScope::Project
    } else {
        RetrievalScope::All
    };

    let pack = build_context(
        &root,
        ContextRequest {
            query: &args.query,
            language: &language,
            scope,
            cache: CacheOptions {
                allow_disk: !args.no_cache,
                force_rebuild: false,
                create_dir_if_missing: false,
            },
            pack: PackOptions {
                max_tokens: args.max_tokens,
                max_chunks_per_doc: args.max_chunks_per_doc,
                merge_adjacent: !args.no_merge,
                dedup: !args.no_dedup,
                min_score: args.min_score,
                include_trace: args.trace,
            },
            embedder: None,
            expand_graph: args.expand_graph,
            include_pinned: args.include_pinned,
            collection: args.collection.as_deref(),
            kind: args.kind.as_deref(),
            include_expired: args.include_expired,
        },
    )?;

    match args.format {
        ContextFormatArg::Json => {
            println!("{}", serde_json::to_string_pretty(&pack)?);
        }
        ContextFormatArg::Markdown => {
            print!("{}", format_markdown(&pack));
            if let Some(trace) = &pack.trace {
                eprint!("\n{}", format_trace_text(trace));
            }
        }
        ContextFormatArg::Xml => {
            print!("{}", format_xml(&pack));
            if let Some(trace) = &pack.trace {
                eprint!("\n{}", format_trace_text(trace));
            }
        }
    }

    for invalid in &pack.invalid {
        output::warning(&format!(
            "Invalid knowledge document {}: {}; run `lbc index` for details",
            invalid.path, invalid.error
        ));
    }

    Ok(())
}
