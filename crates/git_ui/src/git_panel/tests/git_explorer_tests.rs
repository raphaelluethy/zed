use super::*;
use crate::git_graph::{CopyCommitSha, GitGraph};
use git::stash::StashEntry;
use git_explorer::{ActivateExplorerTab, GitExplorer};

fn branch(reference: &str) -> Branch {
    Branch {
        ref_name: reference.into(),
        is_head: false,
        upstream: None,
        most_recent_commit: None,
    }
}

fn open_explorer(
    workspace: &Entity<Workspace>,
    panel: &Entity<GitPanel>,
    cx: &mut VisualTestContext,
) -> Entity<GitExplorer> {
    mount_git_panel(workspace, panel, cx);
    panel.update_in(cx, |panel, window, cx| {
        assert!(panel.explorer.is_none());
        panel.set_active_tab(GitPanelTab::History, window, cx);
        assert!(panel.explorer.is_none());
    });
    draw_panel_frames(cx);
    cx.dispatch_action(ActivateExplorerTab);
    draw_panel_frames(cx);
    panel
        .read_with(cx, |panel, _| panel.explorer.clone())
        .expect("the tab should create an explorer")
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).expect("row should be visible");
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw_panel_frames(cx);
}

#[gpui::test]
async fn explorer_actions_leave_hidden_changes_alone(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "a.txt": "changed"}),
        &[("a.txt", StatusCode::Modified)],
    )
    .await;
    let cx = &mut cx;
    cx.update(|_, cx| load_default_and_vim_keymaps(cx));
    let explorer = open_explorer(&workspace, &panel, cx);
    cx.dispatch_action(FocusChanges);
    cx.update(|window, cx| {
        assert!(explorer.focus_handle(cx).is_focused(window));
        assert_eq!(panel.read(cx).effective_file_rows().len(), 1);
    });
    let diffs = |cx: &VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<SoloDiffView>(cx).count()
        })
    };
    cx.dispatch_action(menu::SecondaryConfirm);
    draw_panel_frames(cx);
    assert_eq!(diffs(cx), 0);
    cx.dispatch_action(Deploy::find());
    cx.simulate_keystrokes("a space b");
    assert_eq!(
        explorer.read_with(cx, |explorer, cx| explorer
            .filter_for_test()
            .read(cx)
            .text(cx)),
        "a b"
    );
    cx.dispatch_action(menu::SecondaryConfirm);
    cx.dispatch_action(git::ToggleStaged);
    cx.dispatch_action(CopyRelativePath);
    draw_panel_frames(cx);
    assert_eq!(diffs(cx), 0);
    assert!(cx.read_from_clipboard().is_none());
    assert_eq!(
        panel.read_with(cx, |panel, _| panel
            .effective_status_entries()
            .first()
            .map(|entry| entry.staging)),
        Some(StageStatus::Unstaged)
    );
    cx.dispatch_action(ActivateChangesTab);
    draw_panel_frames(cx);
    cx.dispatch_action(menu::SecondaryConfirm);
    draw_panel_frames(cx);
    assert_eq!(diffs(cx), 1);
}

#[gpui::test]
async fn clicking_active_tab_keeps_navigation_in_explorer(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, workspace, panel, mut cx) = setup_git_panel_with_changes(
        cx,
        json!({".git": {}, "a": "a", "b": "b"}),
        &[("a", StatusCode::Modified), ("b", StatusCode::Modified)],
    )
    .await;
    let cx = &mut cx;
    cx.update(|_, cx| load_default_and_vim_keymaps(cx));
    let explorer = open_explorer(&workspace, &panel, cx);
    let changes_selection = panel.read_with(cx, |panel, _| panel.selected_entry);
    let tab = cx.debug_bounds("git-explorer-tab").expect("Explorer tab");
    cx.simulate_click(tab.center(), Modifiers::default());
    cx.simulate_keystrokes("down");
    assert_eq!(
        explorer
            .read_with(cx, |explorer, _| explorer.selection_for_test())
            .expect("selection")
            .0,
        1
    );
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_entry),
        changes_selection
    );
    let explorer_selection = explorer.read_with(cx, |explorer, _| explorer.selection_for_test());
    cx.dispatch_action(ActivateChangesTab);
    draw_panel_frames(cx);
    cx.simulate_keystrokes("down");
    assert_ne!(
        panel.read_with(cx, |panel, _| panel.selected_entry),
        changes_selection
    );
    assert_eq!(
        explorer.read_with(cx, |explorer, _| explorer.selection_for_test()),
        explorer_selection
    );
}

