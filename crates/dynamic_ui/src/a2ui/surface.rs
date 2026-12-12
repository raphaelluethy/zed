use super::protocol::{Session, Surface};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub type Position = (usize, usize, usize);

const MAX_BLOCK_BYTES: usize = 64 * 1024;
const MAX_HISTORY_BYTES: usize = 256 * 1024;
const MAX_BLOCKS: usize = 128;
const MAX_MESSAGES: usize = 64;
const MAX_DEPTH: usize = 16;
const MAX_TEXT_BYTES: usize = 4096;

pub fn fenced_payload(source: &str) -> Option<&str> {
    let body = source.strip_prefix("```a2ui")?;
    let body = body
        .strip_prefix("\n")
        .or_else(|| body.strip_prefix("\r\n"))?;
    let body = body.trim_end().strip_suffix("\n```")?;
    Some(body.trim_end_matches('\r'))
}

#[derive(Default)]
pub struct Transcript {
    session: Session,
    budget: HistoryBudget,
    pub records: BTreeMap<Position, Record>,
    pub views: BTreeMap<String, View>,
}

#[derive(Clone, Copy, Default)]
struct HistoryBudget {
    blocks: usize,
    bytes: usize,
}

impl HistoryBudget {
    fn accept(&mut self, source: &str) -> bool {
        if source.len() > MAX_BLOCK_BYTES
            || self.blocks >= MAX_BLOCKS
            || self.bytes + source.len() > MAX_HISTORY_BYTES
        {
            return false;
        }
        self.blocks += 1;
        self.bytes += source.len();
        true
    }
}

pub struct Record {
    source: String,
    budget_before: HistoryBudget,
    pub error: Option<String>,
    pub deleted: bool,
}

pub struct View {
    pub position: Position,
    pub root: Node,
}

pub enum Node {
    Pending,
    Container {
        row: bool,
        card: bool,
        children: Vec<Node>,
    },
    Divider,
    Graph {
        id: String,
        source: std::sync::Arc<str>,
    },
    Text {
        text: String,
        variant: String,
    },
}

impl Transcript {
    pub fn sync_entry<'a>(
        &mut self,
        index: usize,
        current: impl Iterator<Item = (Position, &'a str)>,
    ) -> Option<BTreeSet<usize>> {
        // Replay the same budget decisions, including skipped blocks before
        // the first accepted one in this entry.
        let mut recorded = self.records.range((index, 0, 0)..).peekable();
        let mut budget = recorded
            .peek()
            .map_or(self.budget, |(_, record)| record.budget_before);
        let mut current = current.filter(|(_, source)| budget.accept(source));
        for (position, record) in recorded.take_while(|(position, _)| position.0 == index) {
            if current.next() != Some((*position, record.source.as_str())) {
                return None;
            }
        }
        let mut stale = BTreeSet::new();
        for (position, source) in current {
            if self
                .records
                .last_key_value()
                .is_some_and(|(last, _)| *last >= position)
            {
                return None;
            }
            let previous = self
                .views
                .iter()
                .map(|(id, view)| (id.clone(), view.position))
                .collect::<Vec<_>>();
            self.append(position, source);
            for (id, old) in previous {
                if self.views.get(&id).is_none_or(|view| view.position != old) {
                    stale.insert(old.0);
                }
            }
        }
        Some(stale)
    }

    pub fn append(&mut self, position: Position, source: &str) {
        let budget_before = self.budget;
        if !self.budget.accept(source) {
            return;
        }
        let mut record = Record {
            source: source.to_owned(),
            budget_before,
            error: None,
            deleted: false,
        };
        match self.apply(position, source) {
            Ok(deleted) => record.deleted = deleted,
            Err(error) => record.error = Some(error.to_string()),
        }
        self.records.insert(position, record);
    }

