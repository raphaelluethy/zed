use super::*;
use futures::{channel::mpsc, stream};

impl LspStore {
    /// Each local server contributes one batch as soon as its labels are ready.
    /// Dropping the stream drops the tasks that own outstanding LSP requests.
    pub fn symbols_stream(
        &self,
        query: &str,
        cx: &mut Context<Self>,
    ) -> stream::BoxStream<'static, Result<Vec<Symbol>>> {
        let Some(local) = self.as_local() else {
            return stream::once(self.symbols(query, cx)).boxed();
        };
        let worktrees = self.worktree_store.read(cx);
        let roots = Arc::new(
            worktrees
                .worktrees()
                .map(|tree| {
                    let tree = tree.read(cx);
                    (tree.id(), tree.abs_path(), tree.path_style())
                })
                .collect::<Vec<_>>(),
        );
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        let mut requested = BTreeSet::new();
        let mut requests = Vec::new();
        for (seed, state) in &local.language_server_ids {
            let source_worktree_id = seed.worktree_id;
            if !worktrees
                .worktree_for_id(source_worktree_id, cx)
                .is_some_and(|tree| tree.read(cx).is_visible())
                || !requested.insert(state.id)
            {
                continue;
            }
            let Some(LanguageServerState::Running {
                adapter, server, ..
            }) = local.language_servers.get(&state.id)
            else {
                continue;
            };
            if !matches!(
                server.capabilities().workspace_symbol_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ) {
                continue;
            }
            let request = server.request::<workspace_symbols::WorkspaceSymbols>(
                lsp::WorkspaceSymbolParams {
                    query: query.to_owned(),
                    ..Default::default()
                },
                timeout,
            );
            let server_id = server.server_id();
            let adapter = adapter.clone();
            let languages = self.languages.clone();
            let roots = roots.clone();
            let nonce = self.nonce;
            requests.push(move || async move {
                let response = request
                    .await
                    .into_response()
                    .context("workspace symbols request")?;
                let symbols = response
                    .into_iter()
                    .flatten()
                    .filter_map(|symbol| {
                        let uri = match &symbol.location {
                            OneOf::Left(location) => &location.uri,
                            OneOf::Right(location) => &location.uri,
                        };
                        let abs_path = uri.to_file_path().ok()?;
                        // Match WorktreeStore::find_worktree using the request's root snapshot.
                        let path = SanitizedPath::new(&abs_path);
                        let path = roots
                            .iter()
                            .find_map(|(worktree_id, root, style)| {
                                let relative =
                                    style.strip_prefix(path.as_ref(), root.as_ref()).ok()?;
                                Some(SymbolLocation::InProject(ProjectPath {
                                    worktree_id: *worktree_id,
                                    path: RelPath::new(relative, *style).ok()?.into_arc(),
                                }))
                            })
                            .unwrap_or_else(|| SymbolLocation::OutsideProject {
                                signature: Self::symbol_signature_with_nonce(nonce, &abs_path),
                                abs_path: abs_path.into(),
                            });
                        Some(CoreSymbol {
                            source_language_server_id: server_id,
                            language_server_name: adapter.name.clone(),
                            source_worktree_id,
                            path,
                            kind: lsp_to_symbol_kind(symbol.kind),
                            name: collapse_newlines(&symbol.name, "↵ "),
                            container_name: symbol
                                .container_name
                                .as_deref()
                                .map(|name| collapse_newlines(name, "↵ ")),
                            range: SymbolRange::from_lsp(symbol),
                        })
                    })
                    .collect();
                let mut batch = Vec::new();
                populate_labels_for_symbols(symbols, &languages, Some(adapter), &mut batch).await;
                Ok(batch)
            });
        }
        if requests.is_empty() {
            return stream::empty().boxed();
        }

