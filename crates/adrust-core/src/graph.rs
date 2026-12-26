use crate::model::{AdrDocument, AdrStatus};
use petgraph::Direction;
use petgraph::stable_graph::{NodeIndex, StableDiGraph};
use petgraph::visit::{EdgeRef, IntoEdgeReferences};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Supersedes,
    SupersededBy,
    RelatesTo,
    DependsOn,
    LinksTo,
    Mentions,
}

impl EdgeKind {
    pub fn label(self) -> &'static str {
        match self {
            EdgeKind::Supersedes => "supersedes",
            EdgeKind::SupersededBy => "superseded_by",
            EdgeKind::RelatesTo => "relates_to",
            EdgeKind::DependsOn => "depends_on",
            EdgeKind::LinksTo => "links_to",
            EdgeKind::Mentions => "mentions",
        }
    }

    pub fn parse(raw: &str) -> Option<EdgeKind> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "supersedes" => Some(EdgeKind::Supersedes),
            "superseded_by" => Some(EdgeKind::SupersededBy),
            "relates_to" => Some(EdgeKind::RelatesTo),
            "depends_on" => Some(EdgeKind::DependsOn),
            "links_to" => Some(EdgeKind::LinksTo),
            "mentions" => Some(EdgeKind::Mentions),
            _ => None,
        }
    }
}

/// Filter options for bounded subgraph extraction (ADR-0009).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphFilter {
    pub root_id: Option<String>,
    pub depth: Option<usize>,
    pub edge_kinds: Vec<EdgeKind>,
    pub include_mentions: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Mermaid,
    Dot,
}

