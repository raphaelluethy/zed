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
use std::{cell::Cell, rc::Rc};
use util::path;
use workspace::{AppState, MultiWorkspace, OpenOptions};

async fn setup(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    lsp::FakeLanguageServer,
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
                "example1.txt": "one", "example2.txt": "two", "example3.txt": "three",
                "example4.txt": "four", "example5.txt": "five", "example6.txt": "six"
            }),
        )
        .await;
    let project = Project::test(state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(language::rust_lang());
    let mut servers = languages.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            capabilities: lsp::ServerCapabilities {
                workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            ..Default::default()
        },
    );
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
    (workspace, server, cx)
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
            for (index, row) in group.iter().skip(1).take(5).enumerate() {
                assert_eq!(
                    *row,
                    match tab {
                        Tab::Files => Row::File(index),
                        Tab::Symbols => Row::Symbol(index),
                        _ => Row::Action(index),
                    }
                );
            }
        }
        assert_eq!(
            rows.get(6),
            Some(&Row::More(Tab::Files, "Show all 6 files".into()))
        );
        assert_eq!(
            rows.get(13),
            Some(&Row::More(Tab::Symbols, "Show all 7 symbols".into()))
        );
    });
    cx.simulate_keystrokes("down down down down down enter");
    picker.read_with(cx, |picker, cx| {
        assert_eq!(picker.delegate.tab, Tab::Files);
        assert_eq!(picker.delegate.match_count(), 6);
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
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        1
    );
    cx.simulate_keystrokes("enter");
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
    let (workspace, server, cx) = setup(cx).await;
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
    cx.dispatch_action(workspace::ReopenLastPicker);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none())
    });
    assert!(requests.try_recv().is_err());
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
    cx.simulate_keystrokes("x backspace");
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    search.update_in(cx, |picker, window, cx| {
        picker.set_query("ezzzz", window, cx)
    });
    search.read_with(cx, |picker, _| assert_eq!(picker.delegate.rows, rows));
    cx.run_until_parked();
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    search.update_in(cx, |picker, window, cx| {
        let selected = picker.delegate.selected_index();
        assert_eq!(picker.delegate.row(selected), Some(Row::Symbol(0)));
        assert!(
            picker
                .delegate
                .render_match(selected, true, window, cx)
                .is_some()
        );
    });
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
async fn empty_list_confirms_the_first_symbol_after_debounce(cx: &mut TestAppContext) {
    let (workspace, server, cx) = setup(cx).await;
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![symbol(
            "Example",
            lsp::SymbolKind::STRUCT,
        )])))
    });
    cx.dispatch_action(Toggle);
    cx.simulate_keystrokes("tab e enter");
    picker(&workspace, cx).read_with(cx, |picker, _| {
        assert_eq!(picker.delegate.tab, Tab::Types);
        assert_eq!(picker.delegate.match_count(), 0);
    });
    cx.executor().advance_clock(SYMBOL_DELAY);
    cx.run_until_parked();
    assert_opened_example(&workspace, cx);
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
    cx.simulate_keystrokes("enter");
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<SearchEverywhere>(cx).is_none());
        let editor = workspace.active_item_as::<Editor>(cx).expect("file opened");
        assert_eq!(editor.read(cx).text(cx), "two");
    });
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
    search.read_with(cx, |picker, _| {
        assert_eq!(
            picker.delegate.row(picker.delegate.selected_index()),
            Some(Row::Action(0))
        );
    });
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
    for tab in [Tab::All, Tab::Files] {
        if tab == Tab::Files {
            cx.simulate_keystrokes("tab tab");
        }
        search.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.tab, tab);
            assert_eq!(picker.delegate.match_count(), 0);
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(picker(&workspace, cx), search);
    }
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
