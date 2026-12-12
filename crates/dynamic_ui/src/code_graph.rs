use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result, ensure};
use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::Value;

pub const TOOL_NAME: &str = "render_code_graph";
pub const DESCRIPTION: &str = "Display an interactive diagram, chart or table in Zed. \
    Use this for requests to visualize code, relationships or measurements. \
    Link records to verified project files and one-based lines where available. \
    Use flow for directed relationships, bar for nonnegative comparisons, table for rows, \
    line for ordered points or scatter for independent points. \
    Supply real data and keep labels short. Use at most 64 records and 64 KiB of JSON.";
pub const MAX_BYTES: usize = 64 * 1024;
const MAX_NODES: usize = 64;
const MAX_EDGES: usize = 128;
const MAX_COLUMNS: usize = 6;
const MAX_VALUE: f64 = 1e12;

pub fn schema() -> Schema {
    json_schema!({
        "type": "object",
        "additionalProperties": false,
        "required": ["nodes"],
        "properties": {
            "title": {"type": "string", "maxLength": 160},
            "kind": {"type": "string", "enum": ["flow", "bar", "table", "line", "scatter"], "default": "flow"},
            "unit": {"type": "string", "description": "Unit for bar values or the Y axis.", "maxLength": 24},
            "x_unit": {"type": "string", "description": "X-axis unit for line and scatter plots.", "maxLength": 24},
            "columns": {
                "type": "array", "minItems": 1, "maxItems": MAX_COLUMNS,
                "description": "Table column names. The first column contains the node label.",
                "items": {"type": "string", "maxLength": 64}
            },
            "nodes": {
                "type": "array", "minItems": 1, "maxItems": MAX_NODES,
                "description": "One entry per node, bar, row or point. Line charts join points in input order.",
                "items": {
                    "type": "object", "additionalProperties": false, "required": ["id", "label"],
                    "properties": {
                        "id": {"type": "string", "description": "Unique node ID.", "maxLength": 64},
                        "label": {"type": "string", "maxLength": 128},
                        "detail": {"type": "string", "maxLength": 256},
                        "file": {"type": "string", "description": "Existing project-relative path with forward slashes.", "maxLength": 1024},
                        "line": {"type": "integer", "minimum": 1, "description": "One-based line, only when file is set."},
                        "value": {"type": "number", "minimum": -MAX_VALUE, "maximum": MAX_VALUE, "description": "Required nonnegative bar value or signed Y coordinate for line and scatter."},
                        "x": {"type": "number", "minimum": -MAX_VALUE, "maximum": MAX_VALUE, "description": "Required X coordinate for line and scatter only."},
                        "cells": {
                            "type": "array", "maxItems": 5,
                            "description": "Table only. One string per column after the first.",
                            "items": {"type": "string", "maxLength": 256}
                        }
                    }
                }
            },
            "edges": {
                "type": "array", "maxItems": MAX_EDGES,
                "description": "Flow only. Directed links between node IDs.",
                "items": {
                    "type": "object", "additionalProperties": false, "required": ["from", "to"],
                    "properties": {
                        "from": {"type": "string", "maxLength": 64},
                        "to": {"type": "string", "maxLength": 64},
                        "label": {"type": "string", "maxLength": 128}
                    }
                }
            }
        }
    })
}

pub fn input_schema() -> Value {
    schema().to_value()
}

pub fn render(input: Value) -> Result<String> {
    // Bound serialization even when a tool caller bypasses the published schema.
    let mut bytes = vec![0; MAX_BYTES];
    let mut remaining = bytes.as_mut_slice();
    serde_json::to_writer(&mut remaining, &input).context("Graph exceeds 64 KiB")?;
    let length = MAX_BYTES - remaining.len();
    bytes.truncate(length);
    // A label containing a fence must survive the Markdown round trip literally.
    let source = String::from_utf8(bytes)?.replace('`', "\\u0060");
    ensure!(source.len() < MAX_BYTES, "Graph exceeds 64 KiB");
    Graph::parse(&source)?;
    Ok(format!("```zed-graph\n{source}\n```"))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Flow,
    Bar,
    Table,
    Line,
    Scatter,
}