        // Label adapters return !Send futures. Share one local executor across all
        // servers for this query so even synchronous highlighters run off the UI.
        let (sender, receiver) = mpsc::unbounded();
        let worker = cx
            .background_executor()
            .dedicated()
            .name("project symbols")
            .spawn(move |_| async move {
                let mut batches = requests
                    .into_iter()
                    .map(|request| request())
                    .collect::<FuturesUnordered<_>>();
                while let Some(batch) = batches.next().await {
                    if sender.unbounded_send(batch).is_err() {
                        break;
                    }
                }
            });
        stream::unfold((worker, receiver), |(worker, mut receiver)| async move {
            let batch = receiver.next().await?;
            Some((batch, (worker, receiver)))
        })
        .boxed()
    }
}

#[cfg(test)]
#[gpui::test]
async fn streamed_symbols_match_project_symbols(cx: &mut gpui::TestAppContext) {
    use util::path;

    cx.update(|cx| {
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
        release_channel::init(Version::new(0, 0, 0), cx);
    });
    let fs = fs::FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), serde_json::json!({"main.rs": ""}))
        .await;
    fs.insert_tree(path!("/hidden"), serde_json::json!({"data.json": "{}"}))
        .await;
    let project = crate::Project::test(fs, [path!("/root").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(language::rust_lang());
    languages.add(language::json_lang());
    let mut servers = languages.register_fake_lsp("Rust", language::FakeLspAdapter::default());
    let mut unsupported = languages.register_fake_lsp(
        "Rust",
        language::FakeLspAdapter {
            name: "unsupported",
            capabilities: Default::default(),
            ..Default::default()
        },
    );
    let mut hidden = languages.register_fake_lsp(
        "JSON",
        language::FakeLspAdapter {
            name: "hidden",
            ..Default::default()
        },
    );
    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/root/main.rs"), cx)
        })
        .await
        .expect("open main.rs");
    let server = servers.next().await.expect("Rust server");
    let unsupported = unsupported.next().await.expect("unsupported server");
    let _tree = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/hidden"), false, cx)
        })
        .await
        .expect("invisible worktree");
    let _hidden_buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/hidden/data.json"), cx)
        })
        .await
        .expect("open data.json");
    let hidden = hidden.next().await.expect("invisible worktree server");
    cx.run_until_parked();
    let mut unsupported_requests = unsupported
        .set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async { Ok(None) });
    let mut hidden_requests =
        hidden.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async { Ok(None) });
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        let deferred = lsp::WorkspaceSymbol {
            name: "Foo\nBar".into(),
            kind: lsp::SymbolKind::CLASS,
            tags: None,
            container_name: Some("Outer\nInner".into()),
            location: OneOf::Right(lsp::WorkspaceLocation {
                uri: lsp::Uri::from_file_path(path!("/root/main.rs")).expect("local URI"),
            }),
            data: Some(serde_json::json!(42)),
        };
        let external = lsp::WorkspaceSymbol {
            name: "Foo".into(),
            location: OneOf::Left(lsp::Location::new(
                lsp::Uri::from_file_path(path!("/other.rs")).expect("external URI"),
                lsp::Range::new(lsp::Position::new(2, 1), lsp::Position::new(2, 4)),
            )),
            ..deferred.clone()
        };
        Ok(Some(lsp::WorkspaceSymbolResponse::Nested(vec![
            deferred, external,
        ])))
    });
    let expected = project
        .update(cx, |project, cx| project.symbols("Foo", cx))
        .await
        .expect("symbols");
    assert_eq!(expected.len(), 2);
    let mut batches = project
        .read_with(cx, |project, _| project.lsp_store())
        .update(cx, |store, cx| store.symbols_stream("Foo", cx));
    let actual = batches.next().await.expect("one batch").expect("symbols");
    assert!(batches.next().await.is_none());
    assert!(unsupported_requests.try_recv().is_err());
    assert!(hidden_requests.try_recv().is_err());
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.path, expected.path);
        assert_eq!(actual.range(), expected.range());
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.label, expected.label);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.container_name, expected.container_name);
        assert_eq!(
            actual.source_language_server_id,
            expected.source_language_server_id
        );
        assert_eq!(actual.language_server_name, expected.language_server_name);
        assert_eq!(actual.source_worktree_id, expected.source_worktree_id);
    }
}
