use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;

pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(super) const NODE_WIDTH: f32 = 204.;
pub(super) const NODE_HEIGHT: f32 = 86.;
const HORIZONTAL_GAP: f32 = 24.;
const VERTICAL_GAP: f32 = 58.;
const SIDE_MARGIN: f32 = 28.;
const VERTICAL_MARGIN: f32 = 24.;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    #[default]
    Flow,
    Bar,
}

pub(super) struct Graph {
    pub(super) kind: Kind,
    pub(super) unit: Option<String>,
    pub(super) title: String,
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
    pub(super) width: f32,
    pub(super) height: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Node {
    id: String,
    pub(super) label: String,
    pub(super) detail: Option<String>,
    pub(super) file: Option<String>,
    pub(super) line: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    pub(super) value: Option<f64>,
    #[serde(skip)]
    pub(super) x: f32,
    #[serde(skip)]
    pub(super) y: f32,
}

pub(super) struct Edge {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphInput {
    #[serde(default)]
    kind: Kind,
    #[serde(default, deserialize_with = "present")]
    unit: Option<String>,
    title: Option<String>,
    nodes: Vec<Node>,
    #[serde(default)]
    edges: Vec<EdgeInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeInput {
    from: String,
    to: String,
    label: Option<String>,
}

// A field forbidden on flow graphs must be absent, even when the supplied value is null.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

impl Graph {
    pub(super) fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= MAX_BYTES, "Graph exceeds 64 KiB");
        let input: GraphInput = serde_json::from_str(source).context("Invalid graph JSON")?;
        ensure!(
            (1..=64).contains(&input.nodes.len()),
            "Expected 1–64 graph nodes"
        );
        ensure!(input.edges.len() <= 128, "Expected at most 128 graph edges");
        if input.kind == Kind::Bar {
            ensure!(input.edges.is_empty(), "Bar charts cannot have edges");
        }
        if let Some(unit) = &input.unit {
            ensure!(input.kind == Kind::Bar, "Only bar charts can have units");
            check_text(unit, "chart unit", 24)?;
        }
        let title = input.title.unwrap_or_else(|| "Code graph".into());
        check_text(&title, "graph title", 160)?;
        let mut indices = BTreeMap::new();
        for (index, node) in input.nodes.iter().enumerate() {
            check_text(&node.id, "node ID", 64)?;
            ensure!(
                indices.insert(node.id.as_str(), index).is_none(),
                "Duplicate node ID"
            );
            check_text(&node.label, "node label", 128)?;
            match input.kind {
                Kind::Flow => ensure!(node.value.is_none(), "Only bars can have values"),
                Kind::Bar => ensure!(
                    node.value
                        .is_some_and(|value| (0.0..=1e12).contains(&value)),
                    "Each bar needs a number between 0 and 10¹²"
                ),
            }
            if let Some(detail) = &node.detail {
                check_text(detail, "node detail", 256)?;
            }
            if let Some(file) = &node.file {
                check_text(file, "file path", 1024)?;
                ensure!(
                    !file.starts_with('~')
                        && !file.contains([':', '\\'])
                        && file.split('/').all(|part| {
                            !part.is_empty() && part.trim() == part && !part.ends_with('.')
                        }),
                    "Expected a project-relative file path"
                );
            }
            if let Some(line) = node.line {
                ensure!(
                    node.file.is_some() && line > 0,
                    "Expected a file and a one-based line"
                );
            }
        }

