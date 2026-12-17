use super::*;
use editor::Editor;
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{TestAppContext, VisualTestContext};
use language::{FakeLspAdapter, Point};
use serde_json::json;
use settings::KeymapFile;
use std::{cell::Cell, path::Path, rc::Rc};
use util::path;
use workspace::{AppState, MultiWorkspace, OpenOptions};

async fn setup(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    lsp::FakeLanguageServer,
    &mut VisualTestContext,
) {
    let (workspace, server, (), cx) = setup_with_servers(cx, |_| ()).await;
    (workspace, server, cx)
}

async fn setup_with_servers<T>(
    cx: &mut TestAppContext,
    register: impl FnOnce(&language::LanguageRegistry) -> T,
) -> (
    Entity<Workspace>,
    lsp::FakeLanguageServer,
    T,
    &mut VisualTestContext,
) {
    let state = cx.update(|cx| {
        cx.set_global(db::AppDatabase::test_new());
        let state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        menu::init();
        workspace::init(state.clone(), cx);
        command_palette::init(cx);
        file_finder::init(cx);
        init(cx);
        let asset = if cfg!(target_os = "macos") {
            "keymaps/default-macos.json"
        } else if cfg!(target_os = "windows") {
            "keymaps/default-windows.json"
        } else {
            "keymaps/default-linux.json"
        };
        cx.bind_keys(
            KeymapFile::load_asset_allow_partial_failure(asset, cx).expect("default bindings"),
        );
        state
    });
    state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({
                "main.rs": "fn main() {}\nstruct Example;",
                ".git": {}, ".gitignore": "generated.rs\n", "generated.rs": "struct Example;",
                "example1.txt": "one", "example2.txt": "two", "example3.txt": "three",
                "example4.txt": "four", "example5.txt": "five", "example6.txt": "six"
            }),
        )
        .await;
    let project = Project::test(state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(language::rust_lang());
    let mut servers = languages.register_fake_lsp("Rust", symbol_server("fast"));
    let extra = register(&languages);
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                path!("/root/main.rs").into(),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .expect("open editor");
    let server = servers.next().await.expect("start Rust server");
    cx.run_until_parked();
    (workspace, server, extra, cx)
}

fn picker(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<Picker<SearchDelegate>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<SearchEverywhere>(cx)
            .expect("Search Everywhere open")
            .read(cx)
            .picker
            .clone()
    })
}

