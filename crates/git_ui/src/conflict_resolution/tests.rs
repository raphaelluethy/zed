use super::*;
use editor::{
    actions::{Redo, Undo},
    display_map::DisplayRow,
};
use fs::{FakeFs, Fs};
use git::{
    repository::repo_path,
    status::{UnmergedStatus, UnmergedStatusCode},
};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use settings::SettingsStore;
use std::{path::Path, sync::Arc};
use theme::LoadThemes;
use util::path;
use workspace::{MultiWorkspace, pane::SaveIntent};

const MARKERS: &str = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n";

impl ConflictResolutionView {
    fn selected_merge<'a>(&self, cx: &'a App) -> Option<&'a MergeView> {
        Some(self.editors.get(self.selected.as_ref()?)?.read(cx))
    }
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

fn window(
    project: Entity<Project>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("workspace");
    cx.run_until_parked();
    (workspace, VisualTestContext::from_window(window.into(), cx))
}

async fn project(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    let root = Path::new(path!("/project"));
    fs.insert_tree(
        root,
        json!({".git": {}, "a.md": MARKERS, "b.txt": MARKERS, "c.bin": "binary"}),
    )
    .await;
    let project = Project::test(fs.clone(), [root], cx).await;
    cx.run_until_parked();
    (fs, project)
}

fn conflict(fs: &FakeFs, operation: GitOperation) {
    conflict_in_files(fs, operation, &["a.md", "b.txt", "c.bin"]);
}

fn conflict_in_files(fs: &FakeFs, operation: GitOperation, names: &[&str]) {
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.operation_in_progress = Some(operation);
        for &name in names {
            state.unmerged_paths.insert(
                repo_path(name),
                UnmergedStatus {
                    first_head: UnmergedStatusCode::Updated,
                    second_head: UnmergedStatusCode::Updated,
                },
            );
            state.fork_operations.conflict_stages.insert(
                repo_path(name),
                ConflictStages {
                    base: Some(b"base".to_vec()),
                    ours: Some(b"ours".to_vec()),
                    theirs: Some(b"theirs".to_vec()),
                    is_binary: name == "c.bin",
                    uses_binary_merge: false,
                },
            );
        }
    })
    .expect("simulate a conflict from the terminal");
}

fn tab(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<ConflictResolutionView> {
    cx.dispatch_action(ResolveConflicts);
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<ConflictResolutionView>(cx)
            .next()
            .expect("resolution tab")
    })
}

fn select(view: &Entity<ConflictResolutionView>, name: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.select(repo_path(name), window, cx)
    });
    cx.run_until_parked();
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

async fn tool(
    [remote, local, base, merged]: [&str; 4],
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext, Task<Result<()>>) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    let root = Path::new(path!("/project"));
    fs.insert_tree(
        root,
        json!({"remote": remote, "local": local, "base": base, "merged": merged}),
    )
    .await;
    let project = Project::test(fs, [root], cx).await;
    let (workspace, mut cx) = window(project, cx);
    let paths = ["remote", "local", "base", "merged"].map(|name| root.join(name));
    let wait = workspace.update_in(&mut cx, |workspace, window, cx| {
        open_merge_tool(paths, workspace, window, cx)
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    (workspace, cx, wait)
}

async fn merged_buffer(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<language::Buffer> {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/project/merged"), cx)
        })
        .await
        .expect("MERGED")
}

async fn close_tool(workspace: &Entity<Workspace>, intent: SaveIntent, cx: &mut VisualTestContext) {
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        let id = pane.active_item().expect("tool tab").item_id();
        pane.close_item_by_id(id, intent, window, cx)
    })
    .await
    .expect("close");
    cx.run_until_parked();
}

#[gpui::test]
async fn merge_tool_fills_empty_output_and_waits_for_saved_resolution(cx: &mut TestAppContext) {
    let (workspace, mut cx, mut wait) = tool(
        [
            "unchanged\nshared\nremote\n",
            "local\nshared\noriginal\n",
            "unchanged\nshared\noriginal\n",
            "",
        ],
        cx,
    )
    .await;
    let merged = merged_buffer(&workspace, &mut cx).await;
    let text = |cx: &VisualTestContext| merged.read_with(cx, |buffer, _| buffer.text());
    assert_eq!(text(&cx), "local\nshared\nremote\n");
    assert!(cx.debug_bounds("merge-Theirs-0").is_none());
    click("merge-Ours-0", &mut cx);
    assert_eq!(text(&cx), "unchanged\nshared\nremote\n");
    click("merge-reset", &mut cx);
    assert_eq!(text(&cx), "local\nshared\nremote\n");
    assert!(futures::poll!(&mut wait).is_pending());
    close_tool(&workspace, SaveIntent::Save, &mut cx).await;
    wait.await.expect("saved resolution");
    let fs = workspace.read_with(&cx, |workspace, cx| {
        workspace.project().read(cx).fs().clone()
    });
    assert_eq!(
        fs.load(path!("/project/merged").as_ref())
            .await
            .expect("disk"),
        text(&cx)
    );
}

#[gpui::test]
async fn merge_tool_rejects_closing_untouched_ours(cx: &mut TestAppContext) {
    let (workspace, mut cx, wait) = tool(["remote\n", "local\n", "base\n", "local\n"], cx).await;
    close_tool(&workspace, SaveIntent::Skip, &mut cx).await;
    assert!(wait.await.is_err());
}

#[gpui::test]
async fn merge_tool_keeps_whitespace_template_and_reports_discard(cx: &mut TestAppContext) {
    let (workspace, mut cx, wait) = tool(["remote\n", "local\n", "base\n", "  \n"], cx).await;
    let merged = merged_buffer(&workspace, &mut cx).await;
    let text = |cx: &VisualTestContext| merged.read_with(cx, |buffer, _| buffer.text());
    assert_eq!(text(&cx), "  \n");
    click("merge-Theirs-0", &mut cx);
    assert_eq!(text(&cx), "remote\n");
    click("merge-reset", &mut cx);
    assert_eq!(text(&cx), "  \n");
    click("merge-Ours-0", &mut cx);
    close_tool(&workspace, SaveIntent::Skip, &mut cx).await;
    assert!(wait.await.is_err());
}

