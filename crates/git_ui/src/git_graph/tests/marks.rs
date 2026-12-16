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
    graph.read_with(cx, |graph, cx| {
        assert_eq!(
            graph.selected_commits(),
            &HashSet::from_iter([first, third])
        );
        assert!(graph.mark_color(0, cx).is_none());
        assert!(graph.mark_color(1, cx).is_some());
        assert!(graph.mark_color(2, cx).is_none());
        assert!(graph.mark_color(3, cx).is_some());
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
