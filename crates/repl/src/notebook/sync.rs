use std::sync::{Arc, Weak};

use collections::{HashMap, HashSet};
use globset::GlobBuilder;
use lsp::{GlobPattern, LanguageServer, LanguageServerId, OneOf, TextDocumentItem, Uri};
use serde::Deserialize;
use serde_json::{Value, json};
use util::ResultExt;

const NOTEBOOK_TYPE: &str = "jupyter-notebook";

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SyncOptions {
    notebook_selector: Vec<Selector>,
    #[serde(default)]
    save: bool,
}

#[derive(Deserialize)]
struct Selector {
    notebook: Option<OneOf<String, NotebookFilter>>,
    cells: Option<Vec<CellFilter>>,
}

#[derive(Deserialize)]
struct CellFilter {
    language: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NotebookFilter {
    notebook_type: Option<String>,
    scheme: Option<String>,
    pattern: Option<GlobPattern>,
}

fn pattern_matches(pattern: &GlobPattern, uri: &Uri) -> bool {
    let Ok(path) = uri.to_file_path() else {
        return false;
    };
    let (pattern, path) = match pattern {
        GlobPattern::String(pattern) => (pattern, path),
        GlobPattern::Relative(relative) => {
            let base = match &relative.base_uri {
                OneOf::Left(folder) => &folder.uri,
                OneOf::Right(uri) => uri,
            };
            let Ok(base) = base.to_file_path() else {
                return false;
            };
            let Ok(path) = path.strip_prefix(base) else {
                return false;
            };
            (&relative.pattern, path.to_owned())
        }
    };
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .is_ok_and(|glob| glob.compile_matcher().is_match(path))
}

impl Selector {
    fn matches_notebook(&self, uri: &Uri) -> bool {
        let matches_type = |name: &str| name == "*" || name == NOTEBOOK_TYPE;
        match &self.notebook {
            None => self.cells.is_some(),
            Some(OneOf::Left(name)) => matches_type(name),
            Some(OneOf::Right(filter)) => {
                (filter.notebook_type.is_some()
                    || filter.scheme.is_some()
                    || filter.pattern.is_some())
                    && filter.notebook_type.as_deref().is_none_or(matches_type)
                    && filter
                        .scheme
                        .as_deref()
                        .is_none_or(|scheme| scheme == "*" || scheme == uri.scheme())
                    && filter
                        .pattern
                        .as_ref()
                        .is_none_or(|pattern| pattern_matches(pattern, uri))
            }
        }
    }
}

impl SyncOptions {
    pub(super) fn select(&self, uri: &Uri) -> impl Fn(&str) -> bool + '_ {
        let selectors = self
            .notebook_selector
            .iter()
            .filter(|selector| selector.matches_notebook(uri))
            .collect::<Vec<_>>();
        move |language| {
            selectors.iter().any(|selector| {
                selector.cells.as_ref().is_none_or(|cells| {
                    cells
                        .iter()
                        .any(|cell| cell.language == "*" || cell.language == language)
                })
            })
        }
    }
}

pub(super) struct CellDocument {
    pub code: bool,
    pub document: TextDocumentItem,
}

impl CellDocument {
    fn description(&self) -> Value {
        json!({"kind": if self.code { 2 } else { 1 }, "document": self.document.uri})
    }

    fn identifier(&self) -> Value {
        json!({"uri": self.document.uri})
    }

    fn change(&mut self, version: i32) -> Value {
        self.document.version = version;
        json!({
            "document": {"uri": self.document.uri, "version": version},
            "changes": [{"text": self.document.text}]
        })
    }
}

struct Session {
    server: Weak<LanguageServer>,
    uri: Uri,
    version: i32,
    save: bool,
    cells: Vec<CellDocument>,
}

impl Session {
    fn changes(&self, cells: &mut [CellDocument]) -> Option<Value> {
        let version = self.version + 1;
        let mut changes = json!({});
        let mut text_changes = Vec::new();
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
                if old.document.text != cell.document.text {
                    text_changes.push(cell.change(version));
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
        }
        if !text_changes.is_empty() {
            changes["textContent"] = Value::Array(text_changes);
        }
        Some(changes)
    }

    fn send_change(&mut self, server: &LanguageServer, cells: Value) -> bool {
        self.version += 1;
        server
            .notify::<DidChange>(json!({
                "notebookDocument": {"uri": self.uri, "version": self.version},
                "change": {"cells": cells}
            }))
            .log_err()
            .is_some()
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
        options: &SyncOptions,
        mut cells: Vec<CellDocument>,
    ) {
        let id = server.server_id();
        if let Some(session) = self.sessions.get_mut(&id)
            && session.uri == *uri
            && let Some(changes) = session.changes(&mut cells)
        {
            if changes != json!({}) && session.send_change(server, changes) {
                session.cells = cells;
            }
            return;
        }
        self.sessions.remove(&id);
        if server
            .notify::<DidOpen>(json!({
                "notebookDocument": {
                    "uri": uri, "notebookType": NOTEBOOK_TYPE, "version": 0,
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
                    save: options.save,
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
                cell.document.text = text.to_owned();
                let content = cell.change(session.version + 1);
                session.send_change(&server, json!({"textContent": [content]}));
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
    fn changing_cell_order_preserves_versions_and_only_opens_new_documents() -> anyhow::Result<()> {
        fn cell(id: &str, text: &str) -> anyhow::Result<CellDocument> {
            Ok(CellDocument {
                code: true,
                document: TextDocumentItem::new(
                    format!("zed-notebook-cell:///demo/test.ipynb#{id}").parse()?,
                    "python".to_owned(),
                    0,
                    text.to_owned(),
                ),
            })
        }
        let session = Session {
            server: Weak::new(),
            uri: "file:///demo/test.ipynb".parse()?,
            save: false,
            version: 4,
            cells: vec![cell("a", "x")?, cell("b", "y")?, cell("c", "z")?],
        };
        let mut cells = [cell("c", "z")?, cell("a", "new")?, cell("d", "")?];
        let change = session.changes(&mut cells).expect("same language");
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
                "changes": [{"text": "new"}]
            }])
        );
        Ok(())
    }

    #[test]
    fn selects_only_matching_notebooks_and_languages() -> anyhow::Result<()> {
        let options: SyncOptions = serde_json::from_value(json!({
            "notebookSelector": [
                {"notebook": "other"},
                {"notebook": {"scheme": "untitled"}},
                {"notebook": {"notebookType": "jupyter-notebook", "scheme": "file", "pattern": "**/demo/*.ipynb"},
                 "cells": [{"language": "python"}]},
                {"cells": [{"language": "markdown"}]}
            ]
        }))?;
        let demo = "file:///demo/test.ipynb".parse()?;
        let other = "file:///other/test.ipynb".parse()?;
        assert!(options.select(&demo)("python"));
        assert!(!options.select(&demo)("ruby"));
        assert!(!options.select(&other)("python"));
        assert!(options.select(&other)("markdown"));
        assert!(!options.save);
        Ok(())
    }
}
