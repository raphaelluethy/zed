#![cfg(debug_assertions)]

use super::*;
use git::repository::{Branch, CommitSummary};
use menu::{Confirm, SelectFirst};

fn mount_graph(graph: &Entity<GitGraph>, cx: &mut gpui::VisualTestContext) -> Entity<Workspace> {
    let workspace = graph.read_with(cx, |graph, _| graph.workspace.upgrade().expect("workspace"));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
    });
    cx.run_until_parked();
    workspace
}

#[gpui::test]
async fn branch_chips_rename_only_the_current_branch_and_leave_tags_alone(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let sha = test_oid(1);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[sha], cx).await;
    let repository = project.read_with(cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    let branches = [
        "refs/heads/main",
        "refs/heads/topic",
        "refs/remotes/origin/other",
    ]
    .map(|name| Branch {
        is_head: name == "refs/heads/main",
        ref_name: name.into(),
        upstream: None,
        most_recent_commit: Some(CommitSummary {
            sha: sha.to_string().into(),
            subject: "Subject".into(),
            author_name: "Author".into(),
            commit_timestamp: 0,
            has_parent: false,
        }),
    });
    repository.update(cx, |repo, cx| {
        repo.set_branch_list_for_test(branches.to_vec(), cx)
    });
    let workspace = mount_graph(&graph, cx);
    let open = |name: &'static str, cx: &mut gpui::VisualTestContext| {
        let menu = graph.update_in(cx, |graph, window, cx| {
            graph.deploy_ref_context_menu(point(px(20.), px(20.)), 0, name.into(), window, cx);
            graph.context_menu.as_ref().expect("ref menu").menu.clone()
        });
        cx.run_until_parked();
        menu
    };
    open("origin/other", cx).update_in(cx, |menu, window, cx| {
        menu.select_first(&SelectFirst, window, cx);
        menu.confirm(&Confirm, window, cx);
    });
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("origin/other")
    );
    open("tag: main", cx);
    assert!(cx.debug_bounds("MENU_ITEM-Branch from Here…").is_none());
    cx.dispatch_action(menu::Cancel);
    open("HEAD -> main", cx);
    let rename = cx.debug_bounds("MENU_ITEM-Rename Branch…").expect("rename");
    cx.simulate_click(rename.center(), Default::default());
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<crate::RenameBranchModal>(cx)
            .is_some()
    }));
    cx.dispatch_action(menu::Cancel);
    open("topic", cx);
    assert!(cx.debug_bounds("MENU_ITEM-Rename Branch…").is_none());
    let checkout = cx
        .debug_bounds("MENU_ITEM-Check Out Branch")
        .expect("checkout");
    cx.simulate_click(checkout.center(), Default::default());
    fs.with_git_state(Path::new("/project/.git"), false, |state| {
        assert_eq!(state.current_branch_name.as_deref(), Some("topic"));
    })
    .expect("checkout");
}