#[gpui::test]
async fn rebuilding_preserves_branch_selection(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    let mut topic = branch("refs/heads/topic");
    topic.most_recent_commit = Some(CommitSummary {
        sha: "1".repeat(40).into(),
        author_name: "user".into(),
        subject: "first".into(),
        has_parent: false,
        commit_timestamp: 1,
    });
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![topic.clone()], cx)
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    cx.dispatch_action(menu::SelectNext);
    topic.most_recent_commit.as_mut().expect("commit").sha = "2".repeat(40).into();
    let mut branches = (0..100)
        .map(|index| branch(&format!("refs/heads/feature-{index}")))
        .collect::<Vec<_>>();
    branches.push(branch("refs/heads/trunk"));
    branches.push(topic);
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(branches.clone(), cx)
    });
    draw_panel_frames(cx);
    assert_eq!(
        explorer.read_with(cx, |explorer, _| explorer.selection_for_test()),
        Some((101, "topic".into()))
    );
    assert!(cx.debug_bounds("git-explorer-row-101").is_some());
    branches.pop();
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(branches, cx)
    });
    draw_panel_frames(cx);
    assert_eq!(
        explorer.read_with(cx, |explorer, _| explorer.selection_for_test()),
        Some((101, "trunk".into()))
    );
}

#[gpui::test]
async fn selection_follows_stash_when_a_new_stash_is_added(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    let explorer = open_explorer(&workspace, &panel, cx);
    let stash = |byte, index, message: &str| StashEntry {
        oid: Oid::from_bytes(&[byte; 20]).expect("valid oid"),
        index,
        branch: None,
        message: message.into(),
        timestamp: 1,
    };
    let confirmed = Rc::new(Cell::new(false));
    let _subscription = panel.update_in(cx, |panel, window, cx| {
        let confirmed = confirmed.clone();
        let explorer = explorer.clone();
        let store = panel.project.read(cx).git_store().clone();
        cx.subscribe_in(&store, window, move |_, store, event, window, cx| {
            if matches!(
                event,
                GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StashEntriesChanged, true)
            ) && store
                .read(cx)
                .active_repository()
                .is_some_and(|repository| repository.read(cx).stash_entries.entries.len() == 2)
            {
                assert_eq!(
                    explorer.read(cx).selection_for_test().expect("old row").1,
                    "stash@{0} · draft"
                );
                window.dispatch_action(Box::new(menu::Confirm), cx);
                confirmed.set(true);
            }
        })
    });
    for (index, entries) in [
        vec![stash(1, 0, "draft")],
        vec![stash(2, 0, "new"), stash(1, 1, "draft")],
    ]
    .into_iter()
    .enumerate()
    {
        fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
            state.stash_entries.entries = entries.into();
        })
        .expect("fake repository");
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        draw_panel_frames(cx);
        if index == 0 {
            cx.dispatch_action(menu::SelectLast);
        }
        let (_, label) = explorer
            .read_with(cx, |explorer, _| explorer.selection_for_test())
            .expect("selected stash");
        assert_eq!(label.as_ref(), format!("stash@{{{index}}} · draft"));
    }
    assert!(confirmed.get());
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.item_of_type::<CommitView>(cx).is_none()
    }));
}

#[gpui::test]
async fn explorer_reapplies_filter_on_repository_switch(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    let cx = &mut cx;
    let (first, second) = project.read_with(cx, |project, cx| {
        project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect_tuple()
            .expect("two repositories")
    });
    first.update(cx, |repository, cx| {
        repository.set_as_active_repository(cx);
        repository.set_branch_list_for_test(vec![branch("refs/heads/topic-first")], cx);
    });
    second.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(
            vec![branch("refs/heads/main"), branch("refs/heads/topic-second")],
            cx,
        );
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("topic");
    draw_panel_frames(cx);
    let rows =
        |cx: &VisualTestContext| explorer.read_with(cx, |explorer, _| explorer.rows_for_test());
    assert_eq!(rows(cx), [(1, "topic-first".into(), false, false)]);
    second.update(cx, |repository, cx| repository.set_as_active_repository(cx));
    draw_panel_frames(cx);
    assert_eq!(rows(cx), [(1, "topic-second".into(), false, false)]);
    assert_eq!(
        explorer.read_with(cx, |explorer, _| explorer.selection_for_test()),
        Some((0, "topic-second".into()))
    );

    project.update(cx, |project, cx| {
        let id = project
            .worktrees(cx)
            .next()
            .expect("worktree")
            .read(cx)
            .id();
        project.remove_worktree(id, cx);
    });
    draw_panel_frames(cx);
    assert!(rows(cx).is_empty());
    cx.dispatch_action(menu::Cancel);
    draw_panel_frames(cx);
    cx.update(|window, cx| assert!(explorer.focus_handle(cx).is_focused(window)));
    cx.dispatch_action(menu::Cancel);
    draw_panel_frames(cx);
    cx.update(|window, cx| assert!(!explorer.focus_handle(cx).contains_focused(window, cx)));
}

