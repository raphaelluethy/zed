use super::*;

const HEAD: &str = "one\ntwo\nthree\nfour\nfive\n";
const INDEX: &str = "ONE\ntwo\nthree\nfour\nFIVE\n";
const WORKTREE: &str = "ONE\nTWO\nthree\nFOUR\nFIVE\n";

async fn partial_file(
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<GitPanel>, VisualTestContext) {
    init_test(cx);
    let (fs, panel, mut cx) = setup_git_panel_with_index_contents(
        cx,
        &[("file", HEAD)],
        &[("file", INDEX)],
        json!({".git": {}, "file": WORKTREE}),
    )
    .await;
    let workspace = panel.read_with(&cx, |panel, _| {
        panel.workspace.upgrade().expect("workspace")
    });
    mount_git_panel(&workspace, &panel, &mut cx);
    workspace.update_in(&mut cx, Workspace::focus_panel::<GitPanel>);
    draw_panel_frames(&mut cx);
    (fs, panel, cx)
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    draw_panel_frames(cx);
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw_panel_frames(cx);
}

#[gpui::test]
async fn keyboard_toggles_hunks_for_the_selected_file(cx: &mut TestAppContext) {
    let (_, _, mut cx) = partial_file(cx).await;
    cx.update(|_, cx| load_default_and_vim_keymaps(cx));
    cx.dispatch_action(FocusChanges);
    cx.dispatch_action(LastEntry);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_some());
    assert!(cx.debug_bounds("git-hunks-Staged-file").is_none());
    cx.simulate_keystrokes("alt-h");
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
    cx.simulate_keystrokes("alt-h");
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_none());
}

#[gpui::test]
async fn hovering_an_unselected_file_shows_its_hunk_toggle(cx: &mut TestAppContext) {
    let (_, panel, mut cx) = partial_file(cx).await;
    cx.dispatch_action(FirstEntry);
    draw_panel_frames(&mut cx);
    let selected = panel.read_with(&cx, |panel, _| panel.selected_entry);
    let (row, bounds) = panel.read_with(&cx, |panel, _| {
        let row = panel
            .entry_by_path_in_section(&repo_path("file"), Section::Unstaged)
            .expect("unstaged row");
        let bounds = panel
            .scroll_handle
            .0
            .borrow()
            .base_handle
            .bounds_for_item(row)
            .expect("row bounds");
        (row, bounds)
    });
    assert_ne!(selected, Some(row));
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_none());

    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_some());

    let header = cx
        .debug_bounds("git-panel-changes-header")
        .expect("changes header");
    cx.simulate_mouse_move(header.center(), None, Modifiers::default());
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_none());
    assert!(cx.debug_bounds("git-hunks-Staged-file").is_some());

    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_some());

    panel.update_in(&mut cx, |panel, window, cx| {
        panel.deploy_panel_context_menu(header.center(), None, false, window, cx);
    });
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunks-Unstaged-file").is_none());
    cx.dispatch_action(menu::Cancel);
    draw_panel_frames(&mut cx);
}

#[gpui::test]
async fn stage_only_one_worktree_hunk(cx: &mut TestAppContext) {
    let (fs, _, mut cx) = partial_file(cx).await;
    cx.dispatch_action(LastEntry);
    click("git-hunks-Unstaged-file", &mut cx);
    click("git-hunk-Stage-Line 4", &mut cx);
    assert_eq!(
        worktree_and_index(&fs, "file").await,
        (
            WORKTREE.into(),
            Some("ONE\ntwo\nthree\nFOUR\nFIVE\n".into())
        )
    );
}

#[gpui::test]
async fn unstage_only_one_index_hunk(cx: &mut TestAppContext) {
    let (fs, _, mut cx) = partial_file(cx).await;
    cx.dispatch_action(FirstEntry);
    click("git-hunks-Staged-file", &mut cx);
    click("git-hunk-Unstage-Line 1", &mut cx);
    assert_eq!(
        worktree_and_index(&fs, "file").await,
        (
            WORKTREE.into(),
            Some("one\ntwo\nthree\nfour\nFIVE\n".into())
        )
    );
}

#[gpui::test]
async fn collapsing_one_section_leaves_the_other_expanded(cx: &mut TestAppContext) {
    let (_, _, mut cx) = partial_file(cx).await;
    cx.dispatch_action(FirstEntry);
    click("git-hunks-Staged-file", &mut cx);
    cx.dispatch_action(LastEntry);
    click("git-hunks-Unstaged-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Unstage-Line 1").is_some());
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
    cx.dispatch_action(FirstEntry);
    click("git-hunks-Staged-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Unstage-Line 1").is_none());
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
}