#[gpui::test]
async fn merge_tool_ours_preserves_user_line_after_conflict(cx: &mut TestAppContext) {
    let (workspace, mut cx, wait) = tool(
        [
            "a\nb\nc\n",
            "A\nb\nc\n",
            "a\nb\nc\n",
            "a\nUSER_LINE\nb\nc\n",
        ],
        cx,
    )
    .await;
    let merged = merged_buffer(&workspace, &mut cx).await;
    click("merge-Ours-0", &mut cx);
    assert_eq!(
        merged.read_with(&cx, |buffer, _| buffer.text()),
        "A\nUSER_LINE\nb\nc\n"
    );
    close_tool(&workspace, SaveIntent::Skip, &mut cx).await;
    assert!(wait.await.is_err());
}

#[gpui::test]
async fn merge_tool_ours_preserves_user_line_before_conflict(cx: &mut TestAppContext) {
    let (workspace, mut cx, wait) = tool(
        [
            "a\nb\nc\n",
            "a\nB\nc\n",
            "a\nb\nc\n",
            "a\nUSER_LINE\nb\nc\n",
        ],
        cx,
    )
    .await;
    let merged = merged_buffer(&workspace, &mut cx).await;
    click("merge-Ours-0", &mut cx);
    assert_eq!(
        merged.read_with(&cx, |buffer, _| buffer.text()),
        "a\nUSER_LINE\nB\nc\n"
    );
    close_tool(&workspace, SaveIntent::Skip, &mut cx).await;
    assert!(wait.await.is_err());
}

#[gpui::test]
async fn merge_tool_checkbox_preserves_an_edit_inside_markers(cx: &mut TestAppContext) {
    let (workspace, mut cx, wait) = tool(["theirs", "ours", "base", &MARKERS.repeat(2)], cx).await;
    let merged = merged_buffer(&workspace, &mut cx).await;
    merged.update(&mut cx, |buffer, cx| {
        let start = MARKERS.find("ours").expect("ours");
        buffer.edit([(start..start + 4, "manual")], None, cx);
    });
    click("merge-all-Theirs", &mut cx);
    assert_eq!(
        merged.read_with(&cx, |buffer, _| buffer.text()),
        format!("{}theirs\n", MARKERS.replace("ours", "manual"))
    );
    close_tool(&workspace, SaveIntent::Save, &mut cx).await;
    assert!(
        wait.await
            .expect_err("saved markers")
            .to_string()
            .contains("conflict markers")
    );
}

#[gpui::test]
async fn merge_tool_rejects_binary_stages_before_opening(cx: &mut TestAppContext) {
    let (workspace, cx, wait) = tool(["\0\0binary", "ours", "base", ""], cx).await;
    assert!(
        wait.await
            .expect_err("binary stage")
            .to_string()
            .contains("Binary")
    );
    assert!(workspace.read_with(&cx, |workspace, cx| {
        workspace.items_of_type::<MergeView>(cx).next().is_none()
    }));
}

#[gpui::test]
async fn merge_tool_caps_the_three_stages_together(cx: &mut TestAppContext) {
    let local = "a".repeat(32 * 1024 * 1024 - 1);
    let (_workspace, _window, wait) = tool(["b", &local, "c", ""], cx).await;
    assert!(
        wait.await
            .expect_err("combined size")
            .to_string()
            .contains("32 MiB")
    );
}

#[gpui::test]
async fn markerless_git_merge_seeds_clean_changes_and_conflicts_in_one_edit(
    cx: &mut TestAppContext,
) {
    let (fs, project) = project(cx).await;
    let ours = "local\nkeep\nold\nspace\ncommon change\ngap\nleft";
    fs.insert_file(path!("/project/b.txt"), ours.as_bytes().to_vec())
        .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.conflict_stages.insert(
            repo_path("b.txt"),
            ConflictStages {
                base: Some(b"old\nkeep\nold\nspace\nold\ngap\nold".to_vec()),
                ours: Some(ours.as_bytes().to_vec()),
                theirs: Some(b"old\nkeep\nremote\nspace\ncommon change\ngap\nright".to_vec()),
                is_binary: false,
                uses_binary_merge: true,
            },
        );
    })
    .expect("set stages");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    let buffer = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .buffer
            .clone()
    });
    let text = |cx: &VisualTestContext| buffer.read_with(cx, |buffer, _| buffer.text());
    let expected = "local\nkeep\nremote\nspace\ncommon change\ngap\n<<<<<<< LOCAL\nleft\n=======\nright\n>>>>>>> REMOTE\n";
    assert_eq!(text(&cx), expected);
    assert_eq!(
        fs.load(path!("/project/b.txt").as_ref())
            .await
            .expect("disk"),
        ours
    );
    click("merge-Theirs-0", &mut cx);
    assert_eq!(
        text(&cx),
        "local\nkeep\nremote\nspace\ncommon change\ngap\nright\n"
    );
    cx.dispatch_action(Undo);
    assert_eq!(text(&cx), expected);
    cx.dispatch_action(Undo);
    assert_eq!(text(&cx), ours);
}

#[gpui::test]
async fn markerless_git_merge_keeps_manual_resolutions(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/b.txt"), b"mine".to_vec())
        .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state
            .fork_operations
            .conflict_stages
            .get_mut(&repo_path("b.txt"))
            .expect("stages")
            .uses_binary_merge = true;
    })
    .expect("set -merge");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    view.read_with(&cx, |view, cx| {
        let editor = &view
            .editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor;
        assert_eq!(editor.result.read(cx).text(cx), "mine");
        assert!(!view.is_dirty(cx));
    });
}

#[gpui::test]
async fn side_panes_use_the_result_encoding_and_normalize_line_endings(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let utf16 = |text: &str| {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    fs.insert_file(
        path!("/project/b.txt"),
        utf16(&format!("\u{feff}{MARKERS}")),
    )
    .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.conflict_stages.insert(
            repo_path("b.txt"),
            ConflictStages {
                base: None,
                ours: Some(utf16("café\r\n")),
                theirs: Some(utf16("\u{feff}日本語\r\n")),
                ..Default::default()
            },
        );
    })
    .expect("add/add stages");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        let Some(SidePanes::Ready([ours, theirs], _)) =
            &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("missing stage editors");
        };
        assert_eq!(ours.read(cx).text(cx), "café\n");
        assert_eq!(theirs.read(cx).text(cx), "日本語\n");
    });
    assert!(cx.debug_bounds("toggle-base").is_none());
}