#[gpui::test]
async fn rebuilding_preserves_filtered_selection(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    let mut branches = [
        "refs/heads/topic-a",
        "refs/heads/topic-b",
        "refs/heads/topic-c",
    ]
    .map(branch)
    .to_vec();
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(branches.clone(), cx)
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("topic");
    draw_panel_frames(cx);
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::SelectNext);
    let selection = |cx: &VisualTestContext| {
        explorer
            .read_with(cx, |explorer, _| explorer.selection_for_test())
            .expect("selection")
    };
    let (index, label) = selection(cx);
    assert_eq!(index, 2);
    cx.dispatch_action(ActivateChangesTab);
    draw_panel_frames(cx);
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(branches.clone(), cx)
    });
    draw_panel_frames(cx);
    cx.dispatch_action(ActivateExplorerTab);
    draw_panel_frames(cx);
    assert_eq!(selection(cx), (index, label.clone()));
    let _subscription = cx.update(|_, cx| {
        cx.observe(&explorer, |explorer, cx| {
            assert!(
                explorer.read(cx).selection_for_test().is_some(),
                "filtered results disappeared during refresh"
            );
        })
    });
    branches.push(branch("refs/heads/topic"));
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(branches, cx)
    });
    draw_panel_frames(cx);
    assert_eq!(selection(cx), (3, label));
}

#[gpui::test]
async fn pending_filter_is_cancelled_on_edit_refresh_and_hide(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(
            vec![branch("refs/heads/main"), branch("refs/heads/topic")],
            cx,
        )
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    let filter = explorer.read_with(cx, |explorer, _| explorer.filter_for_test());
    let start_filter = |query: &'static str, cx: &mut VisualTestContext| {
        filter.update_in(cx, |editor, window, cx| editor.set_text(query, window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        explorer
            .read_with(cx, |explorer, _| explorer.cancellation_for_test())
            .expect("filter in flight")
    };
    let selection = |cx: &VisualTestContext| {
        explorer.read_with(cx, |explorer, _| explorer.selection_for_test())
    };
    let first = start_filter("main", cx);
    let rows = explorer.read_with(cx, |explorer, _| explorer.rows_for_test());
    cx.update(|window, cx| window.dispatch_action(Box::new(menu::Confirm), cx));
    assert_eq!(
        explorer.read_with(cx, |explorer, _| explorer.rows_for_test()),
        rows
    );
    start_filter("topic", cx);
    assert!(first.load(Ordering::Acquire));
    draw_panel_frames(cx);
    assert_eq!(selection(cx), Some((0, "topic".into())));

    let stale = start_filter("main", cx);
    assert_eq!(selection(cx), Some((0, "topic".into())));
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(
            vec![branch("refs/heads/main"), branch("refs/heads/new")],
            cx,
        )
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(stale.load(Ordering::Acquire));
    let rebuilding = explorer
        .read_with(cx, |explorer, _| explorer.cancellation_for_test())
        .expect("refresh in flight");
    start_filter("new", cx);
    assert!(rebuilding.load(Ordering::Acquire));
    draw_panel_frames(cx);
    assert_eq!(selection(cx), Some((0, "new".into())));

    let pending = start_filter("missing", cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<GitPanel>(window, cx)
    });
    assert!(pending.load(Ordering::Acquire));
    draw_panel_frames(cx);
    assert_eq!(selection(cx), Some((0, "new".into())));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_panel::<GitPanel>(window, cx)
    });
    draw_panel_frames(cx);
    assert_eq!(selection(cx), None);
}

