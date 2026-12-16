use std::time::Duration;

use super::location::{display_path, open_file, position, visible_path};
use anyhow::{Context as _, Result, ensure};
use futures::FutureExt as _;
use gpui::{App, AsyncApp, Entity, Task};
use language::{Buffer, Location};
use lsp::TypeHierarchyDirection;
use project::{
    DocumentSymbol, Project,
    lsp_store::{LspStoreEvent, SymbolLocation},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use text::{Anchor, Point, ToPoint as _};
use util::truncate_and_trailoff;

/// Query Zed's language servers for code navigation, documentation, symbol relationships or diagnostics.
/// Use workspace_symbols with a query to find a name. Use document_symbols with a path to outline a file.
/// For a position, supply a path and line with either a symbol or a column. Diagnostics may omit path for a project summary.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LspQuery {
    pub operation: LspOperation,
    /// Existing project-relative file, optionally prefixed with its project folder name.
    pub path: Option<String>,
    /// One-based source line for position queries.
    pub line: Option<u32>,
    /// One-based Unicode character column, defaults to 1 if symbol is absent.
    pub column: Option<u32>,
    /// Exact text on the line. Uses the occurrence nearest to column, or the first one without a column.
    pub symbol: Option<String>,
    /// Nonempty search string for workspace_symbols only.
    pub query: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LspOperation {
    Hover,
    Definition,
    Declaration,
    TypeDefinition,
    Implementation,
    References,
    WorkspaceSymbols,
    DocumentSymbols,
    IncomingCalls,
    OutgoingCalls,
    Supertypes,
    Subtypes,
    Monikers,
    Diagnostics,
}

impl LspQuery {
    pub fn summary(&self) -> String {
        use LspOperation::*;
        let action = match self.operation {
            Hover => "Hover",
            Definition => "Find definition",
            Declaration => "Find declaration",
            TypeDefinition => "Find type definition",
            Implementation => "Find implementations",
            References => "Find references",
            WorkspaceSymbols => "Search workspace symbols",
            DocumentSymbols => "List document symbols",
            IncomingCalls => "Find callers",
            OutgoingCalls => "Find callees",
            Supertypes => "Find supertypes",
            Subtypes => "Find subtypes",
            Monikers => "Find symbol IDs",
            Diagnostics => "Check diagnostics",
        };
        let mut summary = action.to_string();
        if let Some(target) = self.path.as_deref().or(self.query.as_deref()) {
            summary.push_str(&format!(" · {:?}", truncate_and_trailoff(target, 4096)));
            if let Some(line) = self.line {
                summary.push_str(&format!(":{line}"));
                if let Some(column) = self.column {
                    summary.push_str(&format!(":{column}"));
                }
            }
            if let Some(symbol) = self.symbol.as_deref() {
                summary.push_str(&format!(" · {:?}", truncate_and_trailoff(symbol, 256)));
            }
        }
        summary
    }

    pub fn run(self, project: Entity<Project>, cx: &mut App) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            // The editor can be configured to wait indefinitely for an LSP response.
            let timeout = cx.background_executor().timer(Duration::from_secs(15));
            futures::select_biased! {
                result = self.execute(&project, cx).fuse() => result.map_err(|error| format!("{error:#}")),
                _ = timeout.fuse() => Err("Language server query timed out.".to_owned()),
            }
        })
    }

    async fn execute(&self, project: &Entity<Project>, cx: &mut AsyncApp) -> Result<String> {
        use LspOperation::*;
        if matches!(self.operation, Supertypes | Subtypes | Monikers) {
            ensure!(
                project.read_with(cx, |project, _| project.is_local()),
                "Type hierarchy and symbol IDs are only available in local projects"
            );
        }
        let mut output = Output::default();
        ensure!(
            self.symbol
                .as_ref()
                .is_none_or(|symbol| symbol.len() <= 256),
            "Symbol exceeds 256 bytes. Use a column instead."
        );
        let has_position = self.line.is_some() || self.column.is_some() || self.symbol.is_some();
        if self.operation == WorkspaceSymbols {
            ensure!(
                self.path.is_none() && !has_position,
                "workspace_symbols takes only a query"
            );
            let query = self.query.as_deref().map(str::trim).unwrap_or_default();
            ensure!(
                !query.is_empty() && query.len() <= 512,
                "Supply a nonempty query of at most 512 bytes"
            );
            let symbols = project
                .update(cx, |project, cx| project.symbols(query, cx))
                .await?;
            project.read_with(cx, |project, cx| {
                for symbol in symbols {
                    let SymbolLocation::InProject(path) = &symbol.path else {
                        continue;
                    };
                    let Some(path) = visible_path(project, path, cx) else {
                        continue;
                    };
                    // Deferred workspace symbols have no line until explicitly resolved.
                    let line = symbol
                        .range()
                        .map(|range| format!(":{}", range.start.0.row.saturating_add(1)))
                        .unwrap_or_default();
                    if !output.push(&format!(
                        "{path}{line}  {:?} {}",
                        symbol.kind,
                        truncate_and_trailoff(&symbol.name, 256)
                    )) {
                        break;
                    }
                }
            });
            return Ok(output.finish());
        }

        ensure!(
            self.query.is_none(),
            "query is only used for workspace_symbols"
        );
        if matches!(self.operation, Diagnostics | DocumentSymbols) {
            ensure!(
                !has_position,
                "This operation takes a file path without a position"
            );
        } else {
            ensure!(self.line.is_some(), "Supply a one-based line number");
        }
        if self.operation == Diagnostics && self.path.is_none() {
            project.read_with(cx, |project, cx| {
                for (path, _, summary) in project.diagnostic_summaries(false, cx) {
                    if let Some(path) = visible_path(project, &path, cx)
                        && !output.push(&format!(
                            "{path}  {} errors, {} warnings",
                            summary.error_count, summary.warning_count
                        ))
                    {
                        break;
                    }
                }
            });
            if output.text.is_empty() {
                return Ok("No cached project diagnostics".into());
            }
            return Ok(format!("Cached project diagnostics\n{}", output.finish()));
        }

        let path = self
            .path
            .as_deref()
            .context("Supply a project-relative file path")?;
        let buffer = open_file(project, path, cx)
            .await
            .map_err(anyhow::Error::msg)?;
        let (position, position_note) = self
            .line
            .map(|line| {
                buffer.read_with(cx, |buffer, _| {
                    position(buffer, line, self.column, self.symbol.as_deref())
                })
            })
            .transpose()
            .map_err(anyhow::Error::msg)?
            .unzip();
        let _registration = project.update(cx, |project, cx| {
            project.register_buffer_with_language_servers(&buffer, cx)
        });
        if self.operation != Diagnostics {
            wait_for_server(project, &buffer, cx).await?;
        }
        let path = project
            .read_with(cx, |project, cx| display_path(project, buffer.read(cx), cx))
            .context("File is no longer available in the project")?;
        match self.operation {
            Diagnostics => {
                let store = project.read_with(cx, |project, _| project.lsp_store());
                let refreshed = match store
                    .update(cx, |store, cx| {
                        store.pull_diagnostics_for_buffer(buffer.clone(), cx)
                    })
                    .await
                {
                    Ok(()) => true,
                    Err(error) => {
                        log::debug!("Unable to refresh diagnostics: {error:#}");
                        false
                    }
                };
                buffer.read_with(cx, |buffer, _| {
                    let snapshot = buffer.snapshot();
                    for entry in snapshot.diagnostics_in_range::<_, Point>(0..snapshot.len(), false)
                    {
                        if entry.diagnostic.is_primary
                            && !output.push(&format!(
                                "{path}:{}  {:?} {}",
                                entry.range.start.row + 1,
                                entry.diagnostic.severity,
                                truncate_and_trailoff(entry.diagnostic.message.as_str(), 1024)
                            ))
                        {
                            break;
                        }
                    }
                });
                if output.text.is_empty() {
                    output.text = if refreshed {
                        format!("No diagnostics in {path}")
                    } else {
                        format!(
                            "No diagnostics reported for {path} yet. Its language server may still be analyzing it."
                        )
                    };
                } else if !refreshed {
                    output.text.insert_str(0, "Cached file diagnostics\n");
                }
            }
            DocumentSymbols => {
                let symbols = project
                    .update(cx, |project, cx| project.document_symbols(&buffer, cx))
                    .await?;
                output.document_symbols(&path, &symbols);
            }
            operation => {
                let position = position.context("Missing symbol position")?;
                output
                    .query_position(project, &buffer, position, operation, cx)
                    .await?;
            }
        }
        let current_path =
            project.read_with(cx, |project, cx| display_path(project, buffer.read(cx), cx));
        ensure!(
            current_path == Some(path),
            "File changed or became inaccessible during query"
        );
        Ok(match position_note.flatten() {
            Some(note) => format!("{note}\n{}", output.finish()),
            None => output.finish(),
        })
    }
}

