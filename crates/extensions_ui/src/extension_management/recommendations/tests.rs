use super::*;
use async_compression::futures::bufread::GzipEncoder;
use extension::ExtensionHostProxy;
use futures::AsyncReadExt;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, point, px};
use http_client::{HttpClient as _, Response};
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use util::{path, test::TempTree};

#[derive(Clone, Default)]
pub(super) struct KvReadCounter(Arc<AtomicUsize>);

impl Global for KvReadCounter {}

impl KvReadCounter {
    pub(super) fn record(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let state = AppState::test(cx);
        // Watching a missing directory falls back to polling on a timer the tests never reach.
        let installed_dir = paths::extensions_dir().join("installed");
        cx.foreground_executor()
            .block_on(state.fs.create_dir(&installed_dir))
            .expect("create installed extensions directory");
        AppState::set_global(state.clone(), cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .extension
                    .auto_install_extensions
                    .insert("html".into(), false);
            });
        });
        cx.set_global(db::AppDatabase::test_new());
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        extension::init(cx);
        extension_host::init(
            Arc::new(ExtensionHostProxy::new()),
            state.fs.clone(),
            state.client.clone(),
            state.managed_resources.clone(),
            cx,
        );
        editor::init(cx);
        crate::init(cx);
        state
    })
}

async fn install_extension_on_disk(id: &str, state: &AppState, cx: &mut TestAppContext) {
    state
        .fs
        .as_fake()
        .insert_tree(
            paths::extensions_dir().join("installed").join(id),
            json!({
                "extension.toml": format!(
                    "id = '{id}'\nname = '{id}'\nversion = '0.0.1'\nschema_version = 1\n"
                ),
            }),
        )
        .await;
    advance(cx, extension_host::RELOAD_DEBOUNCE_DURATION);
    assert!(cx.read(|cx| {
        ExtensionStore::global(cx)
            .read(cx)
            .installed_extensions()
            .contains_key(id)
    }));
}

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
    workspace.read_with(cx, |workspace, _| {
        workspace.notification_ids().into_iter().any(|id| {
            matches!(id, NotificationId::Composite(kind, _) if kind == std::any::TypeId::of::<Recommendations>())
        })
    })
}

#[test]
fn project_keys_distinguish_hosts_at_the_same_path() {
    let root = Path::new("/project");
    let ssh = |host: &'static str, port| RemoteConnectionIdentity::Ssh {
        host: host.into(),
        username: Some("alice".into()),
        port,
    };
    let keys = [
        None,
        Some(ssh("host", None)),
        Some(ssh("host", Some(2222))),
        Some(ssh("other", None)),
        Some(RemoteConnectionIdentity::Wsl {
            distro_name: "host".into(),
            user: Some("alice".into()),
        }),
        Some(RemoteConnectionIdentity::Docker {
            container_id: "host".into(),
            remote_user: "alice".into(),
        }),
        Some(RemoteConnectionIdentity::Mock { id: 1 }),
        Some(RemoteConnectionIdentity::Mock { id: 2 }),
    ]
    .map(|remote| project_key(remote, root));
    assert_eq!(
        keys.iter().collect::<collections::BTreeSet<_>>().len(),
        keys.len()
    );
}

fn click(label: &str, cx: &mut VisualTestContext) {
    let position = button_position(label, cx);
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
}

fn button_position(label: &str, cx: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    cx.simulate_scale_factor_change(1.);
    cx.simulate_accessibility_activation();
    cx.update(|window, cx| {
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
    })
}