fn symbol_server(name: &'static str) -> FakeLspAdapter {
    FakeLspAdapter {
        name,
        capabilities: lsp::ServerCapabilities {
            workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn symbol(name: &str, kind: lsp::SymbolKind) -> lsp::SymbolInformation {
    #[allow(deprecated)]
    lsp::SymbolInformation {
        name: name.into(),
        kind,
        tags: None,
        deprecated: None,
        container_name: None,
        location: lsp::Location::new(
            lsp::Uri::from_file_path(path!("/root/main.rs")).expect("file URI"),
            lsp::Range::new(lsp::Position::new(1, 7), lsp::Position::new(1, 14)),
        ),
    }
}

fn deferred_symbol(
    name: &str,
    container_name: Option<&str>,
    kind: lsp::SymbolKind,
) -> lsp::WorkspaceSymbol {
    lsp::WorkspaceSymbol {
        name: name.into(),
        kind,
        tags: None,
        container_name: container_name.map(Into::into),
        location: lsp::OneOf::Right(lsp::WorkspaceLocation {
            uri: lsp::Uri::from_file_path(path!("/root/main.rs")).expect("file URI"),
        }),
        data: Some(serde_json::json!(name)),
    }
}

#[gpui::test]
async fn preview_follows_file_and_type_selection(cx: &mut TestAppContext) {
    let (workspace, server, mut servers, cx) = setup_with_servers(cx, |languages| {
        languages.register_fake_lsp("Rust", symbol_server("slow"))
    })
    .await;
    let slow = servers.next().await.expect("second Rust server");
    let (reply, wait) = oneshot::channel();
    let mut wait = Some(wait);
    slow.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |params, _| {
        let wait = (params.query == "example").then(|| wait.take()).flatten();
        async move {
            let Some(wait) = wait else { return Ok(None) };
            wait.await?;
            let mut ignored = symbol("Example", lsp::SymbolKind::CLASS);
            ignored.location.uri =
                lsp::Uri::from_file_path(path!("/root/generated.rs")).expect("file URI");
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![ignored])))
        }
    });
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![
            symbol("example", lsp::SymbolKind::FUNCTION),
            symbol("ExampleTwo", lsp::SymbolKind::STRUCT),
        ])))
    });
    let (sender, mut previews) = mpsc::unbounded();
    let _subscription = cx.update(|_, cx| {
        cx.observe_new(move |editor: &mut Editor, _, cx| {
            if editor.read_only(cx) {
                sender.unbounded_send(cx.entity()).expect("preview editor");
            }
        })
    });
    cx.dispatch_action(Toggle);
    cx.simulate_input("example4");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(previews.try_recv().is_err());
    cx.dispatch_action(picker::SetPreviewRight);
    let preview = previews.try_recv().expect("read-only preview");
    assert_eq!(preview.read_with(cx, |editor, cx| editor.text(cx)), "four");
    cx.simulate_keystrokes("backspace 2");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert_eq!(preview.read_with(cx, |editor, cx| editor.text(cx)), "two");
    cx.simulate_keystrokes("backspace tab");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(preview.read_with(cx, |editor, cx| editor.text(cx).contains("struct Example")));
    let search = picker(&workspace, cx);
    assert_eq!(
        search.read_with(cx, |picker, _| picker.delegate.match_count()),
        1
    );
    let edits = |cx: &mut VisualTestContext| {
        preview.read_with(cx, |editor, cx| {
            editor.buffer().read(cx).snapshot(cx).edit_count()
        })
    };
    let before = edits(cx);
    reply.send(()).expect("release second batch");
    cx.run_until_parked();
    assert_eq!(
        search.read_with(cx, |picker, _| picker.delegate.match_count()),
        2
    );
    assert!(search.read_with(cx, |picker, cx| matches!(
        picker.delegate.selected_target(cx),
        Some(PreviewTarget::Symbol(symbol)) if symbol.name == "ExampleTwo"
    )));
    assert_eq!(edits(cx), before);
}

#[gpui::test]
async fn later_batches_keep_the_selected_symbol(cx: &mut TestAppContext) {
    let (workspace, fast, mut servers, cx) = setup_with_servers(cx, |languages| {
        languages.register_fake_lsp("Rust", symbol_server("slow"))
    })
    .await;
    let slow = servers.next().await.expect("second Rust server");
    let (sender, mut replies) = mpsc::unbounded();
    slow.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| {
        let (reply, wait) = oneshot::channel();
        sender.unbounded_send(reply).expect("record slow request");
        async move {
            wait.await?;
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol(
                "Example",
                lsp::SymbolKind::CLASS,
            )])))
        }
    });
    for (tab, count, expected) in [
        (Tab::Symbols, 2, "ExampleC"),
        (Tab::Symbols, 100, "ExampleC"),
        (Tab::All, 5, "ExampleZ4"),
    ] {
        fast.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| async move {
            let mut first = symbol("ExampleB", lsp::SymbolKind::CLASS);
            first.location.range = lsp::Range::default();
            let mut symbols = vec![first, symbol("ExampleC", lsp::SymbolKind::CLASS)];
            symbols.extend(
                (2..count).map(|index| symbol(&format!("ExampleZ{index}"), lsp::SymbolKind::CLASS)),
            );
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols)))
        });
        cx.dispatch_action(Toggle);
        if tab == Tab::Symbols {
            cx.simulate_keystrokes("tab tab tab");
        }
        cx.simulate_input("example");
        cx.executor().advance_clock(SYMBOL_DELAY);
        cx.run_until_parked();
        let search = picker(&workspace, cx);
        if tab == Tab::Symbols {
            assert_eq!(
                search.read_with(cx, |picker, _| picker.delegate.match_count()),
                count
            );
            cx.simulate_keystrokes("down");
        } else {
            // Skip the file group and select the fifth symbol, about to move to sixth.
            cx.simulate_keystrokes("down down down down down down down down down down");
        }
        replies
            .try_recv()
            .expect("slow request")
            .send(())
            .expect("reply");
        cx.run_until_parked();
        search.read_with(cx, |picker, cx| {
            let Some(PreviewTarget::Symbol(symbol)) = picker.delegate.selected_target(cx) else {
                panic!("expected a selected symbol");
            };
            assert_eq!(symbol.name, expected);
        });
        cx.simulate_keystrokes("enter");
        assert_opened_example(&workspace, cx);
    }
}

