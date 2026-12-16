use super::*;
use stash_selected::StashSelected;

#[gpui::test]
async fn test_stash_selected_files(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({
            ".git": {},
            "docs": {"notes.md": "draft"},
            "src": {"lib.rs": "changed", "other.rs": "keep"},
        }),
        &[
            ("docs/notes.md", StatusCode::Modified),
            ("src/lib.rs", StatusCode::Modified),
            ("src/other.rs", StatusCode::Modified),
        ],
    )
    .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    cx.simulate_accessibility_activation();
    draw_panel_frames(&mut cx);
    let open_menu = |window: &mut Window, cx: &mut App| {
        panel.update(cx, |panel, cx| {
            let index = entry_index_for_repo_path(panel, &repo_path("src/lib.rs"))
                .expect("lib.rs should have a row");
            panel.deploy_entry_context_menu(gpui::point(px(0.), px(0.)), index, window, cx);
        });
    };
    let unmarked = capture_first_menu_frame(&mut cx, open_menu);
    assert!(!unmarked.contains("Stash Selected Files"));
    cx.dispatch_action(menu::Cancel);

    panel.update(&mut cx, |panel, cx| {
        let index = entry_index_for_repo_path(panel, &repo_path("docs/notes.md"))
            .expect("notes.md should have a row");
        panel.toggle_mark(index, cx);
    });
    let marked = capture_first_menu_frame(&mut cx, open_menu);
    assert_menu_shortcut(&marked, "Stash Selected Files", None);
    draw_panel_frames(&mut cx);
    cx.dispatch_action(menu::SelectFirst);
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::Confirm);
    draw_panel_frames(&mut cx);
    cx.simulate_input("draft");
    panel.update(&mut cx, |panel, _| panel.clear_marks());
    cx.dispatch_action(menu::Confirm);

    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert_eq!(
            state.stash_paths_calls,
            [(
                vec![repo_path("docs/notes.md"), repo_path("src/lib.rs")],
                Some("draft".into())
            )]
        );
    })
    .expect("the fake repository should exist");
}

#[gpui::test]
async fn test_stash_selected_directory(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().tree_view = Some(true);
            })
        });
    });
    let (fs, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({
            ".git": {},
            "src": {"a.rs": "a", "b.rs": "b"},
            "other.rs": "keep",
        }),
        &[
            ("src/a.rs", StatusCode::Modified),
            ("src/b.rs", StatusCode::Modified),
            ("other.rs", StatusCode::Modified),
        ],
    )
    .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    panel.update_in(&mut cx, |panel, window, cx| {
        let index = directory_index_for_repo_path(panel, &repo_path("src"))
            .expect("src should have a directory row");
        mark_file(panel, "src/a.rs");
        panel.toggle_mark(index, cx);
        panel.collapse_selected_entry(&CollapseSelectedEntry, window, cx);
        panel.list_focus_handle.focus(window, cx);
    });
    draw_panel_frames(&mut cx);
    cx.dispatch_action(StashSelected);
    cx.dispatch_action(menu::Confirm);
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert_eq!(
            state.stash_paths_calls,
            [(vec![repo_path("src/a.rs"), repo_path("src/b.rs")], None)]
        );
    })
    .expect("the fake repository should exist");
}

#[gpui::test]
async fn test_stash_selected_refuses_pathspec_magic(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "[ab].txt": "pattern", "a.txt": "keep", "safe": "safe"}),
        &[
            ("[ab].txt", StatusCode::Modified),
            ("a.txt", StatusCode::Modified),
            ("safe", StatusCode::Modified),
        ],
    )
    .await;
    panel.update(&mut cx, |panel, _| {
        mark_file(panel, "safe");
        mark_file(panel, "[ab].txt");
    });
    assert_stash_refused(&fs, &workspace, &panel, &mut cx);
}

#[gpui::test]
async fn test_stash_selected_refuses_unmarked_conflicts(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, project, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "conflict": "unmerged", "other": "changed"}),
        &[],
    )
    .await;
    let conflict = FileStatus::Unmerged(UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    });
    fs.set_status_for_repo(
        path!("/project/.git").as_ref(),
        &[
            ("conflict", conflict),
            ("other", StatusCode::Modified.worktree()),
        ],
    );
    settle_git_panel(&project, &panel, &mut cx).await;
    panel.update(&mut cx, |panel, _| mark_file(panel, "other"));
    assert_stash_refused(&fs, &workspace, &panel, &mut cx);
}

fn assert_stash_refused(
    fs: &FakeFs,
    workspace: &Entity<Workspace>,
    panel: &Entity<GitPanel>,
    cx: &mut VisualTestContext,
) {
    mount_git_panel(workspace, panel, cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.list_focus_handle.focus(window, cx)
    });
    cx.dispatch_action(StashSelected);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.has_notification(&NotificationId::unique::<StashSelected>()));
        assert!(workspace.active_modal::<StashMessageModal>(cx).is_none());
    });
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert!(state.stash_paths_calls.is_empty());
    })
    .expect("the fake repository should exist");
}
