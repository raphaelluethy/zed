use std::sync::{Arc, Weak};

use collections::{HashMap, HashSet};
use lsp::{LanguageServer, LanguageServerId, TextDocumentItem, Uri};
use project::lsp_store::notebook::JUPYTER_NOTEBOOK_TYPE;
use serde_json::{Value, json};
use util::ResultExt;

pub(super) enum DidOpen {}
impl lsp::notification::Notification for DidOpen {
    type Params = Value;
    const METHOD: &'static str = "notebookDocument/didOpen";
}

pub(super) enum DidChange {}
impl lsp::notification::Notification for DidChange {
    type Params = Value;
    const METHOD: &'static str = "notebookDocument/didChange";
}

pub(super) enum DidSave {}
impl lsp::notification::Notification for DidSave {
    type Params = Value;
    const METHOD: &'static str = "notebookDocument/didSave";
}

pub(super) enum DidClose {}
impl lsp::notification::Notification for DidClose {
    type Params = Value;
    const METHOD: &'static str = "notebookDocument/didClose";
}

pub(super) struct CellDocument {
    pub code: bool,
    pub metadata: Value,
    pub execution_summary: Option<super::cell::ExecutionSummary>,
    pub document: TextDocumentItem,
}

impl CellDocument {
    fn description(&self) -> Value {
        let mut description =
            json!({"kind": if self.code { 2 } else { 1 }, "document": self.document.uri});
        if self
            .metadata
            .as_object()
            .is_some_and(|metadata| !metadata.is_empty())
        {
            description["metadata"] = self.metadata.clone();
        }
        if let Some(summary) = self.execution_summary {
            description["executionSummary"] = json!(summary);
        }
        description
    }

    fn identifier(&self) -> Value {
        json!({"uri": self.document.uri})
    }

    fn change(&mut self, version: i32, previous: &str) -> Value {
        self.document.version = version;
        json!({
            "document": {"uri": self.document.uri, "version": version},
            "changes": [text_change(previous, &self.document.text)]
        })
    }
}

fn text_change(previous: &str, text: &str) -> Value {
    fn position(text: &str) -> lsp::Position {
        let mut position = lsp::Position::default();
        for character in text.chars() {
            if character == '\n' {
                position.line += 1;
                position.character = 0;
            } else {
                position.character += character.len_utf16() as u32;
            }
        }
        position
    }

    let prefix = previous
        .chars()
        .zip(text.chars())
        .take_while(|(old, new)| old == new)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let (unchanged, removed) = previous.split_at(prefix);
    let (_, inserted) = text.split_at(prefix);
    let suffix = removed
        .chars()
        .rev()
        .zip(inserted.chars().rev())
        .take_while(|(old, new)| old == new)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let (before_end, _) = previous.split_at(previous.len() - suffix);
    let (replacement, _) = inserted.split_at(inserted.len() - suffix);
    json!({
        "range": {"start": position(unchanged), "end": position(before_end)},
        "text": replacement
    })
}

struct Session {
    server: Weak<LanguageServer>,
    uri: Uri,
    version: i32,
    save: bool,
    metadata: Value,
    cells: Vec<CellDocument>,
}

impl Session {
    fn cell_changes(&self, cells: &mut [CellDocument]) -> Option<Value> {
        let version = self.version + 1;
        let mut changes = json!({});
        let mut text_changes = Vec::new();
        let mut data_changes = Vec::new();
        let mut opened = Vec::new();
        let mut old_cells = self
            .cells
            .iter()
            .map(|cell| (&cell.document.uri, cell))
            .collect::<HashMap<_, _>>();
        // LSP has no in-place language change for a cell. Reopen the notebook
        // if the kernel language or cell kind changed.
        if cells.iter().any(|cell| {
            old_cells.get(&cell.document.uri).is_some_and(|old| {
                old.document.language_id != cell.document.language_id || old.code != cell.code
            })
        }) {
            return None;
        }
        for cell in cells.iter_mut() {
            if let Some(old) = old_cells.remove(&cell.document.uri) {
                if old.metadata != cell.metadata || old.execution_summary != cell.execution_summary
                {
                    data_changes.push(cell.description());
                }
                if old.document.text != cell.document.text {
                    text_changes.push(cell.change(version, &old.document.text));
                } else {
                    cell.document.version = old.document.version;
                }
            } else {
                cell.document.version = version;
                opened.push(json!(cell.document));
            }
        }
        if self
            .cells
            .iter()
            .map(|cell| &cell.document.uri)
            .ne(cells.iter().map(|cell| &cell.document.uri))
        {
            changes["structure"] = json!({
                "array": {"start": 0, "deleteCount": self.cells.len(), "cells": cells.iter().map(CellDocument::description).collect::<Vec<_>>()},
                "didOpen": opened,
                "didClose": old_cells.values().map(|cell| cell.identifier()).collect::<Vec<_>>()
            });
        } else if !data_changes.is_empty() {
            changes["data"] = Value::Array(data_changes);
        }
        if !text_changes.is_empty() {
            changes["textContent"] = Value::Array(text_changes);
        }
        Some(changes)
    }

    fn send_change(&mut self, server: &LanguageServer, change: Value) -> bool {
        let version = self.version + 1;
        if server
            .notify::<DidChange>(json!({
                "notebookDocument": {"uri": self.uri, "version": version},
                "change": change
            }))
            .log_err()
            .is_none()
        {
            return false;
        }
        self.version = version;
        true
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(server) = self.server.upgrade() {
            server.notify::<DidClose>(json!({
                "notebookDocument": {"uri": self.uri},
                "cellTextDocuments": self.cells.iter().map(CellDocument::identifier).collect::<Vec<_>>()
            })).log_err();
        }
    }
}

