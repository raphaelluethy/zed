use super::*;
use crate::extension_suggestions::tests::{init_test, install_extension_on_disk};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, point, px};
use http_client::{HttpClient as _, Response};
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use serde_json::json;
use std::sync::Mutex;
use util::path;
use workspace::AppState;

async fn recommend(state: &AppState, ids: &[&str]) {
    let settings = json!({"recommended_extensions": ids}).to_string();
    state
        .fs
        .as_fake()
        .insert_tree(
            path!("/project"),
            json!({
                ".zed": {"settings.json": settings}
            }),
        )
        .await;
}

async fn open<'a>(
    state: &Arc<AppState>,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(state.fs.clone(), [path!("/project").as_ref()], cx).await;
    cx.add_window_view(|window, cx| Workspace::new(None, project, state.clone(), window, cx))
}

fn advance(cx: &TestAppContext, duration: Duration) {
    cx.run_until_parked();
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

fn offered(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .any(|tree| workspace.has_notification(&notification_id(tree.read(cx).id())))
    })
}

fn click(label: &str, cx: &mut VisualTestContext) {
    cx.simulate_scale_factor_change(1.);
    cx.simulate_accessibility_activation();
    let position = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let bounds = window
            .last_a11y_tree_update()
            .expect("accessibility tree")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .and_then(|(_, node)| node.bounds())
            .expect("visible button");
        point(
            px((bounds.x0 + bounds.x1) as f32 / 2.),
            px((bounds.y0 + bounds.y1) as f32 / 2.),
        )
    });
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
async fn recommendations_wait_for_project_trust(cx: &mut TestAppContext) {
    let state = init_test(cx);
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    recommend(&state, &["emmet"]).await;
    let project =
        Project::test_with_worktree_trust(state.fs.clone(), [path!("/project").as_ref()], cx).await;
    let store = project.read_with(cx, |project, _| project.worktree_store());
    let worktree = store.read_with(cx, |store, cx| {
        store.worktrees().next().expect("project").read(cx).id()
    });
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::new(None, project, state, window, cx));
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    let trusted = cx.update(|_, cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    trusted.update(cx, |trusted, cx| {
        trusted.trust(
            &store,
            [PathTrust::Worktree(worktree)].into_iter().collect(),
            cx,
        );
    });
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));
}

#[gpui::test]
async fn install_all_only_requests_missing_registry_ids_and_reports_failures(
    cx: &mut TestAppContext,
) {
    let state = init_test(cx);
    install_extension_on_disk("installed", &state, cx).await;
    recommend(
        &state,
        &[
            "emmet",
            "gleam",
            " emmet ",
            "installed",
            "ruff",
            "",
            "../bad",
            "test?query",
            "one,two",
        ],
    )
    .await;
    let (workspace, cx) = open(&state, cx).await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    state.client.http_client().as_fake().replace_handler({
        let requests = requests.clone();
        move |_, request| {
            requests
                .lock()
                .expect("requests")
                .push(request.uri().path().to_string());
            async { anyhow::bail!("test download failure") }
        }
    });
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));
    assert!(requests.lock().expect("requests").is_empty());
    click("Install All", cx);
    assert!(!offered(&workspace, cx));
    assert_eq!(
        *requests.lock().expect("requests"),
        ["/extensions/emmet/download", "/extensions/gleam/download"]
    );
    assert!(workspace.read_with(cx, |workspace, _| !workspace.notification_ids().is_empty()));
}

#[gpui::test]
async fn dismissal_survives_partial_install_and_restart_until_the_list_changes(
    cx: &mut TestAppContext,
) {
    let state = init_test(cx);
    let database = cx.read(|cx| db::AppDatabase(db::AppDatabase::global(cx).clone()));
    recommend(&state, &["gleam", "emmet", "gleam", "lua"]).await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));
    install_extension_on_disk("lua", &state, cx).await;
    let key = workspace.update(cx, |workspace, cx| {
        changed_lists(workspace, &mut BTreeMap::default(), cx)
            .pop()
            .expect("recommendations")
            .key
    });
    click("Dismiss", cx);
    assert!(!offered(&workspace, cx));
    assert_eq!(
        KeyValueStore::from_app_db(&database)
            .read_kvp(&key)
            .expect("stored list")
            .as_deref(),
        Some("emmet,gleam,lua")
    );
    install_extension_on_disk("emmet", &state, cx).await;
    recommend(&state, &["lua", "emmet", "gleam"]).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));

    let mut restarted = cx.new_app();
    let state = init_test(&mut restarted);
    restarted.set_global(database);
    install_extension_on_disk("emmet", &state, &mut restarted).await;
    install_extension_on_disk("lua", &state, &mut restarted).await;
    recommend(&state, &["lua", "emmet", "gleam"]).await;
    let (workspace, cx) = open(&state, &mut restarted).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    recommend(&state, &["gleam", "emmet", "lua", "zig"]).await;
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));
    install_extension_on_disk("gleam", &state, cx).await;
    assert!(offered(&workspace, cx));
    install_extension_on_disk("zig", &state, cx).await;
    assert!(!offered(&workspace, cx));
    restarted.quit();
}