#[gpui::test]
async fn deferred_symbols_with_same_name_keep_their_identity(cx: &mut TestAppContext) {
    let (workspace, fast, mut servers, cx) = setup_with_servers(cx, |languages| {
        languages.register_fake_lsp("Rust", symbol_server("slow"))
    })
    .await;
    let slow = servers.next().await.expect("second Rust server");
    fast.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        Ok(Some(lsp::WorkspaceSymbolResponse::Nested(vec![
            deferred_symbol("new", Some("A"), lsp::SymbolKind::FUNCTION),
            deferred_symbol("new", Some("B"), lsp::SymbolKind::FUNCTION),
            deferred_symbol("new", Some("A"), lsp::SymbolKind::STRUCT),
        ])))
    });
    let (sender, mut replies) = mpsc::unbounded();
    slow.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| {
        let (reply, wait) = oneshot::channel();
        sender.unbounded_send(reply).expect("record slow request");
        async move {
            wait.await?;
            Ok(Some(lsp::WorkspaceSymbolResponse::Nested(vec![
                deferred_symbol("new", Some("A"), lsp::SymbolKind::FUNCTION),
                deferred_symbol("newer", Some("C"), lsp::SymbolKind::FUNCTION),
            ])))
        }
    });
    cx.dispatch_action(Toggle);
    let search = picker(&workspace, cx);
    search.update_in(cx, |picker, window, cx| {
        picker.delegate.set_tab(Tab::Symbols, window, cx);
    });
    cx.simulate_input("new");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    let (symbols, target_index) = search.read_with(cx, |picker, cx| {
        let delegate = &picker.delegate;
        assert_eq!(delegate.tab, Tab::Symbols);
        assert_eq!(delegate.match_count(), 3);
        let source = &delegate
            .symbols
            .as_ref()
            .expect("symbols picker")
            .0
            .read(cx)
            .delegate;
        let symbols = (0..source.match_count())
            .filter_map(|index| source.symbol_for_match(index).cloned())
            .collect::<Vec<_>>();
        assert_eq!(symbols.len(), 3);
        let target_index = symbols
            .iter()
            .rposition(|symbol| symbol.name == "new")
            .expect("same-named deferred symbol");
        (symbols, target_index)
    });
    for symbol in &symbols {
        assert!(symbol.range().is_none());
        assert_eq!(symbol.name, "new");
        assert_eq!(symbol.path, symbols[0].path);
    }
    for left in 0..symbols.len() {
        for right in left + 1..symbols.len() {
            assert!(!same_symbol(&symbols[left], &symbols[right]));
            assert!(
                PreviewTarget::Symbol(symbols[left].clone())
                    != PreviewTarget::Symbol(symbols[right].clone())
            );
        }
    }
    search.update_in(cx, |picker, window, cx| {
        picker.set_selected_index(0, None, true, window, cx);
    });
    search.read_with(cx, |picker, cx| {
        assert!(picker.delegate.try_get_preview_data_for_match(cx).is_some());
    });
    search.update_in(cx, |picker, window, cx| {
        picker.set_selected_index(1, None, true, window, cx);
    });
    search.read_with(cx, |picker, cx| {
        assert!(picker.delegate.try_get_preview_data_for_match(cx).is_some());
    });
    search.update_in(cx, |picker, window, cx| {
        picker.set_selected_index(target_index, None, true, window, cx);
    });
    let selected = search.read_with(cx, |picker, cx| {
        let Some(PreviewTarget::Symbol(symbol)) = picker.delegate.selected_target(cx) else {
            panic!("expected a selected symbol");
        };
        symbol
    });
    replies
        .try_recv()
        .expect("slow request")
        .send(())
        .expect("reply");
    cx.run_until_parked();
    search.read_with(cx, |picker, cx| {
        let Some(PreviewTarget::Symbol(symbol)) = picker.delegate.selected_target(cx) else {
            panic!("expected a selected symbol");
        };
        assert!(same_symbol(&symbol, &selected));
        assert_eq!(symbol.container_name, selected.container_name);
        assert_eq!(symbol.kind, selected.kind);

        let source = &picker
            .delegate
            .symbols
            .as_ref()
            .expect("symbols picker")
            .0
            .read(cx)
            .delegate;
        let same_container_symbols = (0..source.match_count())
            .filter_map(|index| source.symbol_for_match(index).cloned())
            .filter(|symbol| {
                symbol.name == "new"
                    && symbol.container_name.as_deref() == Some("A")
                    && symbol.kind == SymbolKind::Function
            })
            .collect::<Vec<_>>();
        assert_eq!(same_container_symbols.len(), 2);
        assert_ne!(
            same_container_symbols[0].source_language_server_id,
            same_container_symbols[1].source_language_server_id
        );
        assert!(!same_symbol(
            &same_container_symbols[0],
            &same_container_symbols[1]
        ));
        assert!(
            PreviewTarget::Symbol(same_container_symbols[0].clone())
                != PreviewTarget::Symbol(same_container_symbols[1].clone())
        );
    });
}

