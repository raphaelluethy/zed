//! Tests for dynamic (un)registration of language server capabilities, handled in
//! `project::lsp_store::dynamic_registration`.

use std::collections::BTreeMap;

use pretty_assertions::assert_eq;
use project::lsp_store::TokenType;

use super::*;

#[gpui::test]
async fn test_workspace_symbol_resolves_only_on_navigation(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
    )
    .await;
    let method = "workspace/symbol";
    register_capability(
        &server,
        method,
        "symbols",
        Some(json!({"resolveProvider": true})),
    )
    .await;
    let uri = Uri::from_file_path(path!("/the-root/a.rs")).expect("file URI");
    let partial = lsp::WorkspaceSymbol {
        name: "foo\nbar".into(),
        kind: lsp::SymbolKind::FUNCTION,
        tags: Some(vec![lsp::SymbolTag::DEPRECATED]),
        container_name: Some("module\nname".into()),
        location: lsp::OneOf::Right(lsp::WorkspaceLocation { uri: uri.clone() }),
        data: Some(json!({"id": [17, null, {"nested": true}]})),
    };
    let range = lsp::Range::new(lsp::Position::new(3, 7), lsp::Position::new(3, 10));
    let complete = lsp::WorkspaceSymbol {
        name: "foo".into(),
        location: lsp::OneOf::Left(lsp::Location::new(uri.clone(), range)),
        ..partial.clone()
    };
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>({
        let partial = partial.clone();
        move |_, _| {
            let symbols = vec![complete.clone(), partial.clone()];
            async move { Ok(Some(lsp::WorkspaceSymbolResponse::Nested(symbols))) }
        }
    });
    let resolutions = Arc::new(atomic::AtomicUsize::new(0));
    // The same path, encoded differently.
    let resolved_uri = Uri::from_str(&uri.as_str().replace("/a.rs", "/%61.rs")).expect("file URI");
    server.set_request_handler::<lsp::WorkspaceSymbolResolve, _, _>({
        let resolutions = resolutions.clone();
        move |mut symbol, _| {
            assert_eq!(symbol, partial);
            resolutions.fetch_add(1, atomic::Ordering::SeqCst);
            symbol.location = lsp::OneOf::Left(lsp::Location::new(resolved_uri.clone(), range));
            async move { Ok(symbol) }
        }
    });

    let search = |cx: &mut gpui::TestAppContext| {
        project.update(cx, |project, cx| project.symbols("foo", cx))
    };
    let open = |symbol: &project::Symbol, cx: &mut gpui::TestAppContext| {
        project.update(cx, |project, cx| project.open_buffer_for_symbol(symbol, cx))
    };
    let symbols = search(cx).await.expect("workspace symbols");
    let [complete, partial] = symbols.as_slice() else {
        panic!("expected two symbols")
    };
    assert_eq!(partial.range(), None);
    assert_eq!(complete.range(), Some(language::range_from_lsp(range)));
    open(complete, cx).await.expect("open complete symbol");
    assert_eq!(resolutions.load(atomic::Ordering::SeqCst), 0);
    open(&partial.clone(), cx)
        .await
        .expect("preview partial symbol");
    assert_eq!(partial.range(), Some(language::range_from_lsp(range)));
    open(partial, cx).await.expect("confirm preview");
    assert_eq!(resolutions.load(atomic::Ordering::SeqCst), 1);

    let symbols = search(cx).await.expect("workspace symbols");
    let partial = symbols
        .iter()
        .find(|symbol| symbol.range().is_none())
        .expect("unresolved symbol");
    server.set_request_handler::<lsp::WorkspaceSymbolResolve, _, _>({
        let resolutions = resolutions.clone();
        move |symbol, _| {
            resolutions.fetch_add(1, atomic::Ordering::SeqCst);
            async move { Ok(symbol) }
        }
    });
    assert!(open(partial, cx).await.is_err());
    assert_eq!(partial.range(), None);
    assert_eq!(resolutions.load(atomic::Ordering::SeqCst), 2);
    unregister_capabilities(&server, method, &["symbols"]).await;
    assert!(open(partial, cx).await.is_err());
    assert_eq!(resolutions.load(atomic::Ordering::SeqCst), 2);
}

#[gpui::test]
async fn test_dynamic_semantic_tokens_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/the-root"),
        json!({
            "a.rs": "fn main() {}",
        }),
    )
    .await;

    let project = Project::test(fs.clone(), [path!("/the-root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());
    let mut fake_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "the-language-server",
            // Crucially, no `semantic_tokens_provider` is advertised statically; the
            // server only offers it through dynamic registration (as Roslyn does).
            ..FakeLspAdapter::default()
        },
    );

    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    let fake_server = fake_servers.next().await.unwrap();
    let server_id = fake_server.server.server_id();
    cx.executor().run_until_parked();

    let semantic_tokens_provider = |cx: &mut gpui::TestAppContext| {
        project.read_with(cx, |project, cx| {
            project
                .lsp_store()
                .read(cx)
                .lsp_server_capabilities
                .get(&server_id)
                .and_then(|capabilities| capabilities.semantic_tokens_provider.clone())
        })
    };

    assert!(
        semantic_tokens_provider(cx).is_none(),
        "server should not advertise semantic tokens before dynamic registration"
    );

    fake_server
        .request::<lsp::request::RegisterCapability>(
            lsp::RegistrationParams {
                registrations: vec![lsp::Registration {
                    id: "semantic-tokens".to_string(),
                    method: "textDocument/semanticTokens".to_string(),
                    register_options: serde_json::to_value(
                        lsp::SemanticTokensRegistrationOptions {
                            text_document_registration_options:
                                lsp::TextDocumentRegistrationOptions {
                                    document_selector: None,
                                },
                            semantic_tokens_options: lsp::SemanticTokensOptions {
                                legend: lsp::SemanticTokensLegend {
                                    token_types: vec!["keyword".into(), "variable".into()],
                                    token_modifiers: vec![],
                                },
                                full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                                ..lsp::SemanticTokensOptions::default()
                            },
                            static_registration_options: lsp::StaticRegistrationOptions {
                                id: None,
                            },
                        },
                    )
                    .ok(),
                }],
            },
            DEFAULT_LSP_REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .unwrap();
    cx.executor().run_until_parked();

    let provider = semantic_tokens_provider(cx)
        .expect("semantic tokens provider should be set after dynamic registration");
    // The capability round-trips through capability-sync serialization, which may
    // normalize the registration options into plain options; either shape is fine
    // as long as the legend survives.
    let legend = match provider {
        lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(options) => options.legend,
        lsp::SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(options) => {
            options.semantic_tokens_options.legend
        }
    };
    assert_eq!(
        legend.token_types,
        vec!["keyword".into(), "variable".into()],
    );

    fake_server
        .request::<lsp::request::UnregisterCapability>(
            lsp::UnregistrationParams {
                unregisterations: vec![lsp::Unregistration {
                    id: "semantic-tokens".to_string(),
                    method: "textDocument/semanticTokens".to_string(),
                }],
            },
            DEFAULT_LSP_REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .unwrap();
    cx.executor().run_until_parked();

    assert!(
        semantic_tokens_provider(cx).is_none(),
        "semantic tokens provider should be cleared after unregistration"
    );
}

#[gpui::test]
async fn test_range_only_semantic_tokens_use_utf16_and_cache_by_version(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            semantic_tokens_provider: Some(
                lsp::SemanticTokensOptions {
                    full: Some(lsp::SemanticTokensFullOptions::Bool(false)),
                    range: Some(false),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        },
    )
    .await;
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open test buffer");
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "fn main() {}\n//🦀")], None, cx)
    });

    let method = "textDocument/semanticTokens";
    let supports_tokens = |cx: &gpui::TestAppContext| {
        project.read_with(cx, |project, cx| {
            project.any_language_server_supports_semantic_tokens(&buffer, cx)
        })
    };
    register_capability(
        &fake_server,
        method,
        "untitled",
        Some(json!({
            "documentSelector": [{"scheme": "untitled"}],
            "legend": {"tokenTypes": ["function"], "tokenModifiers": []},
            "full": true,
        })),
    )
    .await;
    assert!(!supports_tokens(cx));
    register_capability(
        &fake_server,
        method,
        "range",
        Some(json!({
            "documentSelector": [{"scheme": "file"}],
            "legend": {"tokenTypes": ["function"], "tokenModifiers": []},
            "range": {},
        })),
    )
    .await;
    assert!(supports_tokens(cx));

    let requests = Arc::new(atomic::AtomicUsize::new(0));
    fake_server.set_request_handler::<lsp::SemanticTokensRangeRequest, _, _>({
        let requests = requests.clone();
        move |params, _| {
            assert_eq!(
                params.text_document.uri,
                lsp::Uri::from_file_path(path!("/the-root/a.rs")).expect("valid file URI")
            );
            assert_eq!(params.range.start, lsp::Position::new(0, 0));
            assert_eq!(params.range.end, lsp::Position::new(1, 4));
            let first = requests.fetch_add(1, atomic::Ordering::SeqCst) == 0;
            async move {
                Ok(first.then(|| {
                    lsp::SemanticTokensRangeResult::Tokens(lsp::SemanticTokens {
                        result_id: Some("range".into()),
                        data: vec![0, 3, 4, 0, 0],
                    })
                }))
            }
        }
    });
    let server_id = fake_server.server.server_id();
    let store = project.read_with(cx, |project, _| project.lsp_store());
    let fetch = |cx: &mut gpui::TestAppContext| {
        store.update(cx, |store, cx| store.semantic_tokens(buffer.clone(), cx))
    };
    for _ in 0..2 {
        let response = fetch(cx).await.expect("range tokens");
        let tokens = response
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.get(&server_id))
            .expect("range provider");
        assert_eq!(tokens.len(), 1);
    }
    assert_eq!(requests.load(atomic::Ordering::SeqCst), 1);

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, " ")], None, cx));
    let updated = fetch(cx).await.expect("empty range response");
    assert!(
        updated
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.get(&server_id))
            .is_none_or(|tokens| tokens.is_empty())
    );
    assert_eq!(requests.load(atomic::Ordering::SeqCst), 2);
    unregister_capabilities(&fake_server, method, &["range"]).await;
    assert!(!supports_tokens(cx));
}

#[gpui::test]
async fn test_local_semantic_tokens_request_uses_matching_dynamic_registration(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/semanticTokens";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    let matching_options = lsp::SemanticTokensRegistrationOptions {
        text_document_registration_options: lsp::TextDocumentRegistrationOptions {
            document_selector: Some(vec![lsp::DocumentFilter {
                language: Some("rust".to_string()),
                scheme: Some("file".to_string()),
                pattern: None,
            }]),
        },
        semantic_tokens_options: lsp::SemanticTokensOptions {
            legend: lsp::SemanticTokensLegend {
                token_types: vec!["keyword".into()],
                token_modifiers: Vec::new(),
            },
            range: Some(true),
            full: Some(lsp::SemanticTokensFullOptions::Delta { delta: Some(true) }),
            ..lsp::SemanticTokensOptions::default()
        },
        static_registration_options: lsp::StaticRegistrationOptions::default(),
    };
    let nonmatching_options = lsp::SemanticTokensRegistrationOptions {
        text_document_registration_options: lsp::TextDocumentRegistrationOptions {
            document_selector: Some(vec![lsp::DocumentFilter {
                language: Some("rust".to_string()),
                scheme: Some("untitled".to_string()),
                pattern: None,
            }]),
        },
        semantic_tokens_options: lsp::SemanticTokensOptions {
            legend: lsp::SemanticTokensLegend {
                token_types: vec!["comment".into()],
                token_modifiers: Vec::new(),
            },
            full: Some(lsp::SemanticTokensFullOptions::Bool(false)),
            ..lsp::SemanticTokensOptions::default()
        },
        static_registration_options: lsp::StaticRegistrationOptions::default(),
    };

    register_capability(
        &fake_server,
        method,
        "file-semantic-tokens",
        serde_json::to_value(matching_options).ok(),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "untitled-semantic-tokens",
        serde_json::to_value(nonmatching_options).ok(),
    )
    .await;
    cx.executor().run_until_parked();

    let aggregate_options = match server_capabilities(&project, server_id, cx)
        .semantic_tokens_provider
        .expect("expected the later registration to become the aggregate capability")
    {
        lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(options) => options,
        lsp::SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(options) => {
            options.semantic_tokens_options
        }
    };
    assert_eq!(
        aggregate_options.full,
        Some(lsp::SemanticTokensFullOptions::Bool(false)),
        "expected the nonmatching registration to make the aggregate capability reject full requests",
    );

    let semantic_token_request_count = Arc::new(atomic::AtomicUsize::new(0));
    fake_server.set_request_handler::<lsp::request::SemanticTokensFullRequest, _, _>({
        let semantic_token_request_count = semantic_token_request_count.clone();
        move |params, _| {
            semantic_token_request_count.fetch_add(1, atomic::Ordering::SeqCst);
            assert_eq!(
                params.text_document.uri,
                lsp::Uri::from_file_path(path!("/the-root/a.rs")).unwrap()
            );
            async move {
                Ok(Some(lsp::SemanticTokensResult::Tokens(
                    lsp::SemanticTokens::default(),
                )))
            }
        }
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        })
        .await
        .unwrap();

    assert_eq!(
        semantic_token_request_count.load(atomic::Ordering::SeqCst),
        1,
        "expected the matching registration to route a full semantic tokens request",
    );

    let stylizer_token_type = |cx: &mut gpui::TestAppContext| {
        lsp_store.update(cx, |lsp_store, cx| {
            let language = buffer.read(cx).language().map(|language| language.name());
            lsp_store
                .get_or_create_token_stylizer(server_id, language.as_ref(), cx)
                .and_then(|stylizer| stylizer.token_type_name(TokenType(0)).cloned())
        })
    };
    assert_eq!(
        stylizer_token_type(cx).as_deref(),
        Some("keyword"),
        "expected the stylizer to use the matching registration's legend instead of the aggregate one",
    );

    let updated_matching_options = lsp::SemanticTokensRegistrationOptions {
        text_document_registration_options: lsp::TextDocumentRegistrationOptions {
            document_selector: Some(vec![lsp::DocumentFilter {
                language: Some("rust".to_string()),
                scheme: Some("file".to_string()),
                pattern: None,
            }]),
        },
        semantic_tokens_options: lsp::SemanticTokensOptions {
            legend: lsp::SemanticTokensLegend {
                token_types: vec!["function".into()],
                token_modifiers: Vec::new(),
            },
            full: Some(lsp::SemanticTokensFullOptions::Delta { delta: Some(true) }),
            ..lsp::SemanticTokensOptions::default()
        },
        static_registration_options: lsp::StaticRegistrationOptions::default(),
    };
    register_capability(
        &fake_server,
        method,
        "file-semantic-tokens-2",
        serde_json::to_value(updated_matching_options).ok(),
    )
    .await;
    cx.executor().run_until_parked();

    assert_eq!(
        stylizer_token_type(cx).as_deref(),
        Some("function"),
        "expected the cached stylizer to be rebuilt for the newest matching registration's legend",
    );
}

#[gpui::test]
async fn test_semantic_tokens_refresh_when_duplicate_removal_changes_provider_order(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/semanticTokens";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let registration_options = |scheme: &str, token_type: &str| {
        serde_json::to_value(lsp::SemanticTokensRegistrationOptions {
            text_document_registration_options: lsp::TextDocumentRegistrationOptions {
                document_selector: Some(vec![lsp::DocumentFilter {
                    language: Some("rust".to_string()),
                    scheme: Some(scheme.to_string()),
                    pattern: None,
                }]),
            },
            semantic_tokens_options: lsp::SemanticTokensOptions {
                legend: lsp::SemanticTokensLegend {
                    token_types: vec![token_type.to_owned().into()],
                    token_modifiers: Vec::new(),
                },
                full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                ..lsp::SemanticTokensOptions::default()
            },
            static_registration_options: lsp::StaticRegistrationOptions::default(),
        })
        .ok()
    };

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    register_capability(
        &fake_server,
        method,
        "file-keyword-a",
        registration_options("file", "keyword"),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "file-function",
        registration_options("file", "function"),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "file-keyword-b",
        registration_options("file", "keyword"),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "untitled-comment",
        registration_options("untitled", "comment"),
    )
    .await;
    cx.executor().run_until_parked();
    refresh_events.lock().clear();

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let stylizer_token_type = |cx: &mut gpui::TestAppContext| {
        lsp_store.update(cx, |lsp_store, cx| {
            let language = buffer.read(cx).language().map(|language| language.name());
            lsp_store
                .get_or_create_token_stylizer(server_id, language.as_ref(), cx)
                .and_then(|stylizer| stylizer.token_type_name(TokenType(0)).cloned())
        })
    };
    assert_eq!(
        stylizer_token_type(cx).as_deref(),
        Some("keyword"),
        "expected the newest matching duplicate to provide the initial legend",
    );

    unregister_capabilities(&fake_server, method, &["file-keyword-b"]).await;
    cx.executor().run_until_parked();

    assert_eq!(
        refresh_events.lock().as_slice(),
        &[format!("semantic_tokens({server_id})")],
        "expected removing an ordered duplicate to invalidate semantic tokens",
    );
    assert_eq!(
        stylizer_token_type(cx).as_deref(),
        Some("function"),
        "expected the next matching registration to provide the updated legend",
    );
}