        let mut edges = Vec::with_capacity(input.edges.len());
        let mut pairs = BTreeSet::new();
        for edge in input.edges {
            let from = *indices
                .get(edge.from.as_str())
                .context("Unknown edge source")?;
            let to = *indices
                .get(edge.to.as_str())
                .context("Unknown edge target")?;
            ensure!(pairs.insert((from, to)), "Duplicate graph edge");
            if let Some(label) = &edge.label {
                check_text(label, "edge label", 128)?;
            }
            edges.push(Edge {
                from,
                to,
                label: edge.label,
            });
        }
        let mut nodes = input.nodes;
        let (width, height) = match input.kind {
            Kind::Flow => layout(&mut nodes, &edges)?,
            Kind::Bar => (0., 0.),
        };
        Ok(Self {
            kind: input.kind,
            unit: input.unit,
            title,
            nodes,
            edges,
            width,
            height,
        })
    }
}

fn check_text(value: &str, name: &str, limit: usize) -> Result<()> {
    ensure!(
        value.len() <= limit
            && !value.trim().is_empty()
            && !value.chars().any(|character| {
                character.is_control()
                    || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            }),
        "Expected a single-line {name} of 1–{limit} bytes"
    );
    Ok(())
}

fn layout(nodes: &mut [Node], edges: &[Edge]) -> Result<(f32, f32)> {
    let mut remaining: BTreeSet<usize> = (0..nodes.len()).collect();
    let mut rows = Vec::new();
    while let Some(&first) = remaining.first() {
        let mut parents = BTreeMap::new();
        for edge in edges {
            if edge.from != edge.to && remaining.contains(&edge.from) {
                parents.insert(edge.to, edge.from);
            }
        }
        let mut row: Vec<usize> = remaining
            .iter()
            .copied()
            .filter(|index| !parents.contains_key(index))
            .collect();
        if row.is_empty() {
            // Every remaining node has a predecessor. Walk backwards to break the
            // cycle itself, keeping downstream nodes below it regardless of input order.
            let mut seen = BTreeSet::new();
            let mut index = first;
            while seen.insert(index) {
                index = *parents.get(&index).context("Missing predecessor")?;
            }
            row.push(index);
        }
        for index in &row {
            remaining.remove(index);
        }
        rows.push(row);
    }

    let row_width = |count: usize| count as f32 * (NODE_WIDTH + HORIZONTAL_GAP) - HORIZONTAL_GAP;
    let widest = rows.iter().map(Vec::len).max().context("Empty graph")?;
    let width = row_width(widest) + 2. * SIDE_MARGIN;
    let height =
        rows.len() as f32 * (NODE_HEIGHT + VERTICAL_GAP) - VERTICAL_GAP + 2. * VERTICAL_MARGIN;
    let mut placed = BTreeMap::new();
    for (row_index, row) in rows.iter_mut().enumerate() {
        // Keep children close to their parents to reduce edge crossings. Input order
        // breaks ties, so siblings stay put when the message is re-rendered.
        row.sort_by_cached_key(|index| {
            let mut sum = 0usize;
            let mut count = 0usize;
            for edge in edges {
                if edge.to == *index
                    && let Some(&column) = placed.get(&edge.from)
                {
                    sum += column;
                    count += 1;
                }
            }
            sum / count.max(1)
        });
        let offset = (width - row_width(row.len())) / 2.;
        for (column, &index) in row.iter().enumerate() {
            let node = nodes.get_mut(index).context("Unknown graph node")?;
            node.x = offset + column as f32 * (NODE_WIDTH + HORIZONTAL_GAP);
            node.y = VERTICAL_MARGIN + row_index as f32 * (NODE_HEIGHT + VERTICAL_GAP);
            placed.insert(index, node.x as usize);
        }
    }
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lays_out_branches_in_parent_order() -> Result<()> {
        let graph = Graph::parse(
            r#"{
            "title":"Delivery",
            "nodes":[
                {"id":"cart","label":"Basket","file":"src/cart.rs","line":9},
                {"id":"quote","label":"Quote"},
                {"id":"fee","label":"Fee","detail":"Optional"},
                {"id":"check","label":"Validate"},
                {"id":"total","label":"Total"}
            ],
            "edges":[
                {"from":"cart","to":"check","label":"calls"},
                {"from":"quote","to":"fee"},
                {"from":"check","to":"total"},
                {"from":"fee","to":"total"}
            ]
        }"#,
        )?;
        assert_eq!(graph.kind, Kind::Flow);
        assert_eq!(graph.title, "Delivery");
        let [cart, quote, fee, check, total] = graph.nodes.as_slice() else {
            anyhow::bail!("Expected all nodes in input order");
        };
        assert_eq!(cart.file.as_deref(), Some("src/cart.rs"));
        assert_eq!(cart.line, Some(9));
        assert_eq!(
            graph.edges.first().and_then(|edge| edge.label.as_deref()),
            Some("calls")
        );
        assert_eq!(cart.x, check.x);
        assert_eq!(quote.x, fee.x);
        assert!(cart.y + NODE_HEIGHT < check.y && check.y + NODE_HEIGHT < total.y);
        assert!(check.x + NODE_WIDTH < fee.x);
        assert_eq!(total.x + NODE_WIDTH / 2., graph.width / 2.);
        assert!(total.y + NODE_HEIGHT < graph.height);
        Ok(())
    }