#[gpui::test]
async fn source_update_drops_stale_pinned_symbol(cx: &mut TestAppContext) {
    let (workspace, fast, (mut first_slow, mut second_slow), cx) =
        setup_with_servers(cx, |languages| {
            (
                languages.register_fake_lsp("Rust", symbol_server("slow1")),
                languages.register_fake_lsp("Rust", symbol_server("slow2")),
            )
        })
        .await;
    let slow1 = first_slow.next().await.expect("second Rust server");
    let slow2 = second_slow.next().await.expect("third Rust server");
    fast.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        let symbols = (5..100)
            .map(|index| symbol(&format!("item{index:02}"), lsp::SymbolKind::FUNCTION))
            .collect::<Vec<_>>();
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols)))
    });
    let (first_sender, mut first_replies) = mpsc::unbounded();
    slow1.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| {
        let (reply, wait) = oneshot::channel();
        first_sender
            .unbounded_send(reply)
            .expect("record first slow request");
        async move {
            wait.await?;
            let symbols = (0..5)
                .map(|index| symbol(&format!("item{index:02}"), lsp::SymbolKind::FUNCTION))
                .collect::<Vec<_>>();
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols)))
        }
    });
    let (second_sender, mut second_replies) = mpsc::unbounded();
    slow2.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| {
        let (reply, wait) = oneshot::channel();
        second_sender
            .unbounded_send(reply)
            .expect("record second slow request");
        async move {
            wait.await?;
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol(
                "item0",
                lsp::SymbolKind::FUNCTION,
            )])))
        }
    });
    cx.dispatch_action(Toggle);
    cx.simulate_input("item");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    let search = picker(&workspace, cx);
    let target_row = search.read_with(cx, |picker, cx| {
        let delegate = &picker.delegate;
        assert_eq!(delegate.tab, Tab::All);
        assert_eq!(delegate.symbol_results.count, 95);
        let symbols = &delegate.symbols.as_ref().expect("symbols picker").0;
        delegate
            .rows
            .iter()
            .position(|row| match row {
                Row::Symbol(index) => symbols
                    .read(cx)
                    .delegate
                    .symbol_for_match(*index)
                    .is_some_and(|symbol| symbol.name == "item05"),
                _ => false,
            })
            .expect("target symbol row")
    });
    search.update_in(cx, |picker, window, cx| {
        picker.set_selected_index(target_row, None, true, window, cx);
    });
    first_replies
        .try_recv()
        .expect("first slow request")
        .send(())
        .expect("reply");
    cx.run_until_parked();
    search.read_with(cx, |picker, _| {
        let delegate = &picker.delegate;
        assert_eq!(delegate.symbol_results.count, 100);
        assert!(!delegate.rows.contains(&Row::Symbol(GROUP_LIMIT - 1)));
        assert!(delegate.rows.contains(&Row::Symbol(GROUP_LIMIT)));
    });

    let non_symbol_row = search.read_with(cx, |picker, _| {
        picker
            .delegate
            .rows
            .iter()
            .position(|row| matches!(row, Row::More(..)))
            .expect("show all row")
    });
    search.update_in(cx, |picker, window, cx| {
        picker.set_selected_index(non_symbol_row, None, true, window, cx);
    });
    search.read_with(cx, |picker, _| {
        assert!(picker.delegate.selected_symbol.is_none());
        assert!(picker.delegate.has_pinned_symbol());
    });
    second_replies
        .try_recv()
        .expect("second slow request")
        .send(())
        .expect("reply");
    cx.run_until_parked();
    search.read_with(cx, |picker, _| {
        let delegate = &picker.delegate;
        assert_eq!(delegate.symbol_results.count, 100);
        assert!(!delegate.has_pinned_symbol());
        assert!(delegate.rows.contains(&Row::Symbol(GROUP_LIMIT - 1)));
    });
}

