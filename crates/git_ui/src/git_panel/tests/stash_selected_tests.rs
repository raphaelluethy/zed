use super::*;
use stash_selected::StashSelected;
use workspace::notifications::simple_message_notification::MessageNotification;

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
                let panel = settings.git_panel.get_or_insert_default();
                panel.tree_view = Some(true);
                panel.group_by = Some(GitPanelGroupBy::None);
            })
        });
    });
    let (fs, project, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({
            ".git": {},
            "src": {
                "a.rs": "a",
                "nested": {"new.rs": "new", "later.rs": "later"},
                "stale.rs": "clean",
            },
            "other.rs": "keep",
        }),
        &[],
    )
    .await;
    let modified = StatusCode::Modified.worktree();
    let set_changes = |extra| {
        fs.set_status_for_repo(
            path!("/project/.git").as_ref(),
            &[
                ("src/a.rs", modified),
                ("src/nested/new.rs", FileStatus::Untracked),
                (extra, modified),
                ("other.rs", modified),
            ],
        );
    };
    set_changes("src/stale.rs");
    settle_git_panel(&project, &panel, &mut cx).await;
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
    set_changes("src/nested/later.rs");
    settle_git_panel(&project, &panel, &mut cx).await;
    cx.dispatch_action(menu::Confirm);
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        let [(paths, None)] = state.stash_paths_calls.as_slice() else {
            panic!("expected one stash without a message");
        };
        let mut paths = paths.clone();
        paths.sort();
        assert_eq!(
            paths,
            [repo_path("src/a.rs"), repo_path("src/nested/new.rs")]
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
    assert_stash_refused(
        &fs,
        &workspace,
        &panel,
        "Cannot stash selection: Git could interpret \"[ab].txt\" as a pattern that matches other files.",
        &mut cx,
    );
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
    panel.update(&mut cx, |panel, _| {
        mark_file(panel, "other");
        panel.selected_entry = entry_index_for_repo_path(panel, &repo_path("other"));
    });
    assert_stash_refused(
        &fs,
        &workspace,
        &panel,
        "Resolve and stage all merge conflicts before stashing files.",
        &mut cx,
    );
}

fn assert_stash_refused(
    fs: &FakeFs,
    workspace: &Entity<Workspace>,
    panel: &Entity<GitPanel>,
    expected_message: &str,
    cx: &mut VisualTestContext,
) {
    mount_git_panel(workspace, panel, cx);
    panel.update_in(cx, |panel, window, cx| {
        panel.list_focus_handle.focus(window, cx)
    });
    cx.dispatch_action(StashSelected);
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<StashMessageModal>(cx).is_none());
        let notification = workspace
            .notification_views()
            .into_iter()
            .find_map(|view| view.downcast::<MessageNotification>().ok())
            .expect("stash error notification");
        assert_eq!(
            notification
                .read(cx)
                .copied_text()
                .map(SharedString::as_ref),
            Some(expected_message)
        );
    });
    assert_no_stash(fs);
}

fn assert_no_stash(fs: &FakeFs) {
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert!(state.stash_paths_calls.is_empty());
    })
    .expect("the fake repository should exist");
}

fn focus_marked_file(panel: &Entity<GitPanel>, cx: &mut VisualTestContext) {
    panel.update_in(cx, |panel, window, cx| {
        mark_file(panel, "a");
        panel.selected_entry = entry_index_for_repo_path(panel, &repo_path("a"));
        panel.list_focus_handle.focus(window, cx);
        cx.notify();
    });
    draw_panel_frames(cx);
    assert!(cx.update(|window, cx| window.is_action_available(&StashSelected, cx)));
}

#[gpui::test]
async fn test_cancelled_selection_does_not_limit_stash_all(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "a": "changed", "b": "other"}),
        &[("a", StatusCode::Modified), ("b", StatusCode::Modified)],
    )
    .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    focus_marked_file(&panel, &mut cx);
    cx.dispatch_action(StashSelected);
    assert!(workspace.read_with(&cx, |workspace, cx| {
        workspace.active_modal::<StashMessageModal>(cx).is_some()
    }));
    cx.dispatch_action(menu::Cancel);
    cx.dispatch_action(StashAll);
    cx.dispatch_action(menu::Confirm);
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert_eq!(
            state.stash_paths_calls,
            [(vec![repo_path("a"), repo_path("b")], None)]
        );
    })
    .expect("the fake repository should exist");
}

#[gpui::test]
async fn test_stash_selected_rechecks_status_on_confirm(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| workspace::init(workspace::AppState::test(cx), cx));
    let (fs, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "a": "changed", "b": "keep"}), &[])
            .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    let modified = StatusCode::Modified.worktree();
    let conflict = FileStatus::Unmerged(UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    });
    for (changes, expected_message) in [
        (
            vec![("a", modified), ("b", conflict)],
            "Resolve and stage all merge conflicts before stashing files.",
        ),
        (
            vec![("b", modified)],
            "The selected files have no changes to stash.",
        ),
    ] {
        fs.set_status_for_repo(path!("/project/.git").as_ref(), &[("a", modified)]);
        settle_git_panel(&project, &panel, &mut cx).await;
        focus_marked_file(&panel, &mut cx);
        cx.dispatch_action(StashSelected);
        fs.set_status_for_repo(path!("/project/.git").as_ref(), &changes);
        settle_git_panel(&project, &panel, &mut cx).await;
        assert_confirmation_refused(&fs, &workspace, expected_message, &mut cx);
    }
    cx.update(|window, _| window.remove_window());
}