#[gpui::test]
async fn startup_without_recommendations_skips_the_index_and_kv(cx: &mut TestAppContext) {
    let reads = KvReadCounter::default();
    cx.set_global(reads.clone());
    let state = cx.update(|cx| {
        let state = AppState::test(cx);
        super::init(cx);
        state
    });
    state
        .fs
        .as_fake()
        .insert_tree(path!("/project"), json!({}))
        .await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    assert!(cx.update(|_, cx| ExtensionStore::try_global(cx).is_none()));
    assert_eq!(reads.0.load(Ordering::Relaxed), 0);
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn unrelated_settings_changes_do_not_repeat_viewed_recommendations(cx: &mut TestAppContext) {
    let state = init_test(cx);
    let reads = KvReadCounter::default();
    cx.set_global(reads.clone());
    recommend(&state, &["emmet"]).await;
    let (workspace, cx) = open(&state, cx).await;
    advance(cx, DEBOUNCE);
    assert_eq!(reads.0.load(Ordering::Relaxed), 1);
    state
        .client
        .http_client()
        .as_fake()
        .replace_handler(|_, _| async { Ok(Response::new(r#"{"data":[]}"#.into())) });
    click("View Extensions", cx);
    assert!(!offered(&workspace, cx));
    state
        .fs
        .as_fake()
        .insert_tree(
            path!("/project"),
            json!({
                ".zed": {"settings.json": r#"{"recommended_extensions":["emmet"],"tab_size":2}"#}
            }),
        )
        .await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&workspace, cx));
    assert_eq!(reads.0.load(Ordering::Relaxed), 1);
}

#[gpui::test]
async fn dismiss_closes_the_same_project_in_every_window(cx: &mut TestAppContext) {
    let state = init_test(cx);
    recommend(&state, &["emmet"]).await;
    let mut other = cx.clone();
    let (first, cx) = open(&state, cx).await;
    let (second, other) = open(&state, &mut other).await;
    advance(cx, DEBOUNCE);
    assert!(offered(&first, cx));
    assert!(offered(&second, other));
    click("Dismiss", cx);
    assert!(!offered(&first, cx));
    assert!(!offered(&second, other));
}

#[gpui::test]
async fn install_all_does_not_overlap_across_windows(cx: &mut TestAppContext) {
    let state = init_test(cx);
    recommend(&state, &["emmet", "gleam"]).await;
    let mut other = cx.clone();
    let mut reopened = cx.clone();
    let (first, cx) = open(&state, cx).await;
    let (second, other) = open(&state, &mut other).await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let delay = Duration::from_secs(1);
    state.client.http_client().as_fake().replace_handler({
        let requests = requests.clone();
        let executor = cx.executor();
        move |_, request| {
            requests
                .lock()
                .expect("requests")
                .push(request.uri().path().to_owned());
            let timer = executor.timer(delay);
            async move {
                timer.await;
                anyhow::bail!("test download failure")
            }
        }
    });
    advance(cx, DEBOUNCE);
    assert!(requests.lock().expect("requests").is_empty());
    let position = button_position("Install All", other);
    other.simulate_mouse_move(position, None, Modifiers::none());
    click("Install All", cx);
    other.simulate_click(position, Modifiers::none());
    other.run_until_parked();
    assert_eq!(
        *requests.lock().expect("requests"),
        ["/extensions/emmet/download"]
    );
    assert!(!offered(&first, cx));
    assert!(!offered(&second, other));
    let (third, reopened) = open(&state, &mut reopened).await;
    advance(cx, DEBOUNCE);
    assert!(!offered(&third, reopened));
    advance(cx, delay - DEBOUNCE);
    assert_eq!(
        *requests.lock().expect("requests"),
        ["/extensions/emmet/download", "/extensions/gleam/download"]
    );
    advance(cx, delay);
}

#[gpui::test]
async fn explicitly_auto_installed_extensions_are_not_offered(cx: &mut TestAppContext) {
    let state = init_test(cx);
    advance(cx, extension_host::RELOAD_DEBOUNCE_DURATION);
    recommend(&state, &["gleam"]).await;
    let (workspace, cx) = open(&state, cx).await;
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings
                .extension
                .auto_install_extensions
                .insert("gleam".into(), true);
        });
    });
    advance(cx, DEBOUNCE);
    assert_eq!(
        cx.update(|_, cx| ExtensionStore::global(cx)
            .read(cx)
            .extension_status("gleam")),
        ExtensionStatus::NotInstalled
    );
    assert!(!offered(&workspace, cx));
}