#[gpui::test]
async fn grouped_results_and_tab_navigation(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    let mut requests =
        server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|params, _| async move {
            assert_eq!(params.query, "e");
            let mut symbols = (0..6)
                .map(|index| symbol(&format!("example{index}"), lsp::SymbolKind::FUNCTION))
                .collect::<Vec<_>>();
            symbols.push(symbol("Example", lsp::SymbolKind::STRUCT));
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols)))
        });
    cx.simulate_keystrokes("shift shift");
    let picker = picker(&workspace, cx);
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    picker.read_with(cx, |picker, _| {
        assert_eq!(picker.delegate.tab, Tab::All);
        assert!(picker.delegate.rows.contains(&Row::File(0)));
        assert!(picker.delegate.rows.contains(&Row::Action(0)));
    });
    assert!(requests.try_recv().is_err());
    cx.simulate_keystrokes("e");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok());
    picker.read_with(cx, |picker, _| {
        let rows = &picker.delegate.rows;
        assert_eq!(rows.len(), 21);
        for (group, tab) in rows
            .chunks_exact(7)
            .zip([Tab::Files, Tab::Symbols, Tab::Actions])
        {
            assert_eq!(group.first(), Some(&Row::Heading(tab)));
            assert!(matches!(group.last(), Some(Row::More(source, _)) if *source == tab));
        }
        assert_eq!(
            rows.get(6),
            Some(&Row::More(Tab::Files, "Show all 7 files".into()))
        );
        assert_eq!(
            rows.get(13),
            Some(&Row::More(Tab::Symbols, "Show all 7 symbols".into()))
        );
    });
    cx.simulate_keystrokes("down down down down down enter");
    picker.read_with(cx, |picker, cx| {
        assert_eq!(picker.delegate.tab, Tab::Files);
        assert_eq!(picker.delegate.match_count(), 7);
        assert_eq!(picker.query(cx), "e");
    });
    for (key, tab) in [
        ("shift-tab", Tab::Types),
        ("shift-tab", Tab::All),
        ("shift-tab", Tab::Actions),
        ("tab", Tab::All),
        ("tab", Tab::Types),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(picker.read_with(cx, |picker, _| picker.delegate.tab), tab);
    }
    cx.simulate_keystrokes("enter");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert_opened_example(&workspace, cx);
}

fn assert_opened_example(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let editor = workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none());
        workspace
            .active_item_as::<Editor>(cx)
            .expect("target editor")
    });
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        assert_eq!(
            editor.selections.newest::<Point>(&snapshot).head(),
            Point::new(1, 7)
        );
    });
}

#[gpui::test]
async fn symbol_requests_are_lazy_debounced_and_cancelled(cx: &mut TestAppContext) {
    let (_workspace, server, cx) = setup(cx).await;
    let (sender, mut requests) = mpsc::unbounded();
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |params, _| {
        let (reply, receiver) = oneshot::channel();
        sender
            .unbounded_send((params.query, reply))
            .expect("record request");
        async move { Ok(receiver.await?) }
    });
    cx.dispatch_action(Toggle);
    cx.simulate_keystrokes("tab tab a");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    cx.simulate_keystrokes("tab b");
    cx.executor()
        .advance_clock(SYMBOL_DELAY - Duration::from_millis(1));
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    cx.simulate_keystrokes("c");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    let (query, first) = requests.try_recv().expect("first request");
    assert_eq!(query, "abc");
    assert!(!first.is_canceled());
    cx.simulate_keystrokes("d");
    assert!(first.is_canceled());
    cx.simulate_keystrokes("backspace");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    let (query, second) = requests.try_recv().expect("replacement request");
    assert_eq!(query, "abc");
    assert!(!second.is_canceled());
    cx.simulate_keystrokes("escape");
    assert!(second.is_canceled());
}

