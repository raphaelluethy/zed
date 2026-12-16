use super::*;
use crate::file_finder_tests::init_test;
use gpui::{TestAppContext, VisualTestContext};
use project::{FS_WATCH_LATENCY, RemoveOptions};
use serde_json::json;
use util::path;
use workspace::{CloseActiveItem, MultiWorkspace, OpenOptions};

fn detached_picker(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (Entity<Picker<FileFinderDelegate>>, gpui::Subscription) {
    workspace.update_in(cx, |workspace, window, cx| {
        let delegate = FileFinderDelegate::new_detached(workspace, cx);
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        let subscription = window.subscribe(workspace.project(), cx, {
            let picker = picker.clone();
            move |_, event, window, cx| {
                FileFinderDelegate::handle_project_event(&picker, event, window, cx);
            }
        });
        (picker, subscription)
    })
}

#[gpui::test]
async fn empty_query_loads_history_and_prunes_deleted_files(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({"recent.rs": "", "other.rs": ""}))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let path = Path::new(path!("/root/recent.rs"));
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(path.to_owned(), OpenOptions::default(), window, cx)
        })
        .await
        .expect("open recent file");
    cx.dispatch_action(CloseActiveItem {
        save_intent: None,
        close_pinned: false,
    });
    cx.run_until_parked();

    let cancelled = detached_picker(&workspace, cx).0.downgrade();
    cx.run_until_parked();
    assert!(cancelled.upgrade().is_none());

    let (picker, _subscription) = detached_picker(&workspace, cx);
    cx.run_until_parked();
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        1
    );
    app_state
        .fs
        .remove_file(path, RemoveOptions::default())
        .await
        .expect("delete recent file");
    cx.executor()
        .advance_clock(FS_WATCH_LATENCY + WORKTREE_UPDATE_REFRESH_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        0
    );
}

#[gpui::test]
async fn worktree_update_during_history_load_does_not_delay_first_search(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({"target.rs": ""}))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (root, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let picker = workspace.update_in(cx, |workspace, window, cx| {
        let delegate = FileFinderDelegate::new_detached(workspace, cx);
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        assert!(picker.read(cx).delegate.is_updating_matches());
        let worktree = project
            .read(cx)
            .worktrees(cx)
            .next()
            .expect("root worktree");
        let event =
            project::Event::WorktreeUpdatedEntries(worktree.read(cx).id(), Default::default());
        FileFinderDelegate::handle_project_event(&picker, &event, window, cx);
        picker.update(cx, |picker, cx| picker.set_query("target.rs", window, cx));
        picker
    });
    cx.run_until_parked();
    picker.read_with(cx, |picker, _| {
        assert!(!picker.delegate.is_updating_matches());
        assert_eq!(picker.delegate.match_count(), 1);
    });
}

#[gpui::test]
async fn confirm_opens_file_after_worktree_refresh(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let fs = app_state.fs.as_fake();
    fs.insert_tree(path!("/root"), json!({"other.rs": ""}))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let (picker, _subscription) = detached_picker(&workspace, cx);
    picker.update_in(cx, |picker, window, cx| picker.set_query("tgt", window, cx));
    cx.run_until_parked();
    let initial_count = picker.read_with(cx, |picker, _| picker.delegate.match_count());
    assert_eq!(initial_count, 1);
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.existing_match_count()),
        0
    );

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
        assert_eq!(picker.delegate.existing_match_count(), 1);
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
