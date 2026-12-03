use anyhow::Result;

use crate::{
    cli::args::IngestArgs,
    knowledge::ingest::{IngestOptions, ingest},
};

pub fn run(args: IngestArgs) -> Result<()> {
    let report = ingest(IngestOptions {
        source: &args.source,
        project: &args.project,
        collection: &args.collection,
        default_kind: &args.kind,
        memory_tier: args.tier.as_deref(),
        update: args.update,
        dry_run: args.dry_run,
        max_items: args.max_items as usize,
    })?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let mode = if report.dry_run { " (dry-run)" } else { "" };
        println!(
            "Ingest summary{mode}\n  Collection: {}\n  Created: {}\n  Updated: {}\n  Unchanged: {}\n  Skipped conflicts: {}\n  Errors: {}",
            report.collection,
            report.created,
            report.updated,
            report.unchanged,
            report.skipped_conflicts,
            report.errors
        );
        for item in &report.items {
            let detail = item
                .detail
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            println!(
                "  [{:?}] {} ({}){detail}",
                item.action, item.source_id, item.origin
            );
        }
    }

    Ok(())
}