#[gpui::test]
async fn longer_query_keeps_settled_rows_until_replaced(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    let mut requests =
        server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|params, _| async move {
            if params.query != "e" {
                return futures::future::pending().await;
            }
            Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol(
                "Example",
                lsp::SymbolKind::STRUCT,
            )])))
        });
    cx.dispatch_action(Toggle);
    cx.simulate_keystrokes("e");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok());
    let search = picker(&workspace, cx);
    let rows = search.read_with(cx, |picker, _| picker.delegate.rows.clone());
    assert!(rows.contains(&Row::File(0)));
    assert!(rows.contains(&Row::Action(0)));
    assert!(rows.contains(&Row::Symbol(0)));
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("ezzzz", window, cx)
    });
    search.read_with(cx, |picker, _| assert_eq!(picker.delegate.rows, rows));
    cx.run_until_parked();
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_opened_example(&workspace, cx);
}

#[gpui::test]
async fn types_rechecks_replacements_with_the_same_symbol_count(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|params, _| async move {
        let result = match params.query.as_str() {
            "e" => symbol("Example", lsp::SymbolKind::STRUCT),
            "ex" => symbol("execute", lsp::SymbolKind::FUNCTION),
            query => panic!("unexpected symbol query: {query}"),
        };
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![result])))
    });
    cx.dispatch_action(Toggle);
    let search = picker(&workspace, cx);
    for (keys, count) in [
        ("tab e", 1),
        ("x", 0),
        ("tab tab", 1),
        ("backspace backspace", 0),
    ] {
        cx.simulate_keystrokes(keys);
        cx.executor().advance_clock(SYMBOL_DELAY);
        cx.run_until_parked();
        assert_eq!(
            search.read_with(cx, |picker, _| picker.delegate.match_count()),
            count,
            "after {keys}"
        );
    }
}

#[gpui::test]
async fn secondary_confirm_splits_and_toggle_closes(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    cx.dispatch_action(Toggle);
    let search = picker(&workspace, cx).downgrade();
    cx.dispatch_action(Toggle);
    assert!(search.upgrade().is_none());
    cx.dispatch_action(Toggle);
    picker(&workspace, cx).update_in(cx, |picker, window, cx| {
        picker.set_query("example4.txt", window, cx)
    });
    cx.run_until_parked();
    // Until the replacement arrives, the selected row still points to example4.
    picker(&workspace, cx).update_in(cx, |picker, window, cx| {
        picker.set_query("example5.txt", window, cx)
    });
    cx.dispatch_action(menu::SecondaryConfirm);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none());
        assert_eq!(workspace.panes().len(), 2);
        let editor = workspace
            .active_item_as::<Editor>(cx)
            .expect("split editor");
        assert_eq!(editor.read(cx).text(cx), "four");
    });
}

#[gpui::test]
async fn early_confirm_waits_for_the_first_file_match(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    // Dispatch without pumping the executor, so history is still pending at Enter.
    cx.update(|window, cx| window.dispatch_action(Box::new(Toggle), cx));
    let picker = picker(&workspace, cx);
    picker.update_in(cx, |picker, window, cx| {
        picker.set_query("example3.txt", window, cx)
    });
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        0
    );
    cx.dispatch_action(menu::Confirm);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none());
        let editor = workspace.active_item_as::<Editor>(cx).expect("file opened");
        assert_eq!(editor.read(cx).text(cx), "three");
    });
}

#[gpui::test]
async fn replacing_the_query_cancels_early_confirm(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    cx.update(|window, cx| window.dispatch_action(Box::new(Toggle), cx));
    let search = picker(&workspace, cx);
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("example1.txt", window, cx);
    });
    cx.update(|window, cx| window.dispatch_action(Box::new(menu::Confirm), cx));
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("example2.txt", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(picker(&workspace, cx), search);
}

#[gpui::test]
async fn confirm_original_editor_action_while_symbols_are_pending(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    let (sender, mut requests) = mpsc::unbounded();
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(move |_, _| {
        sender.unbounded_send(()).expect("record request");
        futures::future::pending()
    });
    let editor = workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).expect("editor")
    });
    let invoked = Rc::new(Cell::new(0));
    let _subscription = editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        cx.notify();
        let invoked = invoked.clone();
        editor.register_action(move |_: &command_palette::RemoveSelected, _, _| {
            invoked.set(invoked.get() + 1)
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(window.is_action_available(&command_palette::RemoveSelected, cx))
    });
    cx.dispatch_action(Toggle);
    cx.update(|window, cx| {
        assert!(!window.is_action_available(&command_palette::RemoveSelected, cx))
    });
    let search = picker(&workspace, cx);
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("command palette: remove selected", window, cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok());
    cx.dispatch_action(menu::Confirm);
    assert_eq!(invoked.get(), 1);
    cx.update(|window, cx| assert!(editor.focus_handle(cx).is_focused(window)));
}