#[gpui::test]
async fn test_completion_resolve_uses_matching_dynamic_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let method = "textDocument/completion";
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    register_capability(
        &fake_server,
        method,
        "file-completion",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "file" }],
            "resolveProvider": true,
        })),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "untitled-completion",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "untitled" }],
            "resolveProvider": false,
        })),
    )
    .await;
    cx.executor().run_until_parked();

    fake_server.set_request_handler::<lsp::request::Completion, _, _>(|_, _| async move {
        Ok(Some(lsp::CompletionResponse::Array(vec![
            lsp::CompletionItem {
                label: "completion".to_string(),
                data: Some(json!({ "resolve": true })),
                ..lsp::CompletionItem::default()
            },
        ])))
    });
    let resolve_requests = Arc::new(atomic::AtomicUsize::new(0));
    fake_server.set_request_handler::<lsp::request::ResolveCompletionItem, _, _>({
        let resolve_requests = resolve_requests.clone();
        move |mut item, _| {
            resolve_requests.fetch_add(1, atomic::Ordering::SeqCst);
            async move {
                item.detail = Some("resolved".to_string());
                Ok(item)
            }
        }
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let responses = lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.completions(
                &buffer,
                buffer.read(cx).anchor_after(PointUtf16::new(0, 0)),
                lsp::CompletionContext {
                    trigger_kind: lsp::CompletionTriggerKind::INVOKED,
                    trigger_character: None,
                },
                cx,
            )
        })
        .await
        .unwrap();
    let completions = responses
        .into_iter()
        .flat_map(|response| response.completions)
        .collect::<Vec<_>>();
    assert_eq!(completions.len(), 1);
    let completions = Rc::new(RefCell::new(completions.into_boxed_slice()));

    lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.resolve_completions(buffer.clone(), vec![0], completions, cx)
        })
        .await
        .unwrap();

    assert_eq!(
        resolve_requests.load(atomic::Ordering::SeqCst),
        1,
        "expected the matching file registration to enable completion resolve",
    );
}

#[gpui::test]
async fn test_code_lens_resolve_uses_matching_dynamic_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let method = "textDocument/codeLens";
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    register_capability(
        &fake_server,
        method,
        "file-code-lens",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "file" }],
            "resolveProvider": true,
        })),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "untitled-code-lens",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "untitled" }],
            "resolveProvider": false,
        })),
    )
    .await;
    cx.executor().run_until_parked();

    fake_server.set_request_handler::<lsp::request::CodeLensRequest, _, _>(|_, _| async move {
        Ok(Some(vec![lsp::CodeLens {
            range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
            command: None,
            data: Some(json!({ "resolve": true })),
        }]))
    });
    let resolve_requests = Arc::new(atomic::AtomicUsize::new(0));
    fake_server.set_request_handler::<lsp::request::CodeLensResolve, _, _>({
        let resolve_requests = resolve_requests.clone();
        move |mut lens, _| {
            resolve_requests.fetch_add(1, atomic::Ordering::SeqCst);
            async move {
                lens.command = Some(lsp::Command {
                    title: "resolved".to_string(),
                    command: "test.resolve".to_string(),
                    arguments: None,
                });
                Ok(lens)
            }
        }
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let actions = lsp_store
        .update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx))
        .await
        .unwrap()
        .expect("expected code lens actions");
    let (lens_id, action) = actions.into_iter().next().expect("expected one code lens");
    let resolved = lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.resolve_code_lens(&buffer, action.server_id, lens_id, cx)
        })
        .await
        .expect("expected the code lens to resolve")
        .1;

    assert_eq!(
        resolve_requests.load(atomic::Ordering::SeqCst),
        1,
        "expected the matching file registration to enable code lens resolve",
    );
    assert_eq!(resolved.lsp_action.title(), "resolved");
}

