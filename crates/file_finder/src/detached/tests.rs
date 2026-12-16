use super::*;
use crate::file_finder_tests::init_test;
use gpui::TestAppContext;
use project::FS_WATCH_LATENCY;
use serde_json::json;
use util::path;
use workspace::MultiWorkspace;

#[gpui::test]
async fn confirm_opens_file_after_worktree_refresh(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let fs = app_state.fs.as_fake();
    fs.insert_tree(path!("/root"), json!({"other.rs": ""}))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (root, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let picker = workspace.update_in(cx, |workspace, window, cx| {
        let delegate = FileFinderDelegate::new_detached(workspace, cx);
        cx.new(|cx| Picker::uniform_list(delegate, window, cx))
    });
    let _subscription = cx.update(|window, cx| {
        let picker = picker.clone();
        window.subscribe(&project, cx, move |_, event, window, cx| {
            FileFinderDelegate::handle_project_event(&picker, event, window, cx);
        })
    });
    picker.update_in(cx, |picker, window, cx| picker.set_query("tgt", window, cx));
    cx.run_until_parked();
    let initial_count = picker.read_with(cx, |picker, _| picker.delegate.match_count());

    fs.insert_file(path!("/root/target.rs"), b"new file".to_vec())
        .await;
    cx.executor().advance_clock(FS_WATCH_LATENCY);
    cx.run_until_parked();
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        initial_count
    );
    cx.executor()
        .advance_clock(WORKTREE_UPDATE_REFRESH_DEBOUNCE);
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        assert_eq!(picker.delegate.match_count(), initial_count + 1);
        picker.delegate.confirm(false, window, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        let editor = workspace
            .active_item_as::<Editor>(cx)
            .expect("confirm opens an editor");
        assert_eq!(editor.read(cx).text(cx), "new file");
    });
}