#[gpui::test]
async fn remote_head_chip_omits_checkout_and_delete(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let sha = test_oid(1);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[sha], cx).await;
    let repository = project.read_with(cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    repository.update(cx, |repo, cx| {
        repo.set_branch_list_for_test(
            vec![Branch {
                is_head: false,
                ref_name: "refs/remotes/origin/HEAD".into(),
                upstream: None,
                most_recent_commit: Some(CommitSummary {
                    sha: sha.to_string().into(),
                    subject: "Subject".into(),
                    author_name: "Author".into(),
                    commit_timestamp: 0,
                    has_parent: false,
                }),
            }],
            cx,
        )
    });
    mount_graph(&graph, cx);
    graph.update_in(cx, |graph, window, cx| {
        graph.deploy_ref_context_menu(point(px(20.), px(20.)), 0, "origin/HEAD".into(), window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("MENU_ITEM-Check Out Branch").is_none());
    assert!(
        cx.debug_bounds("MENU_ITEM-Delete Remote-Tracking Branch…")
            .is_none()
    );
    assert!(cx.debug_bounds("MENU_ITEM-Branch from Here…").is_some());
}

#[gpui::test]
async fn branch_from_here_trims_the_branch_name(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let sha = test_oid(1);
    let (_project, graph, cx) = open_git_graph_with_history(&fs, &[sha], cx).await;
    mount_graph(&graph, cx);
    graph.update_in(cx, |graph, window, cx| {
        graph.deploy_entry_context_menu(point(px(20.), px(20.)), 0, None, window, cx);
    });
    cx.run_until_parked();
    let entry = cx
        .debug_bounds("MENU_ITEM-Branch from Here…")
        .expect("branch entry");
    cx.simulate_click(entry.center(), Default::default());
    cx.run_until_parked();
    cx.simulate_input("  topic  ");
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    let expected = sha.to_string();
    fs.with_git_state(Path::new("/project/.git"), false, |state| {
        assert_eq!(
            state.refs.get("refs/heads/topic").map(String::as_str),
            Some(expected.as_str())
        );
        assert!(!state.refs.contains_key("refs/heads/  topic  "));
    })
    .expect("repository");
}

#[gpui::test]
async fn commit_menu_checks_out_detached(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let (_project, graph, cx) = open_git_graph_with_history(&fs, &[test_oid(1)], cx).await;
    let path = Path::new("/project/.git");
    fs.set_head_and_index_for_repo(path, &[("file.txt", "content".into())]);
    fs.set_branch_name(path, Some("main"));
    mount_graph(&graph, cx);
    graph.update_in(cx, |graph, window, cx| {
        graph.deploy_entry_context_menu(point(px(20.), px(20.)), 0, None, window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("MENU_ITEM-Branch from Here…").is_some());
    let checkout = cx
        .debug_bounds("MENU_ITEM-Check Out Commit (Detached)")
        .expect("checkout");
    cx.simulate_click(checkout.center(), Default::default());
    fs.with_git_state(path, false, |state| {
        assert!(state.current_branch_name.is_none())
    })
    .expect("detached");
}

fn seed_rebase_plan(fs: &FakeFs, base: Oid, commits: &[Oid]) {
    use git::repository::{RebaseCommit, RebasePlan};
    let path = Path::new("/project/.git");
    fs.set_branch_name(path, Some("main"));
    fs.with_git_state(path, false, |state| {
        state.fork_operations.rebase_plan = Some(RebasePlan {
            upstream: base.to_string(),
            upstream_oid: base,
            head: *commits.last().expect("non-empty plan"),
            head_ref: "refs/heads/main".into(),
            checkout: None,
            commits: commits
                .iter()
                .map(|&sha| RebaseCommit {
                    sha,
                    subject: "Old".into(),
                    is_merge: false,
                })
                .collect(),
        });
    })
    .expect("plan");
}

#[gpui::test]
async fn squash_selected_only_groups_commits_in_the_plan(cx: &mut TestAppContext) {
    use git::repository::RebaseAction::{Pick, Squash};
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [base, first, other, middle, head] = [1, 2, 3, 4, 5].map(test_oid);
    let (_project, graph, cx) =
        open_git_graph_with_history(&fs, &[head, middle, other, first, base], cx).await;
    seed_rebase_plan(&fs, base, &[first, middle, head]);
    mount_graph(&graph, cx);
    let secondary = cx.update(|_, cx| gpui::Modifiers::secondary_key(cx));
    let mark = |selector, cx: &mut gpui::VisualTestContext| {
        let row = cx.debug_bounds(selector).expect("row");
        cx.simulate_click(row.center(), secondary);
    };
    let start = |cx: &mut gpui::VisualTestContext| {
        graph.update_in(cx, |graph, window, cx| {
            graph.deploy_entry_context_menu(point(px(20.), px(20.)), 0, None, window, cx);
        });
        cx.run_until_parked();
        for button in ["MENU_ITEM-Squash Selected Commits…", "start-rebase"] {
            let bounds = cx.debug_bounds(button).expect(button);
            cx.simulate_click(bounds.center(), Default::default());
            cx.run_until_parked();
        }
    };
    mark("rebase-target-0", cx);
    mark("rebase-target-3", cx);
    mark("rebase-target-2", cx);
    start(cx);
    assert!(cx.debug_bounds("rebase-row-0").is_none());
    cx.dispatch_action(menu::Cancel);
    mark("rebase-target-2", cx);
    start(cx);
    fs.with_git_state(Path::new("/project/.git"), false, |state| {
        assert_eq!(state.fork_operations.started.len(), 1);
        assert_eq!(
            state.fork_operations.rebase_actions,
            [(first, Pick), (head, Squash), (middle, Pick)]
        );
    })
    .expect("only the valid selection ran");
}

#[gpui::test]
async fn graph_rebase_drag_previews_before_switching_to_interactive(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [base, head] = [1, 2].map(test_oid);
    let (_project, graph, cx) = open_git_graph_with_history(&fs, &[head, base], cx).await;
    seed_rebase_plan(&fs, base, &[head]);
    mount_graph(&graph, cx);
    let start = cx.debug_bounds("rebase-target-0").expect("head").center();
    let end = cx.debug_bounds("rebase-target-1").expect("target").center();
    let drag = |to, cx: &mut gpui::VisualTestContext| {
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Default::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
        cx.run_until_parked();
    };
    drag(start + point(px(3.), px(0.)), cx);
    assert!(cx.debug_bounds("start-rebase").is_none());
    drag(end, cx);
    let edit = cx.debug_bounds("edit-plan").expect("preview");
    cx.simulate_click(edit.center(), Default::default());
    assert!(cx.debug_bounds("edit-plan").is_none());
    assert!(cx.debug_bounds("rebase-row-0").is_some());
    cx.dispatch_action(menu::Cancel);
    fs.with_git_state(Path::new("/project/.git"), false, |state| {
        assert!(state.fork_operations.started.is_empty())
    })
    .expect("no writes");
}

#[gpui::test]
async fn remote_repository_does_not_start_graph_rebase_drag(cx: &mut TestAppContext) {
    use project::git_store::GitStore;

    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [base, head] = [1, 2].map(test_oid);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[head, base], cx).await;
    seed_rebase_plan(&fs, base, &[head]);
    let repo_id = graph.read_with(cx, |graph, _| graph.repo_id);
    let (client, worktrees, buffers) = project.read_with(cx, |project, _| {
        (
            project.client(),
            project.worktree_store(),
            project.buffer_store().clone(),
        )
    });
    let server = client::test::FakeServer::for_client(1, &client, cx).await;
    let upstream = client::AnyProtoClient::from(client.clone());
    GitStore::init(&upstream);
    let store = cx.new(|cx| GitStore::remote(&worktrees, buffers, upstream, 1, cx));
    let _subscription = client
        .subscribe_to_entity(1)
        .expect("remote store")
        .set_entity(&store, &cx.to_async());
    server.send(client::proto::UpdateRepository {
        project_id: 1,
        id: repo_id.0,
        abs_path: "/project".into(),
        is_last_update: true,
        ..Default::default()
    });
    cx.run_until_parked();
    mount_graph(&graph, cx);
    let commit_count = graph.read_with(cx, |graph, _| graph.graph_data.commits.len());
    assert_eq!(commit_count, 2);
    assert!(!store.read_with(cx, |store, _| store.is_local()));
    graph.update(cx, |graph, cx| {
        graph.git_store = store;
        graph.graph_data.max_commit_count = AllCommitCount::FullyLoaded(commit_count);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(graph.read_with(cx, |graph, cx| graph.get_repository(cx).is_some()));

    let start = cx.debug_bounds("rebase-target-0").expect("head").center();
    let end = cx.debug_bounds("rebase-target-1").expect("target").center();
    cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Default::default());
    assert!(!cx.update(|_, cx| cx.has_active_drag()));
    cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("start-rebase").is_none());
}

#[gpui::test]
async fn interactive_rebase_validates_the_plan_and_keeps_rewords_with_commits(
    cx: &mut TestAppContext,
) {
    use git::repository::RebaseAction;
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [base, first, other, head] = [1, 2, 3, 4].map(test_oid);
    let (_project, graph, cx) =
        open_git_graph_with_history(&fs, &[head, other, first, base], cx).await;
    let path = Path::new("/project/.git");
    seed_rebase_plan(&fs, base, &[first, head]);
    mount_graph(&graph, cx);
    graph.update_in(cx, |graph, window, cx| {
        graph.deploy_entry_context_menu(point(px(20.), px(20.)), 3, None, window, cx);
    });
    cx.run_until_parked();
    let click = |selector, cx: &mut gpui::VisualTestContext| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    };
    click("MENU_ITEM-Interactive Rebase onto This Commit…", cx);
    let row = cx.debug_bounds("rebase-row-0").expect("oldest");
    let action = point(row.left() + px(28.), row.center().y);
    cx.simulate_click(action, Default::default());
    click("MENU_ITEM-Fixup", cx);
    click("start-rebase", cx);
    fs.with_git_state(path, false, |state| {
        assert!(state.fork_operations.started.is_empty())
    })
    .expect("no write");
    cx.simulate_click(action, Default::default());
    click("MENU_ITEM-Reword", cx);
    cx.simulate_input("New message");
    cx.simulate_click(
        point(row.right() - px(18.), row.center().y),
        Default::default(),
    );
    click("start-rebase", cx);
    fs.with_git_state(path, false, |state| {
        assert_eq!(
            state.fork_operations.rebase_actions,
            [
                (head, RebaseAction::Pick),
                (first, RebaseAction::RewordSubject("New message".into()))
            ]
        );
    })
    .expect("submitted plan");
}

#[gpui::test]
async fn hard_reset_and_drop_name_the_branch_and_require_confirmation(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let head = test_oid(2);
    let (_project, graph, cx) = open_git_graph_with_history(&fs, &[head, test_oid(1)], cx).await;
    let path = Path::new("/project/.git");
    fs.set_branch_name(path, Some("topic"));
    mount_graph(&graph, cx);
    for label in [
        "MENU_ITEM-Hard Reset topic…",
        "MENU_ITEM-Drop Commit from topic…",
    ] {
        graph.update_in(cx, |graph, window, cx| {
            graph.deploy_entry_context_menu(point(px(20.), px(20.)), 1, None, window, cx);
        });
        cx.run_until_parked();
        let entry = cx.debug_bounds(label).expect("commit operation");
        cx.simulate_click(entry.center(), Default::default());
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        fs.with_git_state(path, false, |state| {
            assert_eq!(state.refs.get("HEAD"), Some(&head.to_string()));
            assert_eq!(state.current_branch_name.as_deref(), Some("topic"));
        })
        .expect("repository");
    }
}
