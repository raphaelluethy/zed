use super::*;
use activity::{GitActivityPanel, sort_jobs};
use gpui::SharedString;
use project::git_store::JobInfo;
use std::time::Instant;

#[gpui::test]
async fn shows_running_jobs_and_ticks_only_while_visible(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, project, workspace, _, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}, "nested": {".git": {}}}), &[]).await;
    workspace.update_in(&mut cx, Workspace::open_panel::<GitActivityPanel>);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-activity-empty").is_some());
    let repositories = project.read_with(&cx, |project, cx| {
        project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect_vec()
    });
    let mut jobs = Vec::new();
    for repository in repositories {
        let (release, wait) = futures::channel::oneshot::channel::<()>();
        let done = repository.update(&mut cx, |repository, _| {
            repository.send_job("fetch", Some("Fetching".into()), |_, _| wait)
        });
        jobs.push((release, done));
    }
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-activity-nested-Fetching-0").is_some());
    assert!(cx.debug_bounds("git-activity-project-Fetching-0").is_some());

    let activity = workspace.read_with(&cx, |workspace, cx| {
        workspace
            .panel::<GitActivityPanel>(cx)
            .expect("activity panel")
    });
    activity.update(&mut cx, |_, cx| cx.emit(PanelEvent::ZoomIn));
    draw_panel_frames(&mut cx);
    workspace.read_with(&cx, |workspace, _| {
        let zoomed = workspace.zoomed_item().and_then(gpui::AnyWeakView::upgrade);
        assert_eq!(
            zoomed.map(|item| item.entity_id()),
            Some(activity.entity_id())
        );
    });
    assert!(cx.debug_bounds("git-activity-project-Fetching-0").is_some());

    let updates = Rc::new(Cell::new(0));
    let _subscription = workspace.update(&mut cx, |_, cx| {
        let updates = updates.clone();
        cx.observe(&activity, move |_, _, _| updates.set(updates.get() + 1))
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    draw_panel_frames(&mut cx);
    assert!(updates.get() > 0);
    assert!(cx.debug_bounds("git-activity-project-Fetching-0").is_none());
    assert!(cx.debug_bounds("git-activity-empty").is_none());
    activity.update(&mut cx, |_, cx| cx.emit(PanelEvent::ZoomOut));
    cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    cx.run_until_parked();
    updates.set(0);
    cx.executor().advance_clock(Duration::from_secs(4));
    assert_eq!(updates.get(), 0);
    cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-activity-empty").is_none());
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.close_panel::<GitActivityPanel>(window, cx)
    });
    cx.run_until_parked();
    updates.set(0);
    for (release, done) in jobs {
        release.send(()).expect("release job");
        done.await.expect("job result").expect("completed");
    }
    cx.executor().advance_clock(Duration::from_secs(4));
    assert_eq!(updates.get(), 0);
    workspace.update_in(&mut cx, Workspace::open_panel::<GitActivityPanel>);
    draw_panel_frames(&mut cx);
    assert!(cx.debug_bounds("git-activity-empty").is_some());
}

#[gpui::test]
fn jobs_started_at_the_same_instant_sort_deterministically(_cx: &mut TestAppContext) {
    let start = Instant::now();
    let expected = vec![
        (
            SharedString::from("nested"),
            JobInfo {
                start,
                message: "Fetching".into(),
            },
        ),
        (
            SharedString::from("nested"),
            JobInfo {
                start,
                message: "Pulling".into(),
            },
        ),
        (
            SharedString::from("project"),
            JobInfo {
                start,
                message: "Fetching".into(),
            },
        ),
        (
            SharedString::from("project"),
            JobInfo {
                start,
                message: "Pulling".into(),
            },
        ),
    ];
    let mut orders = vec![
        expected.clone(),
        expected.iter().cloned().rev().collect::<Vec<_>>(),
        vec![
            expected[1].clone(),
            expected[3].clone(),
            expected[0].clone(),
            expected[2].clone(),
        ],
    ];
    for jobs in &mut orders {
        sort_jobs(jobs);
        assert_eq!(jobs, &expected);
    }
}

#[gpui::test]
async fn activity_moves_between_docks(cx: &mut TestAppContext) {
    init_test(cx);
    let (_, _, workspace, _, mut cx) =
        setup_git_panel_with_changes(cx, json!({".git": {}}), &[]).await;
    workspace.update_in(&mut cx, Workspace::open_panel::<GitActivityPanel>);
    draw_panel_frames(&mut cx);
    workspace.read_with(&cx, |workspace, cx| {
        assert!(
            workspace
                .bottom_dock()
                .read(cx)
                .panel::<GitActivityPanel>()
                .is_some()
        );
    });
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.git_activity_panel.get_or_insert_default().dock =
                    Some(settings::DockPosition::Right);
            });
        });
    });
    draw_panel_frames(&mut cx);
    workspace.read_with(&cx, |workspace, cx| {
        assert!(
            workspace
                .right_dock()
                .read(cx)
                .panel::<GitActivityPanel>()
                .is_some()
        );
        assert!(
            workspace
                .bottom_dock()
                .read(cx)
                .panel::<GitActivityPanel>()
                .is_none()
        );
    });
    assert!(cx.debug_bounds("git-activity-empty").is_some());
}