    #[test]
    fn bar_values_keep_input_order_and_file_destinations() -> Result<()> {
        let graph = Graph::parse(
            r#"{
            "kind":"bar", "unit":"ms",
            "nodes":[
                {"id":"hit","label":"Cache hit","value":0},
                {"id":"miss","label":"Cache miss","value":12.5,"file":"src/cache.rs","line":3},
                {"id":"limit","label":"Limit","value":1e12}
            ]
        }"#,
        )?;
        assert_eq!(graph.kind, Kind::Bar);
        assert_eq!(graph.unit.as_deref(), Some("ms"));
        let [hit, miss, limit] = graph.nodes.as_slice() else {
            anyhow::bail!("Expected three bars");
        };
        assert_eq!(hit.value, Some(0.));
        assert_eq!(miss.value, Some(12.5));
        assert_eq!(miss.file.as_deref(), Some("src/cache.rs"));
        assert_eq!(miss.line, Some(3));
        assert_eq!(limit.value, Some(1e12));
        Ok(())
    }

    #[test]
    fn rejects_incompatible_chart_fields_and_invalid_values() {
        let plain = json!({"id":"a","label":"A"});
        let bar = json!({"id":"b","label":"B","value":1});
        for input in [
            json!({"nodes":[bar]}),
            json!({"nodes":[{"id":"a","label":"A","value":null}]}),
            json!({"nodes":[plain],"unit":null}),
            json!({"kind":"flow","unit":"ms","nodes":[plain]}),
            json!({"kind":"unknown","nodes":[plain]}),
            json!({"kind":"bar","nodes":[plain,bar]}),
            json!({"kind":"bar","nodes":[bar],"unit":"x".repeat(25)}),
            json!({"kind":"bar","nodes":[bar],"edges":[{"from":"b","to":"b"}]}),
            json!({"kind":"bar","nodes":[{"id":"a","label":"A","value":-0.01}]}),
            json!({"kind":"bar","nodes":[{"id":"a","label":"A","value":1e13}]}),
        ] {
            assert!(Graph::parse(&input.to_string()).is_err(), "{input}");
        }
        assert!(
            Graph::parse(r#"{"kind":"bar","nodes":[{"id":"a","label":"A","value":1e999}]}"#)
                .is_err()
        );
    }

    #[test]
    fn cycles_self_loops_and_isolated_nodes_preserve_all_edges() -> Result<()> {
        let graph = Graph::parse(
            r#"{
            "nodes":[
                {"id":"out","label":"Output"},
                {"id":"a","label":"A"},
                {"id":"b","label":"B"},
                {"id":"c","label":"C"}
            ],
            "edges":[
                {"from":"a","to":"b"}, {"from":"b","to":"a"},
                {"from":"b","to":"out"}, {"from":"b","to":"b"}
            ]
        }"#,
        )?;
        let [output, first, second, isolated] = graph.nodes.as_slice() else {
            anyhow::bail!("Expected four nodes");
        };
        assert_eq!(graph.edges.len(), 4);
        assert!(output.y > second.y);
        assert_ne!(first.y, second.y);
        assert_eq!(isolated.y, VERTICAL_MARGIN);
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_destinations() {
        for file in [
            "../outside",
            "/absolute",
            "src/../outside",
            "./main.go",
            "src//main.go",
            "file:///etc/passwd",
            "https://example.org",
            "C:/file",
            "C:\\file",
            "\\\\share\\path",
            "~/file",
            "src\u{0}file",
            "src/.. /file",
            "src/\u{202e}file",
        ] {
            let input = json!({"nodes":[{"id":"a","label":"A","file":file}]});
            assert!(Graph::parse(&input.to_string()).is_err(), "{file:?}");
        }
        for node in [
            json!({"id":"a","label":"A","line":1}),
            json!({"id":"a","label":"A","line":0,"file":"lib.rs"}),
            json!({"id":"a","label":"A","command":"open"}),
            json!({"id":"a","label":"A","x":5}),
            json!({"id":"a","label":"A".repeat(129)}),
            json!({"id":"a","label":"A","detail":"x".repeat(257)}),
        ] {
            assert!(Graph::parse(&json!({"nodes":[node]}).to_string()).is_err());
        }
    }

    #[test]
    fn rejects_oversized_and_inconsistent_graphs() {
        assert!(Graph::parse(&" ".repeat(MAX_BYTES + 1)).is_err());
        let mut nodes = (0..65)
            .map(|index| json!({"id":index.to_string(),"label":"Node"}))
            .collect::<Vec<_>>();
        assert!(Graph::parse(&json!({"nodes":nodes}).to_string()).is_err());
        nodes.pop();
        let mut edges = (0..129)
            .map(|index| json!({"from":(index / 64).to_string(), "to":(index % 64).to_string()}))
            .collect::<Vec<_>>();
        assert!(Graph::parse(&json!({"nodes":nodes,"edges":edges}).to_string()).is_err());
        edges.pop();
        assert!(Graph::parse(&json!({"nodes":nodes,"edges":edges}).to_string()).is_ok());
        for input in [
            json!({"nodes":[]}),
            json!({"nodes":[{"id":"a","label":"A"},{"id":"a","label":"B"}]}),
            json!({"nodes":nodes,"edges":[{"from":"0","to":"missing"}]}),
            json!({"nodes":nodes,"edges":[{"from":"0","to":"1"},{"from":"0","to":"1"}]}),
        ] {
            assert!(Graph::parse(&input.to_string()).is_err());
        }
    }
}