#[gpui::test]
async fn test_inlay_hint_resolve_state_uses_matching_dynamic_registration(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/inlayHint";
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "fn main() {}")], None, cx);
    });
    cx.executor().run_until_parked();

    register_capability(
        &fake_server,
        method,
        "file-inlay-hints",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "file" }],
            "resolveProvider": true,
        })),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "untitled-inlay-hints",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "untitled" }],
            "resolveProvider": false,
        })),
    )
    .await;
    cx.executor().run_until_parked();

    fake_server.set_request_handler::<lsp::request::InlayHintRequest, _, _>(|_, _| async move {
        Ok(Some(vec![lsp::InlayHint {
            position: lsp::Position::new(0, 0),
            label: lsp::InlayHintLabel::String("hint".to_string()),
            kind: None,
            text_edits: None,
            tooltip: None,
            padding_left: None,
            padding_right: None,
            data: Some(json!({ "resolve": true })),
        }]))
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let hint_tasks = lsp_store.update(cx, |lsp_store, cx| {
        let range =
            buffer.read(cx).anchor_before(0)..buffer.read(cx).anchor_after(buffer.read(cx).len());
        lsp_store.inlay_hints(
            InvalidationStrategy::None,
            buffer.clone(),
            vec![range],
            None,
            cx,
        )
    });
    let mut hints = Vec::new();
    for (_, hint_task) in hint_tasks {
        for (_, server_hints) in hint_task.await.unwrap() {
            hints.extend(server_hints.into_iter().map(|(_, hint)| hint));
        }
    }

    assert_eq!(hints.len(), 1);
    assert_matches!(
        &hints[0].resolve_state,
        ResolveState::CanResolve(id, _) if *id == server_id,
        "expected the matching file registration to mark the hint as resolvable",
    );
}

#[gpui::test]
async fn test_dynamic_document_highlight_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/documentHighlight";
    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);

    assert_eq!(
        server_capabilities(&project, server_id, cx).document_highlight_provider,
        None,
    );

    let registration_options = |language: &str| {
        json!({
            "documentSelector": [{ "language": language, "scheme": "file" }],
        })
    };
    let registered_provider = Some(lsp::OneOf::Right(lsp::DocumentHighlightOptions {
        work_done_progress_options: lsp::WorkDoneProgressOptions::default(),
    }));
    register_capability(
        &fake_server,
        method,
        "python-document-highlight",
        Some(registration_options("python")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_highlight_provider,
        registered_provider,
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("document_highlights({server_id})")],
        "expected the first registration to refresh",
    );

    register_capability(
        &fake_server,
        method,
        "rust-document-highlight",
        Some(registration_options("rust")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_highlight_provider,
        registered_provider,
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("document_highlights({server_id})")],
        "expected adding a distinct selector with identical provider options to refresh",
    );

    register_capability(
        &fake_server,
        method,
        "rust-document-highlight-duplicate",
        Some(registration_options("rust")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected a registration identical to an existing one to not refresh",
    );

    unregister_capabilities(&fake_server, method, &["rust-document-highlight-duplicate"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected removing a duplicate registration to not refresh",
    );

    unregister_capabilities(&fake_server, method, &["rust-document-highlight"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_highlight_provider,
        registered_provider,
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("document_highlights({server_id})")],
        "expected removing a selector while another provider remains to refresh",
    );

    unregister_capabilities(&fake_server, method, &["python-document-highlight"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_highlight_provider,
        None,
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("document_highlights({server_id})")],
        "expected the last unregistration to clear the capability and refresh",
    );
}

#[gpui::test]
async fn test_dynamic_registration_sends_metadata_downstream_before_refresh(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let downstream = Arc::new(RecordingProtoClient::default());
    project.update(cx, |project, cx| {
        project.lsp_store().update(cx, |lsp_store, cx| {
            lsp_store.shared(1, rpc::AnyProtoClient::new(downstream.clone()), cx);
        });
    });
    cx.executor().run_until_parked();
    downstream.sent.lock().clear();

    register_capability(
        &fake_server,
        "textDocument/documentHighlight",
        "rust-document-highlight",
        Some(json!({
            "documentSelector": [{ "language": "rust", "scheme": "file" }],
        })),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        downstream.sent.lock().drain(..).collect::<Vec<_>>(),
        vec!["UpdateLanguageServer", "RefreshDocumentHighlights"],
        "expected the capability update to reach guests before the refresh that depends on it",
    );

    unregister_capabilities(
        &fake_server,
        "textDocument/documentHighlight",
        &["rust-document-highlight"],
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        downstream.sent.lock().drain(..).collect::<Vec<_>>(),
        vec!["UpdateLanguageServer", "RefreshDocumentHighlights"],
    );
}

#[gpui::test]
async fn test_multi_registration_inlay_hint(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/inlayHint";

    let options_a = lsp::InlayHintOptions {
        resolve_provider: Some(true),
        ..lsp::InlayHintOptions::default()
    };
    let options_b = lsp::InlayHintOptions {
        resolve_provider: Some(false),
        ..lsp::InlayHintOptions::default()
    };

    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        None,
        "expected no inlay hint provider before any registration",
    );

    register_capability(
        &fake_server,
        method,
        "inlay-hint-a",
        serde_json::to_value(&options_a).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_a.clone())
        )),
        "expected the first registration's options after the first registration",
    );

    register_capability(
        &fake_server,
        method,
        "inlay-hint-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_b)
        )),
        "expected the second registration's options after the second registration",
    );

    unregister_capabilities(&fake_server, method, &["inlay-hint-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_a)
        )),
        "expected the remaining registration's options to be restored",
    );

    unregister_capabilities(&fake_server, method, &["inlay-hint-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        None,
        "expected inlay hint provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_multi_registration_code_lens(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/codeLens";

    let options_a = lsp::CodeLensOptions {
        resolve_provider: Some(true),
    };
    let options_b = lsp::CodeLensOptions {
        resolve_provider: Some(false),
    };

    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        None,
        "expected no code lens provider before any registration",
    );

    register_capability(
        &fake_server,
        method,
        "code-lens-a",
        serde_json::to_value(options_a).ok(),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "code-lens-b",
        serde_json::to_value(options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        Some(options_b),
        "expected the second registration's options after two registrations",
    );

    unregister_capabilities(&fake_server, method, &["code-lens-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        Some(options_a),
        "expected the remaining registration's options to be restored",
    );

    unregister_capabilities(&fake_server, method, &["code-lens-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        None,
        "expected code lens provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_multi_registration_document_symbol(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/documentSymbol";

    let options_b = lsp::DocumentSymbolOptions {
        label: Some("custom".to_string()),
        work_done_progress_options: lsp::WorkDoneProgressOptions::default(),
    };

    assert_eq!(
        server_capabilities(&project, server_id, cx).document_symbol_provider,
        None,
        "expected no document symbol provider before any registration",
    );

    register_capability(&fake_server, method, "document-symbol-a", None).await;
    register_capability(
        &fake_server,
        method,
        "document-symbol-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_symbol_provider,
        Some(lsp::OneOf::Right(options_b)),
        "expected the second registration's options after two registrations",
    );

    unregister_capabilities(&fake_server, method, &["document-symbol-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_symbol_provider,
        Some(lsp::OneOf::Left(true)),
        "expected the remaining registration's options to be restored",
    );

    unregister_capabilities(&fake_server, method, &["document-symbol-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).document_symbol_provider,
        None,
        "expected document symbol provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_multi_registration_restores_static_capability(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            inlay_hint_provider: Some(lsp::OneOf::Left(true)),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/inlayHint";

    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Left(true)),
        "expected the statically declared inlay hint provider before any dynamic registration",
    );

    let dynamic_options = lsp::InlayHintOptions {
        resolve_provider: Some(true),
        ..lsp::InlayHintOptions::default()
    };
    register_capability(
        &fake_server,
        method,
        "inlay-hint-dynamic",
        serde_json::to_value(&dynamic_options).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(dynamic_options)
        )),
        "expected the dynamic registration's options to override the static capability",
    );

    unregister_capabilities(&fake_server, method, &["unknown-id", "inlay-hint-dynamic"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Left(true)),
        "expected the static capability to be restored after unregistering the last dynamic registration, despite an unknown ID earlier in the batch",
    );
}

#[gpui::test]
async fn test_multi_registration_duplicate_id_keeps_order(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/inlayHint";

    let options_a = lsp::InlayHintOptions {
        resolve_provider: Some(true),
        ..lsp::InlayHintOptions::default()
    };
    let options_b = lsp::InlayHintOptions {
        resolve_provider: Some(false),
        ..lsp::InlayHintOptions::default()
    };
    let options_a_replacement = lsp::InlayHintOptions::default();

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    register_capability(
        &fake_server,
        method,
        "inlay-hint-a",
        serde_json::to_value(&options_a).ok(),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "inlay-hint-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![
            format!("inlay_hints({server_id})"),
            format!("inlay_hints({server_id})"),
        ],
        "expected both registrations to trigger a refresh",
    );

    register_capability(
        &fake_server,
        method,
        "inlay-hint-a",
        serde_json::to_value(&options_a_replacement).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_b)
        )),
        "expected the latest distinct registration to stay active after a duplicate ID replaced an older one",
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("inlay_hints({server_id})")],
        "expected replacing an inactive registration to refresh selector-aware caches",
    );

    unregister_capabilities(&fake_server, method, &["inlay-hint-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_a_replacement)
        )),
        "expected the replaced registration's options to be restored",
    );

    unregister_capabilities(&fake_server, method, &["inlay-hint-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        None,
        "expected inlay hint provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_registration_with_unchanged_options_does_not_refresh(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/codeLens";

    let options = lsp::CodeLensOptions {
        resolve_provider: Some(true),
    };

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    register_capability(
        &fake_server,
        method,
        "lens-a",
        serde_json::to_value(options).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
        "expected the first registration to refresh",
    );

    register_capability(
        &fake_server,
        method,
        "lens-a",
        serde_json::to_value(options).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected a registration with options identical to the active ones to not refresh",
    );

    unregister_capabilities(&fake_server, method, &["lens-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
        "expected the last unregistration to clear the capability and refresh",
    );
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        None,
        "expected the code lens provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_selector_only_registration_change_refreshes_cached_lsp_data(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/codeLens";
    let registration_options = |scheme: &str| {
        json!({
            "documentSelector": [{ "language": "rust", "scheme": scheme }],
            "resolveProvider": true,
        })
    };

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    register_capability(
        &fake_server,
        method,
        "lens",
        Some(registration_options("file")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
    );

    register_capability(
        &fake_server,
        method,
        "lens",
        Some(registration_options("untitled")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
        "expected changing only the document selector to invalidate cached LSP data",
    );
}

#[gpui::test]
async fn test_duplicate_content_registration_changes_do_not_refresh(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/codeLens";
    let registration_options = |scheme: &str| {
        json!({
            "documentSelector": [{ "language": "rust", "scheme": scheme }],
            "resolveProvider": true,
        })
    };
    let expected_options = lsp::CodeLensOptions {
        resolve_provider: Some(true),
    };

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    register_capability(
        &fake_server,
        method,
        "lens-a",
        Some(registration_options("file")),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "lens-b",
        Some(registration_options("untitled")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![
            format!("code_lens({server_id})"),
            format!("code_lens({server_id})"),
        ],
        "expected registrations with distinct selectors to refresh",
    );

    register_capability(
        &fake_server,
        method,
        "lens-a",
        Some(registration_options("untitled")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        Some(expected_options),
        "expected the active code lens options to survive a duplicate ID replacement",
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
        "expected a selector change of any registration to refresh",
    );

    unregister_capabilities(&fake_server, method, &["lens-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        Some(expected_options),
        "expected the duplicate-content registration to keep the capability active",
    );
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected removing a registration whose content a remaining one duplicates to not refresh",
    );

    register_capability(
        &fake_server,
        method,
        "lens-c",
        Some(registration_options("untitled")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected a new registration with content identical to an existing one to not refresh",
    );

    unregister_capabilities(&fake_server, method, &["lens-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        Some(expected_options),
        "expected the capability to survive removing one of two identical registrations",
    );
    assert_eq!(
        refresh_events.lock().as_slice(),
        &[] as &[String],
        "expected removing one of two identical registrations to not refresh",
    );

    unregister_capabilities(&fake_server, method, &["lens-c"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).code_lens_provider,
        None,
        "expected the code lens provider to be cleared after unregistering the last registration",
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("code_lens({server_id})")],
        "expected the last unregistration to clear the capability and refresh",
    );
}

#[gpui::test]
async fn test_selector_aware_routing_with_duplicate_content_registrations(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/completion";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_triggers = |cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };
    let registration_options = |scheme: &str, trigger: &str| {
        json!({
            "documentSelector": [{ "language": "rust", "scheme": scheme }],
            "triggerCharacters": [trigger],
        })
    };
    let colon_options = lsp::CompletionOptions {
        trigger_characters: Some(vec![":".to_string()]),
        ..lsp::CompletionOptions::default()
    };

    register_capability(
        &fake_server,
        method,
        "completion-a",
        Some(registration_options("file", ".")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected the matching registration's triggers to apply to the buffer",
    );

    register_capability(
        &fake_server,
        method,
        "completion-b",
        Some(registration_options("untitled", ":")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected the non-matching registration's triggers to be excluded from the buffer",
    );
    assert_eq!(
        server_capabilities(&project, server_id, cx).completion_provider,
        Some(colon_options.clone()),
        "expected the latest registration's options to be active",
    );

    register_capability(
        &fake_server,
        method,
        "completion-a",
        Some(registration_options("untitled", ":")),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::new(),
        "expected re-registering with a non-matching selector to remove the triggers from the buffer",
    );
    assert_eq!(
        server_capabilities(&project, server_id, cx).completion_provider,
        Some(colon_options.clone()),
        "expected the active options to survive a duplicate ID replacement of an older registration",
    );

    unregister_capabilities(&fake_server, method, &["completion-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::new(),
        "expected the remaining duplicate-content registration to still not match the buffer",
    );
    assert_eq!(
        server_capabilities(&project, server_id, cx).completion_provider,
        Some(colon_options),
        "expected the capability to survive removing one of two identical registrations",
    );

    unregister_capabilities(&fake_server, method, &["completion-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::new(),
        "expected no completion triggers after unregistering the last registration",
    );
    assert_eq!(
        server_capabilities(&project, server_id, cx).completion_provider,
        None,
        "expected the completion provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_multi_registration_completion_triggers(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let method = "textDocument/completion";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_triggers = |cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };

    let options_a = lsp::CompletionOptions {
        trigger_characters: Some(vec![".".to_string()]),
        ..lsp::CompletionOptions::default()
    };
    let options_b = lsp::CompletionOptions {
        trigger_characters: Some(vec![":".to_string()]),
        ..lsp::CompletionOptions::default()
    };

    register_capability(
        &fake_server,
        method,
        "completion-a",
        serde_json::to_value(&options_a).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected the first registration's triggers to be applied",
    );

    register_capability(
        &fake_server,
        method,
        "completion-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string(), ":".to_string()]),
        "expected global dynamic registrations to union their triggers",
    );

    let options_a_replacement = lsp::CompletionOptions {
        trigger_characters: Some(vec!["!".to_string()]),
        ..lsp::CompletionOptions::default()
    };
    register_capability(
        &fake_server,
        method,
        "completion-a",
        serde_json::to_value(&options_a_replacement).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from(["!".to_string(), ":".to_string()]),
        "expected replacing a registration to update its triggers without dropping the others",
    );

    unregister_capabilities(&fake_server, method, &["completion-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from(["!".to_string()]),
        "expected the replaced registration's triggers to be restored",
    );

    unregister_capabilities(&fake_server, method, &["completion-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::new(),
        "expected completion triggers to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_multi_registration_middle_removal(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/inlayHint";

    let options_a = lsp::InlayHintOptions {
        resolve_provider: Some(true),
        ..lsp::InlayHintOptions::default()
    };
    let options_b = lsp::InlayHintOptions {
        resolve_provider: Some(false),
        ..lsp::InlayHintOptions::default()
    };

    register_capability(
        &fake_server,
        method,
        "inlay-hint-a",
        serde_json::to_value(&options_a).ok(),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "inlay-hint-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();

    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    unregister_capabilities(&fake_server, method, &["inlay-hint-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Right(
            lsp::InlayHintServerCapabilities::Options(options_b)
        )),
        "expected the latest registration to stay active after removing an older one from the middle",
    );
    assert_eq!(
        refresh_events.lock().drain(..).collect::<Vec<_>>(),
        vec![format!("inlay_hints({server_id})")],
        "expected removing an inactive registration to refresh selector-aware caches",
    );

    unregister_capabilities(&fake_server, method, &["inlay-hint-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        None,
        "expected inlay hint provider to be cleared after unregistering the last registration",
    );
}

#[gpui::test]
async fn test_refresh_during_code_lens_fetch_does_not_resurrect_stale_data(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let method = "textDocument/codeLens";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    let lens_requests = Arc::new(atomic::AtomicUsize::new(0));
    let (gate_tx, gate_rx) = futures::channel::oneshot::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(Some(gate_rx)));
    fake_server.set_request_handler::<lsp::request::CodeLensRequest, _, _>({
        let lens_requests = lens_requests.clone();
        let gate_rx = gate_rx.clone();
        move |_, _| {
            lens_requests.fetch_add(1, atomic::Ordering::Release);
            let gate = gate_rx.lock().take();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                Ok(Some(vec![lsp::CodeLens {
                    range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
                    command: Some(lsp::Command {
                        title: "stale lens".to_string(),
                        command: "lens_cmd".to_string(),
                        arguments: None,
                    }),
                    data: None,
                }]))
            }
        }
    });

    register_capability(
        &fake_server,
        method,
        "lens",
        serde_json::to_value(lsp::CodeLensOptions {
            resolve_provider: None,
        })
        .ok(),
    )
    .await;
    cx.executor().run_until_parked();

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let first_fetch =
        lsp_store.update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx));
    cx.executor().advance_clock(Duration::from_millis(50));
    cx.executor().run_until_parked();
    assert_eq!(
        lens_requests.load(atomic::Ordering::Acquire),
        1,
        "expected the code lens request to be in flight before the unregistration",
    );

    unregister_capabilities(&fake_server, method, &["lens"]).await;
    cx.executor().run_until_parked();

    gate_tx.send(()).unwrap();
    first_fetch.await.unwrap();
    cx.executor().run_until_parked();

    let actions = lsp_store
        .update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx))
        .await
        .unwrap();
    assert_eq!(
        actions.map(|actions| actions.len()),
        Some(0),
        "expected no code lens data after the unregistration, even though a stale fetch completed after it",
    );
    assert_eq!(
        lens_requests.load(atomic::Ordering::Acquire),
        1,
        "expected the unregistered server to not be queried again",
    );
}

#[gpui::test]
async fn test_multi_registration_unregister_with_static_only(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            inlay_hint_provider: Some(lsp::OneOf::Left(true)),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let server_id = fake_server.server.server_id();

    unregister_capabilities(&fake_server, "textDocument/inlayHint", &["unknown-id"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).inlay_hint_provider,
        Some(lsp::OneOf::Left(true)),
        "expected the static capability to survive unregistering an unknown ID",
    );
}

#[gpui::test]
async fn test_multi_registration_completion_static_restore(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let static_options = lsp::CompletionOptions {
        trigger_characters: Some(vec![".".to_string()]),
        ..lsp::CompletionOptions::default()
    };
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            completion_provider: Some(static_options.clone()),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/completion";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_triggers = |cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected the static trigger characters before any dynamic registration",
    );

    let dynamic_options = lsp::CompletionOptions {
        trigger_characters: Some(vec![":".to_string()]),
        ..lsp::CompletionOptions::default()
    };
    register_capability(
        &fake_server,
        method,
        "completion-dynamic",
        serde_json::to_value(&dynamic_options).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string(), ":".to_string()]),
        "expected the dynamic registration's triggers to union with the static ones",
    );

    unregister_capabilities(&fake_server, method, &["completion-dynamic"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).completion_provider,
        Some(static_options),
        "expected the static completion provider to be restored",
    );
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected the static trigger characters to be restored",
    );
}

#[gpui::test]
async fn test_multi_registration_same_id_different_methods(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();

    let code_lens_options = lsp::CodeLensOptions {
        resolve_provider: Some(true),
    };
    register_capability(&fake_server, "textDocument/inlayHint", "shared-id", None).await;
    register_capability(
        &fake_server,
        "textDocument/codeLens",
        "shared-id",
        serde_json::to_value(code_lens_options).ok(),
    )
    .await;
    cx.executor().run_until_parked();

    unregister_capabilities(&fake_server, "textDocument/codeLens", &["shared-id"]).await;
    cx.executor().run_until_parked();
    let capabilities = server_capabilities(&project, server_id, cx);
    assert_eq!(
        capabilities.code_lens_provider, None,
        "expected the code lens registration to be removed",
    );
    assert_eq!(
        capabilities.inlay_hint_provider,
        Some(lsp::OneOf::Left(true)),
        "expected the inlay hint registration with the same ID to stay intact",
    );
}

#[gpui::test]
async fn test_multi_registration_diagnostics(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/diagnostic";
    fake_server.set_request_handler::<lsp::request::DocumentDiagnosticRequest, _, _>(
        move |_, _| async move {
            Ok(lsp::DocumentDiagnosticReportResult::Report(
                lsp::DocumentDiagnosticReport::Full(
                    lsp::RelatedFullDocumentDiagnosticReport::default(),
                ),
            ))
        },
    );

    let options_a = lsp::DiagnosticServerCapabilities::Options(lsp::DiagnosticOptions {
        identifier: Some("diagnostics-a".to_string()),
        ..lsp::DiagnosticOptions::default()
    });
    let options_b = lsp::DiagnosticServerCapabilities::Options(lsp::DiagnosticOptions {
        identifier: Some("diagnostics-b".to_string()),
        ..lsp::DiagnosticOptions::default()
    });

    register_capability(
        &fake_server,
        method,
        "diag-a",
        serde_json::to_value(&options_a).ok(),
    )
    .await;
    register_capability(
        &fake_server,
        method,
        "diag-b",
        serde_json::to_value(&options_b).ok(),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).diagnostic_provider,
        Some(options_b),
        "expected the latest diagnostic registration to be active",
    );

    unregister_capabilities(&fake_server, method, &["diag-b"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).diagnostic_provider,
        Some(options_a.clone()),
        "expected the remaining diagnostic registration to be restored",
    );

    unregister_capabilities(&fake_server, method, &["unknown-id"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).diagnostic_provider,
        Some(options_a),
        "expected an unknown unregistration ID to leave the diagnostic provider intact",
    );

    unregister_capabilities(&fake_server, method, &["diag-a"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).diagnostic_provider,
        None,
        "expected the diagnostic provider to be cleared after unregistering the last registration",
    );
}

/// One large scenario for all per-server-refreshable LSP data kinds (document colors,
/// links, folding ranges, symbols, code lens, semantic tokens, inlay hints), asserting
/// at the data level that per-server refreshes never disturb other servers:
/// neither the second server on the same buffer, nor a server of an unrelated language.
#[gpui::test]
async fn test_per_server_refreshes_keep_other_servers_data(cx: &mut gpui::TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/the-root"),
        json!({ "a.rs": "fn main() {\n}\n", "b.md": "# title\ntext\n" }),
    )
    .await;
    let project = Project::test(fs, [path!("/the-root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());
    language_registry.add(markdown_lang());

    let mut static_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "static-server",
            capabilities: all_lsp_data_server_capabilities(),
            ..FakeLspAdapter::default()
        },
    );
    let mut dynamic_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "dynamic-server",
            ..FakeLspAdapter::default()
        },
    );
    let mut markdown_servers = language_registry.register_fake_lsp(
        "Markdown",
        FakeLspAdapter {
            name: "markdown-server",
            capabilities: all_lsp_data_server_capabilities(),
            ..FakeLspAdapter::default()
        },
    );
    cx.executor().run_until_parked();

    let (rust_buffer, _rust_lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let (markdown_buffer, _markdown_lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/b.md"), cx)
        })
        .await
        .unwrap();
    let static_server = static_servers.next().await.unwrap();
    let dynamic_server = dynamic_servers.next().await.unwrap();
    let markdown_server = markdown_servers.next().await.unwrap();
    let static_server_id = static_server.server.server_id();
    let dynamic_server_id = dynamic_server.server.server_id();
    let markdown_server_id = markdown_server.server.server_id();
    let static_counts = serve_lsp_data(&static_server, 1);
    let dynamic_counts = serve_lsp_data(&dynamic_server, 2);
    let markdown_counts = serve_lsp_data(&markdown_server, 3);
    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    cx.executor().run_until_parked();

    let only_static = lsp_data_labels(&[(static_server_id, 1)]);
    let both_rust_servers = lsp_data_labels(&[(static_server_id, 1), (dynamic_server_id, 2)]);
    let only_markdown = lsp_data_labels(&[(markdown_server_id, 3)]);
    let dynamic_refresh = InvalidationStrategy::RefreshRequested {
        server_id: dynamic_server_id,
    };
    let all_dynamic_refresh_events = vec![
        format!("code_lens({dynamic_server_id})"),
        format!("document_colors({dynamic_server_id})"),
        format!("document_links({dynamic_server_id})"),
        format!("document_symbols({dynamic_server_id})"),
        format!("folding_ranges({dynamic_server_id})"),
        format!("inlay_hints({dynamic_server_id})"),
        format!("semantic_tokens({dynamic_server_id})"),
    ];

    assert_eq!(
        fetch_all_lsp_data(&project, &rust_buffer, InvalidationStrategy::None, cx).await,
        only_static,
        "expected only the statically capable server's data after the initial fetch",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &markdown_buffer, InvalidationStrategy::None, cx).await,
        only_markdown,
        "expected the markdown server's data after the initial fetch",
    );
    assert_eq!(refresh_events.lock().as_slice(), &[] as &[String]);

    register_all_lsp_data_capabilities(&dynamic_server).await;
    cx.executor().run_until_parked();
    assert_eq!(
        sorted(refresh_events.lock().drain(..)),
        all_dynamic_refresh_events,
        "expected every dynamic registration to trigger the corresponding per-server refresh",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &rust_buffer, dynamic_refresh, cx).await,
        both_rust_servers,
        "expected both servers' data after the dynamic registrations",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &markdown_buffer, InvalidationStrategy::None, cx).await,
        only_markdown,
        "expected the registrations of another language's server to not disturb markdown data",
    );

    dynamic_server
        .request::<lsp::request::CodeLensRefresh>((), DEFAULT_LSP_REQUEST_TIMEOUT)
        .await
        .into_response()
        .unwrap();
    dynamic_server
        .request::<lsp::request::SemanticTokensRefresh>((), DEFAULT_LSP_REQUEST_TIMEOUT)
        .await
        .into_response()
        .unwrap();
    dynamic_server
        .request::<lsp::request::InlayHintRefreshRequest>((), DEFAULT_LSP_REQUEST_TIMEOUT)
        .await
        .into_response()
        .unwrap();
    cx.executor().run_until_parked();
    assert_eq!(
        sorted(refresh_events.lock().drain(..)),
        vec![
            format!("code_lens({dynamic_server_id})"),
            format!("inlay_hints({dynamic_server_id})"),
            format!("semantic_tokens({dynamic_server_id})"),
        ],
        "expected the server-sent refresh requests to trigger per-server refreshes",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &rust_buffer, dynamic_refresh, cx).await,
        both_rust_servers,
        "expected the per-server refresh requests to keep the other server's data",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &markdown_buffer, InvalidationStrategy::None, cx).await,
        only_markdown,
        "expected another language server's refresh requests to not disturb markdown data",
    );

    unregister_all_lsp_data_capabilities(&dynamic_server).await;
    cx.executor().run_until_parked();
    assert_eq!(
        sorted(refresh_events.lock().drain(..)),
        all_dynamic_refresh_events,
        "expected every unregistration to trigger the corresponding per-server refresh",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &rust_buffer, dynamic_refresh, cx).await,
        only_static,
        "expected the unregistrations to drop only the dynamic server's data",
    );
    assert_eq!(
        fetch_all_lsp_data(&project, &markdown_buffer, InvalidationStrategy::None, cx).await,
        only_markdown,
        "expected the unregistrations of another language's server to not disturb markdown data",
    );

    assert_eq!(
        *static_counts.lock(),
        BTreeMap::from_iter([
            ("code_lens", 1),
            ("colors", 1),
            ("document_symbols", 1),
            ("folding_ranges", 1),
            ("inlay_hints", 1),
            ("links", 1),
            ("semantic_tokens", 1),
        ]),
        "expected the static server to never be re-queried by the other server's changes",
    );
    assert_eq!(
        *dynamic_counts.lock(),
        BTreeMap::from_iter([
            ("code_lens", 2),
            ("colors", 1),
            ("document_symbols", 1),
            ("folding_ranges", 1),
            ("inlay_hints", 2),
            ("links", 1),
            ("semantic_tokens", 2),
        ]),
        "expected the dynamic server to be re-queried only after registering and for the kinds it requested refreshes for",
    );
    assert_eq!(
        *markdown_counts.lock(),
        BTreeMap::from_iter([
            ("code_lens", 1),
            ("colors", 1),
            ("document_symbols", 1),
            ("folding_ranges", 1),
            ("inlay_hints", 1),
            ("links", 1),
            ("semantic_tokens", 1),
        ]),
        "expected the markdown server to never be re-queried by the rust servers' changes",
    );
}