#[gpui::test]
async fn stage_highlights_follow_edits_and_base_is_optional(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(
        path!("/project/b.txt"),
        format!("color blue\nkeep\n{MARKERS}").into_bytes(),
    )
    .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.conflict_stages.insert(
            repo_path("b.txt"),
            ConflictStages {
                base: Some(b"color white\nkeep\nbase\n".to_vec()),
                ours: Some(b"color green\nextra\nkeep\nours\n".to_vec()),
                theirs: Some(b"color blue\nkeep\ntheirs\n".to_vec()),
                ..Default::default()
            },
        );
    })
    .expect("set stages");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let (ours, theirs, result) = view.read_with(&cx, |view, cx| {
        let Some(SidePanes::Ready([ours, theirs], _)) =
            &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("stage editors")
        };
        (
            ours.clone(),
            theirs.clone(),
            view.editors
                .get(&repo_path("b.txt"))
                .expect("result")
                .read(cx)
                .editor
                .buffer
                .clone(),
        )
    });
    let highlights = |pane: &Entity<Editor>, cx: &mut VisualTestContext| {
        pane.update_in(cx, |editor, window, cx| {
            editor.all_text_background_highlights(window, cx)
        })
    };
    assert!(
        highlights(&ours, &mut cx)
            .iter()
            .any(|(range, _)| range.start.column() == 6)
    );
    assert!(highlights(&theirs, &mut cx).is_empty());
    click("toggle-base", &mut cx);
    let base = view.read_with(&cx, |view, cx| {
        let Some(SidePanes::Ready(_, navigation)) = &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("stage editors")
        };
        navigation.base_editor.clone().expect("base editor")
    });
    base.update_in(&mut cx, |editor, window, cx| {
        assert!(editor.focus_handle(cx).is_rendered(window));
        assert!(editor.read_only(cx));
        assert_eq!(editor.text(cx), "color white\nkeep\nbase\n");
    });
    click("toggle-base", &mut cx);
    base.update_in(&mut cx, |editor, window, cx| {
        assert!(!editor.focus_handle(cx).is_rendered(window))
    });
    result.update(&mut cx, |buffer, cx| {
        buffer.edit([(6..10, "green\nextra")], None, cx)
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert!(highlights(&ours, &mut cx).is_empty());
    assert!(
        highlights(&theirs, &mut cx)
            .iter()
            .any(|(range, _)| range.start.column() == 6)
    );
}

#[gpui::test]
async fn stage_highlights_include_insertions_adjacent_to_conflict_boundaries(
    cx: &mut TestAppContext,
) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/b.txt"), MARKERS.as_bytes().to_vec())
        .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.conflict_stages.insert(
            repo_path("b.txt"),
            ConflictStages {
                base: Some(b"base\n".to_vec()),
                ours: Some(format!("before\n{MARKERS}after\n").into_bytes()),
                theirs: Some(MARKERS.as_bytes().to_vec()),
                ..Default::default()
            },
        );
    })
    .expect("set stages");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let ours = view.read_with(&cx, |view, cx| {
        let Some(SidePanes::Ready([ours, _], _)) = &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("stage editors")
        };
        ours.clone()
    });
    let starts = ours
        .update_in(&mut cx, |editor, window, cx| {
            editor.all_text_background_highlights(window, cx)
        })
        .into_iter()
        .map(|(range, _)| range.start.row())
        .collect::<Vec<_>>();
    assert!(starts.contains(&DisplayRow(0)), "{starts:?}");
    assert!(starts.contains(&DisplayRow(6)), "{starts:?}");
}

#[gpui::test]
async fn navigating_with_unloaded_side_ranges_arms_scroll_sync(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/b.txt"), MARKERS.repeat(2).into_bytes())
        .await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let merge = view.read_with(&cx, |view, _| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .clone()
    });
    merge.update_in(&mut cx, |merge, window, cx| {
        if let Some(SidePanes::Ready(_, navigation)) = merge.sides.as_mut() {
            navigation.clear_side_ranges_for_test();
        } else {
            panic!("side panes not ready");
        }
        merge.navigate_for_test(1, window, cx);
        let Some(SidePanes::Ready(_, navigation)) = merge.sides.as_ref() else {
            panic!("side panes not ready");
        };
        assert!(navigation.is_syncing_for_test());
    });
    cx.run_until_parked();
    merge.read_with(&cx, |merge, _| {
        let Some(SidePanes::Ready(_, navigation)) = merge.sides.as_ref() else {
            panic!("side panes not ready");
        };
        assert!(!navigation.is_syncing_for_test());
    });
}

