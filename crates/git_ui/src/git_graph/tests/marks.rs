use super::*;
use gpui::{Modifiers, VisualTestContext};

fn click_row(
    graph: &Entity<GitGraph>,
    row: usize,
    modifiers: Modifiers,
    cx: &mut VisualTestContext,
) {
    let position = graph.update_in(cx, |graph, window, cx| {
        let bounds = graph.graph_canvas_bounds.get().expect("graph canvas");
        point(
            bounds.center().x,
            bounds.top() + GitGraph::row_height(window, cx) * (row as f32 + 0.5),
        )
    });
    cx.simulate_click(position, modifiers);
}

#[gpui::test]
async fn marks_follow_commits_when_head_moves(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [first, second, third, fourth, fifth] = [1, 2, 3, 4, 5].map(test_oid);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[third, second, first], cx).await;
    let workspace = graph.read_with(cx, |graph, _| graph.workspace.upgrade().expect("workspace"));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
    });
    cx.run_until_parked();
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    click_row(&graph, 1, secondary, cx);
    graph.read_with(cx, |graph, _| {
        assert!(graph.selected_commits().contains(&second));
        assert_eq!(graph.selected_entry_idx, None);
    });
    click_row(&graph, 1, secondary, cx);
    graph.read_with(cx, |graph, _| assert!(graph.selected_commits().is_empty()));

    click_row(&graph, 2, secondary, cx);
    click_row(&graph, 0, secondary, cx);
    set_linear_history(&fs, &[fourth, third, second, first]);
    reload_git_graph(&project, &graph, cx).await;
    graph.read_with(cx, |graph, _| {
        assert_eq!(
            graph.selected_commits(),
            &HashSet::from_iter([first, third])
        );
        assert!(!graph.is_marked(0));
        assert!(graph.is_marked(1));
        assert!(!graph.is_marked(2));
        assert!(graph.is_marked(3));
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let highlight = cx.theme().colors().element_selection_background;
        assert_eq!(
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background.as_solid() == Some(highlight))
                .count(),
            6,
            "both marks should span the refs, graph and table columns"
        );
    });
    set_linear_history(&fs, &[fifth, second, first]);
    reload_git_graph(&project, &graph, cx).await;
    graph.read_with(cx, |graph, _| {
        assert_eq!(graph.selected_commits(), &HashSet::from_iter([first]))
    });

    click_row(&graph, 1, Modifiers::default(), cx);
    graph.read_with(cx, |graph, _| {
        assert!(graph.selected_commits().is_empty());
        assert_eq!(selected_row_sha(graph), Some(second));
    });
}

#[gpui::test]
async fn comparison_follows_graph_order_and_marks_belong_to_one_repo(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [first, second] = [1, 2].map(test_oid);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[second, first], cx).await;
    fs.insert_tree(
        Path::new("/project/nested"),
        json!({".git": {}, "file": ""}),
    )
    .await;
    reload_git_graph(&project, &graph, cx).await;
    graph.update(cx, |graph, cx| {
        graph.marked_commits.extend([first, second]);
        assert_eq!(graph.comparison_pair(cx), Some([first, second]));
        // FakeGitRepository returns the same rows for both log orders.
        graph.log_order = LogOrder::ReverseChronological;
        graph.invalidate_state(cx);
        graph.fetch_initial_graph_data(cx);
    });
    cx.run_until_parked();
    graph.update(cx, |graph, cx| {
        assert_eq!(graph.comparison_pair(cx), Some([second, first]));
        let other = graph
            .git_store
            .read(cx)
            .repositories()
            .keys()
            .copied()
            .find(|id| *id != graph.repo_id)
            .expect("nested repository");
        graph.set_repo_id(other, cx);
        assert_eq!(graph.repo_id, other);
        assert!(graph.selected_commits().is_empty());
    });
}