/// Unlike [`test_per_server_refreshes_keep_other_servers_data`], focuses on the
/// dynamic capability changes as the refresh trigger: how they combine data from
/// static and dynamic capabilities (e.g. completion trigger characters), and which
/// servers get [re-]queried after the capability changes.
#[gpui::test]
async fn test_dynamic_registration_refreshes_lsp_data(cx: &mut gpui::TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/the-root"), json!({ "a.rs": "fn main() {\n}\n" }))
        .await;
    let project = Project::test(fs, [path!("/the-root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());

    let mut static_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "static-server",
            capabilities: lsp::ServerCapabilities {
                completion_provider: Some(lsp::CompletionOptions {
                    trigger_characters: Some(vec![".".to_string()]),
                    ..lsp::CompletionOptions::default()
                }),
                ..all_lsp_data_server_capabilities()
            },
            ..FakeLspAdapter::default()
        },
    );
    let mut dynamic_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "dynamic-server",
            ..FakeLspAdapter::default()
        },
    );
    cx.executor().run_until_parked();

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let static_server = static_servers.next().await.unwrap();
    let dynamic_server = dynamic_servers.next().await.unwrap();
    let dynamic_server_id = dynamic_server.server.server_id();
    let static_counts = serve_lsp_data(&static_server, 1);
    let dynamic_counts = serve_lsp_data(&dynamic_server, 2);
    let (refresh_events, _refresh_events_subscription) = observe_refresh_events(&project, cx);
    let buffer_triggers = |cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };
    cx.executor().run_until_parked();

    let all_kinds_queried_once = BTreeMap::from_iter([
        ("code_lens", 1),
        ("colors", 1),
        ("document_symbols", 1),
        ("folding_ranges", 1),
        ("inlay_hints", 1),
        ("links", 1),
        ("semantic_tokens", 1),
    ]);
    let all_dynamic_refresh_events = vec![
        format!("code_lens({dynamic_server_id})"),
        format!("document_colors({dynamic_server_id})"),
        format!("document_links({dynamic_server_id})"),
        format!("document_symbols({dynamic_server_id})"),
        format!("folding_ranges({dynamic_server_id})"),
        format!("inlay_hints({dynamic_server_id})"),
        format!("semantic_tokens({dynamic_server_id})"),
    ];

    fetch_all_lsp_data(&project, &buffer, InvalidationStrategy::None, cx).await;
    assert_eq!(
        *static_counts.lock(),
        all_kinds_queried_once,
        "expected the initial fetch to query the statically capable server",
    );
    assert_eq!(
        *dynamic_counts.lock(),
        BTreeMap::new(),
        "expected the initial fetch to skip the server without capabilities",
    );
    assert_eq!(buffer_triggers(cx), BTreeSet::from([".".to_string()]));
    assert_eq!(refresh_events.lock().as_slice(), &[] as &[String]);

    register_all_lsp_data_capabilities(&dynamic_server).await;
    register_capability(
        &dynamic_server,
        "textDocument/completion",
        "completions",
        serde_json::to_value(lsp::CompletionOptions {
            trigger_characters: Some(vec![":".to_string()]),
            ..lsp::CompletionOptions::default()
        })
        .ok(),
    )
    .await;
    cx.executor().run_until_parked();

    assert_eq!(
        sorted(refresh_events.lock().drain(..)),
        all_dynamic_refresh_events,
        "expected every dynamic registration to trigger the corresponding per-server refresh",
    );
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string(), ":".to_string()]),
        "expected trigger characters from both servers to be combined",
    );

    fetch_all_lsp_data(
        &project,
        &buffer,
        InvalidationStrategy::RefreshRequested {
            server_id: dynamic_server_id,
        },
        cx,
    )
    .await;
    assert_eq!(
        *dynamic_counts.lock(),
        all_kinds_queried_once,
        "expected the newly registered server to be queried after the refreshes",
    );
    assert_eq!(
        *static_counts.lock(),
        all_kinds_queried_once,
        "expected per-server refreshes to leave the static server's cached data untouched",
    );

    unregister_all_lsp_data_capabilities(&dynamic_server).await;
    unregister_capabilities(&dynamic_server, "textDocument/completion", &["completions"]).await;
    cx.executor().run_until_parked();

    assert_eq!(
        sorted(refresh_events.lock().drain(..)),
        all_dynamic_refresh_events,
        "expected every unregistration to trigger the corresponding per-server refresh",
    );
    assert_eq!(
        buffer_triggers(cx),
        BTreeSet::from([".".to_string()]),
        "expected only the static server's trigger characters to remain",
    );

    fetch_all_lsp_data(
        &project,
        &buffer,
        InvalidationStrategy::RefreshRequested {
            server_id: dynamic_server_id,
        },
        cx,
    )
    .await;
    assert_eq!(
        *dynamic_counts.lock(),
        all_kinds_queried_once,
        "expected the unregistered server to not be queried anymore",
    );
    assert_eq!(
        *static_counts.lock(),
        all_kinds_queried_once,
        "expected the static server to never be re-queried by another server's capability changes",
    );
}

#[gpui::test]
async fn test_semantic_tokens_server_set_shrink_invalidates_completed_task(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/semanticTokens";
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    register_capability(
        &fake_server,
        method,
        "semantic-tokens",
        serde_json::to_value(lsp::SemanticTokensRegistrationOptions {
            text_document_registration_options: lsp::TextDocumentRegistrationOptions {
                document_selector: None,
            },
            semantic_tokens_options: lsp::SemanticTokensOptions {
                legend: lsp::SemanticTokensLegend {
                    token_types: vec!["keyword".into()],
                    token_modifiers: Vec::new(),
                },
                full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                ..lsp::SemanticTokensOptions::default()
            },
            static_registration_options: lsp::StaticRegistrationOptions::default(),
        })
        .ok(),
    )
    .await;
    fake_server.set_request_handler::<lsp::request::SemanticTokensFullRequest, _, _>(
        |_, _| async move {
            Ok(Some(lsp::SemanticTokensResult::Tokens(
                lsp::SemanticTokens {
                    result_id: None,
                    data: vec![0, 0, 2, 0, 0],
                },
            )))
        },
    );
    cx.executor().run_until_parked();

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let initial_tokens = lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        initial_tokens
            .tokens
            .as_ref()
            .map(|tokens| tokens.keys().copied().collect::<HashSet<_>>()),
        Some(HashSet::from_iter([server_id])),
    );

    unregister_capabilities(&fake_server, method, &["semantic-tokens"]).await;
    cx.executor().run_until_parked();

    let tokens_after_unregistration = lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        })
        .await
        .unwrap();
    assert!(
        tokens_after_unregistration
            .tokens
            .is_none_or(|tokens| tokens.is_empty()),
        "expected the completed semantic-token task to drop the inapplicable server",
    );
}

#[gpui::test]
async fn test_semantic_tokens_refresh_invalidates_only_the_refreshed_server(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/the-root"), json!({ "a.rs": "fn main() {}" }))
        .await;
    let project = Project::test(fs, [path!("/the-root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());

    let semantic_tokens_capabilities = lsp::ServerCapabilities {
        semantic_tokens_provider: Some(
            lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(
                lsp::SemanticTokensOptions {
                    full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                    ..lsp::SemanticTokensOptions::default()
                },
            ),
        ),
        ..lsp::ServerCapabilities::default()
    };
    let mut servers_a = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "server-a",
            capabilities: semantic_tokens_capabilities.clone(),
            ..FakeLspAdapter::default()
        },
    );
    let mut servers_b = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "server-b",
            capabilities: semantic_tokens_capabilities,
            ..FakeLspAdapter::default()
        },
    );
    cx.executor().run_until_parked();

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
    let server_a = servers_a.next().await.unwrap();
    let server_b = servers_b.next().await.unwrap();
    for server in [&server_a, &server_b] {
        server.set_request_handler::<lsp::request::SemanticTokensFullRequest, _, _>(
            move |_, _| async move {
                Ok(Some(lsp::SemanticTokensResult::Tokens(
                    lsp::SemanticTokens::default(),
                )))
            },
        );
    }
    let server_a_id = server_a.server.server_id();
    let server_b_id = server_b.server.server_id();
    cx.executor().run_until_parked();

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let cached_token_servers = |cx: &mut gpui::TestAppContext| {
        lsp_store.read_with(cx, |lsp_store, _| {
            lsp_store.semantic_token_servers(buffer_id)
        })
    };

    lsp_store
        .update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        cached_token_servers(cx),
        vec![server_a_id, server_b_id],
        "expected tokens from both servers after the initial fetch",
    );

    for repetition in 0..2 {
        server_a
            .request::<lsp::request::SemanticTokensRefresh>((), DEFAULT_LSP_REQUEST_TIMEOUT)
            .await
            .into_response()
            .unwrap();
        let refresh_task = lsp_store.update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        });
        assert_eq!(
            cached_token_servers(cx),
            vec![server_b_id],
            "expected refresh {repetition} to invalidate only the refreshed server's tokens",
        );
        let concurrent_task = lsp_store.update(cx, |lsp_store, cx| {
            lsp_store.semantic_tokens(buffer.clone(), cx)
        });
        assert_eq!(
            cached_token_servers(cx),
            vec![server_b_id],
            "expected a concurrent query {repetition} to not invalidate the data again",
        );
        refresh_task.await.unwrap();
        concurrent_task.await.unwrap();
        assert_eq!(
            cached_token_servers(cx),
            vec![server_a_id, server_b_id],
            "expected the refreshed server's tokens to be re-fetched after refresh {repetition}",
        );
    }
}

#[gpui::test]
async fn test_semantic_tokens_refresh_during_fetch_does_not_resurrect_stale_data(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            semantic_tokens_provider: Some(
                lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(
                    lsp::SemanticTokensOptions {
                        full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                        ..lsp::SemanticTokensOptions::default()
                    },
                ),
            ),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let server_id = fake_server.server.server_id();

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
    cx.executor().run_until_parked();

    let stale_data = vec![0, 0, 2, 0, 0];
    let fresh_data = vec![0, 0, 2, 0, 0, 0, 3, 4, 0, 0];
    let token_requests = Arc::new(atomic::AtomicUsize::new(0));
    let (gate_tx, gate_rx) = futures::channel::oneshot::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(Some(gate_rx)));
    fake_server.set_request_handler::<lsp::request::SemanticTokensFullRequest, _, _>({
        let token_requests = token_requests.clone();
        let gate_rx = gate_rx.clone();
        let stale_data = stale_data.clone();
        let fresh_data = fresh_data.clone();
        move |_, _| {
            let request = token_requests.fetch_add(1, atomic::Ordering::Release);
            let gate = gate_rx.lock().take();
            let data = if request == 0 {
                stale_data.clone()
            } else {
                fresh_data.clone()
            };
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                Ok(Some(lsp::SemanticTokensResult::Tokens(
                    lsp::SemanticTokens {
                        result_id: None,
                        data,
                    },
                )))
            }
        }
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let stale_fetch = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.semantic_tokens(buffer.clone(), cx)
    });
    cx.executor().run_until_parked();
    assert_eq!(
        token_requests.load(atomic::Ordering::Acquire),
        1,
        "expected the first fetch to be in flight before the refresh",
    );

    fake_server
        .request::<lsp::request::SemanticTokensRefresh>((), DEFAULT_LSP_REQUEST_TIMEOUT)
        .await
        .into_response()
        .unwrap();
    cx.executor().run_until_parked();

    let fresh_fetch = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.semantic_tokens(buffer.clone(), cx)
    });
    fresh_fetch.await.unwrap();

    gate_tx.send(()).unwrap();
    stale_fetch.await.unwrap();
    cx.executor().run_until_parked();

    assert_eq!(
        lsp_store.read_with(cx, |lsp_store, _| lsp_store.semantic_token_data(buffer_id)),
        vec![(server_id, fresh_data)],
        "expected the stale fetch, completed after the refresh, to not overwrite the refreshed tokens",
    );
    assert_eq!(
        token_requests.load(atomic::Ordering::Acquire),
        2,
        "expected exactly the stale and the fresh fetches to have queried the server",
    );
}

#[gpui::test]
async fn test_code_lens_concurrent_fetches_are_deduplicated(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            code_lens_provider: Some(lsp::CodeLensOptions {
                resolve_provider: None,
            }),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();

    let lens_requests = Arc::new(atomic::AtomicUsize::new(0));
    fake_server.set_request_handler::<lsp::request::CodeLensRequest, _, _>({
        let lens_requests = lens_requests.clone();
        move |_, _| {
            lens_requests.fetch_add(1, atomic::Ordering::Release);
            async move { Ok(Some(Vec::new())) }
        }
    });

    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let first_fetch =
        lsp_store.update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx));
    let second_fetch =
        lsp_store.update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx));
    cx.executor().advance_clock(Duration::from_millis(50));
    first_fetch.await.unwrap();
    second_fetch.await.unwrap();
    assert_eq!(
        lens_requests.load(atomic::Ordering::Acquire),
        1,
        "expected concurrent code lens fetches to share one LSP request",
    );

    lsp_store
        .update(cx, |lsp_store, cx| lsp_store.code_lens_actions(&buffer, cx))
        .await
        .unwrap();
    assert_eq!(
        lens_requests.load(atomic::Ordering::Acquire),
        1,
        "expected a repeated fetch for the unchanged buffer to be served from the cache",
    );
}

#[gpui::test]
async fn test_watched_file_kinds(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let fs = project.read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_tree(path!("/external"), json!({})).await;
    let method = "workspace/didChangeWatchedFiles";
    register_capability(
        &server,
        method,
        "worktree",
        Some(json!({ "watchers": [{
            "globPattern": path!("/the-root/*.rs"),
            "kind": lsp::WatchKind::Create | lsp::WatchKind::Delete,
        }] })),
    )
    .await;
    register_capability(
        &server,
        method,
        "other",
        Some(json!({ "watchers": [
            { "globPattern": path!("**/watched.rs"), "kind": lsp::WatchKind::Delete },
            { "globPattern": path!("/external/*.rs"), "kind": lsp::WatchKind::Change },
            { "globPattern": path!("/the-root/*.rs"), "kind": lsp::WatchKind::empty() },
        ] })),
    )
    .await;
    let changes = Arc::new(Mutex::new(Vec::new()));
    server.handle_notification::<lsp::notification::DidChangeWatchedFiles, _>({
        let changes = changes.clone();
        move |params, _| changes.lock().extend(params.changes)
    });
    cx.executor().run_until_parked();

    let local = Path::new(path!("/the-root/watched.rs"));
    let external = Path::new(path!("/external/watched.rs"));
    for path in [local, external] {
        fs.write(path, b"first").await.expect("create watched file");
    }
    cx.executor().run_until_parked();
    for path in [local, external] {
        fs.write(path, b"second")
            .await
            .expect("modify watched file");
    }
    cx.executor().run_until_parked();
    for path in [local, external] {
        fs.remove_file(path, Default::default())
            .await
            .expect("delete watched file");
    }
    cx.executor().run_until_parked();
    let event = |path: &Path, typ| lsp::FileEvent {
        uri: Uri::from_file_path(path).expect("file URI"),
        typ,
    };
    assert_eq!(
        mem::take(&mut *changes.lock()),
        [
            event(local, lsp::FileChangeType::CREATED),
            event(external, lsp::FileChangeType::CHANGED),
            event(local, lsp::FileChangeType::DELETED),
        ]
    );

    unregister_capabilities(&server, method, &["worktree"]).await;
    fs.write(local, b"third")
        .await
        .expect("recreate watched file");
    cx.executor().run_until_parked();
    fs.remove_file(local, Default::default())
        .await
        .expect("delete watched file again");
    cx.executor().run_until_parked();
    assert_eq!(
        mem::take(&mut *changes.lock()),
        [event(local, lsp::FileChangeType::DELETED)]
    );
}

#[gpui::test]
async fn test_multiple_did_change_watched_files_registrations(cx: &mut gpui::TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "src": {
                "a.rs": "",
                "b.rs": "",
            },
            "docs": {
                "readme.md": "",
            },
        }),
    )
    .await;

    let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());
    let mut fake_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "the-language-server",
            ..FakeLspAdapter::default()
        },
    );

    cx.executor().run_until_parked();

    project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/root/src/a.rs"), cx)
        })
        .await
        .unwrap();

    let fake_server = fake_servers.next().await.unwrap();
    cx.executor().run_until_parked();

    let file_changes = Arc::new(Mutex::new(Vec::new()));

    // Register two separate watched file registrations.
    register_capability(
        &fake_server,
        "workspace/didChangeWatchedFiles",
        "reg-1",
        serde_json::to_value(lsp::DidChangeWatchedFilesRegistrationOptions {
            watchers: vec![lsp::FileSystemWatcher {
                glob_pattern: lsp::GlobPattern::String(path!("/root/src/*.rs").to_string()),
                kind: None,
            }],
        })
        .ok(),
    )
    .await;

    register_capability(
        &fake_server,
        "workspace/didChangeWatchedFiles",
        "reg-2",
        serde_json::to_value(lsp::DidChangeWatchedFilesRegistrationOptions {
            watchers: vec![lsp::FileSystemWatcher {
                glob_pattern: lsp::GlobPattern::String(path!("/root/docs/*.md").to_string()),
                kind: None,
            }],
        })
        .ok(),
    )
    .await;

    fake_server.handle_notification::<lsp::notification::DidChangeWatchedFiles, _>({
        let file_changes = file_changes.clone();
        move |params, _| {
            let mut file_changes = file_changes.lock();
            file_changes.extend(params.changes);
            file_changes.sort_by(|a, b| a.uri.cmp(&b.uri));
        }
    });

    cx.executor().run_until_parked();

    // Both registrations should match their respective patterns.
    fs.create_file(
        path!("/root/src/c.rs").as_ref(),
        fs::CreateOptions::default(),
    )
    .await
    .unwrap();
    fs.create_file(
        path!("/root/docs/guide.md").as_ref(),
        fs::CreateOptions::default(),
    )
    .await
    .unwrap();
    cx.executor().run_until_parked();

    assert_eq!(
        &*file_changes.lock(),
        &[
            lsp::FileEvent {
                uri: lsp::Uri::from_file_path(path!("/root/docs/guide.md")).unwrap(),
                typ: lsp::FileChangeType::CREATED,
            },
            lsp::FileEvent {
                uri: lsp::Uri::from_file_path(path!("/root/src/c.rs")).unwrap(),
                typ: lsp::FileChangeType::CREATED,
            },
        ]
    );
    file_changes.lock().clear();

    // Unregister the first registration.
    unregister_capabilities(&fake_server, "workspace/didChangeWatchedFiles", &["reg-1"]).await;
    cx.executor().run_until_parked();

    // Only the second registration should still match.
    fs.create_file(
        path!("/root/src/d.rs").as_ref(),
        fs::CreateOptions::default(),
    )
    .await
    .unwrap();
    fs.create_file(
        path!("/root/docs/notes.md").as_ref(),
        fs::CreateOptions::default(),
    )
    .await
    .unwrap();
    cx.executor().run_until_parked();

    assert_eq!(
        &*file_changes.lock(),
        &[lsp::FileEvent {
            uri: lsp::Uri::from_file_path(path!("/root/docs/notes.md")).unwrap(),
            typ: lsp::FileChangeType::CREATED,
        }]
    );
}