async fn wait_for_server(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let subscription = cx.update(|cx| {
        let project = project.read(cx);
        let store = project.lsp_store();
        let buffer_id = buffer.read(cx).remote_id();
        if !project.is_local()
            || store
                .read(cx)
                .language_server_ids_for_opened_buffer(buffer_id)
                .is_some_and(|ids| !ids.is_empty())
        {
            return None;
        }
        let mut sender = Some(sender);
        Some(cx.subscribe(&store, move |store, _: &LspStoreEvent, cx| {
            if store
                .read(cx)
                .language_server_ids_for_opened_buffer(buffer_id)
                .is_some_and(|ids| !ids.is_empty())
                && let Some(sender) = sender.take()
            {
                sender.send(()).ok();
            }
        }))
    });
    if let Some(_subscription) = subscription {
        let timeout = cx.background_executor().timer(Duration::from_secs(5));
        futures::select_biased! {
            result = receiver.fuse() => result.context("Language server closed")?,
            _ = timeout.fuse() => anyhow::bail!("No language server is ready for this file. Check the project's language server settings."),
        }
    }
    Ok(())
}

#[derive(Default)]
struct Output {
    text: String,
    count: usize,
}

impl Output {
    fn push(&mut self, text: &str) -> bool {
        const MAX_BYTES: usize = 16 * 1024 - 64;
        const TRUNCATED: &str = "\nResults truncated.";
        let remaining = MAX_BYTES.saturating_sub(self.text.len() + TRUNCATED.len() + 1);
        if self.count == 50 || text.len() > remaining {
            if self.count < 50 {
                self.text
                    .push_str(util::truncate_to_byte_limit(text, remaining));
            }
            self.text.push_str(TRUNCATED);
            return false;
        }
        self.count += 1;
        self.text.push_str(text);
        self.text.push('\n');
        true
    }