#[gpui::test]
async fn navigating_and_scrolling_align_conflicts_across_panes(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let gap = "unchanged\n".repeat(60);
    let longer = format!(
        "{}{}{}",
        "unchanged\n".repeat(30),
        "added\n".repeat(40),
        "unchanged\n".repeat(30)
    );
    fs.insert_file(
        path!("/project/b.txt"),
        format!("{MARKERS}{longer}{MARKERS}{gap}").into_bytes(),
    )
    .await;
    conflict(&fs, GitOperation::Merge);
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        let stages = state
            .fork_operations
            .conflict_stages
            .get_mut(&repo_path("b.txt"))
            .expect("stages");
        stages.ours = Some(format!("ours\n{gap}").repeat(2).into_bytes());
        stages.theirs = Some(format!("theirs\n{longer}theirs\n{gap}").into_bytes());
    })
    .expect("set stages");
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let [result, ours, theirs] = view.read_with(&cx, |view, cx| {
        let Some(SidePanes::Ready([ours, theirs], _)) =
            &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("side panes")
        };
        [
            view.editors
                .get(&repo_path("b.txt"))
                .expect("editor")
                .read(cx)
                .editor
                .result
                .clone(),
            ours.clone(),
            theirs.clone(),
        ]
    });
    click("next-conflict", &mut cx);
    assert!(cx.debug_bounds("merge-Ours-1").is_some());
    for (pane, row) in [(&ours, 61), (&theirs, 101)] {
        pane.update_in(&mut cx, |editor, window, cx| {
            let snapshot = editor.display_snapshot(cx);
            let stripes = editor.gutter_highlights_in_range(
                multi_buffer::Anchor::Min..multi_buffer::Anchor::Max,
                &snapshot,
                cx,
            );
            assert!(
                stripes
                    .iter()
                    .any(|(range, _)| range.start.row() == DisplayRow(row))
            );
            assert!(
                editor
                    .all_text_highlights(window, cx)
                    .iter()
                    .any(|(style, ranges)| {
                        style.fade_out.is_some()
                            && ranges.len() == 1
                            && ranges[0].start.row() == DisplayRow(0)
                    })
            );
        });
    }
    // The second conflict starts on Result row 105, display row 109 after both control blocks.
    let mut previous = 60.;
    for step in 0..=6 {
        result.update_in(&mut cx, |editor, window, cx| {
            let mut position = editor.scroll_position(cx);
            position.y = 106.5 + f64::from(step) / 2.;
            editor.set_scroll_position(position, window, cx);
        });
        cx.run_until_parked();
        let top = ours.update(&mut cx, |editor, cx| editor.scroll_position(cx).y);
        assert!(
            (previous..62.).contains(&top) && (step == 0 || top - previous < 0.2),
            "step {step}: {previous} -> {top}"
        );
        previous = top;
    }
    assert!(previous >= 61.);
    ours.update_in(&mut cx, |editor, window, cx| {
        editor.set_scroll_top_row(DisplayRow(71), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        theirs.update(&mut cx, |editor, cx| editor.scroll_position(cx).y),
        111.
    );
    // Result includes four extra marker lines and two control rows per conflict.
    assert_eq!(
        result.update(&mut cx, |editor, cx| editor.scroll_position(cx).y),
        123.
    );
    click("previous-conflict", &mut cx);
    assert!(cx.debug_bounds("merge-Ours-0").is_some());
}

#[gpui::test]
async fn scrolling_reveals_controls_for_later_conflicts(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/b.txt"), MARKERS.repeat(24).into_bytes())
        .await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.simulate_resize(gpui::size(px(1400.), px(620.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("merge-Ours-0").is_some());
    assert!(cx.debug_bounds("merge-Ours-23").is_none());
    let result = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("result")
            .read(cx)
            .editor
            .result
            .clone()
    });
    result.update_in(&mut cx, |editor, window, cx| {
        let last = editor.display_snapshot(cx).max_point().row();
        editor.set_scroll_top_row(last - 10, window, cx);
    });
    click("merge-Ours-23", &mut cx);
    assert_eq!(
        result.read_with(&cx, |editor, cx| editor.text(cx)),
        format!("{}ours\n", MARKERS.repeat(23))
    );
}

#[gpui::test]
async fn checkbox_edits_survive_switches_and_undo_in_one_step(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let second = "<<<<<<< HEAD\nlocal\n||||||| base\noriginal\n=======\nremote\n>>>>>>> branch";
    let original = format!("{MARKERS}middle\n{second}");
    fs.insert_file(path!("/project/b.txt"), original.clone().into_bytes())
        .await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    let result = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .result
            .clone()
    });
    let text = |cx: &VisualTestContext| result.read_with(cx, |editor, cx| editor.text(cx));
    click("merge-Theirs-0", &mut cx);
    assert_eq!(text(&cx), format!("theirs\nmiddle\n{second}"));
    click("merge-Ours-0", &mut cx);
    assert_eq!(text(&cx), format!("ours\ntheirs\nmiddle\n{second}"));
    click("merge-Theirs-0", &mut cx);
    assert_eq!(text(&cx), format!("ours\nmiddle\n{second}"));
    click("merge-Ours-0", &mut cx);
    assert_eq!(text(&cx), original);
    cx.dispatch_action(Undo);
    assert_eq!(text(&cx), format!("ours\nmiddle\n{second}"));
    select(&view, "a.md", &mut cx);
    select(&view, "b.txt", &mut cx);
    click("merge-all-Ours", &mut cx);
    assert_eq!(text(&cx), "ours\nmiddle\nlocal\n");
    click("merge-all-Theirs", &mut cx);
    let both = "ours\ntheirs\nmiddle\nlocal\nremote\n";
    assert_eq!(text(&cx), both);
    cx.dispatch_action(Undo);
    assert_eq!(text(&cx), "ours\nmiddle\nlocal\n");
    cx.dispatch_action(Redo);
    assert_eq!(text(&cx), both);
    click("merge-reset", &mut cx);
    assert_eq!(text(&cx), original);
    cx.dispatch_action(Undo);
    assert_eq!(text(&cx), both);
}

#[gpui::test]
async fn manual_edits_are_not_overwritten_by_checkboxes_or_reset(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/b.txt"), MARKERS.repeat(2).into_bytes())
        .await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    click("merge-all-Ours", &mut cx);
    let buffer = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("result")
            .read(cx)
            .editor
            .buffer
            .clone()
    });
    buffer.update(&mut cx, |buffer, cx| {
        buffer.edit(
            [(0..0, "before\n"), (1..1, "!"), (5..5, "between\n")],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("merge-Ours-0").is_none());
    click("merge-Theirs-1", &mut cx);
    assert_eq!(
        buffer.read_with(&cx, |buffer, _| buffer.text()),
        "before\no!urs\nbetween\nours\ntheirs\n"
    );
    click("merge-all-Ours", &mut cx);
    assert_eq!(
        buffer.read_with(&cx, |buffer, _| buffer.text()),
        "before\no!urs\nbetween\ntheirs\n"
    );
    click("merge-reset", &mut cx);
    assert_eq!(
        buffer.read_with(&cx, |buffer, _| buffer.text()),
        format!("before\no!urs\nbetween\n{MARKERS}")
    );
}

#[gpui::test]
async fn checkboxes_return_after_mutation_ends(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("merge-Ours-0").is_some());
    // Test windows can refresh the whole window even when Result is cached.
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
    let _observer = view.update(&mut cx, |view, cx| {
        let result = view
            .selected_merge(cx)
            .expect("merge")
            .editor
            .result
            .clone();
        let notifications = notifications.clone();
        cx.observe(&result, move |_, _, _| {
            notifications.set(notifications.get() + 1)
        })
    });
    let (finish, wait) = futures::channel::oneshot::channel::<()>();
    view.update(&mut cx, |view, cx| {
        let task = cx.spawn(async move |_, _| {
            wait.await?;
            Ok(())
        });
        view.track(task, Some(repo_path("b.txt")), cx);
    });
    cx.run_until_parked();
    assert!(notifications.replace(0) > 0, "Result notified at start");
    assert!(cx.debug_bounds("merge-Ours-0").is_none());
    finish.send(()).expect("finish mutation");
    cx.run_until_parked();
    assert!(notifications.get() > 0, "Result notified at completion");
    assert!(cx.debug_bounds("merge-Ours-0").is_some());
}