#[gpui::test]
async fn turning_off_suggestions_while_waiting_prevents_the_prompt(cx: &mut TestAppContext) {
    let state = init_test(cx);
    recommend(&state, &["emmet"]).await;
    let (workspace, cx) = open(&state, cx).await;
    cx.run_until_parked();
    let pending = workspace.update(cx, |workspace, cx| {
        changed_lists(workspace, &mut BTreeMap::default(), cx)
            .pop()
            .expect("pending check")
    });
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| settings.extension.suggest_extensions = false);
    });
    workspace.update(cx, |workspace, cx| pending.show(workspace, cx));
    assert!(!offered(&workspace, cx));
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
    cx.executor().allow_parking();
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
    advance(cx, DEBOUNCE);
    assert!(offered(&workspace, cx));

    // The host unpacks downloads on the real filesystem, even with a fake project.
    let directory = TempTree::new(json!({"installed": {}}));
    let store = cx.update(|_, cx| ExtensionStore::global(cx));
    store.update(cx, |store, cx| {
        store.fs = fs::RealFs::new(None, cx.background_executor().clone());
        store.installed_dir = directory.path().join("installed");
        store.staging_dir = directory.path().join("staging");
        store.index_path = directory.path().join("index.json");
        Arc::get_mut(&mut store.wasm_host)
            .expect("idle wasm host")
            .work_dir = directory.path().join("work");
    });
    let requests = Arc::new(Mutex::new(Vec::new()));
    state.client.http_client().as_fake().replace_handler({
        let requests = requests.clone();
        move |_, request| {
            requests
                .lock()
                .expect("requests")
                .push(request.uri().path().to_string());
            async move {
                if request.uri().path() != "/extensions/gleam/download" {
                    anyhow::bail!("test download failure");
                }
                let manifest =
                    b"id = 'gleam'\nname = 'Gleam'\nversion = '1.2.3'\nschema_version = 1\n";
                let mut archive = async_tar::Builder::new(Vec::new());
                let mut header = async_tar::Header::new_gnu();
                header.set_size(manifest.len() as u64);
                archive
                    .append_data(&mut header, "extension.toml", manifest.as_slice())
                    .await?;
                let bytes = archive.into_inner().await?;
                let mut compressed = Vec::new();
                GzipEncoder::new(bytes.as_slice())
                    .read_to_end(&mut compressed)
                    .await?;
                Ok(Response::new(compressed.into()))
            }
        }
    });
    click("Install All", cx);
    assert!(!offered(&workspace, cx));
    cx.condition(&workspace, |workspace, _| {
        !workspace.notification_ids().is_empty()
    })
    .await;
    assert_eq!(
        *requests.lock().expect("requests"),
        ["/extensions/emmet/download", "/extensions/gleam/download"]
    );
    assert!(store.read_with(cx, |store, _| {
        store.installed_extensions().contains_key("gleam")
    }));
    workspace.read_with(cx, |workspace, cx| {
        let error = workspace
            .notification_views()
            .into_iter()
            .find_map(|view| view.downcast::<MessageNotification>().ok())
            .expect("install failure");
        assert_eq!(
            error.read(cx).copied_text().map(SharedString::as_ref),
            Some("Error: Failed to install: emmet")
        );
    });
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
    assert!(offered(&workspace, cx));
    project.update(cx, |project, cx| project.remove_worktree(id, cx));
    advance(cx, DEBOUNCE);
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
        .insert_tree(
            path!("/project"),
            json!({
                "subdir": {".zed": {"settings.json": r#"{"recommended_extensions":["nested"]}"#}}
            }),
        )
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