#[gpui::test]
async fn compare_two_marks_and_swap_in_place(cx: &mut TestAppContext) {
    use askpass::AskPassDelegate;
    use git::repository::CommitOptions;

    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let [base, middle, head] = [1, 2, 3].map(test_oid);
    let (project, graph, cx) = open_git_graph_with_history(&fs, &[head, middle, base], cx).await;
    let (workspace, repository) = graph.read_with(cx, |graph, cx| {
        (
            graph.workspace.upgrade().expect("workspace"),
            graph.get_repository(cx).expect("repository"),
        )
    });
    let dot_git = Path::new("/project/.git");
    fs.set_head_for_repo(
        dot_git,
        &[("file.txt", "before\n".into())],
        base.to_string(),
    );
    fs.set_index_for_repo(dot_git, &[("file.txt", "after\n".into())]);
    let delegate = AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {});
    repository
        .update(cx, |repository, cx| {
            repository.commit(
                "change".into(),
                None,
                CommitOptions::default(),
                delegate,
                cx,
            )
        })
        .await
        .expect("commit job")
        .expect("commit");
    set_linear_history(&fs, &[head, middle, base]);
    let pane = workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
        workspace.active_pane().clone()
    });
    reload_git_graph(&project, &graph, cx).await;
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    for (row, enabled) in [
        (None, false),
        (Some(0), false),
        (Some(1), true),
        (Some(2), false),
        (Some(1), true),
    ] {
        if let Some(row) = row {
            click_row(&graph, row, secondary, cx);
        }
        let context_menu = graph.update_in(cx, |graph, window, cx| {
            graph.deploy_entry_context_menu(point(px(20.), px(20.)), 0, None, window, cx);
            graph
                .context_menu
                .as_ref()
                .expect("commit menu")
                .menu
                .clone()
        });
        let pending_split = context_menu.update_in(cx, |menu, window, cx| {
            menu.select_first(&SelectFirst, window, cx);
            assert_eq!(menu.selected_index(), Some(1), "View Diff");
            menu.select_next(&SelectNext, window, cx);
            assert_eq!(menu.selected_index() == Some(2), enabled, "Compare Commits");
            if enabled && graph.read(cx).selected_commits().contains(&base) {
                menu.confirm(&menu::Confirm, window, cx);
                let item = pane.read(cx).active_item().expect("loading comparison");
                Some(item.clone_on_split(None, window, cx))
            } else {
                menu.cancel(&Cancel, window, cx);
                None
            }
        });
        cx.run_until_parked();
        if let Some(split) = pending_split {
            let split = split.await.expect("split during load");
            cx.update(|_, cx| {
                let editor = split.act_as::<Editor>(cx).expect("split editor");
                let buffer = editor.read(cx).buffer().read(cx);
                assert_eq!(buffer.snapshot(cx).diff_hunks().count(), 1);
                let file = buffer.all_buffers_iter().next().expect("loaded file");
                assert_eq!(file.read(cx).text(), "after\n");
            });
        }
    }

    let (slot, item) = pane.read_with(cx, |pane, _| {
        (
            pane.active_item_index(),
            pane.active_item().expect("active tab"),
        )
    });
    let view = item.downcast::<CommitView>().expect("comparison tab");
    let editor = cx.update(|_, cx| item.act_as::<Editor>(cx).expect("comparison editor"));
    let check = |base: Oid, head: Oid, text: &str, cx: &VisualTestContext| {
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.active_item_index(), slot);
            assert_eq!(
                pane.active_item().expect("active tab").item_id(),
                view.entity_id()
            );
            assert!(view.read(cx).commit_sha().is_empty());
            assert_eq!(
                view.read(cx).tab_content_text(0, cx).as_ref(),
                format!("{} → {}", base.display_short(), head.display_short())
            );
            let editor = editor.read(cx);
            let buffers = editor.buffer().read(cx).all_buffers();
            assert_eq!(buffers.len(), 1);
            let file = buffers.iter().next().expect("file").read(cx);
            assert_eq!(file.text(), text);
            assert_eq!(
                editor.status_for_buffer_id(file.remote_id(), cx),
                Some(FileStatus::Tracked(TrackedStatus {
                    index_status: StatusCode::Modified,
                    worktree_status: StatusCode::Unmodified,
                }))
            );
        });
    };
    check(base, head, "after\n", cx);

    cx.update(|window, cx| {
        CommitView::open(
            head.to_string(),
            repository.downgrade(),
            workspace.downgrade(),
            Default::default(),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        assert_eq!(pane.items().count(), 3, "View Diff should open separately");
        pane.activate_item(slot, true, true, window, cx);
    });
    cx.run_until_parked();
    let swap = cx.debug_bounds("swap-commits").expect("Swap button");
    cx.simulate_click(swap.center(), Modifiers::default());
    check(head, base, "before\n", cx);

    let source_style = cx.update(|window, cx| {
        item.act_as::<editor::SplittableEditor>(cx)
            .expect("diff editor")
            .update(cx, |editor, cx| {
                editor.toggle_split(&editor::ToggleSplitDiff, window, cx);
                editor.diff_view_style()
            })
    });
    let split = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.split_and_clone(pane.clone(), workspace::SplitDirection::Right, window, cx)
        })
        .await
        .expect("split comparison");
    cx.run_until_parked();
    split.read_with(cx, |split, cx| {
        let copy = split.active_item().expect("split tab");
        let copy_editor = copy.act_as::<Editor>(cx).expect("split editor");
        let source = editor.read(cx).buffer();
        let target = copy_editor.read(cx).buffer();
        assert_ne!(source, target);
        let source = source.read(cx);
        let target = target.read(cx);
        assert_eq!(source.all_buffers(), target.all_buffers());
        assert_eq!(source.snapshot(cx).diff_hunks().count(), 1);
        assert_eq!(target.snapshot(cx).diff_hunks().count(), 1);
        let file = source.all_buffers_iter().next().expect("file");
        let id = file.read(cx).remote_id();
        assert_eq!(
            editor.read(cx).status_for_buffer_id(id, cx),
            copy_editor.read(cx).status_for_buffer_id(id, cx)
        );
        assert_eq!(
            source.diff_for(id).expect("source diff"),
            target.diff_for(id).expect("split diff")
        );
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.activate_item(0, false, false, window, cx);
    });
    cx.run_until_parked();
    let swap = cx.debug_bounds("swap-commits").expect("Swap in split");
    cx.simulate_click(swap.center(), Modifiers::default());
    split.read_with(cx, |split, cx| {
        let copy = split.active_item().expect("split tab");
        assert_eq!(
            copy.act_as::<editor::SplittableEditor>(cx)
                .expect("split diff editor")
                .read(cx)
                .diff_view_style(),
            source_style
        );
        let copy_editor = copy.act_as::<Editor>(cx).expect("split editor");
        let buffers = copy_editor.read(cx).buffer().read(cx).all_buffers();
        assert_eq!(buffers.len(), 1);
        assert_eq!(
            buffers.iter().next().expect("file").read(cx).text(),
            "after\n"
        );
        assert_eq!(
            copy.downcast::<CommitView>()
                .expect("split comparison")
                .read(cx)
                .tab_content_text(0, cx)
                .as_ref(),
            format!("{} → {}", base.display_short(), head.display_short())
        );
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.activate_item(slot, true, true, window, cx);
    });
    check(head, base, "before\n", cx);
}
