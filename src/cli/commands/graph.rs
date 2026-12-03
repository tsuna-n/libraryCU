use anyhow::{Result, bail};

use crate::{
    cli::args::GraphArgs,
    knowledge::{graph::KnowledgeGraph, loader, retrieval::RetrievalScope, storage},
    scanner,
};

pub fn run(args: GraphArgs) -> Result<()> {
    let root = scanner::find_project_root(&args.project)?;

    if args.link_to.is_some() || args.supersedes.is_some() {
        let Some(source_id) = args.source_id.as_deref() else {
            bail!("provide SOURCE_ID when using --link-to or --supersedes");
        };
        let (target, as_supersedes) = if let Some(target) = args.supersedes.as_deref() {
            (target, true)
        } else {
            (args.link_to.as_deref().unwrap(), false)
        };
        let updated = storage::link_entry(source_id, target, as_supersedes, &root)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&updated)?);
        } else {
            let relation = if as_supersedes {
                "supersedes"
            } else {
                "references"
            };
            println!("Linked {} --({relation})--> {}", updated.source_id, target);
        }
        return Ok(());
    }

    let scope = if args.project_only {
        RetrievalScope::Project
    } else {
        RetrievalScope::All
    };
    let report = loader::load_all_documents_with_scope(&root, scope)?;
    let effective: Vec<_> = report
        .documents
        .into_iter()
        .filter(|doc| doc.effective)
        .collect();
    let graph = KnowledgeGraph::build(&effective);

    if let Some(source_id) = args.source_id.as_deref() {
        let neighborhood = graph.neighbors(source_id, args.hops as usize, args.inferred)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&neighborhood)?);
        } else {
            println!(
                "Knowledge graph for {} ({} [{}])",
                neighborhood.seed, neighborhood.seed_title, neighborhood.seed_kind
            );
            if !neighborhood.superseded_by.is_empty() {
                println!("  Superseded by: {}", neighborhood.superseded_by.join(", "));
            }
            println!("  Outgoing links ({}):", neighborhood.outgoing.len());
            for edge in &neighborhood.outgoing {
                let detail = edge
                    .detail
                    .as_deref()
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default();
                println!("    --[{:?}]--> {}{detail}", edge.kind, edge.to);
            }
            println!("  Incoming backlinks ({}):", neighborhood.incoming.len());
            for edge in &neighborhood.incoming {
                let detail = edge
                    .detail
                    .as_deref()
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default();
                println!("    <--[{:?}]-- {}{detail}", edge.kind, edge.from);
            }
            if !neighborhood.reachable.is_empty() {
                println!(
                    "  Reachable within {} hop(s) ({}):",
                    args.hops,
                    neighborhood.reachable.len()
                );
                for node in &neighborhood.reachable {
                    println!(
                        "    [hop {} | {} {:?}] {} — {} [{}]",
                        node.hop,
                        node.direction,
                        node.via_edge_kind,
                        node.source_id,
                        node.title,
                        node.kind
                    );
                }
            }
        }
    } else {
        let stats = graph.stats();
        if args.json {
            println!("{}", serde_json::to_string_pretty(&stats)?);
        } else {
            println!(
                "Knowledge graph summary\n  Nodes: {}\n  Explicit links: {}\n  Inferred links: {}\n  Pinned memories: {}\n  Superseded memories: {}\n  Orphan nodes: {}\n  Broken links: {}",
                stats.nodes,
                stats.explicit_edges,
                stats.inferred_edges,
                stats.pinned_nodes,
                stats.superseded_nodes,
                stats.orphan_nodes,
                stats.broken_links.len()
            );
            if !stats.top_hubs.is_empty() {
                println!("  Top connected hubs:");
                for hub in &stats.top_hubs {
                    println!(
                        "    {} (in={}, out={}) — {}",
                        hub.source_id, hub.in_degree, hub.out_degree, hub.title
                    );
                }
            }
            for broken in &stats.broken_links {
                println!(
                    "  Broken {:?}: {} -> {}",
                    broken.kind, broken.from, broken.target
                );
            }
        }
    }
    Ok(())
}