    fn apply(&mut self, position: Position, source: &str) -> Result<bool> {
        // A malformed batch must not leave preceding messages active behind the source fallback.
        let mut session = self.session.clone();
        let mut changed = BTreeSet::new();
        let mut count = 0;
        for item in serde_json::Deserializer::from_str(source).into_iter::<Value>() {
            let messages = match item? {
                Value::Array(messages) => messages,
                message => vec![message],
            };
            count += messages.len();
            ensure!(count <= MAX_MESSAGES, "Too many A2UI messages");
            for message in messages {
                changed.insert(session.apply(message)?);
            }
        }
        ensure!(count > 0, "Empty A2UI message");
        let mut views = Vec::new();
        for id in changed {
            let root = session.surfaces.get(&id).map(Node::build).transpose()?;
            views.push((id, root));
        }
        self.session = session;
        let mut deleted = false;
        for (id, root) in views {
            if let Some(root) = root {
                self.views.insert(id, View { position, root });
            } else {
                deleted = true;
                self.views.remove(&id);
            }
        }
        Ok(deleted)
    }
}

impl Node {
    fn build(surface: &Surface) -> Result<Self> {
        // Many charts can bind to the same large data model and multiply layout work.
        ensure!(
            surface
                .components
                .values()
                .filter(|component| {
                    matches!(component["component"].as_str(), Some("Chart" | "Table"))
                })
                .count()
                <= 4,
            "Too many charts or tables"
        );
        Self::component(surface, "root", 0, &mut BTreeSet::new())
    }