#[gpui::test]
async fn test_static_open_close_and_preexisting_buffers(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/the-root"), json!({"a.rs": "fn main() {}"}))
        .await;
    let project = Project::test(fs, [path!("/the-root").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(rust_lang());
    let mut servers = Vec::new();
    let options = |enabled| {
        Some(lsp::TextDocumentSyncCapability::Options(
            lsp::TextDocumentSyncOptions {
                open_close: Some(enabled),
                ..Default::default()
            },
        ))
    };
    for (name, text_document_sync, initially_open) in [
        ("enabled", options(true), true),
        ("disabled", options(false), false),
        ("unspecified", None, true),
        (
            "none",
            Some(lsp::TextDocumentSyncCapability::Kind(
                lsp::TextDocumentSyncKind::NONE,
            )),
            false,
        ),
    ] {
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let receiver = languages.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                name,
                capabilities: lsp::ServerCapabilities {
                    text_document_sync: text_document_sync.clone(),
                    ..Default::default()
                },
                initializer: Some(Box::new({
                    let notifications = notifications.clone();
                    move |server| {
                        server.handle_notification::<lsp::notification::DidOpenTextDocument, _>({
                            let notifications = notifications.clone();
                            move |params, _| {
                                notifications
                                    .lock()
                                    .push(("open", params.text_document.uri))
                            }
                        });
                        server.handle_notification::<lsp::notification::DidCloseTextDocument, _>({
                            let notifications = notifications.clone();
                            move |params, _| {
                                notifications
                                    .lock()
                                    .push(("close", params.text_document.uri))
                            }
                        });
                    }
                })),
                ..Default::default()
            },
        );
        servers.push((receiver, notifications, text_document_sync, initially_open));
    }
    let (buffer, handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open before initialization");
    let uri = Uri::from_file_path(path!("/the-root/a.rs")).expect("file URI");
    let mut running = Vec::new();
    for (mut receiver, notifications, text_document_sync, initially_open) in servers {
        let server = receiver.next().await.expect("running server");
        cx.run_until_parked();
        let associated = project.read_with(cx, |project, cx| {
            project
                .lsp_store()
                .read(cx)
                .relevant_server_ids_for_capability_check(&buffer, cx)
        });
        assert!(associated.contains(&server.server.server_id()));
        if initially_open {
            assert_eq!(*notifications.lock(), vec![("open", uri.clone())]);
        } else {
            assert!(notifications.lock().is_empty());
        }
        for method in ["textDocument/didOpen", "textDocument/didClose"] {
            register_capability(
                &server,
                method,
                "rust",
                Some(json!({
                    "documentSelector": [{"language": "rust", "scheme": "file"}]
                })),
            )
            .await;
        }
        assert_eq!(
            server_capabilities(&project, server.server.server_id(), cx).text_document_sync,
            text_document_sync
        );
        running.push((server, notifications));
    }
    cx.update(|_| drop(handle));
    cx.run_until_parked();
    for (_, notifications) in running {
        assert_eq!(
            *notifications.lock(),
            vec![("open", uri.clone()), ("close", uri.clone())]
        );
    }
}

#[gpui::test]
async fn test_independent_open_close_selectors_and_late_registration(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, mut server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
                lsp::TextDocumentSyncOptions {
                    open_close: Some(false),
                    ..Default::default()
                },
            )),
            ..Default::default()
        },
    )
    .await;
    let opens = Arc::new(Mutex::new(Vec::new()));
    let closes = Arc::new(Mutex::new(Vec::new()));
    server.handle_notification::<lsp::notification::DidOpenTextDocument, _>({
        let opens = opens.clone();
        move |params, _| opens.lock().push(params.text_document)
    });
    server.handle_notification::<lsp::notification::DidCloseTextDocument, _>({
        let closes = closes.clone();
        move |params, _| closes.lock().push(params.text_document.uri)
    });
    let open = |path: &'static str, cx: &mut gpui::TestAppContext| {
        project.update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path, cx)
        })
    };
    let (buffer, first) = open(path!("/the-root/a.rs"), cx)
        .await
        .expect("first handle");
    let (_, second) = open(path!("/the-root/a.rs"), cx)
        .await
        .expect("second handle");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "changed")], None, cx));
    let uri = Uri::from_file_path(path!("/the-root/a.rs")).expect("file URI");
    let selector = |pattern: &str| {
        Some(json!({
            "documentSelector": [{"scheme": "file", "language": "rust", "pattern": pattern}]
        }))
    };
    let did_open = "textDocument/didOpen";
    let did_close = "textDocument/didClose";
    register_capability(&server, did_close, "shared", selector("**/b.rs")).await;
    register_capability(&server, did_open, "shared", selector("**/other.rs")).await;
    let (_, other) = open(path!("/the-root/b.rs"), cx)
        .await
        .expect("close-only document");
    cx.update(|_| drop(other));
    cx.run_until_parked();
    assert!(opens.lock().is_empty());
    assert!(closes.lock().is_empty());

    register_capability(&server, did_open, "shared", selector("**/a.rs")).await;
    cx.run_until_parked();
    assert_eq!(opens.lock().len(), 1);
    register_capability(&server, did_open, "overlap", None).await;
    unregister_capabilities(&server, did_open, &["overlap"]).await;
    cx.update(|_| drop(first));
    cx.run_until_parked();
    assert_eq!(
        *opens.lock(),
        vec![lsp::TextDocumentItem::new(
            uri.clone(),
            "rust".into(),
            0,
            "changed".into()
        )]
    );
    assert!(closes.lock().is_empty());

    cx.update(|_| drop(second));
    cx.run_until_parked();
    assert!(closes.lock().is_empty());
    register_capability(
        &server,
        "textDocument/didChange",
        "changes",
        Some(json!({"syncKind": 2})),
    )
    .await;
    let (_, reopened) = open(path!("/the-root/a.rs"), cx)
        .await
        .expect("reopen document");
    let resumed = server
        .receive_notification::<lsp::notification::DidChangeTextDocument>()
        .await;
    assert_eq!(
        resumed.text_document,
        lsp::VersionedTextDocumentIdentifier::new(uri.clone(), 1)
    );
    assert_eq!(
        resumed.content_changes,
        vec![lsp::TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "changed".into(),
        }]
    );
    register_capability(&server, did_close, "shared", selector("**/a.rs")).await;
    unregister_capabilities(&server, did_open, &["shared"]).await;
    cx.run_until_parked();
    assert_eq!(opens.lock().len(), 1);
    assert!(closes.lock().is_empty());
    cx.update(|_| drop(reopened));
    cx.run_until_parked();
    assert_eq!(*closes.lock(), vec![uri.clone()]);

    let (_, disabled) = open(path!("/the-root/a.rs"), cx)
        .await
        .expect("open after unregister");
    cx.update(|_| drop(disabled));
    cx.run_until_parked();
    assert_eq!(opens.lock().len(), 1);
    assert_eq!(*closes.lock(), vec![uri.clone()]);

    register_capability(&server, did_open, "shared", selector("**/a.rs")).await;
    unregister_capabilities(&server, did_close, &["shared"]).await;
    let (_, open_only) = open(path!("/the-root/a.rs"), cx)
        .await
        .expect("open-only document");
    cx.update(|_| drop(open_only));
    cx.run_until_parked();
    assert_eq!(opens.lock().len(), 2);
    assert_eq!(*closes.lock(), vec![uri.clone()]);
    register_capability(&server, did_close, "late", None).await;
    cx.run_until_parked();
    assert_eq!(*closes.lock(), vec![uri.clone(), uri]);
}

#[gpui::test]
async fn test_dynamic_ranges_formatting(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.all_languages.defaults.formatter = Some(FormatterList::Single(
                    Formatter::LanguageServer(settings::LanguageServerFormatterSpecifier::Current),
                ));
            });
        });
    });
    let (project, server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open buffer");
    let (buffer_id, ranges) = buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "a b")], None, cx);
        (
            buffer.remote_id(),
            vec![
                buffer.anchor_before(0)..buffer.anchor_after(1),
                buffer.anchor_before(2)..buffer.anchor_after(3),
            ],
        )
    });
    let requests = Arc::new(Mutex::new(Vec::new()));
    server.set_request_handler::<lsp::RangesFormatting, _, _>({
        let requests = requests.clone();
        move |params, _| {
            requests.lock().push(Some(params.ranges.len()));
            async move { Ok(None) }
        }
    });
    server.set_request_handler::<lsp::request::RangeFormatting, _, _>({
        let requests = requests.clone();
        move |_, _| {
            requests.lock().push(None);
            async move { Ok(None) }
        }
    });
    let format = |cx: &mut gpui::TestAppContext, ranges: Vec<Range<Anchor>>| {
        project.update(cx, |project, cx| {
            project.format(
                HashSet::from_iter([buffer.clone()]),
                project::lsp_store::LspFormatTarget::Ranges(BTreeMap::from([(buffer_id, ranges)])),
                false,
                project::lsp_store::FormatTrigger::Manual,
                cx,
            )
        })
    };
    let supports_formatting = |cx: &mut gpui::TestAppContext| {
        project.read_with(cx, |project, cx| {
            project.supports_range_formatting(&buffer, cx)
        })
    };
    let single = "textDocument/rangeFormatting";
    let multiple = "textDocument/rangesFormatting";
    let selector = |pattern: &str| Some(json!({"documentSelector": [{"pattern": pattern}]}));
    register_capability(&server, multiple, "format", selector("**/other.rs")).await;
    assert!(!supports_formatting(cx));
    format(cx, ranges.clone())
        .await
        .expect("skip unrelated selector");
    assert!(requests.lock().is_empty());

    register_capability(&server, multiple, "format", selector("**/a.rs")).await;
    assert!(supports_formatting(cx));
    format(cx, ranges.clone())
        .await
        .expect("format two selections");
    format(cx, ranges.iter().take(1).cloned().collect())
        .await
        .expect("format one selection");
    assert_eq!(*requests.lock(), vec![Some(2), Some(1)]);

    register_capability(&server, single, "format", None).await;
    format(cx, ranges.clone()).await.expect("prefer ranges");
    unregister_capabilities(&server, multiple, &["format"]).await;
    assert!(
        server_capabilities(&project, server.server.server_id(), cx)
            .document_range_formatting_provider
            .is_some()
    );
    format(cx, ranges.clone())
        .await
        .expect("fall back to individual requests");
    assert_eq!(
        *requests.lock(),
        vec![Some(2), Some(1), Some(2), None, None]
    );

    register_capability(
        &server,
        single,
        "format",
        Some(json!({"rangesSupport": true})),
    )
    .await;
    format(cx, ranges)
        .await
        .expect("range registration with ranges support");
    assert_eq!(
        *requests.lock(),
        vec![Some(2), Some(1), Some(2), None, None, Some(2)]
    );
    unregister_capabilities(&server, single, &["format"]).await;
    assert!(!supports_formatting(cx));
    assert!(
        server_capabilities(&project, server.server.server_id(), cx)
            .document_range_formatting_provider
            .is_none()
    );
}

#[gpui::test]
async fn test_did_change_waits_for_selected_did_open(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, mut server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
                lsp::TextDocumentSyncOptions {
                    open_close: Some(false),
                    change: Some(lsp::TextDocumentSyncKind::FULL),
                    ..Default::default()
                },
            )),
            ..Default::default()
        },
    )
    .await;
    let changes = Arc::new(Mutex::new(Vec::new()));
    server.handle_notification::<lsp::notification::DidChangeTextDocument, _>({
        let changes = changes.clone();
        move |params, _| changes.lock().push(params.text_document.version)
    });
    let did_open = "textDocument/didOpen";
    let selector = |pattern: &str| Some(json!({"documentSelector": [{"pattern": pattern}]}));
    register_capability(&server, did_open, "open", selector("**/other.rs")).await;
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open buffer");
    let edit = |cx: &mut gpui::TestAppContext| {
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
        cx.run_until_parked();
    };
    edit(cx);
    register_capability(
        &server,
        "textDocument/didChange",
        "changes",
        Some(json!({"syncKind": 2})),
    )
    .await;
    edit(cx);
    assert!(changes.lock().is_empty());
    register_capability(&server, did_open, "open", selector("**/a.rs")).await;
    let opened = server
        .receive_notification::<lsp::notification::DidOpenTextDocument>()
        .await;
    assert_eq!(opened.text_document.text, "xx");
    assert_eq!(opened.text_document.version, 0);
    edit(cx);
    assert_eq!(*changes.lock(), vec![1]);
}

#[gpui::test]
async fn test_did_change_without_did_open_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    for open_close in [false, true] {
        let (project, server) = setup_dynamic_registration_test(
            cx,
            lsp::ServerCapabilities {
                text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
                    lsp::TextDocumentSyncOptions {
                        open_close: Some(open_close),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
        )
        .await;
        let changes = Arc::new(Mutex::new(Vec::new()));
        server.handle_notification::<lsp::notification::DidChangeTextDocument, _>({
            let changes = changes.clone();
            move |params, _| changes.lock().push(params.text_document.version)
        });
        let (buffer, _handle) = project
            .update(cx, |project, cx| {
                project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
            })
            .await
            .expect("open buffer");
        let method = "textDocument/didChange";
        for pattern in ["**/other.rs", "**/a.rs"] {
            register_capability(
                &server,
                method,
                "changes",
                Some(json!({"documentSelector": [{"pattern": pattern}], "syncKind": 1})),
            )
            .await;
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
            cx.run_until_parked();
        }
        unregister_capabilities(&server, method, &["changes"]).await;
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
        cx.run_until_parked();
        assert_eq!(*changes.lock(), vec![1]);
    }
}

#[gpui::test]
async fn test_did_change_registration_respects_document_selector(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, mut fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            text_document_sync: Some(lsp::TextDocumentSyncCapability::Kind(
                lsp::TextDocumentSyncKind::FULL,
            )),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let server_id = fake_server.server.server_id();
    let method = "textDocument/didChange";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();
    let uri = lsp::Uri::from_file_path(path!("/the-root/a.rs")).unwrap();
    let sync_options = |sync_kind: lsp::TextDocumentSyncKind| {
        Some(lsp::TextDocumentSyncCapability::Options(
            lsp::TextDocumentSyncOptions {
                change: Some(sync_kind),
                ..lsp::TextDocumentSyncOptions::default()
            },
        ))
    };

    register_capability(
        &fake_server,
        method,
        "change-python",
        Some(json!({
            "documentSelector": [{ "language": "python" }],
            "syncKind": 2,
        })),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).text_document_sync,
        sync_options(lsp::TextDocumentSyncKind::INCREMENTAL),
        "expected the latest registration to be mirrored into the merged capabilities",
    );
    assert_eq!(
        edit_and_receive_change(&buffer, &mut fake_server, cx).await,
        (uri.clone(), false),
        "expected the static full sync for a document outside the registration's selector",
    );

    register_capability(
        &fake_server,
        method,
        "change-rust",
        Some(json!({
            "documentSelector": [{ "language": "rust" }],
            "syncKind": 2,
        })),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        edit_and_receive_change(&buffer, &mut fake_server, cx).await,
        (uri.clone(), true),
        "expected the matching registration's incremental sync to be used",
    );

    unregister_capabilities(&fake_server, method, &["change-python", "change-rust"]).await;
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx).text_document_sync,
        sync_options(lsp::TextDocumentSyncKind::FULL),
        "expected unregistering to restore the static sync kind",
    );
    assert_eq!(
        edit_and_receive_change(&buffer, &mut fake_server, cx).await,
        (uri, false),
        "expected the static full sync after unregistering",
    );
}

#[gpui::test]
async fn test_did_save_registration_respects_document_selector(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, mut fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let method = "textDocument/didSave";

    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();
    let uri = lsp::Uri::from_file_path(path!("/the-root/a.rs")).unwrap();
    let save = async |cx: &mut gpui::TestAppContext| {
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .unwrap();
        cx.executor().run_until_parked();
    };

    // A save notified through this registration would carry the buffer's text.
    register_capability(
        &fake_server,
        method,
        "save-python",
        Some(json!({
            "documentSelector": [{ "language": "python" }],
            "includeText": true,
        })),
    )
    .await;
    cx.executor().run_until_parked();
    save(cx).await;

    register_capability(
        &fake_server,
        method,
        "save-rust",
        Some(json!({
            "documentSelector": [{ "language": "rust" }],
            "includeText": false,
        })),
    )
    .await;
    cx.executor().run_until_parked();
    save(cx).await;
    let params = fake_server
        .receive_notification::<lsp::notification::DidSaveTextDocument>()
        .await;
    assert_eq!(
        (params.text_document.uri, params.text),
        (uri.clone(), None),
        "expected only the registration matching the document to notify its saves",
    );

    unregister_capabilities(&fake_server, method, &["save-python", "save-rust"]).await;
    register_capability(&fake_server, method, "save-all", None).await;
    cx.executor().run_until_parked();
    save(cx).await;
    let params = fake_server
        .receive_notification::<lsp::notification::DidSaveTextDocument>()
        .await;
    assert_eq!(
        (params.text_document.uri, params.text),
        (uri, None),
        "expected a registration without options to apply to every document, without text",
    );
}