#[gpui::test]
async fn collapsed_file_stays_closed_when_load_finishes(cx: &mut TestAppContext) {
    let (_, _, mut cx) = partial_file(cx).await;
    cx.dispatch_action(LastEntry);
    draw_panel_frames(&mut cx);
    let bounds = cx.debug_bounds("git-hunks-Unstaged-file").expect("toggle");
    for _ in 0..2 {
        cx.simulate_click(bounds.center(), Modifiers::default());
    }
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_none());
    click("git-hunks-Unstaged-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
}

#[gpui::test]
async fn status_refresh_closes_the_previous_diff(cx: &mut TestAppContext) {
    let (fs, _, mut cx) = partial_file(cx).await;
    cx.dispatch_action(LastEntry);
    click("git-hunks-Unstaged-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
    fs.set_index_for_repo(
        path!("/project/.git").as_ref(),
        &[("file", INDEX.into()), ("other", HEAD.into())],
    );
    cx.run_until_parked();
    cx.executor().advance_clock(2 * UPDATE_DEBOUNCE);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
    fs.set_index_for_repo(path!("/project/.git").as_ref(), &[("file", HEAD.into())]);
    cx.run_until_parked();
    cx.executor().advance_clock(2 * UPDATE_DEBOUNCE);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_none());
    cx.dispatch_action(LastEntry);
    click("git-hunks-Unstaged-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Lines 1–2").is_some());
}

#[gpui::test]
async fn ninth_expansion_closes_the_oldest_file(cx: &mut TestAppContext) {
    init_test(cx);
    let mut tree = json!({".git": {}});
    let files = ["a", "b", "c", "d", "e", "f", "g", "h", "i"].map(|name| {
        tree[name] = json!(if name == "i" {
            "one\nTWO\n"
        } else {
            "ONE\ntwo\n"
        });
        (name, "one\ntwo\n")
    });
    let (_, panel, mut cx) = setup_git_panel_with_index_contents(cx, &files, &files, tree).await;
    let workspace = panel.read_with(&cx, |panel, _| {
        panel.workspace.upgrade().expect("workspace")
    });
    mount_git_panel(&workspace, &panel, &mut cx);
    workspace.update_in(&mut cx, Workspace::focus_panel::<GitPanel>);
    draw_panel_frames(&mut cx);
    cx.dispatch_action(LastEntry);
    for _ in 0..8 {
        cx.dispatch_action(inline_hunks::ToggleHunks);
        cx.run_until_parked();
        cx.dispatch_action(PreviousEntry);
    }
    cx.dispatch_action(LastEntry);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_some());
    cx.dispatch_action(FirstEntry);
    cx.dispatch_action(inline_hunks::ToggleHunks);
    cx.run_until_parked();
    cx.dispatch_action(LastEntry);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-hunk-Stage-Line 2").is_none());
    assert!(cx.debug_bounds("git-hunk-Stage-Line 1").is_some());
}

#[gpui::test]
async fn tree_view_shows_both_diffs_and_saves_before_staging(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().tree_view = Some(true);
            });
        });
    });
    let (fs, panel, mut cx) = setup_git_panel_with_index_contents(
        cx,
        &[("file", HEAD)],
        &[("file", INDEX)],
        json!({".git": {}, "file": WORKTREE}),
    )
    .await;
    let workspace = panel.read_with(&cx, |panel, _| {
        panel.workspace.upgrade().expect("workspace")
    });
    let project = workspace.read_with(&cx, |workspace, _| workspace.project().clone());
    let buffer = project
        .update(&mut cx, |project, cx| {
            let path = project
                .find_project_path(path!("/project/file"), cx)
                .expect("file");
            project.open_buffer(path, cx)
        })
        .await
        .expect("open file");
    buffer.update(&mut cx, |buffer, cx| {
        buffer.edit([(4..7, "edited")], None, cx);
    });
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_panel.get_or_insert_default().group_by = Some(GitPanelGroupBy::Status);
            });
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(2 * UPDATE_DEBOUNCE);
    mount_git_panel(&workspace, &panel, &mut cx);
    workspace.update_in(&mut cx, Workspace::focus_panel::<GitPanel>);
    cx.dispatch_action(FirstEntry);
    click("git-hunks-Tracked-file", &mut cx);
    assert!(cx.debug_bounds("git-hunk-Unstage-Line 1").is_some());
    click("git-hunk-Stage-Line 2", &mut cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(
        worktree_and_index(&fs, "file").await,
        (WORKTREE.into(), Some(INDEX.into()))
    );
    click("git-hunk-Stage-Line 2", &mut cx);
    cx.simulate_prompt_answer("Save and Stage");
    cx.run_until_parked();
    assert_eq!(
        worktree_and_index(&fs, "file").await,
        (
            "ONE\nedited\nthree\nFOUR\nFIVE\n".into(),
            Some("ONE\nedited\nthree\nfour\nFIVE\n".into())
        )
    );
}