impl ExportFormat {
    pub fn parse(value: &str) -> Option<ExportFormat> {
        match value.trim().to_ascii_lowercase().as_str() {
            "json" => Some(ExportFormat::Json),
            "mermaid" => Some(ExportFormat::Mermaid),
            "dot" | "graphviz" => Some(ExportFormat::Dot),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub project: String,
    pub title: String,
    pub status: Option<AdrStatus>,
    pub path: Option<PathBuf>,
    pub external: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphExportJson {
    pub project: String,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupersessionChain {
    pub target: String,
    pub status: Option<AdrStatus>,
    pub direct_supersedes: Vec<String>,
    pub transitive_supersedes: Vec<String>,
    pub direct_superseded_by: Vec<String>,
    pub transitive_superseded_by: Vec<String>,
    pub active_successors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactAnalysis {
    pub target: String,
    pub direct_dependents: Vec<String>,
    pub transitive_dependents: Vec<String>,
    pub related_adrs: Vec<String>,
    pub inline_referencing_adrs: Vec<String>,
}

/// Directed ADR relationship graph backed by `petgraph::StableDiGraph`.
#[derive(Debug, Clone)]
pub struct AdrGraph {
    project: String,
    graph: StableDiGraph<GraphNode, EdgeKind>,
    index_by_id: BTreeMap<String, NodeIndex>,
}

impl AdrGraph {
    pub fn build(project_name: &str, documents: &[AdrDocument]) -> AdrGraph {
        let mut graph = StableDiGraph::new();
        let mut index_by_id: BTreeMap<String, NodeIndex> = BTreeMap::new();

        for doc in documents {
            let node = GraphNode {
                id: doc.frontmatter.id.clone(),
                project: project_name.to_string(),
                title: doc.frontmatter.title.clone(),
                status: Some(doc.frontmatter.status),
                path: Some(doc.path.clone()),
                external: false,
            };
            let idx = graph.add_node(node);
            index_by_id.insert(doc.frontmatter.id.clone(), idx);
        }

        let mut adr_graph = AdrGraph {
            project: project_name.to_string(),
            graph,
            index_by_id,
        };

        for doc in documents {
            let src_id = &doc.frontmatter.id;
            for target in &doc.frontmatter.supersedes {
                adr_graph.add_edge(src_id, target, EdgeKind::Supersedes);
            }
            for target in &doc.frontmatter.superseded_by {
                adr_graph.add_edge(src_id, target, EdgeKind::SupersededBy);
            }
            for target in &doc.frontmatter.relates_to {
                adr_graph.add_edge(src_id, target, EdgeKind::RelatesTo);
            }
            for target in &doc.frontmatter.depends_on {
                adr_graph.add_edge(src_id, target, EdgeKind::DependsOn);
            }
            for link in &doc.inline_links {
                if let Some(target_id) = &link.resolved_id {
                    adr_graph.add_edge(src_id, target_id, EdgeKind::LinksTo);
                }
            }
            for mention in &doc.soft_mentions {
                if mention.adr_id != *src_id {
                    adr_graph.add_edge(src_id, &mention.adr_id, EdgeKind::Mentions);
                }
            }
        }

        adr_graph
    }

    fn ensure_node(&mut self, id: &str) -> NodeIndex {
        if let Some(&idx) = self.index_by_id.get(id) {
            return idx;
        }
        let (project, external) = match id.split_once(':') {
            Some((proj, _)) => (proj.to_string(), true),
            None => (self.project.clone(), true),
        };
        let node = GraphNode {
            id: id.to_string(),
            project,
            title: id.to_string(),
            status: None,
            path: None,
            external,
        };
        let idx = self.graph.add_node(node);
        self.index_by_id.insert(id.to_string(), idx);
        idx
    }

    fn add_edge(&mut self, from_id: &str, to_id: &str, kind: EdgeKind) {
        let from_idx = self.ensure_node(from_id);
        let to_idx = self.ensure_node(to_id);
        // Avoid duplicating identical (from, to, kind) edges.
        let already_exists = self
            .graph
            .edges_directed(from_idx, Direction::Outgoing)
            .any(|e| e.target() == to_idx && *e.weight() == kind);
        if !already_exists {
            self.graph.add_edge(from_idx, to_idx, kind);
        }
    }

    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        let idx = self.index_by_id.get(id)?;
        self.graph.node_weight(*idx)
    }

    pub fn nodes(&self) -> Vec<GraphNode> {
        let mut out: Vec<GraphNode> = self
            .index_by_id
            .values()
            .filter_map(|idx| self.graph.node_weight(*idx).cloned())
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn edges(&self) -> Vec<GraphEdge> {
        let mut out: Vec<GraphEdge> = Vec::new();
        for edge in self.graph.edge_references() {
            let from = &self.graph[edge.source()].id;
            let to = &self.graph[edge.target()].id;
            out.push(GraphEdge {
                from: from.clone(),
                to: to.clone(),
                kind: *edge.weight(),
            });
        }
        out.sort();
        out
    }

    pub fn direct_supersedes(&self, id: &str) -> Vec<String> {
        self.outgoing_of_kind(id, EdgeKind::Supersedes)
    }

    pub fn direct_superseded_by(&self, id: &str) -> Vec<String> {
        let mut set: BTreeSet<String> = BTreeSet::new();
        for item in self.outgoing_of_kind(id, EdgeKind::SupersededBy) {
            set.insert(item);
        }
        for item in self.incoming_of_kind(id, EdgeKind::Supersedes) {
            set.insert(item);
        }
        set.into_iter().collect()
    }

    pub fn supersession_chain(&self, id: &str) -> Option<SupersessionChain> {
        let node = self.node(id)?;
        let direct_supersedes = self.direct_supersedes(id);
        let direct_superseded_by = self.direct_superseded_by(id);

        let transitive_supersedes = self.traverse_supersedes(id);
        let transitive_superseded_by = self.traverse_superseded_by(id);

        // Compute active successors: leaves of the superseded_by DAG that are not themselves superseded.
        let mut active_set: BTreeSet<String> = BTreeSet::new();
        if direct_superseded_by.is_empty() {
            if node.status == Some(AdrStatus::Accepted) {
                active_set.insert(id.to_string());
            }
        } else {
            for candidate in &transitive_superseded_by {
                let next = self.direct_superseded_by(candidate);
                let cand_status = self.node(candidate).and_then(|n| n.status);
                if next.is_empty() && cand_status == Some(AdrStatus::Accepted) {
                    active_set.insert(candidate.clone());
                }
            }
        }

        Some(SupersessionChain {
            target: id.to_string(),
            status: node.status,
            direct_supersedes,
            transitive_supersedes,
            direct_superseded_by,
            transitive_superseded_by,
            active_successors: active_set.into_iter().collect(),
        })
    }

    pub fn impact_analysis(&self, id: &str) -> Option<ImpactAnalysis> {
        let _ = self.node(id)?;
        let direct_dependents = self.incoming_of_kind(id, EdgeKind::DependsOn);

        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for dep in &direct_dependents {
            if visited.insert(dep.clone()) {
                queue.push_back(dep.clone());
            }
        }
        while let Some(curr) = queue.pop_front() {
            for next in self.incoming_of_kind(&curr, EdgeKind::DependsOn) {
                if next != id && visited.insert(next.clone()) {
                    queue.push_back(next);
                }
            }
        }

        let mut related: BTreeSet<String> = BTreeSet::new();
        for r in self.outgoing_of_kind(id, EdgeKind::RelatesTo) {
            related.insert(r);
        }
        for r in self.incoming_of_kind(id, EdgeKind::RelatesTo) {
            related.insert(r);
        }
        related.remove(id);

        let inline_referencing_adrs = self.incoming_of_kind(id, EdgeKind::LinksTo);

        Some(ImpactAnalysis {
            target: id.to_string(),
            direct_dependents,
            transitive_dependents: visited.into_iter().collect(),
            related_adrs: related.into_iter().collect(),
            inline_referencing_adrs,
        })
    }

    pub fn find_cycles(&self, kind: EdgeKind) -> Vec<Vec<String>> {
        let mut color: BTreeMap<NodeIndex, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
        let mut stack: Vec<NodeIndex> = Vec::new();
        let mut cycles: Vec<Vec<String>> = Vec::new();
        let mut seen_signatures: BTreeSet<String> = BTreeSet::new();

        for &start in self.index_by_id.values() {
            if *color.get(&start).unwrap_or(&0) == 0 {
                self.dfs_cycles(
                    start,
                    kind,
                    &mut color,
                    &mut stack,
                    &mut cycles,
                    &mut seen_signatures,
                );
            }
        }

        cycles
    }

    fn dfs_cycles(
        &self,
        node: NodeIndex,
        kind: EdgeKind,
        color: &mut BTreeMap<NodeIndex, u8>,
        stack: &mut Vec<NodeIndex>,
        cycles: &mut Vec<Vec<String>>,
        seen_signatures: &mut BTreeSet<String>,
    ) {
        color.insert(node, 1);
        stack.push(node);

        let mut neighbors: Vec<NodeIndex> = self
            .graph
            .edges_directed(node, Direction::Outgoing)
            .filter(|e| *e.weight() == kind)
            .map(|e| e.target())
            .collect();
        neighbors.sort_by(|a, b| self.graph[*a].id.cmp(&self.graph[*b].id));

        for next in neighbors {
            match *color.get(&next).unwrap_or(&0) {
                0 => self.dfs_cycles(next, kind, color, stack, cycles, seen_signatures),
                1 => {
                    if let Some(pos) = stack.iter().position(|&x| x == next) {
                        let mut cycle_ids: Vec<String> = stack[pos..]
                            .iter()
                            .map(|&idx| self.graph[idx].id.clone())
                            .collect();
                        let canonical_sig = canonical_cycle_signature(&cycle_ids);
                        if seen_signatures.insert(canonical_sig) {
                            cycle_ids.push(self.graph[next].id.clone());
                            cycles.push(cycle_ids);
                        }
                    }
                }
                _ => {}
            }
        }

        stack.pop();
        color.insert(node, 2);
    }

    pub fn find_orphans(&self) -> Vec<String> {
        let mut orphans = Vec::new();
        for (id, &idx) in &self.index_by_id {
            let node = &self.graph[idx];
            if node.external {
                continue;
            }
            let has_structural = self
                .graph
                .edges_directed(idx, Direction::Outgoing)
                .any(|e| *e.weight() != EdgeKind::Mentions)
                || self
                    .graph
                    .edges_directed(idx, Direction::Incoming)
                    .any(|e| *e.weight() != EdgeKind::Mentions);
            if !has_structural {
                orphans.push(id.clone());
            }
        }
        orphans
    }

    /// Return a filtered subgraph bounded by `edge_kinds`, `include_mentions`,
    /// optional `root_id`, and optional BFS `depth` hops (ADR-0009).
    pub fn filter_subgraph(&self, filter: &GraphFilter) -> AdrGraph {
        let edge_allowed = |kind: EdgeKind| -> bool {
            if !filter.edge_kinds.is_empty() {
                filter.edge_kinds.contains(&kind)
            } else if filter.include_mentions {
                true
            } else {
                kind != EdgeKind::Mentions
            }
        };

        let mut allowed_nodes: BTreeSet<String> = BTreeSet::new();
        if let Some(root) = &filter.root_id {
            if let Some(&root_idx) = self.index_by_id.get(root) {
                allowed_nodes.insert(root.clone());
                let max_depth = filter.depth.unwrap_or(usize::MAX);
                let mut queue: VecDeque<(NodeIndex, usize)> = VecDeque::new();
                queue.push_back((root_idx, 0));

                while let Some((curr, dist)) = queue.pop_front() {
                    if dist >= max_depth {
                        continue;
                    }
                    for dir in [Direction::Outgoing, Direction::Incoming] {
                        for edge in self.graph.edges_directed(curr, dir) {
                            if !edge_allowed(*edge.weight()) {
                                continue;
                            }
                            let neighbor = if dir == Direction::Outgoing {
                                edge.target()
                            } else {
                                edge.source()
                            };
                            let neighbor_id = self.graph[neighbor].id.clone();
                            if allowed_nodes.insert(neighbor_id) {
                                queue.push_back((neighbor, dist + 1));
                            }
                        }
                    }
                }
            }
        } else {
            for id in self.index_by_id.keys() {
                allowed_nodes.insert(id.clone());
            }
        }

        let mut sub_graph = StableDiGraph::new();
        let mut sub_index: BTreeMap<String, NodeIndex> = BTreeMap::new();
        for id in &allowed_nodes {
            if let Some(node) = self.node(id) {
                let idx = sub_graph.add_node(node.clone());
                sub_index.insert(id.clone(), idx);
            }
        }

        for edge in self.edges() {
            if !edge_allowed(edge.kind) {
                continue;
            }
            if let (Some(&src), Some(&dst)) =
                (sub_index.get(&edge.from), sub_index.get(&edge.to))
            {
                sub_graph.add_edge(src, dst, edge.kind);
            }
        }

        AdrGraph {
            project: self.project.clone(),
            graph: sub_graph,
            index_by_id: sub_index,
        }
    }

    /// Compact JSON representation omitting repeated `project` and `path` fields on nodes (ADR-0009).
    pub fn export_compact_json(&self) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = self
            .nodes()
            .into_iter()
            .map(|n| {
                let mut obj = serde_json::Map::new();
                obj.insert("id".to_string(), serde_json::Value::String(n.id));
                obj.insert("title".to_string(), serde_json::Value::String(n.title));
                if let Some(status) = n.status {
                    obj.insert(
                        "status".to_string(),
                        serde_json::Value::String(status.as_str().to_string()),
                    );
                }
                if n.external {
                    obj.insert("external".to_string(), serde_json::Value::Bool(true));
                }
                serde_json::Value::Object(obj)
            })
            .collect();

        let edges: Vec<serde_json::Value> = self
            .edges()
            .into_iter()
            .map(|e| {
                serde_json::json!({
                    "from": e.from,
                    "to": e.to,
                    "kind": e.kind.label()
                })
            })
            .collect();

        serde_json::json!({
            "nodes": nodes,
            "edges": edges
        })
    }

    pub fn export(&self, format: ExportFormat) -> String {
        match format {
            ExportFormat::Json => {
                let payload = GraphExportJson {
                    project: self.project.clone(),
                    nodes: self.nodes(),
                    edges: self.edges(),
                };
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
            }
            ExportFormat::Mermaid => self.export_mermaid(),
            ExportFormat::Dot => self.export_dot(),
        }
    }

    fn export_mermaid(&self) -> String {
        let mut out = String::from("flowchart TD\n");
        for node in self.nodes() {
            let safe_id = mermaid_node_id(&node.id);
            let status_tag = node
                .status
                .map(|s| s.as_str())
                .unwrap_or("external");
            let label = format!("{}: {} ({})", node.id, node.title, status_tag)
                .replace('"', "'");
            out.push_str(&format!("    {}[\"{}\"]\n", safe_id, label));
        }
        for edge in self.edges() {
            if edge.kind == EdgeKind::SupersededBy || edge.kind == EdgeKind::Mentions {
                continue;
            }
            let from = mermaid_node_id(&edge.from);
            let to = mermaid_node_id(&edge.to);
            let arrow = match edge.kind {
                EdgeKind::Supersedes => "==>|supersedes|",
                EdgeKind::DependsOn => "-->|depends_on|",
                EdgeKind::RelatesTo => "-.->|relates_to|",
                EdgeKind::LinksTo => "-.->|links_to|",
                EdgeKind::SupersededBy | EdgeKind::Mentions => "-->",
            };
            out.push_str(&format!("    {} {} {}\n", from, arrow, to));
        }
        out
    }

    fn export_dot(&self) -> String {
        let mut out = format!("digraph \"{}\" {{\n    rankdir=TB;\n", self.project);
        for node in self.nodes() {
            let status_tag = node
                .status
                .map(|s| s.as_str())
                .unwrap_or("external");
            let label = format!("{}\\n{} ({})", node.id, node.title, status_tag)
                .replace('"', "\\\"");
            out.push_str(&format!("    \"{}\" [label=\"{}\"];\n", node.id, label));
        }
        for edge in self.edges() {
            if edge.kind == EdgeKind::SupersededBy || edge.kind == EdgeKind::Mentions {
                continue;
            }
            let style = match edge.kind {
                EdgeKind::Supersedes => "bold",
                EdgeKind::DependsOn => "solid",
                EdgeKind::RelatesTo | EdgeKind::LinksTo => "dashed",
                EdgeKind::SupersededBy | EdgeKind::Mentions => "dotted",
            };
            out.push_str(&format!(
                "    \"{}\" -> \"{}\" [label=\"{}\", style={}];\n",
                edge.from,
                edge.to,
                edge.kind.label(),
                style
            ));
        }
        out.push_str("}\n");
        out
    }

    fn outgoing_of_kind(&self, id: &str, kind: EdgeKind) -> Vec<String> {
        let Some(&idx) = self.index_by_id.get(id) else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .graph
            .edges_directed(idx, Direction::Outgoing)
            .filter(|e| *e.weight() == kind)
            .map(|e| self.graph[e.target()].id.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn incoming_of_kind(&self, id: &str, kind: EdgeKind) -> Vec<String> {
        let Some(&idx) = self.index_by_id.get(id) else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .graph
            .edges_directed(idx, Direction::Incoming)
            .filter(|e| *e.weight() == kind)
            .map(|e| self.graph[e.source()].id.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn traverse_supersedes(&self, start: &str) -> Vec<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for next in self.direct_supersedes(start) {
            if next != start && visited.insert(next.clone()) {
                queue.push_back(next);
            }
        }
        while let Some(curr) = queue.pop_front() {
            for next in self.direct_supersedes(&curr) {
                if next != start && visited.insert(next.clone()) {
                    queue.push_back(next);
                }
            }
        }
        visited.into_iter().collect()
    }

    fn traverse_superseded_by(&self, start: &str) -> Vec<String> {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for next in self.direct_superseded_by(start) {
            if next != start && visited.insert(next.clone()) {
                queue.push_back(next);
            }
        }
        while let Some(curr) = queue.pop_front() {
            for next in self.direct_superseded_by(&curr) {
                if next != start && visited.insert(next.clone()) {
                    queue.push_back(next);
                }
            }
        }
        visited.into_iter().collect()
    }
}

fn mermaid_node_id(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn canonical_cycle_signature(cycle: &[String]) -> String {
    if cycle.is_empty() {
        return String::new();
    }
    let mut min_idx = 0usize;
    for i in 1..cycle.len() {
        if cycle[i] < cycle[min_idx] {
            min_idx = i;
        }
    }
    let mut rotated = Vec::with_capacity(cycle.len());
    for i in 0..cycle.len() {
        rotated.push(cycle[(min_idx + i) % cycle.len()].as_str());
    }
    rotated.join("->")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NamingConfig;
    use crate::parser::parse_adr_str;
    use std::path::PathBuf;

    fn make_doc(id: &str, status: &str, supersedes: &[&str], superseded_by: &[&str]) -> AdrDocument {
        let sup_yaml = if supersedes.is_empty() {
            String::new()
        } else {
            format!(
                "supersedes:\n{}",
                supersedes
                    .iter()
                    .map(|s| format!("  - {}\n", s))
                    .collect::<String>()
            )
        };
        let by_yaml = if superseded_by.is_empty() {
            String::new()
        } else {
            format!(
                "superseded_by:\n{}",
                superseded_by
                    .iter()
                    .map(|s| format!("  - {}\n", s))
                    .collect::<String>()
            )
        };
        let raw = format!(
            "---\nid: {}\ntitle: Title {}\nstatus: {}\ndate: \"2026-12-25\"\n{}{}\n---\n\n# Title {}\n",
            id, id, status, sup_yaml, by_yaml, id
        );
        parse_adr_str(
            &PathBuf::from(format!("{}.md", id)),
            &raw,
            &NamingConfig::default(),
        )
        .expect("parse doc")
    }

    #[test]
    fn traces_transitive_supersession_and_active_successor() {
        let docs = vec![
            make_doc("ADR-0001", "superseded", &[], &["ADR-0002"]),
            make_doc("ADR-0002", "superseded", &["ADR-0001"], &["ADR-0003"]),
            make_doc("ADR-0003", "accepted", &["ADR-0002"], &[]),
        ];
        let graph = AdrGraph::build("demo", &docs);

        let chain = graph.supersession_chain("ADR-0001").expect("chain");
        assert_eq!(chain.direct_superseded_by, vec!["ADR-0002"]);
        assert_eq!(chain.transitive_superseded_by, vec!["ADR-0002", "ADR-0003"]);
        assert_eq!(chain.active_successors, vec!["ADR-0003"]);

        let chain3 = graph.supersession_chain("ADR-0003").expect("chain3");
        assert_eq!(chain3.transitive_supersedes, vec!["ADR-0001", "ADR-0002"]);
        assert_eq!(chain3.active_successors, vec!["ADR-0003"]);

        // Subgraph filter depth=1 from ADR-0001 includes ADR-0001 and ADR-0002, not ADR-0003.
        let sub = graph.filter_subgraph(&GraphFilter {
            root_id: Some("ADR-0001".to_string()),
            depth: Some(1),
            edge_kinds: vec![EdgeKind::Supersedes],
            include_mentions: false,
        });
        let sub_ids: Vec<String> = sub.nodes().into_iter().map(|n| n.id).collect();
        assert_eq!(sub_ids, vec!["ADR-0001", "ADR-0002"]);

        let compact = sub.export_compact_json();
        assert!(compact["nodes"][0].get("path").is_none());
        assert!(compact["nodes"][0].get("project").is_none());
    }
}