#[gpui::test]
async fn test_did_save_registration_selects_documents_not_opened_in_server(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, mut fake_server) = setup_dynamic_registration_test(
        cx,
        lsp::ServerCapabilities {
            text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
                lsp::TextDocumentSyncOptions {
                    save: Some(lsp::TextDocumentSyncSaveOptions::Supported(true)),
                    ..lsp::TextDocumentSyncOptions::default()
                },
            )),
            ..lsp::ServerCapabilities::default()
        },
    )
    .await;
    let fs = project.read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_tree(path!("/the-root"), json!({ "Cargo.toml": "" }))
        .await;
    let method = "textDocument/didSave";

    let (rust_buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let manifest_buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/the-root/Cargo.toml"), cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();

    let rust_uri = lsp::Uri::from_file_path(path!("/the-root/a.rs")).unwrap();
    let manifest_uri = lsp::Uri::from_file_path(path!("/the-root/Cargo.toml")).unwrap();
    let save = async |buffer: &Entity<Buffer>, cx: &mut gpui::TestAppContext| {
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .unwrap();
        cx.executor().run_until_parked();
    };

    // The static save capability does not cover the manifest, so the next notification is
    // the one for the Rust buffer.
    save(&manifest_buffer, cx).await;
    save(&rust_buffer, cx).await;
    assert_eq!(
        fake_server
            .receive_notification::<lsp::notification::DidSaveTextDocument>()
            .await
            .text_document
            .uri,
        rust_uri,
        "expected the static save capability to only cover documents opened in the server",
    );

    // The manifest has no language, so a registration for a language does not select it.
    register_capability(
        &fake_server,
        method,
        "save-rust",
        Some(json!({ "documentSelector": [{ "language": "rust" }] })),
    )
    .await;
    cx.executor().run_until_parked();
    save(&manifest_buffer, cx).await;
    save(&rust_buffer, cx).await;
    assert_eq!(
        fake_server
            .receive_notification::<lsp::notification::DidSaveTextDocument>()
            .await
            .text_document
            .uri,
        rust_uri,
        "expected a language filter not to select a document without a language",
    );

    // A registration without a selector stands for the documents the server was opened with.
    register_capability(&fake_server, method, "save-opened", None).await;
    cx.executor().run_until_parked();
    save(&manifest_buffer, cx).await;
    save(&rust_buffer, cx).await;
    assert_eq!(
        fake_server
            .receive_notification::<lsp::notification::DidSaveTextDocument>()
            .await
            .text_document
            .uri,
        rust_uri,
        "expected a registration without a selector to only cover documents opened in the server",
    );

    // Like the registration rust-analyzer makes to reload its workspace on manifest saves.
    register_capability(
        &fake_server,
        method,
        "save-files",
        Some(json!({
            "documentSelector": [{ "scheme": "file" }],
            "includeText": false,
        })),
    )
    .await;
    cx.executor().run_until_parked();
    save(&manifest_buffer, cx).await;
    let params = fake_server
        .receive_notification::<lsp::notification::DidSaveTextDocument>()
        .await;
    assert_eq!(
        (params.text_document.uri, params.text),
        (manifest_uri, None),
        "expected a registration selecting the manifest to notify its saves",
    );
}

/// Returns the URI of the change notification and whether the change was incremental.
async fn edit_and_receive_change(
    buffer: &Entity<Buffer>,
    fake_server: &mut lsp::FakeLanguageServer,
    cx: &mut gpui::TestAppContext,
) -> (lsp::Uri, bool) {
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
    let params = fake_server
        .receive_notification::<lsp::notification::DidChangeTextDocument>()
        .await;
    let [change] = params.content_changes.as_slice() else {
        panic!("expected a single content change, got {params:?}");
    };
    (params.text_document.uri, change.range.is_some())
}

#[gpui::test]
async fn test_registration_pattern_scopes_capability_to_matching_documents(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let fs = project.read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_tree(path!("/the-root"), json!({ "b.rs": "" }))
        .await;
    let method = "textDocument/completion";

    let (buffer_a, _lsp_handle_a) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let (buffer_b, _lsp_handle_b) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/b.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_triggers = |buffer: &Entity<Buffer>, cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };

    let error = register_capabilities(
        &fake_server,
        vec![lsp::Registration {
            id: "completion-invalid-pattern".to_string(),
            method: method.to_string(),
            register_options: Some(json!({
                "documentSelector": [{ "language": "rust", "pattern": "**/[a.rs" }],
                "triggerCharacters": [":"],
            })),
        }],
    )
    .await
    .expect_err("an invalid selector pattern should produce an error response");
    assert!(
        error
            .to_string()
            .contains("invalid document filter pattern")
    );
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, fake_server.server.server_id(), cx).completion_provider,
        None,
        "expected a registration with an invalid pattern to be rejected",
    );

    register_capability(
        &fake_server,
        method,
        "completion-a",
        Some(json!({
            "documentSelector": [{ "language": "rust", "pattern": "**/a.rs" }],
            "triggerCharacters": ["."],
        })),
    )
    .await;
    cx.executor().run_until_parked();
    assert_eq!(
        buffer_triggers(&buffer_a, cx),
        BTreeSet::from([".".to_string()]),
        "expected the registration to apply to the document matching its pattern",
    );
    assert_eq!(
        buffer_triggers(&buffer_b, cx),
        BTreeSet::new(),
        "expected the registration not to apply to a document outside its pattern",
    );
}

#[gpui::test]
async fn test_registration_batch_applies_valid_siblings_and_reports_errors(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let (events, _subscription) = observe_refresh_events(&project, cx);
    let mut registrations = vec![
        lsp::Registration {
            id: "hover-valid".to_string(),
            method: "textDocument/hover".to_string(),
            register_options: None,
        },
        lsp::Registration {
            id: "completion-invalid".to_string(),
            method: "textDocument/completion".to_string(),
            register_options: Some(json!({
                "documentSelector": [{ "language": "rust", "pattern": "**/[a.rs" }],
                "triggerCharacters": ["."],
            })),
        },
        lsp::Registration {
            id: "formatting-valid".to_string(),
            method: "textDocument/formatting".to_string(),
            register_options: None,
        },
        lsp::Registration {
            id: "code-lens-invalid".to_string(),
            method: "textDocument/codeLens".to_string(),
            register_options: Some(json!({
                "documentSelector": [{ "language": "rust", "pattern": "**/[b.rs" }],
                "resolveProvider": true,
            })),
        },
    ];

    let error = register_capabilities(&fake_server, registrations.clone())
        .await
        .expect_err("a mixed registration batch should produce an error response")
        .to_string();
    for (method, registration_id, pattern) in [
        ("textDocument/completion", "completion-invalid", "**/[a.rs"),
        ("textDocument/codeLens", "code-lens-invalid", "**/[b.rs"),
    ] {
        assert!(
            error.contains(&format!(
                "server {server_id}, method {method}, registration {registration_id:?}"
            )),
            "expected the failed registration's context in {error}",
        );
        assert!(
            error.contains(pattern),
            "expected the failed registration's pattern in {error}",
        );
    }
    cx.executor().run_until_parked();

    let capabilities = server_capabilities(&project, server_id, cx);
    assert_eq!(
        capabilities.hover_provider,
        Some(lsp::HoverProviderCapability::Simple(true)),
    );
    assert_eq!(capabilities.completion_provider, None);
    assert_eq!(
        capabilities.document_formatting_provider,
        Some(lsp::OneOf::Left(true)),
    );
    assert_eq!(capabilities.code_lens_provider, None);
    buffer.read_with(cx, |buffer, _| {
        assert!(buffer.completion_triggers().is_empty());
    });
    assert!(
        events.lock().is_empty(),
        "a failed registration must not trigger its refresh followup",
    );

    for registration in &mut registrations {
        if let Some(options) = registration.register_options.as_mut() {
            options["documentSelector"] = json!([{ "language": "rust", "pattern": "**/a.rs" }]);
        }
    }
    register_capabilities(&fake_server, registrations)
        .await
        .expect("an all-valid registration batch should produce a success response");
    cx.executor().run_until_parked();

    let capabilities = server_capabilities(&project, server_id, cx);
    assert_eq!(
        capabilities.completion_provider,
        Some(lsp::CompletionOptions {
            trigger_characters: Some(vec![".".to_string()]),
            ..lsp::CompletionOptions::default()
        }),
    );
    assert_eq!(
        capabilities.code_lens_provider,
        Some(lsp::CodeLensOptions {
            resolve_provider: Some(true),
        }),
    );
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(
            buffer.completion_triggers(),
            &BTreeSet::from([".".to_string()]),
        );
    });
    assert_eq!(*events.lock(), vec![format!("code_lens({server_id})")]);
}

#[gpui::test]
async fn test_invalid_registration_pattern_preserves_previous_registration(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let server_id = fake_server.server.server_id();
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let method = "textDocument/completion";
    let registration_id = "completion-a";
    register_capability(
        &fake_server,
        method,
        registration_id,
        Some(json!({
            "documentSelector": [{ "language": "rust", "pattern": "**/a.rs" }],
            "triggerCharacters": ["."],
        })),
    )
    .await;
    cx.executor().run_until_parked();
    let previous_capabilities = server_capabilities(&project, server_id, cx);

    let error = register_capabilities(
        &fake_server,
        vec![lsp::Registration {
            id: registration_id.to_string(),
            method: method.to_string(),
            register_options: Some(json!({
                "documentSelector": [{ "language": "rust", "pattern": "**/[a.rs" }],
                "triggerCharacters": [":"],
            })),
        }],
    )
    .await
    .expect_err("an invalid replacement should produce an error response");
    assert!(
        error
            .to_string()
            .contains("invalid document filter pattern")
    );
    cx.executor().run_until_parked();
    assert_eq!(
        server_capabilities(&project, server_id, cx),
        previous_capabilities,
    );
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(
            buffer.completion_triggers(),
            &BTreeSet::from([".".to_string()]),
        );
    });

    let fs = project.read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_tree(
        path!("/the-root"),
        json!({ "nested": { "a.rs": "", "b.rs": "" } }),
    )
    .await;
    for (path, expected_triggers) in [
        (
            path!("/the-root/nested/a.rs"),
            BTreeSet::from([".".to_string()]),
        ),
        (path!("/the-root/nested/b.rs"), BTreeSet::new()),
    ] {
        let (new_buffer, _lsp_handle) = project
            .update(cx, |project, cx| {
                project.open_local_buffer_with_lsp(path, cx)
            })
            .await
            .unwrap();
        new_buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.completion_triggers(), &expected_triggers);
        });
    }
}

#[gpui::test]
async fn test_invalid_sync_registration_pattern_preserves_previous_registration(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, mut fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let (buffer, _lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();
    let uri = lsp::Uri::from_file_path(path!("/the-root/a.rs")).unwrap();

    for (method, registration_id, options) in [
        (
            "textDocument/didChange",
            "change-a",
            json!({ "syncKind": 1 }),
        ),
        (
            "textDocument/didSave",
            "save-a",
            json!({ "includeText": false }),
        ),
    ] {
        let register_options = |pattern: &str| {
            let mut register_options = options.clone();
            register_options["documentSelector"] = json!([{ "pattern": pattern }]);
            register_options
        };
        register_capability(
            &fake_server,
            method,
            registration_id,
            Some(register_options("**/a.rs")),
        )
        .await;
        let error = register_capabilities(
            &fake_server,
            vec![lsp::Registration {
                id: registration_id.to_string(),
                method: method.to_string(),
                register_options: Some(register_options("**/[a.rs")),
            }],
        )
        .await
        .expect_err("an invalid replacement should produce an error response");
        assert!(
            error
                .to_string()
                .contains("invalid document filter pattern"),
            "unexpected error for an invalid {method} replacement: {error:#}",
        );
    }
    cx.executor().run_until_parked();

    assert_eq!(
        edit_and_receive_change(&buffer, &mut fake_server, cx).await,
        (uri.clone(), false),
        "expected the previous didChange registration to remain in effect",
    );
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    assert_eq!(
        fake_server
            .receive_notification::<lsp::notification::DidSaveTextDocument>()
            .await
            .text_document
            .uri,
        uri,
        "expected the previous didSave registration to remain in effect",
    );
}

#[gpui::test]
async fn test_registration_patterns_respect_globstar_and_character_class_separators(
    cx: &mut gpui::TestAppContext,
) {
    init_test(cx);
    let (project, fake_server) =
        setup_dynamic_registration_test(cx, lsp::ServerCapabilities::default()).await;
    let fs = project.read_with(cx, |project, _| project.fs().as_fake());
    fs.insert_tree(
        path!("/the-root"),
        json!({ "a0b.rs": "", "a": { "b.rs": "" } }),
    )
    .await;

    let (flat_buffer, _flat_lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a0b.rs"), cx)
        })
        .await
        .unwrap();
    let (nested_buffer, _nested_lsp_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a/b.rs"), cx)
        })
        .await
        .unwrap();
    let buffer_triggers = |buffer: &Entity<Buffer>, cx: &mut gpui::TestAppContext| {
        buffer.read_with(cx, |buffer, _| buffer.completion_triggers().clone())
    };

    let mut expected_flat_triggers = BTreeSet::new();
    for (id, pattern, trigger) in [
        ("completion-globstars", "**/the-root/**/**", "."),
        ("completion-negated-class", "**/a[!x]b.rs", ":"),
        ("completion-range-class", "**/a[.-0]b.rs", "!"),
        (
            "completion-braced-globstar",
            "**/the-root/{**,src}/a0b.rs",
            ";",
        ),
        ("completion-literal-brace", "**/{[}],a0b}.rs", "?"),
    ] {
        register_capability(
            &fake_server,
            "textDocument/completion",
            id,
            Some(json!({
                "documentSelector": [{ "language": "rust", "pattern": pattern }],
                "triggerCharacters": [trigger],
            })),
        )
        .await;
        cx.executor().run_until_parked();

        expected_flat_triggers.insert(trigger.to_string());
        assert_eq!(
            buffer_triggers(&flat_buffer, cx),
            expected_flat_triggers,
            "expected {pattern} to enable its trigger for the flat filename",
        );
        assert_eq!(
            buffer_triggers(&nested_buffer, cx),
            BTreeSet::from([".".to_string()]),
            "expected only the globstar trigger for the nested path after registering {pattern}",
        );
    }
}

#[gpui::test]
async fn test_dynamic_navigation_registration(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let methods = [
        "textDocument/declaration",
        "textDocument/typeDefinition",
        "textDocument/implementation",
        "textDocument/references",
        "textDocument/linkedEditingRange",
    ];
    for method in methods {
        register_capability(
            &server,
            method,
            "navigation",
            Some(json!({"documentSelector": [{"language": "rust"}]})),
        )
        .await;
    }
    let capabilities = server_capabilities(&project, server.server.server_id(), cx);
    assert!(capabilities.declaration_provider.is_some());
    assert!(capabilities.type_definition_provider.is_some());
    assert!(capabilities.implementation_provider.is_some());
    assert!(capabilities.references_provider.is_some());
    assert!(capabilities.linked_editing_range_provider.is_some());
    for method in methods {
        unregister_capabilities(&server, method, &["navigation"]).await;
    }
    let capabilities = server_capabilities(&project, server.server.server_id(), cx);
    assert!(capabilities.declaration_provider.is_none());
    assert!(capabilities.type_definition_provider.is_none());
    assert!(capabilities.implementation_provider.is_none());
    assert!(capabilities.references_provider.is_none());
    assert!(capabilities.linked_editing_range_provider.is_none());
    server
        .request::<lsp::FoldingRangeRefresh>((), DEFAULT_LSP_REQUEST_TIMEOUT)
        .await
        .into_response()
        .expect("refresh folding ranges");
}

#[gpui::test]
async fn test_selection_range_and_moniker_registration_selectors(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open buffer");
    server.set_request_handler::<lsp::request::SelectionRangeRequest, _, _>(|_, _| async {
        Ok(Some(vec![lsp::SelectionRange::default()]))
    });
    server.set_request_handler::<lsp::request::MonikerRequest, _, _>(|_, _| async {
        Ok(Some(vec![lsp::Moniker {
            scheme: "rust".into(),
            identifier: "symbol".into(),
            unique: lsp::UniquenessLevel::Project,
            kind: None,
        }]))
    });
    let selections = |cx: &mut gpui::TestAppContext| {
        project.update(cx, |project, cx| {
            project.selection_ranges(&buffer, vec![0], cx)
        })
    };
    let monikers = |cx: &mut gpui::TestAppContext| {
        project.update(cx, |project, cx| project.monikers(&buffer, 0usize, cx))
    };

    let methods = ["textDocument/selectionRange", "textDocument/moniker"];
    for method in methods {
        for (id, pattern) in [("matching", "**/a.rs"), ("other", "**/b.rs")] {
            register_capability(
                &server,
                method,
                id,
                Some(json!({"documentSelector": [{"language": "rust", "pattern": pattern}]})),
            )
            .await;
        }
    }
    let ranges = selections(cx)
        .expect("matching selection range provider")
        .await
        .expect("selection ranges");
    assert_eq!(ranges.len(), 1);
    assert_eq!(monikers(cx).await.expect("monikers").len(), 1);

    for method in methods {
        unregister_capabilities(&server, method, &["matching"]).await;
    }
    let capabilities = server_capabilities(&project, server.server.server_id(), cx);
    assert!(capabilities.selection_range_provider.is_some());
    assert!(capabilities.moniker_provider.is_some());
    assert!(selections(cx).is_none());
    assert!(monikers(cx).await.expect("monikers").is_empty());

    for method in methods {
        unregister_capabilities(&server, method, &["other"]).await;
    }
    let capabilities = server_capabilities(&project, server.server.server_id(), cx);
    assert!(capabilities.selection_range_provider.is_none());
    assert!(capabilities.moniker_provider.is_none());
}

