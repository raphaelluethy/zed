use std::collections::{BTreeMap, BTreeSet};

use crate::code_graph;
pub(super) use crate::code_graph::{Edge, Kind, MAX_BYTES};
use anyhow::{Context as _, Result};

pub(super) const NODE_WIDTH: f32 = 204.;
pub(super) const NODE_HEIGHT: f32 = 86.;
const HORIZONTAL_GAP: f32 = 24.;
const VERTICAL_GAP: f32 = 58.;
const SIDE_MARGIN: f32 = 28.;
const VERTICAL_MARGIN: f32 = 24.;

pub(super) struct Graph {
    pub(super) kind: Kind,
    pub(super) unit: Option<String>,
    pub(super) x_unit: Option<String>,
    pub(super) columns: Vec<String>,
    pub(super) title: String,
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
    pub(super) width: f32,
    pub(super) height: f32,
}

pub(super) struct Node {
    data: code_graph::Node,
    pub(super) x: f32,
    pub(super) y: f32,
}

impl std::ops::Deref for Node {
    type Target = code_graph::Node;

    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl Graph {
    pub(super) fn parse(source: &str) -> Result<Self> {
        let input = code_graph::Graph::parse(source)?;
        let mut nodes: Vec<_> = input
            .nodes
            .into_iter()
            .map(|data| Node { data, x: 0., y: 0. })
            .collect();
        let (width, height) = if input.kind == Kind::Flow {
            layout(&mut nodes, &input.edges)?
        } else {
            (0., 0.)
        };
        Ok(Self {
            kind: input.kind,
            unit: input.unit,
            x_unit: input.x_unit,
            columns: input.columns,
            title: input.title,
            nodes,
            edges: input.edges,
            width,
            height,
        })
    }
}

fn layout(nodes: &mut [Node], edges: &[Edge]) -> Result<(f32, f32)> {
    let mut incoming = vec![Vec::new(); nodes.len()];
    for edge in edges {
        if edge.from != edge.to {
            incoming
                .get_mut(edge.to)
                .context("Unknown graph node")?
                .push(edge.from);
        }
    }
    let mut remaining: BTreeSet<usize> = (0..nodes.len()).collect();
    let mut rows = Vec::new();
    while let Some(&first) = remaining.first() {
        let predecessor = |index: usize| {
            incoming
                .get(index)?
                .iter()
                .rev()
                .copied()
                .find(|parent| remaining.contains(parent))
        };
        let mut row: Vec<usize> = remaining
            .iter()
            .copied()
            .filter(|index| predecessor(*index).is_none())
            .collect();
        if row.is_empty() {
            // Every remaining node has a predecessor. Walk backwards to break the
            // cycle itself, keeping downstream nodes below it regardless of input order.
            let mut seen = BTreeSet::new();
            let mut index = first;
            while seen.insert(index) {
                index = predecessor(index).context("Missing predecessor")?;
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
            for parent in incoming.get(*index).into_iter().flatten() {
                if let Some(&column) = placed.get(parent) {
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
}
