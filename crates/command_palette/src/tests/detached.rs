use super::*;

#[gpui::test]
async fn confirm_dispatches_to_original_editor(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let editor = cx.new_window_entity(Editor::single_line);
    let focus = cx.read(|cx| editor.focus_handle(cx));
    let delegate = CommandPaletteDelegate::for_focused(workspace.downgrade(), focus);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
    });
    cx.simulate_input("abc");

    let picker = cx.new_window_entity(|window, cx| Picker::uniform_list(delegate, window, cx));
    picker.update_in(cx, |picker, window, cx| {
        window.focus(&picker.focus_handle(cx), cx);
        assert!(!editor.focus_handle(cx).is_focused(window));
        picker.update_matches("editor: backspace".into(), window, cx);
    });
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        picker.delegate.confirm(false, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(editor.read_with(cx, |editor, cx| editor.text(cx)), "ab");
}
