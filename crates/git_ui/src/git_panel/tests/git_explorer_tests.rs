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
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<GitPanel>(window, cx)
    });
    repository.update(cx, |repository, cx| {
        repository.set_branch_list_for_test(vec![branch("refs/heads/two")], cx)
    });
    draw_panel_frames(cx);
    assert!(Arc::ptr_eq(&one, &candidates(cx)));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_panel::<GitPanel>(window, cx)
    });
    draw_panel_frames(cx);
    assert_eq!(candidates(cx).first().expect("branch").string, "two");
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
    let [first, second] = [1, 2].map(|byte| Oid::from_bytes(&[byte; 20]).expect("valid oid"));
    let dot_git = Path::new(path!("/project/.git"));
    fs.set_graph_commits(
        dot_git,
        [second, first]
            .map(|sha| {
                Arc::new(InitialGraphCommitData {
                    sha,
                    parents: SmallVec::new(),
                    ref_names: Vec::new(),
                })
            })
            .into(),
    );
    fs.set_commit_data(
        dot_git,
        [first, second].map(|sha| {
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
                sha: sha.to_string().into(),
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