    fn finish(self) -> String {
        if self.text.is_empty() {
            "No results returned in visible project files. The language server may not support this query.".into()
        } else {
            self.text
        }
    }

    fn document_symbols(&mut self, path: &str, symbols: &[DocumentSymbol]) -> bool {
        for symbol in symbols {
            if !self.push(&format!(
                "{path}:{}  {:?} {}",
                symbol.selection_range.start.0.row.saturating_add(1),
                symbol.kind,
                truncate_and_trailoff(&symbol.name, 256)
            )) || !self.document_symbols(path, &symbol.children)
            {
                return false;
            }
        }
        true
    }

    async fn query_position(
        &mut self,
        project: &Entity<Project>,
        buffer: &Entity<Buffer>,
        position: Anchor,
        operation: LspOperation,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        use LspOperation::*;
        let links = match operation {
            Hover => {
                let hovers = project
                    .update(cx, |project, cx| project.hover(buffer, position, cx))
                    .await;
                for block in hovers
                    .into_iter()
                    .flatten()
                    .flat_map(|hover| hover.contents)
                {
                    if !self.push(&block.text) {
                        break;
                    }
                }
                return Ok(());
            }
            Monikers => {
                let monikers = project
                    .update(cx, |project, cx| project.monikers(buffer, position, cx))
                    .await?;
                for moniker in monikers {
                    if !self.push(&format!(
                        "{}:{}",
                        truncate_and_trailoff(&moniker.scheme, 128),
                        truncate_and_trailoff(&moniker.identifier, 1024)
                    )) {
                        break;
                    }
                }
                return Ok(());
            }
            IncomingCalls | OutgoingCalls => {
                return self.calls(project, buffer, position, operation, cx).await;
            }
            References => {
                let locations = project
                    .update(cx, |project, cx| project.references(buffer, position, cx))
                    .await?;
                self.locations(project, locations.into_iter().flatten(), cx);
                return Ok(());
            }
            Definition => {
                project.update(cx, |project, cx| project.definitions(buffer, position, cx))
            }
            Declaration => {
                project.update(cx, |project, cx| project.declarations(buffer, position, cx))
            }
            Implementation => project.update(cx, |project, cx| {
                project.implementations(buffer, position, cx)
            }),
            TypeDefinition => project.update(cx, |project, cx| {
                project.type_definitions(buffer, position, cx)
            }),
            Supertypes | Subtypes => {
                let direction = if operation == Supertypes {
                    TypeHierarchyDirection::Supertypes
                } else {
                    TypeHierarchyDirection::Subtypes
                };
                project.update(cx, |project, cx| {
                    project.type_hierarchy_locations(buffer, position, direction, cx)
                })
            }
            DocumentSymbols | WorkspaceSymbols | Diagnostics => {
                anyhow::bail!("Expected a position query")
            }
        };
        self.locations(
            project,
            links.await?.into_iter().flatten().map(|link| link.target),
            cx,
        );
        Ok(())
    }