#[gpui::test]
async fn test_will_save_edits_and_stale_workspace_edit(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, mut server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open buffer");
    for method in [
        "textDocument/willSave",
        "textDocument/willSaveWaitUntil",
        "textDocument/didSave",
    ] {
        register_capability(
            &server,
            method,
            "save",
            Some(json!({
                "documentSelector": [{"language": "rust"}], "includeText": true
            })),
        )
        .await;
    }
    server.set_request_handler::<lsp::WillSaveWaitUntil, _, _>(|params, _| async move {
        assert_eq!(params.reason, lsp::TextDocumentSaveReason::MANUAL);
        Ok(Some(vec![lsp::TextEdit {
            range: Default::default(),
            new_text: "saved".into(),
        }]))
    });
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .expect("save");
    let before = server
        .receive_notification::<lsp::notification::WillSaveTextDocument>()
        .await;
    let after = server
        .receive_notification::<lsp::notification::DidSaveTextDocument>()
        .await;
    assert_eq!(before.text_document, after.text_document);
    assert_eq!(after.text.as_deref(), Some("saved"));
    let response = server
        .request::<lsp::ApplyWorkspaceEdit>(
            lsp::ApplyWorkspaceEditParams {
                label: None,
                edit: lsp::WorkspaceEdit {
                    document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                        text_document: lsp::OptionalVersionedTextDocumentIdentifier {
                            uri: after.text_document.uri,
                            version: Some(0),
                        },
                        edits: vec![lsp::Edit::Plain(lsp::TextEdit {
                            range: Default::default(),
                            new_text: "stale".into(),
                        })],
                    }])),
                    ..Default::default()
                },
            },
            DEFAULT_LSP_REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .expect("workspace edit response");
    assert!(!response.applied);
    assert!(response.failure_reason.is_some());
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "saved");
}

#[gpui::test]
async fn test_dynamic_create_and_delete_files(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, mut server) = setup_dynamic_registration_test(cx, Default::default()).await;
    for method in [
        "workspace/willCreateFiles",
        "workspace/didCreateFiles",
        "workspace/willDeleteFiles",
        "workspace/didDeleteFiles",
    ] {
        register_capability(
            &server,
            method,
            "files",
            Some(json!({
                "filters": [{"scheme": "file", "pattern": {"glob": "**/*.rs", "matches": "file"}}]
            })),
        )
        .await;
    }
    let mut create =
        server.set_request_handler::<lsp::WillCreateFiles, _, _>(|params, _| async move {
            assert_eq!(
                params.files.first().expect("file").uri,
                uri!("file:///the-root/new.rs")
            );
            Ok(None)
        });
    let mut delete =
        server.set_request_handler::<lsp::WillDeleteFiles, _, _>(|params, _| async move {
            assert_eq!(
                params.files.first().expect("file").uri,
                uri!("file:///the-root/new.rs")
            );
            Ok(None)
        });
    let worktree = project.read_with(cx, |project, cx| {
        project.worktrees(cx).next().expect("worktree")
    });
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    project
        .update(cx, |project, cx| {
            project.create_entry((worktree_id, rel_path("new.rs")), false, cx)
        })
        .await
        .expect("create");
    create.next().await.expect("will create");
    let created = server
        .receive_notification::<lsp::notification::DidCreateFiles>()
        .await;
    assert_eq!(
        created.files.first().expect("file").uri,
        uri!("file:///the-root/new.rs")
    );
    unregister_capabilities(&server, "workspace/didCreateFiles", &["files"]).await;
    let id = worktree.read_with(cx, |worktree, _| {
        worktree
            .entry_for_path(rel_path("new.rs"))
            .expect("created")
            .id
    });
    project
        .update(cx, |project, cx| project.delete_entry(id, cx))
        .expect("entry")
        .await
        .expect("delete");
    delete.next().await.expect("will delete");
    let deleted = server
        .receive_notification::<lsp::notification::DidDeleteFiles>()
        .await;
    assert_eq!(
        deleted.files.first().expect("file").uri,
        uri!("file:///the-root/new.rs")
    );
}

fn file_operation_request<T>(payload: T) -> rpc::TypedEnvelope<T> {
    rpc::TypedEnvelope {
        sender_id: Default::default(),
        original_sender_id: None,
        message_id: 1,
        payload,
        received_at: std::time::Instant::now(),
    }
}

async fn record_creations(server: &lsp::FakeLanguageServer) -> Arc<Mutex<Vec<(String, String)>>> {
    for method in ["workspace/willCreateFiles", "workspace/didCreateFiles"] {
        register_capability(
            server,
            method,
            "create",
            Some(json!({"filters": [
                {"pattern": {"glob": "**/*.rs", "matches": "file"}},
                {"pattern": {"glob": "**/folder", "matches": "folder"}}
            ]})),
        )
        .await;
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    server.set_request_handler::<lsp::WillCreateFiles, _, _>({
        let events = events.clone();
        move |params, _| {
            for file in params.files {
                events.lock().push(("will".to_string(), file.uri));
            }
            async { Ok(None) }
        }
    });
    server.handle_notification::<lsp::notification::DidCreateFiles, _>({
        let events = events.clone();
        move |params, _| {
            for file in params.files {
                events.lock().push(("did".to_string(), file.uri));
            }
        }
    });
    events
}

fn creation_events(uris: &[&str]) -> Vec<(String, String)> {
    uris.iter()
        .flat_map(|uri| ["will", "did"].map(|phase| (phase.to_string(), uri.to_string())))
        .collect()
}

#[gpui::test]
async fn test_save_participants_for_store_remote_and_save_as(cx: &mut gpui::TestAppContext) {
    use project::buffer_store::BufferStore;
    use rpc::{AnyProtoClient, NoopProtoClient, proto};

    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .expect("open buffer");
    let (store, fs, worktree_id) = project.read_with(cx, |project, cx| {
        (
            project.buffer_store().clone(),
            project.fs().clone(),
            project
                .worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id(),
        )
    });
    let creations = record_creations(&server).await;
    register_capability(
        &server,
        "textDocument/willSaveWaitUntil",
        "save",
        Some(json!({"documentSelector": [{"language": "rust"}]})),
    )
    .await;
    server.set_request_handler::<lsp::WillSaveWaitUntil, _, _>(|_, _| async {
        anyhow::bail!("save participant failed")
    });
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "original")], None, cx));
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .expect("save after participant error");
    assert_eq!(
        fs.load(path!("/the-root/a.rs").as_ref())
            .await
            .expect("saved"),
        "original"
    );
    let reasons = Arc::new(Mutex::new(Vec::new()));
    server.set_request_handler::<lsp::WillSaveWaitUntil, _, _>({
        let reasons = reasons.clone();
        move |params, _| {
            assert_eq!(
                params.text_document.uri.as_str(),
                uri!("file:///the-root/a.rs")
            );
            reasons.lock().push(params.reason);
            async {
                Ok(Some(vec![lsp::TextEdit {
                    range: Default::default(),
                    new_text: "x".into(),
                }]))
            }
        }
    });

    store
        .update(cx, |store, cx| store.save_buffer(buffer.clone(), cx))
        .await
        .expect("direct save");
    store.update(cx, |store, cx| {
        store.shared(1, AnyProtoClient::new(NoopProtoClient::new()), cx)
    });
    let request = proto::SaveBuffer {
        project_id: 1,
        buffer_id: buffer.read_with(cx, |buffer, _| buffer.remote_id().to_proto()),
        reason: proto::save_buffer::Reason::AfterDelay as i32,
        ..Default::default()
    };
    BufferStore::handle_save_buffer(
        store.clone(),
        file_operation_request(request.clone()),
        cx.to_async(),
    )
    .await
    .expect("remote save");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved")], None, cx));
    let invalid = proto::SaveBuffer {
        new_path: Some(proto::ProjectPath {
            worktree_id: worktree_id.to_proto(),
            path: "../outside.rs".into(),
        }),
        ..request
    };
    assert!(
        BufferStore::handle_save_buffer(store, file_operation_request(invalid), cx.to_async())
            .await
            .is_err()
    );
    project
        .update(cx, |project, cx| {
            project.save_buffer_as(buffer.clone(), (worktree_id, rel_path("new.rs")).into(), cx)
        })
        .await
        .expect("Save As");
    cx.executor().run_until_parked();
    assert_eq!(
        *reasons.lock(),
        [
            lsp::TextDocumentSaveReason::MANUAL,
            lsp::TextDocumentSaveReason::AFTER_DELAY,
            lsp::TextDocumentSaveReason::MANUAL,
        ]
    );
    assert_eq!(
        fs.load(path!("/the-root/a.rs").as_ref())
            .await
            .expect("original"),
        "xxoriginal"
    );
    assert_eq!(
        fs.load(path!("/the-root/new.rs").as_ref())
            .await
            .expect("saved copy"),
        "xunsavedxxoriginal"
    );
    assert_eq!(
        *creations.lock(),
        creation_events(&[uri!("file:///the-root/new.rs")])
    );
}

#[gpui::test]
async fn test_copy_restore_and_remote_entry_hooks(cx: &mut gpui::TestAppContext) {
    use project::worktree_store::WorktreeStore;
    use rpc::{AnyProtoClient, NoopProtoClient, proto};

    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (store, tree, fs) = project.read_with(cx, |project, cx| {
        (
            project.worktree_store(),
            project.worktrees(cx).next().expect("worktree"),
            project.fs().as_fake(),
        )
    });
    let (worktree_id, source) = tree.read_with(cx, |tree, _| {
        (
            tree.id(),
            tree.entry_for_path(rel_path("a.rs")).expect("source").id,
        )
    });
    store.update(cx, |store, cx| {
        store.shared(1, AnyProtoClient::new(NoopProtoClient::new()), cx)
    });
    let creations = record_creations(&server).await;
    register_capability(
        &server,
        "workspace/didDeleteFiles",
        "delete",
        Some(json!({
            "filters": [{"pattern": {"glob": "**/*"}}]
        })),
    )
    .await;
    let deletions = Arc::new(Mutex::new(Vec::new()));
    server.handle_notification::<lsp::notification::DidDeleteFiles, _>({
        let deletions = deletions.clone();
        move |params, _| {
            deletions
                .lock()
                .extend(params.files.into_iter().map(|file| file.uri))
        }
    });

    project
        .update(cx, |project, cx| {
            project.copy_entry(source, (worktree_id, rel_path("copy.rs")).into(), cx)
        })
        .await
        .expect("copy");
    let copied = WorktreeStore::handle_copy_project_entry(
        store.clone(),
        file_operation_request(proto::CopyProjectEntry {
            project_id: 1,
            entry_id: source.to_proto(),
            new_worktree_id: worktree_id.to_proto(),
            new_path: "remote.rs".into(),
        }),
        cx.to_async(),
    )
    .await
    .expect("remote copy")
    .entry
    .expect("copied file");
    #[allow(deprecated)]
    let legacy_trash = proto::DeleteProjectEntry {
        project_id: 1,
        entry_id: copied.id,
        use_trash: true,
    };
    WorktreeStore::handle_delete_project_entry(
        store.clone(),
        file_operation_request(legacy_trash),
        cx.to_async(),
    )
    .await
    .expect("legacy trash");
    assert_eq!(
        fs.trashed_paths(),
        [PathBuf::from(path!("/the-root/remote.rs"))]
    );

    let created = WorktreeStore::handle_create_project_entry(
        store.clone(),
        file_operation_request(proto::CreateProjectEntry {
            project_id: 1,
            worktree_id: worktree_id.to_proto(),
            path: "folder".into(),
            is_directory: true,
            content: None,
        }),
        cx.to_async(),
    )
    .await
    .expect("remote folder")
    .entry
    .expect("created folder");
    let trash = WorktreeStore::handle_trash_project_entry(
        store.clone(),
        file_operation_request(proto::TrashProjectEntry {
            project_id: 1,
            entry_id: created.id,
        }),
        cx.to_async(),
    )
    .await
    .expect("trash");
    WorktreeStore::handle_restore_project_entry(
        store,
        file_operation_request(proto::RestoreProjectEntry {
            project_id: 1,
            worktree_id: worktree_id.to_proto(),
            trash_id: trash.trash_id,
        }),
        cx.to_async(),
    )
    .await
    .expect("restore");

    fs.insert_tree(path!("/outside"), json!({"pasted.rs": "external"}))
        .await;
    tree.update(cx, |tree, cx| {
        tree.copy_external_entries(
            RelPath::empty_arc(),
            vec![Path::new(path!("/outside/pasted.rs")).into()],
            fs.clone(),
            cx,
        )
    })
    .await
    .expect("paste");
    assert!(
        project
            .update(cx, |project, cx| project.create_entry(
                (worktree_id, rel_path("pasted.rs")),
                false,
                cx
            ))
            .await
            .is_err()
    );
    assert_eq!(
        fs.load(path!("/the-root/pasted.rs").as_ref())
            .await
            .expect("preserved"),
        "external"
    );
    cx.executor().run_until_parked();
    assert_eq!(
        *creations.lock(),
        creation_events(&[
            uri!("file:///the-root/copy.rs"),
            uri!("file:///the-root/remote.rs"),
            uri!("file:///the-root/folder"),
            uri!("file:///the-root/folder"),
            uri!("file:///the-root/pasted.rs"),
        ])
    );
    assert_eq!(
        *deletions.lock(),
        [
            uri!("file:///the-root/remote.rs"),
            uri!("file:///the-root/folder")
        ]
    );
}

#[gpui::test]
async fn test_will_delete_does_not_remove_replacement(cx: &mut gpui::TestAppContext) {
    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (fs, entry_id) = project.read_with(cx, |project, cx| {
        let tree = project.worktrees(cx).next().expect("worktree");
        (
            project.fs().clone(),
            tree.read(cx)
                .entry_for_path(rel_path("a.rs"))
                .expect("entry")
                .id,
        )
    });
    for method in ["workspace/willDeleteFiles", "workspace/didDeleteFiles"] {
        register_capability(
            &server,
            method,
            "delete",
            Some(json!({
                "filters": [{"pattern": {"glob": "**/*.rs"}}]
            })),
        )
        .await;
    }
    let path = Path::new(path!("/the-root/a.rs"));
    server.set_request_handler::<lsp::WillDeleteFiles, _, _>({
        let fs = fs.clone();
        move |_, _| {
            let fs = fs.clone();
            async move {
                fs.remove_file(path, Default::default()).await?;
                fs.write(path, b"replacement").await?;
                Ok(None)
            }
        }
    });
    let mut events = cx.events(&project);
    let mut deleted = server.handle_notification::<lsp::notification::DidDeleteFiles, _>(|_, _| {});
    assert!(
        project
            .update(cx, |project, cx| project.delete_entry(entry_id, cx))
            .expect("entry")
            .await
            .is_err()
    );
    cx.executor().run_until_parked();
    assert_eq!(fs.load(path).await.expect("replacement"), "replacement");
    assert!(deleted.try_recv().is_err());
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::DeletedEntry(_, id) if id == entry_id));
    }
}

#[gpui::test]
async fn test_rename_matches_destination_and_skips_failed_notifications(cx: &mut TestAppContext) {
    use project::worktree_store::WorktreeStore;
    use rpc::{AnyProtoClient, NoopProtoClient, proto};

    init_test(cx);
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (store, worktree_id, entry_id) = project.read_with(cx, |project, cx| {
        let tree = project.worktrees(cx).next().expect("worktree");
        let tree = tree.read(cx);
        (
            project.worktree_store(),
            tree.id(),
            tree.entry_for_path(rel_path("a.rs")).expect("source").id,
        )
    });
    store.update(cx, |store, cx| {
        store.shared(1, AnyProtoClient::new(NoopProtoClient::new()), cx)
    });
    for method in ["workspace/willRenameFiles", "workspace/didRenameFiles"] {
        register_capability(
            &server,
            method,
            "rename",
            Some(json!({
                "filters": [{"pattern": {"glob": "**/*.txt"}}]
            })),
        )
        .await;
    }
    let mut requests = server.set_request_handler::<WillRenameFiles, _, _>(|_, _| async {
        Ok(Some(lsp::WorkspaceEdit {
            changes: Some(
                [(Uri::from_str("untitled:invalid").expect("uri"), vec![])]
                    .into_iter()
                    .collect(),
            ),
            ..Default::default()
        }))
    });
    let mut notifications = server.handle_notification::<DidRenameFiles, _>(|params, _| {
        let rename = params.files.first().expect("rename");
        assert_eq!(rename.old_uri, uri!("file:///the-root/a.rs"));
        assert_eq!(rename.new_uri, uri!("file:///the-root/b.txt"));
    });
    let entry_id = store
        .update(cx, |store, cx| {
            store.rename_entry(entry_id, (worktree_id, rel_path("b.txt")).into(), cx)
        })
        .await
        .expect("rename despite invalid optional edit")
        .into_included()
        .expect("renamed file")
        .id;
    project
        .update(cx, |project, cx| {
            project.create_entry((worktree_id, rel_path("collision.rs")), false, cx)
        })
        .await
        .expect("create collision");
    let failed = WorktreeStore::handle_rename_project_entry(
        store,
        proto::RenameProjectEntry {
            project_id: 1,
            new_worktree_id: worktree_id.to_proto(),
            entry_id: entry_id.to_proto(),
            new_path: "collision.rs".into(),
        },
        cx.to_async(),
    )
    .await;
    assert!(failed.is_err());
    cx.executor().run_until_parked();
    assert!(requests.try_recv().is_ok());
    assert!(requests.try_recv().is_ok());
    assert!(requests.try_recv().is_err());
    assert!(notifications.try_recv().is_ok());
    assert!(notifications.try_recv().is_err());
}