#[derive(Default)]
pub(super) struct NotebookSync {
    sessions: HashMap<LanguageServerId, Session>,
}

impl NotebookSync {
    pub(super) fn synchronize(
        &mut self,
        server: &Arc<LanguageServer>,
        uri: &Uri,
        save: bool,
        metadata: Value,
        mut cells: Vec<CellDocument>,
    ) {
        let id = server.server_id();
        if let Some(session) = self.sessions.get_mut(&id)
            && session.uri == *uri
            && let Some(cell_changes) = session.cell_changes(&mut cells)
        {
            session.save = save;
            let mut change = json!({});
            if cell_changes != json!({}) {
                change["cells"] = cell_changes;
            }
            if session.metadata != metadata {
                change["metadata"] = metadata.clone();
            }
            if change != json!({}) && session.send_change(server, change) {
                session.metadata = metadata;
                session.cells = cells;
            }
            return;
        }
        self.sessions.remove(&id);
        if server
            .notify::<DidOpen>(json!({
                "notebookDocument": {
                    "uri": uri, "notebookType": JUPYTER_NOTEBOOK_TYPE, "version": 0,
                    "metadata": metadata,
                    "cells": cells.iter().map(CellDocument::description).collect::<Vec<_>>()
                },
                "cellTextDocuments": cells.iter().map(|cell| &cell.document).collect::<Vec<_>>()
            }))
            .log_err()
            .is_some()
        {
            self.sessions.insert(
                id,
                Session {
                    server: Arc::downgrade(server),
                    uri: uri.clone(),
                    version: 0,
                    save,
                    metadata,
                    cells,
                },
            );
        }
    }

    pub(super) fn retain(&mut self, active_servers: &HashSet<LanguageServerId>) {
        self.sessions.retain(|id, _| active_servers.contains(id));
    }

    pub(super) fn remove(&mut self, id: LanguageServerId) {
        self.sessions.remove(&id);
    }

    pub(super) fn edit(&mut self, cell_id: &str, text: &str) {
        for session in self.sessions.values_mut() {
            if let Some(server) = session.server.upgrade()
                && let Some(cell) = session
                    .cells
                    .iter_mut()
                    .find(|cell| cell.document.uri.fragment() == Some(cell_id))
                && cell.document.text != text
            {
                let previous = std::mem::replace(&mut cell.document.text, text.to_owned());
                let content = cell.change(session.version + 1, &previous);
                session.send_change(&server, json!({"cells": {"textContent": [content]}}));
            }
        }
    }

    pub(super) fn save(&self) {
        for session in self.sessions.values() {
            if session.save
                && let Some(server) = session.server.upgrade()
            {
                server
                    .notify::<DidSave>(json!({"notebookDocument": {"uri": session.uri}}))
                    .log_err();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_changes_use_utf16_and_preserve_unchanged_text() {
        assert_eq!(
            text_change("a\n😀x\ny!", "a\n😀é!"),
            json!({
                "range": {
                    "start": {"line": 1, "character": 2},
                    "end": {"line": 2, "character": 1}
                },
                "text": "é"
            })
        );
        assert_eq!(
            text_change("aaa", "aaaa"),
            json!({
                "range": {
                    "start": {"line": 0, "character": 3},
                    "end": {"line": 0, "character": 3}
                },
                "text": "a"
            })
        );
    }

    fn cell(id: &str, text: &str) -> anyhow::Result<CellDocument> {
        Ok(CellDocument {
            code: true,
            metadata: json!({}),
            execution_summary: None,
            document: TextDocumentItem::new(
                format!("zed-notebook-cell:///demo/test.ipynb#{id}").parse()?,
                "python".to_owned(),
                0,
                text.to_owned(),
            ),
        })
    }

    #[test]
    fn metadata_changes_preserve_the_cell_text_version() -> anyhow::Result<()> {
        let mut original = cell("a", "x")?;
        original.document.version = 2;
        let session = Session {
            server: Weak::new(),
            uri: "file:///demo/test.ipynb".parse()?,
            save: false,
            metadata: json!({}),
            version: 4,
            cells: vec![original],
        };
        let mut updated = cell("a", "x")?;
        updated.metadata = json!({"tags": ["demo"]});
        let changes = session.cell_changes(std::slice::from_mut(&mut updated));
        assert_eq!(
            changes,
            Some(json!({"data": [{
                "kind": 2, "document": updated.document.uri, "metadata": {"tags": ["demo"]}
            }]}))
        );
        assert_eq!(updated.document.version, 2);
        Ok(())
    }

    #[test]
    fn changing_cell_order_preserves_versions_and_only_opens_new_documents() -> anyhow::Result<()> {
        let session = Session {
            server: Weak::new(),
            uri: "file:///demo/test.ipynb".parse()?,
            save: false,
            metadata: json!({}),
            version: 4,
            cells: vec![cell("a", "x")?, cell("b", "y")?, cell("c", "z")?],
        };
        let mut cells = [cell("c", "z")?, cell("a", "new")?, cell("d", "")?];
        let change = session.cell_changes(&mut cells).expect("same language");
        let [first, second, third] = cells;
        assert_eq!(first.document.version, 0);
        assert_eq!(second.document.version, 5);
        assert_eq!(third.document.version, 5);
        assert_eq!(change["structure"]["didOpen"], json!([third.document]));
        assert_eq!(
            change["structure"]["didClose"],
            json!([{"uri": "zed-notebook-cell:///demo/test.ipynb#b"}])
        );
        assert_eq!(
            change["textContent"],
            json!([{
                "document": {"uri": second.document.uri, "version": 5},
                "changes": [{"range": {
                    "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}
                }, "text": "new"}]
            }])
        );
        Ok(())
    }
}