#[gpui::test]
async fn branch_tree_and_filter(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    cx.update(|_, cx| load_default_and_vim_keymaps(cx));
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    repository.update(cx, |repository, cx| {
        let mut current = branch("refs/heads/fix/ui/sidebar");
        current.is_head = true;
        let mut published = branch("refs/heads/main");
        published.upstream = Some(Upstream {
            ref_name: "refs/remotes/origin/trunk".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 1,
            }),
        });
        let mut gone = branch("refs/heads/fix/ui/local");
        gone.upstream = Some(Upstream {
            ref_name: "refs/remotes/fork/deleted".into(),
            tracking: UpstreamTracking::Gone,
        });
        repository.set_branch_list_for_test(
            vec![
                branch("refs/remotes/origin/trunk"),
                current,
                published,
                branch("refs/remotes/fork/fix/ui/sidebar"),
                gone,
                branch("refs/heads/fix-up"),
            ],
            cx,
        );
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    let rows =
        |cx: &VisualTestContext| explorer.read_with(cx, |explorer, _| explorer.rows_for_test());
    let all = rows(cx);
    assert_eq!(
        all,
        [
            (0, "Local", false, false),
            (1, "fix-up", false, false),
            (1, "fix", false, false),
            (2, "ui", false, false),
            (3, "local", false, false),
            (3, "sidebar", true, true),
            (1, "main", false, true),
            (0, "Remote", false, false),
            (1, "fork", false, false),
            (2, "fix", false, false),
            (3, "ui", false, false),
            (4, "sidebar", false, false),
            (1, "origin", false, false),
            (2, "trunk", false, false),
            (0, "Worktrees", false, false),
            (0, "Stashes", false, false),
        ]
        .map(|(depth, name, head, remote)| (depth, name.to_string(), head, remote))
    );
    cx.update(|window, _| {
        assert!(
            window
                .context_stack()
                .iter()
                .any(|context| context.contains("GitExplorer"))
        )
    });
    cx.simulate_keystrokes("down down right left");
    let mut collapsed = all.clone();
    collapsed.drain(4..6);
    assert_eq!(rows(cx), collapsed);
    cx.simulate_keystrokes("right");
    assert_eq!(rows(cx), all);
    cx.simulate_keystrokes("down up enter");
    assert_eq!(rows(cx), collapsed);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("fuisb");
    draw_panel_frames(cx);
    assert_eq!(rows(cx).len(), 2);
    assert!(rows(cx).iter().all(|(_, label, _, _)| label == "sidebar"));
    cx.simulate_input("zzz");
    draw_panel_frames(cx);
    assert!(rows(cx).is_empty());
    cx.simulate_keystrokes("escape");
    draw_panel_frames(cx);
    assert_eq!(rows(cx), collapsed);
    cx.dispatch_action(ActivateChangesTab);
    draw_panel_frames(cx);
    cx.update(|window, _| {
        assert!(
            !window
                .context_stack()
                .iter()
                .any(|context| context.contains("GitExplorer"))
        )
    });
}

#[gpui::test]
async fn explorer_refreshes_only_for_visible_input_changes(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    let explorer = open_explorer(&workspace, &panel, cx);
    let candidates = |cx: &VisualTestContext| {
        explorer.read_with(cx, |explorer, _| explorer.candidates_for_test())
    };
    let original = candidates(cx);
    repository.update(cx, |_, cx| {
        cx.emit(RepositoryEvent::StatusesChanged);
        cx.emit(RepositoryEvent::TagsChanged);
        cx.emit(RepositoryEvent::BranchListChanged);
    });
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&original, &candidates(cx)));
    cx.dispatch_action(ActivateChangesTab);
    draw_panel_frames(cx);
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![branch("refs/heads/one")], cx)
    });
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&original, &candidates(cx)));
    panel.update_in(cx, |panel, window, cx| {
        panel.set_active_tab(GitPanelTab::Explorer, window, cx)
    });
    draw_panel_frames(cx);
    let one = candidates(cx);
    assert_eq!(one.first().expect("branch").string, "one");
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![branch("refs/heads/one")], cx)
    });
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&one, &candidates(cx)));
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![branch("refs/heads/two")], cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let rebuilding = explorer
        .read_with(cx, |explorer, _| explorer.cancellation_for_test())
        .expect("rebuild in flight");
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<GitPanel>(window, cx)
    });
    assert!(rebuilding.load(Ordering::Acquire));
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&one, &candidates(cx)));
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![branch("refs/heads/three")], cx)
    });
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&one, &candidates(cx)));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_panel::<GitPanel>(window, cx)
    });
    draw_panel_frames(cx);
    assert_eq!(candidates(cx).first().expect("branch").string, "three");
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(Vec::new(), cx)
    });
    draw_panel_frames(cx);
    assert!(candidates(cx).is_empty());
}