#[gpui::test]
async fn reloaded_markers_get_checkboxes(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    assert!(cx.debug_bounds("merge-Ours-0").is_some());
    let updated = MARKERS.replace("ours", "new local text");
    fs.insert_file(path!("/project/b.txt"), updated.clone().into_bytes())
        .await;
    cx.run_until_parked();
    let result = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .result
            .clone()
    });
    assert_eq!(result.read_with(&cx, |editor, cx| editor.text(cx)), updated);
    click("merge-Ours-0", &mut cx);
    assert_eq!(
        result.read_with(&cx, |editor, cx| editor.text(cx)),
        "new local text\n"
    );
    click("merge-reset", &mut cx);
    assert_eq!(result.read_with(&cx, |editor, cx| editor.text(cx)), updated);
}

#[gpui::test]
async fn header_preserves_manual_edits_while_reloaded_markers_are_parsing(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    let buffer = view.update(&mut cx, |view, cx| {
        let buffer = view
            .editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .buffer
            .clone();
        cx.subscribe(&buffer, |_, buffer, event, cx| {
            if matches!(event, language::BufferEvent::Reloaded) {
                let start = MARKERS.find("ours").expect("ours");
                buffer.update(cx, |buffer, cx| {
                    buffer.edit([(start..start + 4, "manual")], None, cx);
                });
            }
        })
        .detach();
        buffer
    });
    fs.insert_file(path!("/project/b.txt"), MARKERS.repeat(2).into_bytes())
        .await;
    cx.run_until_parked();
    click("merge-all-Theirs", &mut cx);
    assert_eq!(
        buffer.read_with(&cx, |buffer, _| buffer.text()),
        format!("{}theirs\n", MARKERS.replace("ours", "manual"))
    );
}

#[gpui::test]
async fn checkbox_choice_survives_reload_that_loses_to_an_edit(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let buffer = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .buffer
            .clone()
    });
    let position = cx.debug_bounds("merge-Ours-0").expect("ours").center();
    cx.simulate_mouse_down(
        position,
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    let reload = buffer.update(&mut cx, |buffer, cx| buffer.reload(cx));
    // The click must land after reload snapshots the buffer for the diff but
    // before it applies the diff. A full simulated click would drain both tasks.
    assert!(cx.executor().tick());
    while cx.dispatcher.tick(true) {}
    assert!(cx.executor().tick());
    cx.simulate_mouse_up(
        position,
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(reload.await.is_err());
    assert!(buffer.read_with(&cx, |buffer, _| buffer.has_conflict()));
    assert_eq!(buffer.read_with(&cx, |buffer, _| buffer.text()), "ours\n");
    click("merge-reset", &mut cx);
    assert_eq!(buffer.read_with(&cx, |buffer, _| buffer.text()), MARKERS);
}

#[gpui::test]
async fn empty_choice_controls_stay_above_the_next_conflict(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let first = "<<<<<<< HEAD\n=======\nfirst\n>>>>>>> topic\n";
    let second = "<<<<<<< HEAD\n=======\nsecond\n>>>>>>> topic\n";
    let empty = "<<<<<<< HEAD\n=======\n>>>>>>> topic\n";
    let original = format!("{first}{second}{empty}");
    fs.insert_file(path!("/project/b.txt"), original.clone().into_bytes())
        .await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "b.txt", &mut cx);
    click("merge-Ours-0", &mut cx);
    let first = cx.debug_bounds("merge-Ours-0").expect("empty result");
    let second = cx
        .debug_bounds("merge-Ours-1")
        .expect("unresolved conflict");
    assert!(first.top() < second.top(), "{first:?} vs {second:?}");
    let result = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("b.txt"))
            .expect("editor")
            .read(cx)
            .editor
            .result
            .clone()
    });
    let text = |cx: &VisualTestContext| result.read_with(cx, |editor, cx| editor.text(cx));
    click("merge-all-Ours", &mut cx);
    assert_eq!(text(&cx), "");
    click("merge-Theirs-2", &mut cx);
    click("merge-Ours-2", &mut cx);
    assert_eq!(text(&cx), "");
    click("merge-Ours-2", &mut cx);
    click("merge-Theirs-1", &mut cx);
    click("merge-Theirs-0", &mut cx);
    assert_eq!(text(&cx), "first\nsecond\n");
    click("merge-all-Theirs", &mut cx);
    assert_eq!(text(&cx), "");
    click("merge-reset", &mut cx);
    assert_eq!(text(&cx), original);
}