#[gpui::test]
async fn dismissal_is_scoped_to_the_worktree(cx: &mut TestAppContext) {
    let state = init_test(cx);
    recommend(&state, &["emmet"]).await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    click("Dismiss", cx);
    assert!(!offered(&workspace, cx));

    state
        .fs
        .as_fake()
        .insert_tree(
            path!("/second"),
            json!({
                ".zed": {"settings.json": r#"{"recommended_extensions":["emmet"]}"#}
            }),
        )
        .await;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let added = project
        .update(cx, |project, cx| {
            project.create_worktree(path!("/second"), true, cx)
        })
        .await
        .expect("second worktree");
    let id = added.read_with(cx, |tree, _| tree.id());
    advance(cx, DEBOUNCE);
    assert!(workspace.read_with(cx, |workspace, _| {
        workspace.has_notification(&notification_id(id))
    }));
    project.update(cx, |project, cx| project.remove_worktree(id, cx));
    advance(cx, DEBOUNCE);
    assert!(!workspace.read_with(cx, |workspace, _| {
        workspace.has_notification(&notification_id(id))
    }));
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn disabled_extensions_count_as_installed(cx: &mut TestAppContext) {
    let state = init_test(cx);
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings
                .extension
                .disabled_extensions
                .insert("emmet".into(), true);
        });
    });
    install_extension_on_disk("emmet", &state, cx).await;
    recommend(&state, &["emmet"]).await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    assert!(cx.update(|_, cx| crate::extension_management::is_disabled(
        "emmet",
        ExtensionStore::global(cx).read(cx)
    )));
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn collab_guests_do_not_receive_project_recommendations(cx: &mut TestAppContext) {
    let state = init_test(cx);
    recommend(&state, &["gleam"]).await;
    let project = Project::test(state.fs.clone(), [path!("/project").as_ref()], cx).await;
    cx.run_until_parked();
    project.update(cx, |project, _| project.mark_as_collab_for_testing());
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::new(None, project, state, window, cx));
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn only_project_settings_apply_and_changes_are_debounced(cx: &mut TestAppContext) {
    let state = init_test(cx);
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings.project.recommended_extensions = Some(vec!["global".into()]);
        });
    });
    state
        .fs
        .as_fake()
        .insert_tree(path!("/project"), json!({}))
        .await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    recommend(&state, &["emmet"]).await;
    advance(cx, DEBOUNCE / 2);
    recommend(&state, &["lua"]).await;
    advance(cx, DEBOUNCE / 2);
    assert!(!offered(&workspace, cx));
    advance(cx, DEBOUNCE / 2);
    assert!(offered(&workspace, cx));
    recommend(&state, &["lua"; MAX_IDS + 1]).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    recommend(&state, &["lua"; MAX_IDS]).await;
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));
    recommend(&state, &[]).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| settings.extension.suggest_extensions = false);
    });
    recommend(&state, &["gleam"]).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn view_shows_only_missing_ids_and_tolerates_an_unknown_id(cx: &mut TestAppContext) {
    let state = init_test(cx);
    install_extension_on_disk("installed", &state, cx).await;
    recommend(&state, &["gleam", "emmet", "unknown", "installed"]).await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    state
        .client
        .http_client()
        .as_fake()
        .replace_handler(|fallback, request| async move {
            let id = match request.uri().path() {
                "/extensions/emmet" => "emmet",
                "/extensions/gleam" => "gleam",
                "/extensions/unknown" => return fallback(request).await,
                other => anyhow::bail!("unexpected request {other}"),
            };
            let entry = |id: &str, schema, date| {
                json!({
                    "id": id, "name": id, "version": "1.0.0", "schema_version": schema,
                    "published_at": date, "download_count": 42, "authors": [],
                    "repository": "https://example.org"
                })
            };
            let response = json!({"data": [
                entry(id, 1, "2026-01-01T00:00:00Z"),
                entry(id, 9999, "2026-02-01T00:00:00Z"),
                entry("unrelated", 1, "2026-03-01T00:00:00Z")
            ]});
            Ok(Response::new(response.to_string().into()))
        });
    click("View Extensions", cx);
    advance(cx, DEBOUNCE);
    let page = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<ExtensionsPage>(cx)
            .expect("extensions page")
    });
    page.update(cx, |page, cx| {
        assert_eq!(
            page.search_query(cx).as_deref(),
            Some("id:emmet,gleam,unknown")
        );
        assert!(page.installed_search_results.is_empty());
        assert!(
            page.remote_extensions
                .iter()
                .all(|entry| entry.manifest.schema_version == Some(1))
        );
        assert_eq!(
            page.remote_extensions
                .iter()
                .map(|entry| entry.id.as_ref())
                .collect::<Vec<_>>(),
            ["emmet", "gleam"]
        );
        assert_eq!(page.displayed_extensions.len(), 2);
        page.filter = ExtensionFilter::Installed;
        page.provides_filter = Some(cloud_api_types::ExtensionProvides::Themes);
    });

    recommend(&state, &["emmet", "gleam", "unknown"]).await;
    advance(cx, DEBOUNCE);
    install_extension_on_disk("gleam", &state, cx).await;
    click("View Extensions", cx);
    advance(cx, DEBOUNCE);
    page.update(cx, |page, cx| {
        assert_eq!(page.search_query(cx).as_deref(), Some("id:emmet,unknown"));
        assert_eq!(page.filter, ExtensionFilter::All);
        assert!(page.provides_filter.is_none());
        assert_eq!(page.displayed_extensions.len(), 1);
    });
}