#[gpui::test]
async fn branch_click_reveals_commit_without_moving_focus(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    let cx = &mut cx;
    cx.update(|_, cx| load_default_and_vim_keymaps(cx));
    let [first, second] = [10, 11].map(|byte| Oid::from_bytes(&[byte; 20]).expect("valid oid"));
    let dot_git = Path::new(path!("/project/.git"));
    let commits = (10..110)
        .rev()
        .map(|byte| Oid::from_bytes(&[byte; 20]).expect("valid oid"));
    fs.set_graph_commits(
        dot_git,
        commits
            .clone()
            .map(|sha| {
                Arc::new(InitialGraphCommitData {
                    sha,
                    parents: SmallVec::new(),
                    ref_names: Vec::new(),
                })
            })
            .collect(),
    );
    fs.set_commit_data(
        dot_git,
        commits.map(|sha| {
            (
                CommitData {
                    sha,
                    parents: SmallVec::new(),
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 1,
                    subject: "test".into(),
                    message: "test".into(),
                },
                false,
            )
        }),
    );
    cx.run_until_parked();
    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("repository");
    repository.update(cx, |repository, cx| {
        let branches = [
            ("refs/heads/main", first),
            ("refs/remotes/origin/topic", second),
        ]
        .map(|(name, sha)| {
            let mut branch = branch(name);
            branch.most_recent_commit = Some(CommitSummary {
                sha: sha.to_string().to_ascii_uppercase().into(),
                subject: "test".into(),
                author_name: "author".into(),
                has_parent: true,
                commit_timestamp: 1,
            });
            branch
        });
        repository.set_branch_list_for_test(branches.into(), cx);
    });
    let explorer = open_explorer(&workspace, &panel, cx);
    let assert_graph = |sha: Oid, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            assert!(explorer.focus_handle(cx).is_focused(window));
            let (graph,) = workspace
                .read(cx)
                .items_of_type::<GitGraph>(cx)
                .collect_tuple()
                .expect("exactly one graph should be open");
            graph
                .focus_handle(cx)
                .dispatch_action(&CopyCommitSha, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(sha.to_string())
        );
    };
    click("git-explorer-row-1", cx);
    assert_graph(first, cx);
    let scroll = workspace.read_with(cx, |workspace, cx| {
        workspace
            .item_of_type::<GitGraph>(cx)
            .expect("graph")
            .read(cx)
            .scroll_handle_for_test(cx)
    });
    scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
    draw_panel_frames(cx);
    assert_eq!(scroll.logical_scroll_top_index(), 0);
    click("git-explorer-row-1", cx);
    assert_graph(first, cx);
    assert!(scroll.logical_scroll_top_index() > 50);
    click("git-explorer-row-4", cx);
    assert_graph(second, cx);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("main");
    draw_panel_frames(cx);
    cx.simulate_keystrokes("enter");
    draw_panel_frames(cx);
    assert_graph(first, cx);
}

#[gpui::test]
async fn stash_click_opens_diff_and_worktree_click_switches_workspace(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    fs.insert_tree(
        path!("/root"),
        json!({
            "project": {".git": {"worktrees": {"topic": {
                "HEAD": "ref: refs/heads/topic\n",
                "gitdir": format!("{}\n", path!("/root/topic/.git")),
                "commondir": "../..\n"
            }}}},
            "topic": {".git": format!("gitdir: {}\n", path!("/root/project/.git/worktrees/topic"))}
        }),
    )
    .await;
    let oid = Oid::from_bytes(&[7; 20]).expect("valid oid");
    fs.with_git_state(path!("/root/project/.git").as_ref(), false, |state| {
        state.stash_entries.entries = Arc::from([StashEntry {
            oid,
            index: 0,
            branch: None,
            message: "draft".into(),
            timestamp: 1,
        }]);
    })
    .expect("fake repository");
    let project = Project::test(fs, [Path::new(path!("/root/project"))], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.update(cx, |multi_workspace, cx| {
        multi_workspace.retain_active_workspace(cx);
        multi_workspace.workspace().clone()
    });
    let panel = workspace.update_in(cx, GitPanel::new);
    let explorer = open_explorer(&workspace, &panel, cx);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("draft");
    draw_panel_frames(cx);
    click("git-explorer-row-0", cx);
    cx.update(|window, cx| {
        let view = workspace
            .read(cx)
            .item_of_type::<CommitView>(cx)
            .expect("stash diff");
        assert_eq!(view.read(cx).commit_sha().as_str(), oid.to_string());
        explorer.focus_handle(cx).focus(window, cx);
    });
    cx.dispatch_action(menu::Cancel);
    cx.dispatch_action(Deploy::find());
    cx.simulate_input("topic");
    draw_panel_frames(cx);
    click("git-explorer-row-0", cx);
    multi_workspace.read_with(cx, |multi_workspace, cx| {
        let active = multi_workspace.workspace();
        assert_ne!(active, &workspace);
        assert_eq!(
            active
                .read(cx)
                .project()
                .read(cx)
                .worktree_root_names(cx)
                .collect::<Vec<_>>(),
            ["topic"]
        );
    });
}