#[gpui::test]
async fn real_merge_from_terminal_to_continue(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    let tree =
        util::test::TempTree::new(json!({".git": {}, "file": "base\n", "resolved": "base\n"}));
    let git = async |arguments: &[&str]| {
        let output = util::command::new_command("git")
            .current_dir(tree.path())
            .env("GIT_CONFIG_GLOBAL", "")
            .env("GIT_CONFIG_SYSTEM", "")
            .args(arguments)
            .output()
            .await
            .expect("run git");
        assert_eq!(
            output.status.success(),
            arguments.first() != Some(&"merge"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("git output")
    };
    git(&["config", "user.name", "Test"]).await;
    git(&["config", "user.email", "test@example.com"]).await;
    git(&["add", "file", "resolved"]).await;
    git(&["commit", "-m", "base"]).await;
    git(&["checkout", "-b", "topic"]).await;
    for name in ["file", "resolved"] {
        std::fs::write(tree.path().join(name), "theirs\n").expect("topic file");
    }
    git(&["commit", "-am", "topic"]).await;
    git(&["checkout", "main"]).await;
    for name in ["file", "resolved"] {
        std::fs::write(tree.path().join(name), "ours\n").expect("main file");
    }
    git(&["commit", "-am", "main"]).await;
    git(&["merge", "topic"]).await;
    git(&["checkout", "--ours", "--", "resolved"]).await;

    let project = Project::test(fs::RealFs::new(None, cx.executor()), [tree.path()], cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    let repository = project.read_with(&cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    repository
        .update(&mut cx, |repository, _| repository.barrier())
        .await
        .expect("initial scan");
    workspace.read_with(&cx, |workspace, cx| {
        assert!(workspace.has_notification(&notification_id(repository.read(cx).id)))
    });
    let view = tab(&workspace, &mut cx);
    select(&view, "resolved", &mut cx);
    view.condition::<ItemEvent>(&cx, |view, _| view.load.is_none())
        .await;
    view.read_with(&cx, |view, cx| {
        let editor = &view.selected_merge(cx).expect("resolved").editor;
        assert_eq!(editor.result.read(cx).text(cx), "ours\n");
        assert!(!view.is_dirty(cx));
    });
    view.update(&mut cx, ConflictResolutionView::mark_resolved);
    view.condition::<ItemEvent>(&cx, |view, _| view.mutation.is_none())
        .await;
    assert_eq!(git(&["show", ":resolved"]).await, "ours\n");
    select(&view, "file", &mut cx);
    view.condition::<ItemEvent>(&cx, |view, _| view.load.is_none())
        .await;
    cx.run_until_parked();
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    view.update_in(&mut cx, |view, window, cx| {
        let Some(SidePanes::Ready([ours, theirs], _)) =
            &view.selected_merge(cx).expect("merge").sides
        else {
            panic!("stage editors");
        };
        for (side, expected) in [(ours, "ours\n"), (theirs, "theirs\n")] {
            assert_eq!(side.read(cx).text(cx), expected);
            assert!(side.read(cx).read_only(cx));
            assert!(side.focus_handle(cx).is_rendered(window));
        }
        let result = &view
            .editors
            .get(&repo_path("file"))
            .expect("editor")
            .read(cx)
            .editor;
        assert!(!result.result.read(cx).read_only(cx));
        assert!(result.result.focus_handle(cx).is_rendered(window));
    });
    click("merge-Ours-0", &mut cx);
    click("merge-Theirs-0", &mut cx);
    view.update(&mut cx, ConflictResolutionView::mark_resolved);
    assert!(view.read_with(&cx, |view, cx| view.is_dirty(cx) && view.mutation.is_none()));
    view.update_in(&mut cx, |view, window, cx| {
        view.save(SaveOptions::default(), project, window, cx)
    })
    .await
    .expect("save");
    view.update(&mut cx, ConflictResolutionView::mark_resolved);
    view.condition::<ItemEvent>(&cx, |view, _| view.mutation.is_none())
        .await;
    view.read_with(&cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error)
    });
    assert_eq!(git(&["show", ":file"]).await, "ours\ntheirs\n");
    repository
        .condition::<RepositoryEvent>(&cx, |repository, _| {
            repository.status_summary().conflict == 0
        })
        .await;
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        view.run_operation(OperationAction::Continue, window, cx);
    });
    view.condition::<ItemEvent>(&cx, |view, _| view.mutation.is_none())
        .await;
    view.read_with(&cx, |view, cx| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(repository.read(cx).merge.operation.is_none());
    });
    assert_eq!(git(&["show", "HEAD:file"]).await, "ours\ntheirs\n");
    assert_eq!(
        git(&["rev-list", "--count", "--parents", "--merges", "HEAD"])
            .await
            .trim(),
        "1"
    );
}

#[gpui::test]
async fn notifies_once_per_operation_even_for_external_merges(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    assert!(cx.update(|window, cx| window.is_action_available(&ResolveConflicts, cx)));
    let id = project.read_with(&cx, |project, cx| {
        assert!(resolve_button(project).is_some());
        notification_id(
            project
                .active_repository(cx)
                .expect("repository")
                .read(cx)
                .id,
        )
    });
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    workspace.update(&mut cx, |workspace, cx| {
        assert!(workspace.has_notification(&id));
        assert!(
            workspace
                .items_of_type::<ConflictResolutionView>(cx)
                .next()
                .is_none()
        );
        workspace.dismiss_notification(&id, cx);
    });
    fs.insert_tree(path!("/project"), json!({"other": "unrelated change"}))
        .await;
    cx.run_until_parked();
    assert!(!workspace.read_with(&cx, |workspace, _| workspace.has_notification(&id)));
    let view = tab(&workspace, &mut cx);
    assert_eq!(view, tab(&workspace, &mut cx));
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Abort, window, cx)
    });
    cx.simulate_prompt_answer("Abort");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(view.repository.read(cx).merge.operation, None);
        assert!(view.files.is_empty());
    });
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |workspace, _| workspace.has_notification(&id)));
}

