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