#[gpui::test]
async fn test_file_operation_timeout_and_deleted_event(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |settings| {
                settings.global_lsp_settings = Some(GlobalLspSettingsContent {
                    request_timeout: Some(0),
                    ..Default::default()
                });
            });
        })
    });
    let (project, server) = setup_dynamic_registration_test(cx, Default::default()).await;
    let (fs, entry_id) = project.read_with(cx, |project, cx| {
        let tree = project.worktrees(cx).next().expect("worktree");
        (
            project.fs().clone(),
            tree.read(cx)
                .entry_for_path(rel_path("a.rs"))
                .expect("source")
                .id,
        )
    });
    register_capability(
        &server,
        "workspace/willDeleteFiles",
        "delete",
        Some(json!({
            "filters": [{"pattern": {"glob": "**/*.rs"}}]
        })),
    )
    .await;
    server.set_request_handler::<lsp::WillDeleteFiles, _, _>(|_, _| future::pending());
    let mut events = cx.events(&project);
    let delete = project
        .update(cx, |project, cx| project.delete_entry(entry_id, cx))
        .expect("entry");
    cx.executor().run_until_parked();
    let path = Path::new(path!("/the-root/a.rs"));
    assert!(fs.is_file(path).await);
    let mut count_deletions = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, Event::DeletedEntry(_, id) if *id == entry_id))
            .count()
    };
    assert_eq!(count_deletions(), 0);
    cx.executor().advance_clock(Duration::from_secs(2));
    delete.await.expect("deletion after timeout");
    cx.executor().run_until_parked();
    assert!(!fs.is_file(path).await);
    assert_eq!(count_deletions(), 1);
}

async fn setup_dynamic_registration_test(
    cx: &mut gpui::TestAppContext,
    capabilities: lsp::ServerCapabilities,
) -> (Entity<Project>, lsp::FakeLanguageServer) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/the-root"), json!({ "a.rs": "" }))
        .await;

    let project = Project::test(fs, [path!("/the-root").as_ref()], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(rust_lang());
    let mut fake_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "the-language-server",
            capabilities,
            ..FakeLspAdapter::default()
        },
    );

    cx.executor().run_until_parked();

    project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/the-root/a.rs"), cx)
        })
        .await
        .unwrap();

    let fake_server = fake_servers.next().await.unwrap();
    cx.executor().run_until_parked();
    (project, fake_server)
}

async fn register_capability(
    fake_server: &lsp::FakeLanguageServer,
    method: &str,
    id: &str,
    register_options: Option<serde_json::Value>,
) {
    register_capabilities(
        fake_server,
        vec![lsp::Registration {
            id: id.to_string(),
            method: method.to_string(),
            register_options,
        }],
    )
    .await
    .unwrap();
}

async fn register_capabilities(
    fake_server: &lsp::FakeLanguageServer,
    registrations: Vec<lsp::Registration>,
) -> anyhow::Result<()> {
    fake_server
        .request::<lsp::request::RegisterCapability>(
            lsp::RegistrationParams { registrations },
            DEFAULT_LSP_REQUEST_TIMEOUT,
        )
        .await
        .into_response()
}

async fn unregister_capabilities(
    fake_server: &lsp::FakeLanguageServer,
    method: &str,
    ids: &[&str],
) {
    fake_server
        .request::<lsp::request::UnregisterCapability>(
            lsp::UnregistrationParams {
                unregisterations: ids
                    .iter()
                    .map(|id| lsp::Unregistration {
                        id: id.to_string(),
                        method: method.to_string(),
                    })
                    .collect(),
            },
            DEFAULT_LSP_REQUEST_TIMEOUT,
        )
        .await
        .into_response()
        .unwrap();
}

fn server_capabilities(
    project: &Entity<Project>,
    server_id: LanguageServerId,
    cx: &mut gpui::TestAppContext,
) -> lsp::ServerCapabilities {
    project.read_with(cx, |project, cx| {
        project
            .lsp_store()
            .read(cx)
            .language_server_for_id(server_id)
            .unwrap()
            .capabilities()
    })
}

fn observe_refresh_events(
    project: &Entity<Project>,
    cx: &mut gpui::TestAppContext,
) -> (Arc<Mutex<Vec<String>>>, gpui::Subscription) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscription = cx.update({
        let events = events.clone();
        let project = project.clone();
        move |cx| {
            cx.subscribe(&project, move |_, event, _| {
                let label = |name: &str, server_id: &Option<LanguageServerId>| {
                    let server_id = server_id
                        .map_or_else(|| "all".to_string(), |server_id| server_id.to_string());
                    format!("{name}({server_id})")
                };
                let event = match event {
                    Event::RefreshInlayHints { server_id, .. } => {
                        format!("inlay_hints({server_id})")
                    }
                    Event::RefreshSemanticTokens { server_id, .. } => {
                        format!("semantic_tokens({server_id})")
                    }
                    Event::RefreshCodeLens { server_id } => label("code_lens", server_id),
                    Event::RefreshDocumentColors { server_id } => {
                        label("document_colors", server_id)
                    }
                    Event::RefreshDocumentLinks { server_id } => label("document_links", server_id),
                    Event::RefreshDocumentHighlights { server_id } => {
                        label("document_highlights", server_id)
                    }
                    Event::RefreshFoldingRanges { server_id } => label("folding_ranges", server_id),
                    Event::RefreshDocumentSymbols { server_id } => {
                        label("document_symbols", server_id)
                    }
                    _ => return,
                };
                events.lock().push(event);
            })
        }
    });
    (events, subscription)
}

fn sorted(events: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut events = events.into_iter().collect::<Vec<_>>();
    events.sort();
    events
}

fn all_lsp_data_server_capabilities() -> lsp::ServerCapabilities {
    lsp::ServerCapabilities {
        color_provider: Some(lsp::ColorProviderCapability::Simple(true)),
        document_link_provider: Some(lsp::DocumentLinkOptions {
            resolve_provider: None,
            work_done_progress_options: lsp::WorkDoneProgressOptions::default(),
        }),
        folding_range_provider: Some(lsp::FoldingRangeProviderCapability::Simple(true)),
        document_symbol_provider: Some(lsp::OneOf::Left(true)),
        code_lens_provider: Some(lsp::CodeLensOptions {
            resolve_provider: None,
        }),
        semantic_tokens_provider: Some(
            lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(
                lsp::SemanticTokensOptions {
                    legend: lsp::SemanticTokensLegend {
                        token_types: vec!["keyword".into()],
                        token_modifiers: Vec::new(),
                    },
                    full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                    ..lsp::SemanticTokensOptions::default()
                },
            ),
        ),
        inlay_hint_provider: Some(lsp::OneOf::Left(true)),
        ..lsp::ServerCapabilities::default()
    }
}

async fn register_all_lsp_data_capabilities(fake_server: &lsp::FakeLanguageServer) {
    register_capability(fake_server, "textDocument/documentColor", "colors", None).await;
    register_capability(
        fake_server,
        "textDocument/documentLink",
        "links",
        serde_json::to_value(lsp::DocumentLinkOptions {
            resolve_provider: None,
            work_done_progress_options: lsp::WorkDoneProgressOptions::default(),
        })
        .ok(),
    )
    .await;
    register_capability(fake_server, "textDocument/foldingRange", "folding", None).await;
    register_capability(fake_server, "textDocument/documentSymbol", "symbols", None).await;
    register_capability(
        fake_server,
        "textDocument/codeLens",
        "code-lens",
        serde_json::to_value(lsp::CodeLensOptions {
            resolve_provider: None,
        })
        .ok(),
    )
    .await;
    register_capability(
        fake_server,
        "textDocument/semanticTokens",
        "tokens",
        serde_json::to_value(lsp::SemanticTokensRegistrationOptions {
            text_document_registration_options: lsp::TextDocumentRegistrationOptions {
                document_selector: None,
            },
            semantic_tokens_options: lsp::SemanticTokensOptions {
                legend: lsp::SemanticTokensLegend {
                    token_types: vec!["keyword".into()],
                    token_modifiers: Vec::new(),
                },
                full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                ..lsp::SemanticTokensOptions::default()
            },
            static_registration_options: lsp::StaticRegistrationOptions::default(),
        })
        .ok(),
    )
    .await;
    register_capability(fake_server, "textDocument/inlayHint", "hints", None).await;
}

async fn unregister_all_lsp_data_capabilities(fake_server: &lsp::FakeLanguageServer) {
    unregister_capabilities(fake_server, "textDocument/documentColor", &["colors"]).await;
    unregister_capabilities(fake_server, "textDocument/documentLink", &["links"]).await;
    unregister_capabilities(fake_server, "textDocument/foldingRange", &["folding"]).await;
    unregister_capabilities(fake_server, "textDocument/documentSymbol", &["symbols"]).await;
    unregister_capabilities(fake_server, "textDocument/codeLens", &["code-lens"]).await;
    unregister_capabilities(fake_server, "textDocument/semanticTokens", &["tokens"]).await;
    unregister_capabilities(fake_server, "textDocument/inlayHint", &["hints"]).await;
}

type LspRequestCounts = Arc<Mutex<BTreeMap<&'static str, usize>>>;

/// Serves distinct data, derived from `index`, for every LSP data kind, and counts the
/// requests served per kind. [`lsp_data_labels`] builds the expected fetch results for
/// the same `index`.
fn serve_lsp_data(fake_server: &lsp::FakeLanguageServer, index: u8) -> LspRequestCounts {
    let counts = LspRequestCounts::default();
    fake_server.set_request_handler::<lsp::request::DocumentColor, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("colors").or_default() += 1;
            async move {
                Ok(vec![lsp::ColorInformation {
                    range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
                    color: lsp::Color {
                        red: 0.0,
                        green: 0.0,
                        blue: 0.0,
                        alpha: f32::from(index),
                    },
                }])
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::DocumentLinkRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("links").or_default() += 1;
            async move {
                Ok(Some(vec![lsp::DocumentLink {
                    range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
                    target: Some(format!("https://server-{index}.example/").parse().unwrap()),
                    tooltip: None,
                    data: None,
                }]))
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::FoldingRangeRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("folding_ranges").or_default() += 1;
            async move {
                Ok(Some(vec![lsp::FoldingRange {
                    start_line: 0,
                    start_character: None,
                    end_line: 1,
                    end_character: None,
                    kind: None,
                    collapsed_text: Some(format!("fold-{index}")),
                }]))
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("document_symbols").or_default() += 1;
            async move {
                #[allow(deprecated)]
                Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![
                    lsp::DocumentSymbol {
                        name: format!("symbol-{index}"),
                        detail: None,
                        kind: lsp::SymbolKind::FUNCTION,
                        tags: None,
                        deprecated: None,
                        range: lsp::Range::default(),
                        selection_range: lsp::Range::default(),
                        children: None,
                    },
                ])))
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::CodeLensRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("code_lens").or_default() += 1;
            async move {
                Ok(Some(vec![lsp::CodeLens {
                    range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
                    command: Some(lsp::Command {
                        title: format!("lens-{index}"),
                        command: "test.command".to_string(),
                        arguments: None,
                    }),
                    data: None,
                }]))
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::SemanticTokensFullRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("semantic_tokens").or_default() += 1;
            async move {
                Ok(Some(lsp::SemanticTokensResult::Tokens(
                    lsp::SemanticTokens {
                        result_id: None,
                        data: semantic_token_test_data(index),
                    },
                )))
            }
        }
    });
    fake_server.set_request_handler::<lsp::request::InlayHintRequest, _, _>({
        let counts = counts.clone();
        move |_, _| {
            *counts.lock().entry("inlay_hints").or_default() += 1;
            async move {
                Ok(Some(vec![lsp::InlayHint {
                    position: lsp::Position::new(0, 0),
                    label: lsp::InlayHintLabel::String(format!("hint-{index}")),
                    kind: None,
                    text_edits: None,
                    tooltip: None,
                    padding_left: None,
                    padding_right: None,
                    data: None,
                }]))
            }
        }
    });
    counts
}

fn semantic_token_test_data(index: u8) -> Vec<u32> {
    vec![0, u32::from(index - 1) * 4, 1, 0, 0]
}

#[derive(Debug, Default, PartialEq)]
struct LspDataLabels {
    colors: Vec<String>,
    links: Vec<String>,
    folding_ranges: Vec<String>,
    document_symbols: Vec<String>,
    code_lens: Vec<String>,
    semantic_tokens: Vec<(LanguageServerId, Vec<u32>)>,
    inlay_hints: Vec<(LanguageServerId, Vec<String>)>,
}

impl LspDataLabels {
    fn sort(&mut self) {
        self.colors.sort();
        self.links.sort();
        self.folding_ranges.sort();
        self.document_symbols.sort();
        self.code_lens.sort();
        self.semantic_tokens.sort();
        self.inlay_hints.sort();
    }
}

/// The expected [`fetch_all_lsp_data`] results for servers set up with [`serve_lsp_data`].
fn lsp_data_labels(servers: &[(LanguageServerId, u8)]) -> LspDataLabels {
    let mut labels = LspDataLabels::default();
    for &(server_id, index) in servers {
        labels.colors.push(format!("color-{index}"));
        labels
            .links
            .push(format!("https://server-{index}.example/"));
        labels.folding_ranges.push(format!("fold-{index}"));
        labels.document_symbols.push(format!("symbol-{index}"));
        labels.code_lens.push(format!("lens-{index}"));
        labels
            .semantic_tokens
            .push((server_id, semantic_token_test_data(index)));
        labels
            .inlay_hints
            .push((server_id, vec![format!("hint-{index}")]));
    }
    labels.sort();
    labels
}

async fn fetch_all_lsp_data(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    inlay_hints_invalidate: InvalidationStrategy,
    cx: &mut gpui::TestAppContext,
) -> LspDataLabels {
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let buffer_id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
    let colors = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.document_colors(buffer.clone(), cx)
    });
    let links = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.fetch_document_links(buffer, cx)
    });
    let folding_ranges = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.fetch_folding_ranges(buffer, cx)
    });
    let document_symbols = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.fetch_document_symbols(buffer, cx)
    });
    let code_lens = lsp_store.update(cx, |lsp_store, cx| lsp_store.code_lens_actions(buffer, cx));
    let semantic_tokens = lsp_store.update(cx, |lsp_store, cx| {
        lsp_store.semantic_tokens(buffer.clone(), cx)
    });
    let inlay_hint_tasks = lsp_store.update(cx, |lsp_store, cx| {
        let query_range =
            buffer.read(cx).anchor_before(0)..buffer.read(cx).anchor_after(buffer.read(cx).len());
        lsp_store.inlay_hints(
            inlay_hints_invalidate,
            buffer.clone(),
            vec![query_range],
            None,
            cx,
        )
    });

    let mut labels = LspDataLabels::default();
    if let Some(colors) = colors {
        labels.colors.extend(
            colors
                .await
                .unwrap()
                .colors
                .into_iter()
                .map(|color| format!("color-{}", color.color.alpha as u8)),
        );
    }
    labels.links.extend(
        links
            .await
            .unwrap_or_default()
            .values()
            .flat_map(|server_links| server_links.values())
            .filter_map(|link| link.target.clone())
            .map(|target| target.to_string()),
    );
    labels.folding_ranges.extend(
        folding_ranges
            .await
            .into_iter()
            .filter_map(|folding_range| folding_range.collapsed_text)
            .map(|collapsed_text| collapsed_text.to_string()),
    );
    labels.document_symbols.extend(
        document_symbols
            .await
            .into_iter()
            .map(|symbol| symbol.text.to_string()),
    );
    labels.code_lens.extend(
        code_lens
            .await
            .unwrap()
            .unwrap_or_default()
            .values()
            .map(|action| action.lsp_action.title().to_string()),
    );
    semantic_tokens.await.unwrap();
    labels.semantic_tokens =
        lsp_store.read_with(cx, |lsp_store, _| lsp_store.semantic_token_data(buffer_id));
    for (_, hints_task) in inlay_hint_tasks {
        for (server_id, server_hints) in hints_task.await.unwrap() {
            let hint_labels = server_hints
                .into_iter()
                .map(|(_, hint)| hint.text().to_string())
                .collect::<Vec<_>>();
            if !hint_labels.is_empty() {
                labels.inlay_hints.push((server_id, hint_labels));
            }
        }
    }
    labels.sort();
    labels
}

#[derive(Default)]
struct RecordingProtoClient {
    sent: Mutex<Vec<&'static str>>,
    handler_set: Mutex<rpc::ProtoMessageHandlerSet>,
}

impl rpc::ProtoClient for RecordingProtoClient {
    fn request(
        &self,
        _: rpc::proto::Envelope,
        _: &'static str,
    ) -> futures::future::BoxFuture<'static, Result<rpc::proto::Envelope>> {
        unimplemented!()
    }

    fn send(&self, _: rpc::proto::Envelope, message_type: &'static str) -> Result<()> {
        self.sent.lock().push(message_type);
        Ok(())
    }

    fn send_response(&self, _: rpc::proto::Envelope, _: &'static str) -> Result<()> {
        Ok(())
    }

    fn message_handler_set(&self) -> &Mutex<rpc::ProtoMessageHandlerSet> {
        &self.handler_set
    }

    fn is_via_collab(&self) -> bool {
        false
    }

    fn has_wsl_interop(&self) -> bool {
        false
    }
}
