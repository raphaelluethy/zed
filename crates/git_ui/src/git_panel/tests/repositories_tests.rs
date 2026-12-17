use super::*;

#[gpui::test]
async fn single_repository_has_no_section(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    mount_git_panel(&workspace, &panel, &mut cx);
    assert!(cx.debug_bounds("git-repositories").is_none());
}

#[gpui::test]
async fn repositories_can_be_collapsed_and_selected(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    mount_git_panel(&workspace, &panel, &mut cx);
    let click = |selector: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx.debug_bounds(selector).expect("visible row");
        cx.simulate_click(bounds.center(), Modifiers::default());
        draw_panel_frames(cx);
    };
    assert!(cx.debug_bounds("git-repository-0").is_none());
    click("git-repositories", &mut cx);
    for (selector, name) in [
        ("git-repository-1", "project"),
        ("git-repository-0", "nested"),
    ] {
        click(selector, &mut cx);
        project.read_with(&cx, |project, cx| {
            let repository = project.active_repository(cx).expect("selected repository");
            assert_eq!(repository.read(cx).display_name(), name);
        });
    }
    click("git-repositories", &mut cx);
    assert!(cx.debug_bounds("git-repository-0").is_none());
}

#[gpui::test]
async fn cancelling_fetch_all_stops_after_the_first_repository(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    for path in [path!("/project/.git"), path!("/project/nested/.git")] {
        fs.with_git_state(path.as_ref(), false, |state| {
            state.fetch_prompt = Some("Password:".into())
        })
        .expect("fake repository");
    }
    mount_git_panel(&workspace, &panel, &mut cx);
    cx.dispatch_action(repositories::FetchAllRepositories);
    draw_panel_frames(&mut cx);
    assert!(workspace.read_with(&cx, |workspace, cx| {
        workspace.active_modal::<AskPassModal>(cx).is_some()
    }));
    cx.dispatch_action(menu::Cancel);
    draw_panel_frames(&mut cx);
    workspace.read_with(&cx, |workspace, cx| {
        assert!(workspace.active_modal::<AskPassModal>(cx).is_none());
        assert!(workspace.notification_ids().is_empty());
    });
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        assert!(
            state.fetches.lock().is_empty(),
            "nested sorts before project"
        );
    })
    .expect("second repository");
}

#[gpui::test]
async fn fetch_all_includes_inactive_repositories(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    mount_git_panel(&workspace, &panel, &mut cx);
    cx.dispatch_action(repositories::FetchAllRepositories);
    cx.run_until_parked();
    for path in [path!("/project/.git"), path!("/project/nested/.git")] {
        fs.with_git_state(path.as_ref(), false, |state| {
            assert!(matches!(
                state.fetches.lock().as_slice(),
                [FetchOptions::All]
            ));
        })
        .expect("fake repository");
    }
}

#[gpui::test]
async fn pull_all_reports_repositories_without_an_upstream(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    mount_git_panel(&workspace, &panel, &mut cx);
    cx.dispatch_action(repositories::PullAllRepositories);
    draw_panel_frames(&mut cx);
    assert!(workspace.read_with(&cx, |workspace, _| {
        workspace.has_notification(&NotificationId::unique::<repositories::PullAllRepositories>())
    }));
}

#[gpui::test]
async fn read_only_repositories_do_not_fetch_or_pull(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, project, workspace, panel, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    project.update(&mut cx, |project, cx| {
        project.mark_as_read_only_for_testing();
        assert!(project.is_read_only(cx));
    });
    mount_git_panel(&workspace, &panel, &mut cx);

    cx.dispatch_action(repositories::FetchAllRepositories);
    cx.dispatch_action(repositories::PullAllRepositories);
    cx.run_until_parked();
    draw_panel_frames(&mut cx);

    for path in [path!("/project/.git"), path!("/project/nested/.git")] {
        fs.with_git_state(path.as_ref(), false, |state| {
            assert!(state.fetches.lock().is_empty());
        })
        .expect("fake repository");
    }
    assert!(!workspace.read_with(&cx, |workspace, _| {
        workspace.has_notification(&NotificationId::unique::<repositories::PullAllRepositories>())
    }));
    assert!(workspace.read_with(&cx, |workspace, cx| {
        workspace.active_modal::<AskPassModal>(cx).is_none()
    }));
}