fn assert_confirmation_refused(
    fs: &FakeFs,
    workspace: &Entity<Workspace>,
    expected_message: &str,
    cx: &mut VisualTestContext,
) {
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<StashMessageModal>(cx).is_some()
    }));
    cx.dispatch_action(menu::Confirm);
    assert_no_stash(fs);
    cx.dispatch_action(zed_actions::toast::RunAction);
    workspace.read_with(cx, |workspace, cx| {
        let log = workspace
            .active_item_as::<Editor>(cx)
            .expect("View Log should open an editor");
        assert_eq!(log.read(cx).text(cx), expected_message);
    });
}

#[gpui::test]
async fn test_stash_selected_rejects_repository_switch(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| workspace::init(workspace::AppState::test(cx), cx));
    let (fs, project, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "a": "changed"}),
        &[("a", StatusCode::Modified)],
    )
    .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    focus_marked_file(&panel, &mut cx);
    cx.dispatch_action(StashSelected);
    fs.insert_tree(path!("/other"), json!({".git": {}, "a": "other"}))
        .await;
    fs.set_status_for_repo(
        path!("/other/.git").as_ref(),
        &[("a", StatusCode::Modified.worktree())],
    );
    project
        .update(&mut cx, |project, cx| {
            project.create_worktree(path!("/other"), true, cx)
        })
        .await
        .expect("second worktree");
    cx.run_until_parked();
    let other = project.read_with(&cx, |project, cx| {
        project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .find(|repo| {
                repo.read(cx).work_directory_abs_path.as_ref() == Path::new(path!("/other"))
            })
            .expect("second repository")
            .clone()
    });
    other.update(&mut cx, |repository, cx| {
        repository.set_as_active_repository(cx)
    });
    settle_git_panel(&project, &panel, &mut cx).await;
    assert_eq!(
        panel.read_with(&cx, |panel, _| panel.active_repository().cloned()),
        Some(other)
    );
    assert_confirmation_refused(
        &fs,
        &workspace,
        "The active repository changed. Select the files again.",
        &mut cx,
    );
    fs.with_git_state(path!("/other/.git").as_ref(), false, |state| {
        assert!(state.stash_paths_calls.is_empty());
    })
    .expect("the second fake repository should exist");
    cx.update(|window, _| window.remove_window());
}

#[gpui::test]
async fn test_stash_selected_requires_active_marks_and_writable_changes(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "a": "changed", "b": "other"}),
        &[("a", StatusCode::Modified), ("b", StatusCode::Modified)],
    )
    .await;
    mount_git_panel(&workspace, &panel, &mut cx);
    cx.simulate_accessibility_activation();
    focus_marked_file(&panel, &mut cx);
    cx.dispatch_action(menu::SelectNext);
    draw_panel_frames(&mut cx);
    assert!(panel.read_with(&cx, |panel, _| panel.has_marks()));
    assert!(!cx.update(|window, cx| window.is_action_available(&StashSelected, cx)));
    cx.dispatch_action(menu::SelectPrevious);
    assert!(cx.update(|window, cx| window.is_action_available(&StashSelected, cx)));
    cx.dispatch_action(ActivateHistoryTab);
    draw_panel_frames(&mut cx);
    assert_eq!(
        panel.read_with(&cx, |panel, _| panel.active_tab),
        GitPanelTab::History
    );
    assert!(!cx.update(|window, cx| window.is_action_available(&StashSelected, cx)));
    let history_menu = capture_first_menu_frame(&mut cx, |window, cx| {
        panel.update(cx, |panel, cx| {
            let commit = CommitHistoryEntry {
                sha: Oid::from_bytes(&[1; 20]).expect("valid commit ID"),
                tag_names: Vec::new(),
            };
            panel.set_commit_history(CommitHistory::Loaded(Rc::from([commit])), cx);
            panel.deploy_history_context_menu(gpui::point(px(0.), px(0.)), 0, window, cx);
        });
    });
    assert!(history_menu.contains("Copy SHA"));
    assert!(!history_menu.contains("Stash Selected Files"));
    cx.dispatch_action(menu::Cancel);
    cx.dispatch_action(ActivateChangesTab);
    focus_marked_file(&panel, &mut cx);
    project.update(&mut cx, |project, cx| {
        project.mark_as_collab_for_testing();
        project.set_role(client::proto::ChannelRole::Guest, cx);
        assert!(project.is_read_only(cx));
    });
    panel.update(&mut cx, |_, cx| cx.notify());
    draw_panel_frames(&mut cx);
    assert!(!cx.update(|window, cx| window.is_action_available(&StashSelected, cx)));
    let menu = capture_first_menu_frame(&mut cx, |window, cx| {
        panel.update(cx, |panel, cx| {
            let index = entry_index_for_repo_path(panel, &repo_path("a")).expect("marked row");
            panel.deploy_entry_context_menu(gpui::point(px(0.), px(0.)), index, window, cx);
        });
    });
    assert!(menu.contains("Stage File"));
    assert!(!menu.contains("Stash Selected Files"));
}