#[gpui::test]
async fn no_notification_button_or_action_in_remote_projects(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    project.update(cx, |project, _| project.mark_as_collab_for_testing());
    let (workspace, mut cx) = window(project.clone(), cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    workspace.read_with(&cx, |workspace, cx| {
        let project = project.read(cx);
        assert!(resolve_button(project).is_none());
        let repository = project.active_repository(cx).expect("repository");
        assert_eq!(
            repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(!workspace.has_notification(&notification_id(repository.read(cx).id)));
    });
    assert!(!cx.update(|window, cx| window.is_action_available(&ResolveConflicts, cx)));
}

#[gpui::test]
async fn unsaved_resolution_survives_switch_and_close_prompts(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        let result = view
            .selected_merge(cx)
            .expect("first editor")
            .editor
            .result
            .clone();
        result.update(cx, |editor, cx| {
            editor.set_text("my resolution", window, cx)
        });
    });
    select(&view, "b.txt", &mut cx);
    view.read_with(&cx, |view, cx| {
        assert!(view.is_dirty(cx));
        assert_eq!(view.editors.len(), 2);
        assert!(!view.can_run(OperationAction::Abort, cx));
    });
    let pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    let close = pane.update_in(&mut cx, |pane, window, cx| {
        pane.close_item_by_id(view.entity_id(), SaveIntent::Close, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    close.await.expect("cancel close");
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state
            .fork_operations
            .conflict_stages
            .get_mut(&repo_path("a.md"))
            .expect("a.md stages")
            .is_binary = true;
    })
    .expect("replace stages");
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        assert!(matches!(view.preview, Some(Preview::WholeFile(_))));
        assert_eq!(view.editors.len(), 1, "release clean editors");
        let editor = &view
            .editors
            .get(&repo_path("a.md"))
            .expect("retained editor")
            .read(cx)
            .editor;
        assert_eq!(editor.result.read(cx).text(cx), "my resolution");
        assert!(editor.result.focus_handle(cx).is_rendered(window));
    });
    assert_eq!(
        fs.load(path!("/project/a.md").as_ref())
            .await
            .expect("working file"),
        MARKERS
    );
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.unmerged_paths.clear();
    })
    .expect("stage externally");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(view.repository.read(cx).status_summary().conflict, 0);
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(!view.can_run(OperationAction::Continue, cx));
    });
}

#[gpui::test]
async fn externally_staging_dirty_files_preserves_selection_and_path_order(
    cx: &mut TestAppContext,
) {
    let (fs, project) = project(cx).await;
    fs.insert_tree(
        path!("/project"),
        json!({"d.txt": MARKERS, "e.txt": MARKERS}),
    )
    .await;
    conflict_in_files(
        &fs,
        GitOperation::Merge,
        &["a.md", "b.txt", "c.bin", "d.txt", "e.txt"],
    );
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    for name in ["e.txt", "d.txt", "b.txt", "a.md"] {
        select(&view, name, &mut cx);
        click("merge-Ours-0", &mut cx);
    }
    for name in ["a.md", "b.txt", "d.txt", "e.txt"] {
        fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
            state.unmerged_paths.remove(&repo_path(name));
        })
        .expect("stage externally");
        cx.run_until_parked();
    }
    view.update_in(&mut cx, |view, window, cx| {
        let result = &view
            .editors
            .get(&repo_path("a.md"))
            .expect("retained editor")
            .read(cx)
            .editor
            .result;
        assert!(result.focus_handle(cx).is_rendered(window));
        assert!(result.read(cx).is_dirty(cx));
        assert_eq!(result.read(cx).text(cx), "ours\n");
        assert_eq!(
            view.files,
            ["c.bin", "a.md", "b.txt", "d.txt", "e.txt"].map(repo_path)
        );
    });
}

async fn open_editor(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let path = workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .active_repository(cx)
            .expect("repository")
            .read(cx)
            .repo_path_to_project_path(&repo_path(name), cx)
            .expect("project path")
    });
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        })
        .await
        .expect("open file")
        .downcast::<Editor>()
        .expect("editor")
}

#[gpui::test]
async fn ordinary_editors_keep_one_inline_row_per_conflict(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    fs.insert_file(path!("/project/a.md"), MARKERS.repeat(24).into_bytes())
        .await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let editor = open_editor(&workspace, "a.md", &mut cx).await;
    cx.run_until_parked();
    editor.update(&mut cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let heights = snapshot
            .blocks_in_range(DisplayRow(0)..snapshot.max_point().row())
            .map(|(_, block)| block.height())
            .collect::<Vec<_>>();
        assert_eq!(heights, vec![1; 24]);
    });
    assert!(cx.debug_bounds("merge-Ours-0").is_none());
}

#[gpui::test]
async fn unsaved_resolution_in_ordinary_editor_blocks_abort(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let editor = open_editor(&workspace, "a.md", &mut cx).await;
    let view = tab(&workspace, &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.editors.is_empty());
        view.run_operation(OperationAction::Abort, window, cx);
    });
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.set_text("ordinary tab edit", window, cx);
    });
    cx.simulate_prompt_answer("Abort");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("a.md"))
        );
        assert_eq!(editor.read(cx).text(cx), "ordinary tab edit");
    });
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Abort, window, cx);
    });
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn dirty_ordinary_editor_blocks_continue_after_external_staging(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        state.refs.insert("MERGE_HEAD".into(), "merge-sha".into());
    })
    .expect("set merge head");
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    fs.insert_tree(
        path!("/project"),
        json!({"a.md": "resolved", "b.txt": "resolved"}),
    )
    .await;
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        for name in ["a.md", "b.txt"] {
            state.unmerged_paths.remove(&repo_path(name));
            state
                .index_contents
                .insert(repo_path(name), b"resolved".to_vec());
        }
    })
    .expect("stage text files externally");
    cx.run_until_parked();
    select(&view, "c.bin", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        view.resolve(ConflictResolution::Ours, window, cx);
    });
    cx.simulate_prompt_answer("Use Ours");
    cx.run_until_parked();
    let editor = open_editor(&workspace, "a.md", &mut cx).await;
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.set_text("unsaved edit after staging", window, cx);
    });
    assert_eq!(view, tab(&workspace, &mut cx));
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        assert!(view.editors.is_empty());
        view.run_operation(OperationAction::Continue, window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("a.md"))
        );
    });
}

#[gpui::test]
async fn switching_files_during_validation_identifies_the_failing_file(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        view.mark_resolved(cx);
        view.select(repo_path("b.txt"), window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, _| {
        assert_eq!(view.selected, Some(repo_path("b.txt")));
        let error = view.error.as_ref().expect("validation failure");
        assert!(
            error.starts_with("a.md: Remove the conflict marker on line 1 "),
            "{error}"
        );
    });
}