    fn component<'a>(
        surface: &'a Surface,
        id: &'a str,
        depth: usize,
        seen: &mut BTreeSet<&'a str>,
    ) -> Result<Self> {
        ensure!(
            depth < MAX_DEPTH && seen.len() < 128,
            "A2UI tree is too large"
        );
        // A shared subtree could expand exponentially and duplicate interactive element IDs.
        ensure!(seen.insert(id), "Repeated A2UI child");
        let Some(component) = surface.components.get(id) else {
            return Ok(Self::Pending);
        };
        let kind = component["component"]
            .as_str()
            .context("Missing component type")?;
        let child = || component["child"].as_str().context("Missing child");
        let string = |value: &Value| -> Result<String> {
            let Some(value) = surface.resolve(value) else {
                ensure!(
                    surface.binding_path(value).is_some(),
                    "Invalid text binding"
                );
                return Ok(String::new());
            };
            let text = value.as_str().context("Expected text")?;
            ensure!(text.len() <= MAX_TEXT_BYTES, "A2UI text is too long");
            Ok(text.to_owned())
        };
        match kind {
            "Column" | "Row" => {
                let children = component["children"]
                    .as_array()
                    .context("Expected a child list")?;
                ensure!(children.len() <= 128, "Too many children");
                let children = children
                    .iter()
                    .map(|child| {
                        Self::component(
                            surface,
                            child.as_str().context("Expected a child ID")?,
                            depth + 1,
                            seen,
                        )
                    })
                    .collect::<Result<_>>()?;
                Ok(Self::Container {
                    row: kind == "Row",
                    card: false,
                    children,
                })
            }
            "Card" => Ok(Self::Container {
                row: false,
                card: true,
                children: vec![Self::component(surface, child()?, depth + 1, seen)?],
            }),
            "Divider" => Ok(Self::Divider),
            "Chart" | "Table" => {
                let data = component.get("data").context("Missing chart data")?;
                let Some(data) = surface.resolve(data) else {
                    ensure!(
                        surface.binding_path(data).is_some(),
                        "Invalid chart binding"
                    );
                    return Ok(Self::Pending);
                };
                let source = serde_json::to_string(data)?;
                let graph = crate::code_graph::Graph::parse(&source)?;
                ensure!(
                    (kind == "Table") == (graph.kind == crate::code_graph::Kind::Table),
                    "Chart kind does not match the component"
                );
                Ok(Self::Graph {
                    id: id.to_owned(),
                    source: source.into(),
                })
            }
            "Text" => Ok(Self::Text {
                text: string(&component["text"])?,
                variant: component["variant"].as_str().unwrap_or_default().to_owned(),
            }),
            _ => bail!("Unsupported A2UI component"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bound_chart_rejects_bad_data_without_replacing_the_visible_series() -> Result<()> {
        let mut state = Transcript::default();
        let initial = json!({"version":"1.0","createSurface":{
            "surfaceId":"timings",
            "components":[{"id":"root","component":"Chart","data":{"@path":"/series"}}]
        }});
        state.append((0, 0, 0), &initial.to_string());
        assert!(matches!(state.views["timings"].root, Node::Pending));
        let update = |filename: &str| {
            json!({"version":"1.0","updateDataModel":{
            "surfaceId":"timings","path":"/series",
            "value":{"kind":"line","nodes":[{"id":"run","label":"Build","x":1,"value":3,"file":filename}]}
        }}).to_string()
        };
        state.append((1, 0, 0), &update("src/build.rs"));
        state.append((2, 0, 0), &update("../build.rs"));
        assert!(state.records[&(2, 0, 0)].error.is_some());
        let view = &state.views["timings"];
        assert_eq!(view.position, (1, 0, 0));
        let Node::Graph { source, .. } = &view.root else {
            bail!("Expected bound chart");
        };
        let graph = crate::code_graph::Graph::parse(source)?;
        assert_eq!(
            graph.nodes.first().and_then(|node| node.file.as_deref()),
            Some("src/build.rs")
        );
        Ok(())
    }

    #[test]
    fn repeated_chart_bindings_are_bounded() {
        let mut state = Transcript::default();
        let create = |count: usize| {
            let children = (0..count)
                .map(|index| index.to_string())
                .collect::<Vec<_>>();
            let mut components =
                vec![json!({"id":"root","component":"Column","children":children})];
            components.extend(
                children
                    .into_iter()
                    .map(|id| json!({"id":id,"component":"Chart","data":{"@path":"/series"}})),
            );
            json!({"version":"1.0","createSurface":{"surfaceId":"sample","components":components}})
                .to_string()
        };
        state.append((0, 0, 0), &create(5));
        assert!(state.records[&(0, 0, 0)].error.is_some());
        state.append((1, 0, 0), &create(4));
        assert!(state.records[&(1, 0, 0)].error.is_none());
    }

    #[test]
    fn fences_are_explicit_and_complete() {
        for ordinary in [
            "",
            "hello",
            "```json\n{}\n```",
            "```a2ui\n{}",
            "```a2ui\n{}\n```\ntext",
            "example\n```a2ui\n{}\n```",
        ] {
            assert_eq!(fenced_payload(ordinary), None);
        }
        assert_eq!(fenced_payload("```a2ui\r\n{}\r\n```\r\n"), Some("{}"));
    }

    #[test]
    fn replay_is_needed_only_when_history_changes() {
        let mut transcript = Transcript::default();
        let initial = (
            (0, 0, 0),
            r#"{"version":"1.0","createSurface":{"surfaceId":"s"}}"#,
        );
        let change = (
            (1, 0, 0),
            r#"{"version":"1.0","updateDataModel":{"surfaceId":"s","value":{}}}"#,
        );
        transcript.append(initial.0, initial.1);
        assert_eq!(
            transcript.sync_entry(0, std::iter::once(initial)),
            Some(BTreeSet::new())
        );
        assert_eq!(
            transcript.sync_entry(1, std::iter::once(change)),
            Some(BTreeSet::from([0]))
        );
        assert_eq!(
            transcript.sync_entry(1, std::iter::once(change)),
            Some(BTreeSet::new())
        );
        assert_eq!(transcript.sync_entry(0, std::iter::empty()), None);
        assert_eq!(
            transcript.sync_entry(1, std::iter::once((change.0, "{}"))),
            None
        );
    }

    #[test]
    fn skipped_blocks_do_not_invalidate_the_recorded_prefix() {
        let mut transcript = Transcript::default();
        let full = " ".repeat(MAX_BLOCK_BYTES);
        for index in 0..3 {
            transcript.append((index, 0, 0), &full);
        }
        transcript.append((3, 0, 0), "{}");
        let oversized = " ".repeat(MAX_BLOCK_BYTES + 1);
        let blocks = [
            ((4, 0, 0), oversized.as_str()),
            ((4, 0, 1), full.as_str()),
            (
                (4, 0, 2),
                r#"{"version":"1.0","createSurface":{"surfaceId":"status"}}"#,
            ),
        ];
        for (position, source) in blocks {
            transcript.append(position, source);
        }
        assert_eq!(transcript.records.len(), 5);
        assert!(transcript.views.contains_key("status"));
        assert_eq!(
            transcript.sync_entry(4, blocks.into_iter()),
            Some(BTreeSet::new())
        );
        assert_eq!(
            transcript.sync_entry(
                4,
                std::iter::once(((4, 0, 1), "{}")).chain(blocks.into_iter().skip(2))
            ),
            None
        );
    }

    #[test]
    fn form_controls_fall_back_to_source_without_replacing_a_visible_surface() -> Result<()> {
        let mut transcript = Transcript::default();
        transcript.append((0, 0, 0), r#"{"version":"1.0","createSurface":{"surfaceId":"status","components":[{"id":"root","component":"Text","text":"Ready"}]}}"#);
        for (index, control) in [
            json!({"id":"root","component":"TextField","label":"Name","value":{"@path":"/name"}}),
            json!({"id":"root","component":"CheckBox","label":"Tests","value":{"@path":"/tests"}}),
            json!({"id":"root","component":"Button","child":"title","action":{"event":{"name":"save"}}}),
        ].into_iter().enumerate() {
            let position = (index + 1, 0, 0);
            transcript.append(position, &json!({"version":"1.0","updateComponents":{
                "surfaceId":"status", "components":[control, {"id":"title","component":"Text","text":"Save"}]
            }}).to_string());
            let record = transcript.records.get(&position).context("Missing record")?;
            assert_eq!(record.error.as_deref(), Some("Unsupported A2UI component"));
            let view = transcript.views.get("status").context("Missing status")?;
            assert_eq!(view.position, (0, 0, 0));
            assert!(matches!(&view.root, Node::Text { text, .. } if text == "Ready"));
        }
        Ok(())
    }

    #[test]
    fn partial_trees_complete_and_invalid_updates_roll_back() -> Result<()> {
        let mut transcript = Transcript::default();
        transcript.append(
            (0, 0, 0),
            r#"{"version":"1.0","createSurface":{"surfaceId":"s"}}"#,
        );
        assert!(matches!(
            transcript.views.get("s").map(|view| &view.root),
            Some(Node::Pending)
        ));
        transcript.append((1,0,0), r#"{"version":"1.0","updateComponents":{"surfaceId":"s","components":[{"id":"root","component":"Text","text":{"@path":"/title"}}]}}
{"version":"1.0","updateDataModel":{"surfaceId":"s","path":"/title","value":"Before"}}"#);
        for (index, bad) in [
            json!({"id":"root","component":"Column","children":["root"]}),
            json!({"id":"root","component":"Row","children":["duplicate","duplicate"]}),
            json!({"id":"root","component":"Image","url":"https://example.com"}),
            json!({"id":"root","component":"Text","text":"x".repeat(MAX_TEXT_BYTES + 1)}),
        ]
        .into_iter()
        .enumerate()
        {
            let position = (index + 2, 0, 0);
            transcript.append(position, &json!([
                {"version":"1.0","updateDataModel":{"surfaceId":"s","path":"/title","value":"After"}},
                {"version":"1.0","updateComponents":{"surfaceId":"s","components":[bad]}}
            ]).to_string());
            assert!(
                transcript
                    .records
                    .get(&position)
                    .context("Missing record")?
                    .error
                    .is_some()
            );
        }
        transcript.append(
            (6, 0, 0),
            r#"{"version":"1.0","updateDataModel":{"surfaceId":"s","path":"/other","value":true}}"#,
        );
        assert!(
            matches!(transcript.views.get("s").map(|view| &view.root), Some(Node::Text { text, .. }) if text == "Before")
        );
        Ok(())
    }

    #[test]
    fn bounds_input_history_and_tree_depth() {
        let mut transcript = Transcript::default();
        transcript.append((0, 0, 0), &"x".repeat(MAX_BLOCK_BYTES + 1));
        assert!(transcript.records.is_empty());
        let components = (0..=MAX_DEPTH)
            .map(|index| {
                json!({
                    "id": if index == 0 { "root".to_owned() } else { index.to_string() },
                    "component":"Card","child": (index+1).to_string()
                })
            })
            .collect::<Vec<_>>();
        transcript.append(
            (1, 0, 0),
            &json!({"version":"1.0","createSurface":{"surfaceId":"s","components":components}})
                .to_string(),
        );
        assert!(transcript.views.is_empty());
        for index in 2..=MAX_BLOCKS + 1 {
            transcript.append((index, 0, 0), "invalid");
        }
        assert_eq!(transcript.records.len(), MAX_BLOCKS);
    }
}
