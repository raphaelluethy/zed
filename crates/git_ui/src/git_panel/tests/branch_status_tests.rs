use super::*;

#[gpui::test]
async fn status_follows_checkout_with_panel_closed(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git":{}}), &[]).await;
    mount_git_panel(&workspace, &panel, &mut cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.close_panel::<GitPanel>(window, cx)
    });
    let git_dir = Path::new(path!("/project/.git"));
    fs.set_branch_name(git_dir, Some("topic"));
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-status-branch-topic").is_some());
    fs.set_branch_name(git_dir, None::<String>);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-status-sync").is_none());
    assert!(cx.debug_bounds("git-status-branch-topic").is_none());
}

#[gpui::test]
async fn synchronized_branch_fetches_from_status_bar(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git":{}}), &[]).await;
    let git_dir = Path::new(path!("/project/.git"));
    fs.with_git_state(git_dir, true, |state| {
        state.branch_upstreams.insert(
            "topic".into(),
            Upstream {
                ref_name: "refs/remotes/origin/topic".into(),
                tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                    ahead: 0,
                    behind: 0,
                }),
            },
        );
    })
    .expect("repository");
    fs.set_branch_name(git_dir, Some("topic"));
    mount_git_panel(&workspace, &panel, &mut cx);
    let bounds = cx.debug_bounds("git-status-sync").expect("sync button");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    fs.with_git_state(git_dir, false, |state| {
        assert!(matches!(
            state.fetches.lock().as_slice(),
            [FetchOptions::All]
        ));
    })
    .expect("repository");
}
