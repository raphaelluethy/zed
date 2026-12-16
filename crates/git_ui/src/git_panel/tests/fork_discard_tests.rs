use super::*;
use util::test::TempTree;

fn enable_backup(cx: &mut App) {
    SettingsStore::update_global(cx, |store, cx| {
        store.update_user_settings(cx, |settings| {
            settings
                .git_panel
                .get_or_insert_default()
                .stash_before_discard = Some(true);
        });
    });
}

#[gpui::test]
async fn bulk_trash_requires_confirmation_and_offers_undo(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        workspace::init(workspace::AppState::test(cx), cx);
        editor::init(cx);
        language_model::init(cx);
        crate::init(cx);
        assert!(!GitPanelSettings::get_global(cx).stash_before_discard);
        enable_backup(cx);
    });
    let tree = TempTree::new(json!({".git": {}, "first": "one", "second": "two"}));
    let root = tree.path();
    let project = Project::test(
        fs::RealFs::new(Some("git".into()), cx.executor()),
        [root],
        cx,
    )
    .await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
    let panel = workspace.update_in(cx, GitPanel::new);
    mount_git_panel(&workspace, &panel, cx);
    await_git_panel_entries(&panel, cx).await;
    for answer in ["Cancel", "Trash"] {
        panel.update_in(cx, |panel, window, cx| {
            panel.clean_all(&TrashUntrackedFiles, window, cx);
        });
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        cx.run_until_parked();
        assert_eq!(root.join("first").exists(), answer == "Cancel");
        assert_eq!(root.join("second").exists(), answer == "Cancel");
    }
    cx.dispatch_action(zed_actions::toast::RunAction);
    cx.run_until_parked();
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    assert_eq!(
        std::fs::read(root.join("first")).expect("restored first"),
        b"one"
    );
    assert_eq!(
        std::fs::read(root.join("second")).expect("restored second"),
        b"two"
    );
    let repository = project.read_with(&*cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    repository
        .update(cx, |repository, cx| {
            repository.run_recorded(
                project::git_store::fork_undo::RecordedOperation::Discard(
                    git::repository::DiscardPaths {
                        untracked: vec![repo_path("first")],
                        ..Default::default()
                    },
                ),
                cx,
            )
        })
        .await
        .expect("discard job")
        .expect("discard");
    std::fs::write(root.join("first"), "later").expect("new file");
    cx.dispatch_action(crate::undo::Undo);
    cx.run_until_parked();
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    cx.run_until_parked();
    cx.dispatch_action(zed_actions::toast::RunAction);
    cx.run_until_parked();
    let error = repository
        .update(cx, |repository, cx| repository.undo(None, cx))
        .await
        .expect("undo job")
        .expect_err("dropped");
    assert!(error.to_string().contains("Nothing to undo"), "{error:#}");
    assert_eq!(std::fs::read(root.join("first")).expect("later"), b"later");
    let refs = util::command::new_command("git")
        .current_dir(root)
        .args(["for-each-ref", "refs/zed/discard"])
        .output()
        .await
        .expect("list refs");
    assert_eq!(String::from_utf8_lossy(&refs.stdout).lines().count(), 1);
}

#[gpui::test]
async fn conflicted_selection_stops_before_confirmation(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(enable_backup);
    let (fs, panel, mut cx) =
        setup_git_panel_with_index_contents(cx, &[], &[], json!({".git": {}, "conflict": "local"}))
            .await;
    let status = FileStatus::Unmerged(UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    });
    panel.update_in(&mut cx, |panel, window, cx| {
        let entry = GitStatusEntry {
            repo_path: repo_path("conflict"),
            status,
            staging: status.staging(),
            diff_stat: None,
        };
        panel.revert_entries(
            vec![DiscardTarget::new(entry, DiscardScope::All)],
            false,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(worktree_and_index(&fs, "conflict").await.0, "local");
}

#[gpui::test]
async fn backup_failure_never_falls_back_to_discard(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(enable_backup);
    let (fs, panel, mut cx) = setup_git_panel_with_index_contents(
        cx,
        &[],
        &[("partial", "staged")],
        json!({".git": {}, "partial": "unstaged"}),
    )
    .await;
    discard_row(&panel, "partial", Section::Staged, &mut cx);
    let (message, detail) = cx.pending_prompt().expect("backup error");
    assert_eq!(message, "Failed to discard changes");
    assert!(detail.contains("real Git repository"));
    assert_eq!(
        worktree_and_index(&fs, "partial").await,
        ("unstaged".into(), Some("staged".into()))
    );
}

#[gpui::test]
async fn discard_rechecks_unsaved_edits_after_confirmation(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(enable_backup);
    let (fs, panel, mut cx) = setup_git_panel_with_index_contents(
        cx,
        &[],
        &[],
        json!({".git": {}, "first": "one", "second": "two"}),
    )
    .await;
    let project = panel.read_with(&cx, |panel, _| panel.project.clone());
    let buffer = project
        .update(&mut cx, |project, cx| {
            let worktree = project
                .worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id();
            project.open_buffer((worktree, rel_path("second")), cx)
        })
        .await
        .expect("open buffer");
    let trash = |cx: &mut VisualTestContext| {
        panel.update_in(cx, |panel, window, cx| {
            panel.clean_all(&TrashUntrackedFiles, window, cx);
        });
    };
    trash(&mut cx);
    buffer.update(&mut cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved")], None, cx);
    });
    cx.simulate_prompt_answer("Trash");
    cx.run_until_parked();
    let (_, detail) = cx.pending_prompt().expect("unsaved edits");
    assert!(detail.contains("Save changes") && detail.contains("second"));
    cx.simulate_prompt_answer("OK");
    trash(&mut cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(worktree_and_index(&fs, "first").await.0, "one");
    assert_eq!(worktree_and_index(&fs, "second").await.0, "two");
}