#[gpui::test]
async fn mark_resolved_checks_saved_snapshot_and_accepts_markdown(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    let editor = view.read_with(&cx, |view, cx| {
        view.editors
            .get(&repo_path("a.md"))
            .expect("editor")
            .read(cx)
            .editor
            .result
            .clone()
    });
    let staged = || {
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            state.index_contents.get(&repo_path("a.md")).cloned()
        })
        .expect("read index")
    };
    for (text, marker_line) in [
        (MARKERS, Some(1)),
        ("before\n>>>>>>> branch\n", Some(2)),
        ("||||||| base\n", Some(1)),
        ("<<<<<<< HEAD\n", Some(1)),
        ("<<<<<<<<<< HEAD\n", Some(1)),
        ("|||||||\n", Some(1)),
        ("x\n>>>>>>>", Some(2)),
        ("Heading\n=======\n", None),
    ] {
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.set_text(text, window, cx)
        });
        view.update(&mut cx, ConflictResolutionView::mark_resolved);
        cx.run_until_parked();
        assert!(staged().is_none());
        view.update_in(&mut cx, |view, window, cx| {
            view.save(
                SaveOptions {
                    format: false,
                    ..Default::default()
                },
                project.clone(),
                window,
                cx,
            )
        })
        .await
        .expect("save");
        cx.run_until_parked();
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), text);
        view.update(&mut cx, ConflictResolutionView::mark_resolved);
        cx.run_until_parked();
        if let Some(line) = marker_line {
            assert!(staged().is_none(), "staged {text:?}");
            view.read_with(&cx, |view, _| {
                let error = view.error.as_ref().expect("marker warning");
                assert!(error.contains(&format!("on line {line} ")), "{error}");
                assert!(error.contains("stage the file from the Git panel"));
            });
        } else {
            assert_eq!(staged().as_deref(), Some(text.as_bytes()));
        }
    }
}

#[gpui::test]
async fn only_the_selected_file_loads_and_superseded_loads_are_dropped(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Rebase);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    let completed = std::rc::Rc::new(std::cell::Cell::new(false));
    view.update_in(&mut cx, |view, window, cx| {
        assert_eq!(view.files.len(), 3);
        assert!(view.load.is_none() && view.preview.is_none() && view.editors.is_empty());
        view.select(repo_path("a.md"), window, cx);
        let first = view.load.take().expect("first load");
        view.load = Some(cx.spawn({
            let completed = completed.clone();
            async move |_, _| {
                first.await;
                completed.set(true);
            }
        }));
        view.select(repo_path("c.bin"), window, cx);
    });
    cx.run_until_parked();
    assert!(!completed.get());
    assert_eq!(std::rc::Rc::strong_count(&completed), 1);
    view.read_with(&cx, |view, _| {
        assert!(view.editors.is_empty());
        assert!(
            matches!(&view.preview, Some(Preview::WholeFile(summary)) if summary.contains("Binary"))
        );
    });
    let oversized = ConflictStagesTooLarge {
        path: repo_path("large"),
        limit_bytes: 1,
    };
    assert!(matches!(
        Preview::from_stages(Err(oversized.into())),
        Err(Preview::WholeFile(summary)) if summary.contains("too large")
    ));
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Skip, window, cx)
    });
    cx.simulate_prompt_answer("Skip");
    cx.run_until_parked();
    assert!(view.read_with(&cx, |view, cx| {
        view.repository.read(cx).merge.operation.is_none()
    }));
}

#[gpui::test]
async fn operation_bar_shows_skip_for_sequenced_operations(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    cx.simulate_accessibility_activation();
    let view = tab(&workspace, &mut cx);
    for operation in [
        GitOperation::Merge,
        GitOperation::CherryPick,
        GitOperation::Revert,
        GitOperation::Rebase,
    ] {
        conflict(&fs, operation);
        cx.run_until_parked();
        let tree = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().expect("operation bar")
        });
        assert!(tree.contains("\"Continue\""), "{operation:?}: {tree}");
        assert_eq!(
            tree.contains("\"Skip\""),
            operation != GitOperation::Merge,
            "{operation:?}"
        );
        assert_eq!(
            view.read_with(&cx, |view, cx| view.can_run(OperationAction::Skip, cx)),
            operation != GitOperation::Merge,
            "{operation:?}"
        );
    }
    for (path, resolution, label, expected) in [
        (
            "a.md",
            ConflictResolution::Ours,
            "Use Rebase Target",
            "ours",
        ),
        (
            "b.txt",
            ConflictResolution::Theirs,
            "Use Replayed Commit",
            "theirs",
        ),
    ] {
        select(&view, path, &mut cx);
        view.update_in(&mut cx, |view, window, cx| {
            view.resolve(resolution, window, cx)
        });
        cx.simulate_prompt_answer(label);
        cx.run_until_parked();
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            assert_eq!(
                state
                    .index_contents
                    .get(&repo_path(path))
                    .map(Vec::as_slice),
                Some(expected.as_bytes())
            );
        })
        .expect("read index");
    }
}

#[gpui::test]
async fn whole_file_choices_stage_before_continue(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    for (name, choice, answer, expected) in [
        ("a.md", ConflictResolution::Ours, "Use Ours", Some("ours")),
        (
            "c.bin",
            ConflictResolution::Theirs,
            "Use Theirs",
            Some("theirs"),
        ),
        ("b.txt", ConflictResolution::Delete, "Delete", None),
    ] {
        select(&view, name, &mut cx);
        view.update_in(&mut cx, |view, window, cx| {
            assert!(!view.can_run(OperationAction::Continue, cx));
            assert!(!view.can_run(OperationAction::Skip, cx));
            view.resolve(choice, window, cx);
        });
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            assert!(!state.unmerged_paths.contains_key(&repo_path(name)));
            assert_eq!(
                state
                    .index_contents
                    .get(&repo_path(name))
                    .map(Vec::as_slice),
                expected.map(str::as_bytes)
            );
        })
        .expect("read index");
    }
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        view.run_operation(OperationAction::Continue, window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert!(view.error.is_none());
        assert_eq!(view.repository.read(cx).merge.operation, None);
        assert!(view.files.is_empty());
    });
}