pub struct Graph {
    pub kind: Kind,
    pub unit: Option<String>,
    pub x_unit: Option<String>,
    pub columns: Vec<String>,
    pub title: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

pub struct Node {
    pub label: String,
    pub detail: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub value: Option<f64>,
    pub x_value: Option<f64>,
    pub cells: Vec<String>,
}

pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphInput {
    #[serde(default)]
    kind: Kind,
    #[serde(default, deserialize_with = "present")]
    unit: Option<String>,
    #[serde(default, deserialize_with = "present")]
    x_unit: Option<String>,
    #[serde(default, deserialize_with = "present")]
    columns: Option<Vec<String>>,
    title: Option<String>,
    nodes: Vec<NodeInput>,
    #[serde(default)]
    edges: Vec<EdgeInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeInput {
    id: String,
    label: String,
    detail: Option<String>,
    file: Option<String>,
    line: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    value: Option<f64>,
    #[serde(default, deserialize_with = "present", rename = "x")]
    x_value: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    cells: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeInput {
    from: String,
    to: String,
    label: Option<String>,
}

// Kind-specific fields must be absent when inapplicable, even if set to null.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

impl Graph {
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= MAX_BYTES, "Graph exceeds 64 KiB");
        let input: GraphInput = serde_json::from_str(source).context("Invalid graph JSON")?;
        ensure!(
            (1..=MAX_NODES).contains(&input.nodes.len()),
            "Expected 1–64 graph nodes"
        );
        ensure!(
            input.edges.len() <= MAX_EDGES,
            "Expected at most 128 graph edges"
        );
        let plot = matches!(input.kind, Kind::Line | Kind::Scatter);
        let table = input.kind == Kind::Table;
        ensure!(
            input.kind == Kind::Flow || input.edges.is_empty(),
            "Only flow diagrams can have edges"
        );
        if let Some(unit) = &input.unit {
            ensure!(
                input.kind == Kind::Bar || plot,
                "Only numeric charts can have units"
            );
            check_text(unit, "chart unit", 24)?;
        }
        if let Some(unit) = &input.x_unit {
            ensure!(plot, "Only line and scatter charts can have X-axis units");
            check_text(unit, "X-axis unit", 24)?;
        }
        ensure!(
            table == input.columns.is_some(),
            "Only tables require columns"
        );
        let columns = input.columns.unwrap_or_default();
        if table {
            ensure!(
                (1..=MAX_COLUMNS).contains(&columns.len()),
                "Expected 1–6 table columns"
            );
            for column in &columns {
                check_text(column, "column name", 64)?;
            }
        }
        let title = input.title.unwrap_or_else(|| "Code graph".into());
        check_text(&title, "graph title", 160)?;
        let mut indices = BTreeMap::new();
        let mut nodes = Vec::with_capacity(input.nodes.len());
        for node in input.nodes {
            check_text(&node.id, "node ID", 64)?;
            ensure!(
                indices.insert(node.id, nodes.len()).is_none(),
                "Duplicate node ID"
            );
            check_text(&node.label, "node label", 128)?;
            ensure!(
                table == node.cells.is_some(),
                "Only table rows require cells"
            );
            let cells = node.cells.unwrap_or_default();
            if table {
                ensure!(
                    cells.len() + 1 == columns.len(),
                    "Supply one cell per column after the label"
                );
                for cell in &cells {
                    if !cell.is_empty() {
                        check_text(cell, "table cell", 256)?;
                    }
                }
            }
            if plot {
                ensure!(
                    node.x_value.is_some_and(|x| x.abs() <= MAX_VALUE)
                        && node.value.is_some_and(|y| y.abs() <= MAX_VALUE),
                    "Each point needs x and value between −10¹² and 10¹²"
                );
            } else {
                ensure!(
                    node.x_value.is_none(),
                    "Only line and scatter plots can have X coordinates"
                );
                if input.kind == Kind::Bar {
                    ensure!(
                        node.value
                            .is_some_and(|value| (0.0..=MAX_VALUE).contains(&value)),
                        "Each bar needs a number between 0 and 10¹²"
                    );
                } else {
                    ensure!(node.value.is_none(), "Only numeric charts can have values");
                }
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
            nodes.push(Node {
                label: node.label,
                detail: node.detail,
                file: node.file,
                line: node.line,
                value: node.value,
                x_value: node.x_value,
                cells,
            });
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
        Ok(Self {
            kind: input.kind,
            unit: input.unit,
            x_unit: input.x_unit,
            columns,
            title,
            nodes,
            edges,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_output_is_one_bounded_markdown_fence() -> Result<()> {
        let input = json!({"nodes":[{"id":"a","label":"a ``` b","file":"lib.rs","line":2}]});
        let output = render(input.clone())?;
        let payload = output
            .strip_prefix("```zed-graph\n")
            .and_then(|source| source.strip_suffix("\n```"))
            .context("Missing graph fence")?;
        assert!(!payload.contains('`'));
        assert_eq!(serde_json::from_str::<Value>(payload)?, input);
        assert!(render(json!({"nodes":[{"id":"a","label":"\n```"}]})).is_err());
        assert!(render(json!({"nodes":[{"id":"a","label":"x".repeat(MAX_BYTES)}]})).is_err());
        Ok(())
    }

    #[test]
    fn table_headers_match_the_label_and_remaining_cells() -> Result<()> {
        let input = json!({
            "kind": "table",
            "columns": ["Module", "Files", "Status"],
            "nodes": [{"id":"m","label":"UI","cells":["3",""],"file":"src/lib.rs"}]
        });
        let table = Graph::parse(&input.to_string())?;
        assert_eq!(table.kind, Kind::Table);
        assert_eq!(table.columns, ["Module", "Files", "Status"]);
        let row = table.nodes.first().context("Missing table row")?;
        assert_eq!(row.cells, ["3", ""]);
        assert_eq!(row.file.as_deref(), Some("src/lib.rs"));
        for columns in [
            json!([]),
            json!(["Label"]),
            json!(["a", "b", "c", "d", "e", "f", "g"]),
        ] {
            let mut invalid = input.clone();
            invalid["columns"] = columns;
            assert!(render(invalid).is_err());
        }
        for cells in [
            json!(["a"]),
            json!(["a", "x".repeat(257)]),
            json!(["a", "b\nc"]),
            json!(["a", 3]),
        ] {
            let mut invalid = input.clone();
            invalid["nodes"][0]["cells"] = cells;
            assert!(render(invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn line_and_scatter_keep_signed_coordinates_in_input_order() -> Result<()> {
        for kind in ["line", "scatter"] {
            let input = json!({
                "kind": kind, "x_unit":"s", "unit":"°C",
                "nodes":[
                    {"id":"a","label":"First","x":1e12,"value":-1e12},
                    {"id":"b","label":"Second","x":-1.5,"value":0,"file":"lib.rs","line":5}
                ]
            });
            let graph = Graph::parse(&input.to_string())?;
            assert_eq!(graph.x_unit.as_deref(), Some("s"));
            assert_eq!(graph.unit.as_deref(), Some("°C"));
            let [first, second] = graph.nodes.as_slice() else {
                anyhow::bail!("Expected two points");
            };
            assert_eq!((first.x_value, first.value), (Some(1e12), Some(-1e12)));
            assert_eq!((second.x_value, second.value), (Some(-1.5), Some(0.)));
            assert_eq!(second.line, Some(5));
            for invalid in [
                json!({"id":"a","label":"A","value":2}),
                json!({"id":"a","label":"A","x":2}),
                json!({"id":"a","label":"A","x":1e13,"value":1}),
                json!({"id":"a","label":"A","x":1,"value":-1e13}),
                json!({"id":"a","label":"A","x":1,"value":2,"cells":[]}),
            ] {
                assert!(render(json!({"kind":kind,"nodes":[invalid]})).is_err());
            }
            assert!(
                render(
                    json!({"kind":kind,"nodes":input["nodes"], "edges":[{"from":"a","to":"b"}]})
                )
                .is_err()
            );
        }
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