    fn locations(
        &mut self,
        project: &Entity<Project>,
        locations: impl Iterator<Item = Location>,
        cx: &AsyncApp,
    ) {
        project.read_with(cx, |project, cx| {
            for location in locations {
                let buffer = location.buffer.read(cx);
                let Some(path) = display_path(project, buffer, cx) else {
                    continue;
                };
                let snapshot = buffer.snapshot();
                let point = location.range.start.to_point(&snapshot);
                let start = Point::new(point.row, 0);
                let end = Point::new(point.row, snapshot.line_len(point.row));
                let snippet: String = snapshot.chars_for_range(start..end).take(200).collect();
                if !self.push(&format!("{path}:{}  {}", point.row + 1, snippet.trim())) {
                    break;
                }
            }
        });
    }

    async fn calls(
        &mut self,
        project: &Entity<Project>,
        buffer: &Entity<Buffer>,
        position: Anchor,
        operation: LspOperation,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let roots = project
            .update(cx, |project, cx| {
                project.prepare_call_hierarchy(buffer, position, cx)
            })
            .await?;
        // A single position can have several hierarchy roots, each requiring a separate request.
        for (index, root) in roots.into_iter().flatten().enumerate() {
            if index == 4 {
                self.push("Additional hierarchy roots omitted.");
                break;
            }
            if project
                .read_with(cx, |project, cx| {
                    display_path(project, root.buffer.read(cx), cx)
                })
                .is_none()
            {
                continue;
            }
            let complete = if operation == LspOperation::IncomingCalls {
                let calls = project
                    .update(cx, |project, cx| project.incoming_calls(root, cx))
                    .await?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| call.from);
                self.call_targets(project, calls, cx)
            } else {
                let calls = project
                    .update(cx, |project, cx| project.outgoing_calls(root, cx))
                    .await?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| call.to);
                self.call_targets(project, calls, cx)
            };
            if !complete {
                break;
            }
        }
        Ok(())
    }

    fn call_targets(
        &mut self,
        project: &Entity<Project>,
        calls: impl Iterator<Item = project::CallHierarchyItem>,
        cx: &AsyncApp,
    ) -> bool {
        project.read_with(cx, |project, cx| {
            for call in calls {
                let buffer = call.buffer.read(cx);
                let Some(path) = display_path(project, buffer, cx) else {
                    continue;
                };
                let line = call.selection_range.start.to_point(&buffer.snapshot()).row + 1;
                if !self.push(&format!(
                    "{path}:{line}  {}",
                    truncate_and_trailoff(&call.name, 256)
                )) {
                    return false;
                }
            }
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;
    use settings::SettingsStore;

    #[test]
    fn lsp_query_summary_identifies_the_position_on_one_line() {
        let input: LspQuery = serde_json::from_value(json!({
            "operation":"references", "path":"root/lib.rs", "line":2,
            "column":4,"symbol":"call\nexample"
        }))
        .expect("query");
        let title = input.summary();
        assert_eq!(title.lines().count(), 1);
        assert!(title.contains("root/lib.rs"));
        assert!(title.contains(":2:4"));
        assert!(title.contains("call\\nexample"));
    }

    #[test]
    fn lsp_query_bounds_large_responses_on_character_boundaries() {
        let mut output = Output::default();
        assert!(!output.push(&"😁".repeat(10_000)));
        let response = output.finish();
        assert!(response.len() <= 16 * 1024);
        assert!(response.ends_with("Results truncated."));
        let mut output = Output::default();
        for _ in 0..50 {
            assert!(output.push("visible"));
        }
        assert!(!output.push("extra"));
        assert!(!output.finish().contains("extra"));
    }

    #[gpui::test]
    async fn lsp_query_starts_server_and_uses_utf16_for_hover_and_definition(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            release_channel::init("0.0.0".parse().expect("version"), cx);
        });
        let filesystem = fs::FakeFs::new(cx.executor());
        filesystem
            .insert_tree(
                util::path!("/root"),
                json!({
                    "main.rs":"fn example() {}\n// 😁 example\n", "private.key":"private"
                }),
            )
            .await;
        let project = Project::test(filesystem, [util::path!("/root").as_ref()], cx).await;
        let languages = project.read_with(cx, |project, _| project.languages().clone());
        languages.add(language::rust_lang());
        let _servers = languages.register_fake_lsp(
            "Rust",
            language::FakeLspAdapter {
                capabilities: lsp::ServerCapabilities {
                    hover_provider: Some(lsp::HoverProviderCapability::Simple(true)),
                    definition_provider: Some(lsp::OneOf::Left(true)),
                    workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                    ..Default::default()
                },
                initializer: Some(Box::new(|server| {
                    server.set_request_handler::<lsp::request::HoverRequest, _, _>(
                        |params, _| async move {
                            assert_eq!(
                                params.text_document_position_params.position,
                                lsp::Position::new(1, 6)
                            );
                            Ok(Some(lsp::Hover {
                                contents: lsp::HoverContents::Scalar(lsp::MarkedString::String(
                                    "fn example()".to_owned(),
                                )),
                                range: None,
                            }))
                        },
                    );
                    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(
                        |params, _| async move {
                            assert_eq!(params.query, "example");
                            let symbols = [
                                ("example", util::path!("/root/main.rs")),
                                ("secret", util::path!("/root/private.key")),
                            ]
                            .into_iter()
                            .map(|(name, path)| lsp::WorkspaceSymbol {
                                name: name.to_owned(),
                                kind: lsp::SymbolKind::FUNCTION,
                                tags: None,
                                container_name: None,
                                data: None,
                                location: lsp::OneOf::Left(lsp::Location::new(
                                    lsp::Uri::from_file_path(path).expect("workspace path"),
                                    lsp::Range::default(),
                                )),
                            })
                            .collect();
                            Ok(Some(lsp::WorkspaceSymbolResponse::Nested(symbols)))
                        },
                    );
                    server.set_request_handler::<lsp::request::GotoDefinition, _, _>(
                        |params, _| async move {
                            let position = params.text_document_position_params;
                            assert_eq!(position.position, lsp::Position::new(1, 6));
                            Ok(Some(lsp::GotoDefinitionResponse::Scalar(
                                lsp::Location::new(
                                    position.text_document.uri,
                                    lsp::Range::new(
                                        lsp::Position::new(0, 3),
                                        lsp::Position::new(0, 10),
                                    ),
                                ),
                            )))
                        },
                    );
                })),
                ..Default::default()
            },
        );
        let mut input: LspQuery = serde_json::from_value(json!({
            "operation":"hover","path":"root/main.rs","line":2,"column":6
        }))
        .expect("hover input");
        let result = cx
            .update(|cx| input.clone().run(project.clone(), cx))
            .await
            .expect("hover");
        assert!(result.contains("fn example()"), "{result}");

        let search: LspQuery = serde_json::from_value(json!({
            "operation":"workspace_symbols","query":"example"
        }))
        .expect("symbol search");
        let result = cx
            .update(|cx| search.run(project.clone(), cx))
            .await
            .expect("workspace symbols");
        assert!(
            result.contains("root/main.rs:1  Function example"),
            "{result}"
        );
        assert!(!result.contains("secret"));
        assert!(!result.contains("private.key"));

        input.operation = LspOperation::Definition;
        input.column = None;
        input.symbol = Some("example".to_string());
        let result = cx
            .update(|cx| input.run(project.clone(), cx))
            .await
            .expect("definition");
        assert!(
            result.contains("root/main.rs:1  fn example() {}"),
            "{result}"
        );

        let diagnostics: LspQuery = serde_json::from_value(json!({
            "operation":"diagnostics","path":"root/main.rs"
        }))
        .expect("diagnostics input");
        let result = cx
            .update(|cx| diagnostics.run(project, cx))
            .await
            .expect("diagnostics");
        assert_eq!(result, "No diagnostics in root/main.rs");
    }
}
