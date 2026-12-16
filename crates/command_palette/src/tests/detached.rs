use super::*;
use std::{cell::Cell, rc::Rc};

#[gpui::test]
async fn standalone_palette_shows_a_result_before_parking(cx: &mut TestAppContext) {
    let state = init_test(cx);
    let project = Project::test(state.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    cx.dispatch_action(workspace::NewFile);
    cx.update(|window, cx| window.dispatch_action(Box::new(Toggle), cx));
    workspace.read_with(cx, |workspace, cx| {
        let palette = workspace
            .active_modal::<CommandPalette>(cx)
            .expect("palette open");
        let picker = palette.read(cx).picker.read(cx);
        assert!(picker.delegate.selected_command().is_some());
    });
}

#[gpui::test]
async fn confirm_dispatches_to_original_editor(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let editor = cx.new_window_entity(Editor::single_line);
    let invocations = Rc::new(Cell::new(0));
    let _subscription = editor.update(cx, |editor, _| {
        let invocations = invocations.clone();
        editor.register_action(move |_: &RemoveSelected, _, _| {
            invocations.set(invocations.get() + 1);
        })
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
    });
    cx.run_until_parked();

    let picker = workspace.update_in(cx, |workspace, window, cx| {
        assert!(window.is_action_available(&RemoveSelected, cx));
        let delegate = CommandPaletteDelegate::for_focused(
            cx.weak_entity(),
            editor.focus_handle(cx),
            window,
            cx,
        );
        window.focus(&workspace.focus_handle(cx), cx);
        assert!(!window.is_action_available(&RemoveSelected, cx));
        workspace.toggle_modal(window, cx, |window, cx| {
            Picker::uniform_list(delegate, window, cx)
        });
        workspace
            .active_modal::<Picker<CommandPaletteDelegate>>(cx)
            .expect("mounted picker")
    });
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        assert!(picker.focus_handle(cx).is_focused(window));
        assert!(!picker.delegate.is_updating_matches());
        assert!(picker.delegate.match_count() > 0);
        assert!(!window.is_action_available(&RemoveSelected, cx));
        picker.set_query("command palette: remove selected", window, cx);
    });
    assert!(picker.read_with(cx, |picker, _| picker.delegate.is_updating_matches()));
    cx.run_until_parked();
    assert!(!picker.read_with(cx, |picker, _| picker.delegate.is_updating_matches()));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(invocations.get(), 1);
}

#[gpui::test]
async fn detached_history_updates_without_blocking_open(cx: &mut TestAppContext) {
    let state = init_test(cx);
    let db = cx.update(|cx| {
        cx.set_global(db::AppDatabase::test_new());
        CommandPaletteDB::global(cx)
    });
    let name = "editor: backspace";
    db.write_command_invocation(name, "bcksp")
        .await
        .expect("seed usage");
    let project = Project::test(state.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    cx.dispatch_action(workspace::NewFile);
    let picker = cx.new_window_entity(|window, cx| {
        let focus = window.focused(cx).expect("editor focus");
        let delegate =
            CommandPaletteDelegate::for_focused(workspace.downgrade(), focus, window, cx);
        Picker::uniform_list(delegate, window, cx)
    });
    assert!(picker.read_with(cx, |picker, _| picker.delegate.is_updating_matches()));
    cx.run_until_parked();
    let removal = picker.update_in(cx, |picker, window, cx| {
        let command = picker.delegate.selected_command().expect("ranked action");
        assert_eq!(command.name, name);
        picker
            .delegate
            .remove_command_history(name.into(), window, cx)
    });
    removal.await;
    cx.run_until_parked();
    picker.read_with(cx, |picker, _| {
        let command = picker
            .delegate
            .selected_command()
            .expect("first alphabetical action");
        assert_ne!(command.name, name);
        assert!(command.usage.is_none());
    });
}