#[gpui::test]
async fn actions_count_toward_palette_usage_but_not_query_history(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    let editor = workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).expect("editor")
    });
    cx.dispatch_action(Toggle);
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_input("editor: delete");
    cx.simulate_keystrokes("enter");
    assert!(editor.read_with(cx, |editor, cx| editor.text(cx).starts_with("n main")));

    let (sender, mut palettes) = mpsc::unbounded();
    let _subscription = cx.update(|_, cx| {
        cx.observe_new(move |_: &mut Picker<CommandPaletteDelegate>, _, cx| {
            sender.unbounded_send(cx.entity()).expect("record palette");
        })
    });
    workspace.update_in(cx, |workspace, window, cx| {
        command_palette::CommandPalette::toggle(workspace, "", window, cx)
    });
    cx.simulate_keystrokes("up");
    let palette = palettes.try_recv().expect("standalone palette");
    assert_eq!(palette.read_with(cx, |picker, cx| picker.query(cx)), "");

    // The invocation still ranks Delete first in a fresh palette.
    cx.simulate_keystrokes("escape");
    workspace.update_in(cx, |workspace, window, cx| {
        command_palette::CommandPalette::toggle(workspace, "", window, cx)
    });
    cx.simulate_keystrokes("enter");
    assert!(editor.read_with(cx, |editor, cx| editor.text(cx).starts_with(" main")));
}

#[gpui::test]
async fn unmatched_query_never_creates_a_file(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async { Ok(None) });
    cx.dispatch_action(Toggle);
    let search = picker(&workspace, cx);
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("zzzzzzz.txt", window, cx)
    });
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(picker(&workspace, cx), search);
}

#[gpui::test]
async fn losing_the_selected_row_scrolls_back_to_the_first(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().clone()
    });
    for (directory, count) in [("kept", 50), ("removed", 30)] {
        let files = (0..count)
            .map(|index| (format!("item{index}.txt"), json!("")))
            .collect::<serde_json::Map<_, _>>();
        fs.as_fake()
            .insert_tree(
                Path::new(path!("/root")).join(directory),
                serde_json::Value::Object(files),
            )
            .await;
    }
    cx.run_until_parked();
    cx.dispatch_action(Toggle);
    cx.simulate_keystrokes("tab tab i t e m");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    let search = picker(&workspace, cx);
    search.update_in(cx, |picker, window, cx| {
        assert_eq!(picker.delegate.match_count(), 80);
        picker.set_selected_index(79, None, true, window, cx);
    });
    cx.run_until_parked();
    assert!(search.read_with(cx, |picker, _| picker.logical_scroll_top_index()) > 0);

    for index in 0..30 {
        let file = Path::new(path!("/root/removed")).join(format!("item{index}.txt"));
        fs.remove_file(&file, Default::default())
            .await
            .expect("remove file");
    }
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    search.read_with(cx, |picker, _| {
        assert_eq!(picker.delegate.match_count(), 50);
        assert_eq!(picker.delegate.selected_index(), 0);
        assert_eq!(picker.logical_scroll_top_index(), 0);
    });
}

#[gpui::test]
async fn jetbrains_keeps_double_shift_for_the_command_palette(cx: &mut TestAppContext) {
    let (workspace, _server, cx) = setup(cx).await;
    cx.update(|_, cx| {
        let asset = if cfg!(target_os = "macos") {
            "keymaps/macos/jetbrains.json"
        } else {
            "keymaps/linux/jetbrains.json"
        };
        cx.bind_keys(
            KeymapFile::load_asset_allow_partial_failure(asset, cx).expect("JetBrains bindings"),
        );
    });
    cx.simulate_keystrokes("shift shift");
    workspace.read_with(cx, |workspace, cx| {
        assert!(
            workspace
                .active_modal::<command_palette::CommandPalette>(cx)
                .is_some()
        );
    });
}
