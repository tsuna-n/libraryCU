//! Bidirectional Knowledge Graph over effective local Markdown memories.
//!
//! Tracks explicit links (`references`, `overrides`, `supersedes`) plus optional
//! inferred co-occurrence links (shared `error_code` or >= 2 shared tags) to
//! power `lbc graph`, MCP `traverse_graph`, and graph-assisted RAG expansion.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::{Result, bail};
use serde::Serialize;

use super::document::KnowledgeDocument;

const MAX_INFERRED_EDGES_PER_NODE: usize = 6;
const MIN_SHARED_TAGS_FOR_INFERRED: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    References,
    Overrides,
    Supersedes,
    RelatedTag,
}

impl EdgeKind {
    pub fn is_explicit(self) -> bool {
        !matches!(self, Self::RelatedTag)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReachableNode {
    pub source_id: String,
    pub title: String,
    pub kind: String,
    pub source: String,
    pub hop: usize,
    pub direction: &'static str,
    pub via_edge_kind: EdgeKind,
    pub via_source_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GraphNeighborhood {
    pub seed: String,
    pub seed_title: String,
    pub seed_kind: String,
    pub outgoing: Vec<GraphEdge>,
    pub incoming: Vec<GraphEdge>,
    pub superseded_by: Vec<String>,
    pub reachable: Vec<ReachableNode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GraphHub {
    pub source_id: String,
    pub title: String,
    pub in_degree: usize,
    pub out_degree: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrokenLink {
    pub from: String,
    pub target: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Serialize)]
pub struct GraphStats {
    pub nodes: usize,
    pub explicit_edges: usize,
    pub inferred_edges: usize,
    pub pinned_nodes: usize,
    pub superseded_nodes: usize,
    pub orphan_nodes: usize,
    pub broken_links: Vec<BrokenLink>,
    pub top_hubs: Vec<GraphHub>,
}

#[derive(Debug, Clone)]
struct NodeInfo {
    source_id: String,
    title: String,
    kind: String,
    source: String,
    pinned: bool,
}

pub struct KnowledgeGraph {
    nodes: HashMap<String, NodeInfo>,
    outgoing: HashMap<String, Vec<GraphEdge>>,
    incoming: HashMap<String, Vec<GraphEdge>>,
    broken_links: Vec<BrokenLink>,
    superseded_by: HashMap<String, Vec<String>>,
}

impl KnowledgeGraph {
    pub fn build(documents: &[KnowledgeDocument]) -> Self {
        let mut nodes = HashMap::with_capacity(documents.len());
        let mut bare_index: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut qualified_set: HashSet<&str> = HashSet::with_capacity(documents.len());

        for doc in documents {
            qualified_set.insert(doc.source_id.as_str());
            bare_index
                .entry(doc.metadata.id.as_str())
                .or_default()
                .push(doc.source_id.as_str());
            nodes.insert(
                doc.source_id.clone(),
                NodeInfo {
                    source_id: doc.source_id.clone(),
                    title: doc.title.clone(),
                    kind: doc.kind.clone(),
                    source: doc.source.clone(),
                    pinned: doc.metadata.pinned,
                },
            );
        }

        let mut outgoing: HashMap<String, Vec<GraphEdge>> = HashMap::new();
        let mut incoming: HashMap<String, Vec<GraphEdge>> = HashMap::new();
        let mut broken_links = Vec::new();
        let mut superseded_by: HashMap<String, Vec<String>> = HashMap::new();
        let mut edge_seen: HashSet<(String, String, EdgeKind)> = HashSet::new();

        let mut add_edge = |from: &str, to: &str, kind: EdgeKind, detail: Option<String>| {
            if from == to {
                return;
            }
            if !edge_seen.insert((from.to_owned(), to.to_owned(), kind)) {
                return;
            }
            let edge = GraphEdge {
                from: from.to_owned(),
                to: to.to_owned(),
                kind,
                detail,
            };
            outgoing
                .entry(from.to_owned())
                .or_default()
                .push(edge.clone());
            incoming.entry(to.to_owned()).or_default().push(edge);
        };

        let resolve_target = |raw: &str| -> Option<String> {
            if raw.contains(':') {
                qualified_set.contains(raw).then(|| raw.to_owned())
            } else {
                bare_index
                    .get(raw)
                    .filter(|matches| matches.len() == 1)
                    .map(|matches| matches[0].to_owned())
            }
        };

        for doc in documents {
            for reference in &doc.metadata.references {
                if let Some(target) = resolve_target(reference) {
                    add_edge(&doc.source_id, &target, EdgeKind::References, None);
                } else {
                    broken_links.push(BrokenLink {
                        from: doc.source_id.clone(),
                        target: reference.clone(),
                        kind: EdgeKind::References,
                    });
                }
            }
            if let Some(target) = doc.metadata.overrides.as_deref()
                && let Some(resolved) = resolve_target(target)
            {
                add_edge(&doc.source_id, &resolved, EdgeKind::Overrides, None);
            }
            if let Some(target) = doc.metadata.supersedes.as_deref() {
                if let Some(resolved) = resolve_target(target) {
                    add_edge(&doc.source_id, &resolved, EdgeKind::Supersedes, None);
                    superseded_by
                        .entry(resolved)
                        .or_default()
                        .push(doc.source_id.clone());
                } else {
                    broken_links.push(BrokenLink {
                        from: doc.source_id.clone(),
                        target: target.to_owned(),
                        kind: EdgeKind::Supersedes,
                    });
                }
            }
        }

        // Add bounded inferred edges for shared error_code or >= 2 shared tags.
        let mut by_code: HashMap<String, Vec<&str>> = HashMap::new();
        let mut doc_tags: Vec<(&str, HashSet<String>)> = Vec::with_capacity(documents.len());
        for doc in documents {
            if let Some(code) = doc.metadata.error_code.as_deref() {
                let norm = code.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    by_code
                        .entry(norm)
                        .or_default()
                        .push(doc.source_id.as_str());
                }
            }
            let tags: HashSet<String> = doc
                .metadata
                .tags
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            if tags.len() >= MIN_SHARED_TAGS_FOR_INFERRED {
                doc_tags.push((doc.source_id.as_str(), tags));
            }
        }

        let mut inferred_count: HashMap<String, usize> = HashMap::new();
        for (code, group) in by_code {
            if group.len() < 2 {
                continue;
            }
            for i in 0..group.len() {
                for j in (i + 1)..group.len() {
                    let a = group[i];
                    let b = group[j];
                    if inferred_count.get(a).copied().unwrap_or(0) >= MAX_INFERRED_EDGES_PER_NODE
                        || inferred_count.get(b).copied().unwrap_or(0)
                            >= MAX_INFERRED_EDGES_PER_NODE
                    {
                        continue;
                    }
                    let detail = Some(format!("shared error_code:{code}"));
                    add_edge(a, b, EdgeKind::RelatedTag, detail.clone());
                    add_edge(b, a, EdgeKind::RelatedTag, detail);
                    *inferred_count.entry(a.to_owned()).or_insert(0) += 1;
                    *inferred_count.entry(b.to_owned()).or_insert(0) += 1;
                }
            }
        }

        for i in 0..doc_tags.len() {
            for j in (i + 1)..doc_tags.len() {
                let (a, tags_a) = &doc_tags[i];
                let (b, tags_b) = &doc_tags[j];
                if inferred_count.get(*a).copied().unwrap_or(0) >= MAX_INFERRED_EDGES_PER_NODE
                    || inferred_count.get(*b).copied().unwrap_or(0) >= MAX_INFERRED_EDGES_PER_NODE
                {
                    continue;
                }
                let shared: Vec<&String> = tags_a.intersection(tags_b).collect();
                if shared.len() >= MIN_SHARED_TAGS_FOR_INFERRED {
                    let mut names: Vec<&str> = shared.into_iter().map(String::as_str).collect();
                    names.sort_unstable();
                    let detail = Some(format!("shared tags: {}", names.join(", ")));
                    add_edge(a, b, EdgeKind::RelatedTag, detail.clone());
                    add_edge(b, a, EdgeKind::RelatedTag, detail);
                    *inferred_count.entry((*a).to_owned()).or_insert(0) += 1;
                    *inferred_count.entry((*b).to_owned()).or_insert(0) += 1;
                }
            }
        }

        // Sort adjacency lists deterministically.
        for list in outgoing.values_mut() {
            list.sort_by(|l, r| l.to.cmp(&r.to).then(l.from.cmp(&r.from)));
        }
        for list in incoming.values_mut() {
            list.sort_by(|l, r| l.from.cmp(&r.from).then(l.to.cmp(&r.to)));
        }
        for list in superseded_by.values_mut() {
            list.sort();
            list.dedup();
        }
        broken_links.sort_by(|l, r| l.from.cmp(&r.from).then(l.target.cmp(&r.target)));

        Self {
            nodes,
            outgoing,
            incoming,
            broken_links,
            superseded_by,
        }
    }

    pub fn superseded_set(&self) -> HashSet<&str> {
        self.superseded_by.keys().map(String::as_str).collect()
    }

    pub fn superseded_by(&self, source_id: &str) -> &[String] {
        self.superseded_by
            .get(source_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn neighbors(
        &self,
        source_id: &str,
        max_hops: usize,
        include_inferred: bool,
    ) -> Result<GraphNeighborhood> {
        let Some(seed_info) = self.nodes.get(source_id) else {
            bail!("knowledge entry {source_id:?} was not found in the active scope");
        };
        let max_hops = max_hops.clamp(1, 3);

        let filter_edges = |edges: Option<&Vec<GraphEdge>>| -> Vec<GraphEdge> {
            edges
                .map(|list| {
                    list.iter()
                        .filter(|e| include_inferred || e.kind.is_explicit())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };

        let direct_out = filter_edges(self.outgoing.get(source_id));
        let direct_in = filter_edges(self.incoming.get(source_id));

        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(source_id.to_owned());
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        queue.push_back((source_id.to_owned(), 0));
        let mut reachable = Vec::new();

        while let Some((current, depth)) = queue.pop_front() {
            if depth >= max_hops {
                continue;
            }
            let next_hop = depth + 1;
            for edge in filter_edges(self.outgoing.get(&current)) {
                if visited.insert(edge.to.clone())
                    && let Some(info) = self.nodes.get(&edge.to)
                {
                    reachable.push(ReachableNode {
                        source_id: info.source_id.clone(),
                        title: info.title.clone(),
                        kind: info.kind.clone(),
                        source: info.source.clone(),
                        hop: next_hop,
                        direction: "outgoing",
                        via_edge_kind: edge.kind,
                        via_source_id: current.clone(),
                    });
                    queue.push_back((edge.to, next_hop));
                }
            }
            for edge in filter_edges(self.incoming.get(&current)) {
                if visited.insert(edge.from.clone())
                    && let Some(info) = self.nodes.get(&edge.from)
                {
                    reachable.push(ReachableNode {
                        source_id: info.source_id.clone(),
                        title: info.title.clone(),
                        kind: info.kind.clone(),
                        source: info.source.clone(),
                        hop: next_hop,
                        direction: "incoming",
                        via_edge_kind: edge.kind,
                        via_source_id: current.clone(),
                    });
                    queue.push_back((edge.from, next_hop));
                }
            }
        }

        Ok(GraphNeighborhood {
            seed: seed_info.source_id.clone(),
            seed_title: seed_info.title.clone(),
            seed_kind: seed_info.kind.clone(),
            outgoing: direct_out,
            incoming: direct_in,
            superseded_by: self.superseded_by(source_id).to_vec(),
            reachable,
        })
    }

    /// Returns 1-hop explicit neighbors (forward & backlink) for RAG expansion:
    /// `(neighbor_source_id, seed_source_id, edge_kind)`.
    pub fn expand_seeds(
        &self,
        seeds: &[&str],
        max_extra: usize,
    ) -> Vec<(String, String, EdgeKind)> {
        let mut seen: HashSet<String> = seeds.iter().map(|s| (*s).to_owned()).collect();
        let mut extra = Vec::new();
        for &seed in seeds {
            if let Some(out_edges) = self.outgoing.get(seed) {
                for edge in out_edges.iter().filter(|e| e.kind.is_explicit()) {
                    if seen.insert(edge.to.clone()) {
                        extra.push((edge.to.clone(), seed.to_owned(), edge.kind));
                        if extra.len() >= max_extra {
                            return extra;
                        }
                    }
                }
            }
            if let Some(in_edges) = self.incoming.get(seed) {
                for edge in in_edges.iter().filter(|e| e.kind.is_explicit()) {
                    if seen.insert(edge.from.clone()) {
                        extra.push((edge.from.clone(), seed.to_owned(), edge.kind));
                        if extra.len() >= max_extra {
                            return extra;
                        }
                    }
                }
            }
        }
        extra
    }

    pub fn stats(&self) -> GraphStats {
        let mut explicit_edges = 0usize;
        let mut inferred_edges = 0usize;
        for edges in self.outgoing.values() {
            for edge in edges {
                if edge.kind.is_explicit() {
                    explicit_edges += 1;
                } else {
                    inferred_edges += 1;
                }
            }
        }

        let mut pinned_nodes = 0usize;
        let mut orphan_nodes = 0usize;
        let mut hubs = Vec::new();

        for (id, info) in &self.nodes {
            if info.pinned {
                pinned_nodes += 1;
            }
            let out_deg = self
                .outgoing
                .get(id)
                .map_or(0, |v| v.iter().filter(|e| e.kind.is_explicit()).count());
            let in_deg = self
                .incoming
                .get(id)
                .map_or(0, |v| v.iter().filter(|e| e.kind.is_explicit()).count());
            if out_deg == 0 && in_deg == 0 {
                orphan_nodes += 1;
            } else {
                hubs.push(GraphHub {
                    source_id: id.clone(),
                    title: info.title.clone(),
                    in_degree: in_deg,
                    out_degree: out_deg,
                });
            }
        }

        hubs.sort_by(|l, r| {
            (r.in_degree + r.out_degree)
                .cmp(&(l.in_degree + l.out_degree))
                .then(l.source_id.cmp(&r.source_id))
        });
        hubs.truncate(10);

        GraphStats {
            nodes: self.nodes.len(),
            explicit_edges,
            inferred_edges,
            pinned_nodes,
            superseded_nodes: self.superseded_by.len(),
            orphan_nodes,
            broken_links: self.broken_links.clone(),
            top_hubs: hubs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::loader::parse_document_for_source;

    fn doc(id: &str, yaml: &str) -> KnowledgeDocument {
        let raw = format!("---\nid: {id}\ntitle: Title {id}\n{yaml}---\nBody of {id}.\n");
        parse_document_for_source(
            &format!("{id}.md"),
            &raw,
            "project",
            &format!("{id}.md"),
            true,
        )
        .unwrap()
    }

    #[test]
    fn traverses_bidirectional_references_supersedes_and_inferred_tags() {
        let docs = vec![
            doc("adr-1", "kind: decision\ntags: [postgres, pooling]\n"),
            doc(
                "adr-2",
                "kind: decision\nsupersedes: project:adr-1\nreferences: [project:runbook]\ntags: [postgres, pooling]\n",
            ),
            doc("runbook", "kind: pattern\npinned: true\n"),
            doc("orphan", "kind: fact\nreferences: [project:missing]\n"),
        ];

        let graph = KnowledgeGraph::build(&docs);
        assert!(graph.superseded_set().contains("project:adr-1"));
        assert_eq!(graph.superseded_by("project:adr-1"), &["project:adr-2"]);

        let hop1 = graph.neighbors("project:adr-1", 1, false).unwrap();
        assert_eq!(hop1.incoming.len(), 1);
        assert_eq!(hop1.incoming[0].from, "project:adr-2");
        assert_eq!(hop1.reachable.len(), 1);

        let hop2 = graph.neighbors("project:adr-1", 2, false).unwrap();
        assert_eq!(hop2.reachable.len(), 2);
        assert!(
            hop2.reachable
                .iter()
                .any(|n| n.source_id == "project:runbook" && n.hop == 2)
        );

        let expanded = graph.expand_seeds(&["project:adr-2"], 5);
        assert_eq!(expanded.len(), 2);

        let stats = graph.stats();
        assert_eq!(stats.nodes, 4);
        assert_eq!(stats.explicit_edges, 2);
        assert_eq!(stats.inferred_edges, 2);
        assert_eq!(stats.pinned_nodes, 1);
        assert_eq!(stats.superseded_nodes, 1);
        assert_eq!(stats.broken_links.len(), 1);
    }
}
