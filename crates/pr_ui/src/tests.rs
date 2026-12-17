use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use credentials_provider::test_support::FakeCredentialsProvider;
use fs::FakeFs;
use git::GitHostingProviderRegistry;
use gpui::{TestAppContext, VisualTestContext};
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response, http::header};
use project::Project;
use serde_json::json;
use util::path;
use workspace::MultiWorkspace;
use zed_credentials_provider::ZedCredentialsProvider;

use super::*;

const REMOTE: &str = "git@github.com:octo/tools.git";
const TOKEN_KEY: &str = "zed-pull-requests:https://github.com/alice";

pub(super) async fn setup<'a>(
    remote: &str,
    client: Arc<dyn HttpClient>,
    credentials: Arc<FakeCredentialsProvider>,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<PullRequestPanel>,
    &'a mut VisualTestContext,
) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        GitHostingProviderRegistry::default_global(cx);
        git_hosting_providers::init(cx);
        cx.set_global(ZedCredentialsProvider(credentials));
        cx.set_http_client(client);
    });
    let filesystem = FakeFs::new(cx.executor());
    filesystem
        .insert_tree(path!("/project"), json!({".git": {}, "file": ""}))
        .await;
    filesystem.set_remote_for_repo(path!("/project/.git").as_ref(), "origin", remote);
    let project = Project::test(filesystem, [path!("/project").as_ref()], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        let panel = PullRequestPanel::new(workspace, cx);
        workspace.add_panel(panel, window, cx);
    });
    cx.run_until_parked();
    let panel = workspace
        .read_with(cx, |workspace, cx| workspace.panel::<PullRequestPanel>(cx))
        .expect("registered panel");
    (workspace, panel, cx)
}

pub(super) fn open(
    workspace: &Entity<Workspace>,
    panel: &Entity<PullRequestPanel>,
    cx: &mut VisualTestContext,
) -> Entity<Loader> {
    workspace.update_in(cx, Workspace::open_panel::<PullRequestPanel>);
    cx.run_until_parked();
    panel
        .read_with(cx, |panel, _| panel.sections.first().cloned())
        .expect("visible panel has a loader")
}

fn show_connect(panel: &Entity<PullRequestPanel>, cx: &mut VisualTestContext) {
    panel.update_in(cx, |panel, window, cx| {
        panel.connect(
            panel.sections.first().expect("repository").clone(),
            window,
            cx,
        )
    });
    cx.run_until_parked();
}

pub(super) fn connect(panel: &Entity<PullRequestPanel>, token: &str, cx: &mut VisualTestContext) {
    show_connect(panel, cx);
    cx.simulate_input(token);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
}

fn change_remote(workspace: &Entity<Workspace>, remote: &str, cx: &mut VisualTestContext) {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .fs()
            .as_fake()
            .set_remote_for_repo(path!("/project/.git").as_ref(), "origin", remote)
    });
    cx.run_until_parked();
}

async fn add_repository(workspace: &Entity<Workspace>, remote: &str, cx: &mut VisualTestContext) {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let filesystem = project.read_with(cx, |project, _| project.fs().as_fake());
    filesystem
        .insert_tree(path!("/other"), json!({".git": {}}))
        .await;
    filesystem.set_remote_for_repo(path!("/other/.git").as_ref(), "origin", remote);
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/other"), true, cx)
        })
        .await
        .expect("second worktree");
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    project.update(cx, |project, cx| {
        project.git_store().update(cx, |store, cx| {
            store.set_active_repo_for_worktree(worktree.read(cx).id(), cx);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn repositories_page_independently_and_show_checks(cx: &mut TestAppContext) {
    let page_two_attempts = AtomicUsize::default();
    let search_started = Arc::new(async_lock::Semaphore::new(0));
    let client = FakeHttpClient::create(move |request| {
        let search_started = search_started.clone();
        let refresh = page_two_attempts.load(Ordering::SeqCst) >= 2;
        let fail = request.uri().query() == Some("page=2")
            && page_two_attempts.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if fail {
                return Ok(Response::builder().status(500).body(AsyncBody::empty())?);
            }
            let mut response = Response::builder();
            let body = match request.uri().path() {
                "/user" => json!({"login":"alice"}),
                "/search/issues" if refresh => {
                    search_started.add_permits(1);
                    return Ok(response.status(503).body(AsyncBody::empty())?);
                }
                "/search/issues" => json!({"items":[],"incomplete_results":false}),
                "/repos/octo/studio/pulls" => {
                    json!([{"number":9,"title":"Studio","state":"open","updated_at":"today","html_url":"https://github.com/octo/studio/pull/9"}])
                }
                "/repos/octo/tools/pulls" if request.uri().query() == Some("page=2") => {
                    let title = if refresh { "Updated tools" } else { "Tools" };
                    json!([{"number":2,"title":title,"state":"open","updated_at":"today","html_url":"https://github.com/octo/tools/pull/2"}])
                }
                "/repos/octo/tools/pulls" => {
                    if refresh {
                        let _permit = search_started.acquire().await;
                    }
                    response = response.header(
                        header::LINK,
                        "<https://api.github.com/repos/octo/tools/pulls?page=2>; rel=\"next\"",
                    );
                    json!([{"number":1,"title":"Update","head":{"sha":"1111111111111111111111111111111111111111"},"state":"open","updated_at":"today","html_url":"https://github.com/octo/tools/pull/1"}])
                }
                path if path.ends_with("/check-runs") => {
                    json!({"check_runs":[{"name":"test","status":"in_progress"}]})
                }
                path if path.ends_with("/status") => {
                    json!({"statuses":[{"context":"build","state":"failure"}]})
                }
                path => panic!("Unexpected request {path}"),
            };
            Ok(response.body(AsyncBody::from(body.to_string()))?)
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let tools = open(&workspace, &panel, cx);
    add_repository(&workspace, "git@github.com:octo/studio.git", cx).await;
    connect(&panel, "sample", cx);
    tools.update(cx, Loader::load_more);
    cx.run_until_parked();
    assert!(tools.read_with(
        cx,
        |loader, _| matches!(&loader.state, State::Ready(rows) if rows.len() == 1)
    ));
    tools.update(cx, Loader::load_more);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(301));
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        let [tools, studio] = panel.sections.as_slice() else {
            panic!("expected both repositories")
        };
        let State::Ready(studio) = &studio.read(cx).state else {
            panic!("expected studio")
        };
        assert!(matches!(studio.as_slice(), [row] if row.summary.title == "Studio"));
        let State::Ready(rows) = &tools.read(cx).state else {
            panic!("expected tools")
        };
        let [first, second] = rows.as_slice() else {
            panic!("expected two pages")
        };
        assert_eq!(
            first.checks.as_ref().map(|(text, _)| text.as_ref()),
            Some("1/2 failed")
        );
        assert_eq!(second.summary.title, "Updated tools");
    });
}

#[gpui::test]
async fn reviewers_of_own_pull_requests(cx: &mut TestAppContext) {
    let reads = Arc::new(AtomicUsize::default());
    let version = Arc::new(AtomicUsize::default());
    let client = FakeHttpClient::create({
        let reads = reads.clone();
        let version = version.clone();
        move |request| {
            let reads = reads.clone();
            let version = version.load(Ordering::SeqCst);
            async move {
                let data = match request.uri().path() {
                    "/user" => json!({"login":"alice"}),
                    "/repos/octo/tools/pulls" => json!([
                        {"number":8,"title":"Other","state":"open","updated_at":"today","html_url":"https://github.com/octo/tools/pull/8"},
                        {"number":7,"title":"Own","state":"open","user":{"login":"alice"},"updated_at":version.to_string(),"html_url":"https://github.com/octo/tools/pull/7"}]),
                    "/repos/octo/tools/pulls/7/reviews" => {
                        reads.fetch_add(1, Ordering::SeqCst);
                        json!([{"id":2,"user":{"login":"bob"},"state":"CHANGES_REQUESTED"},{"id":3,"user":{"login":"bob"},"state":"APPROVED"}])
                    }
                    "/repos/octo/tools/pulls/7/requested_reviewers" => {
                        json!({"teams":[{"slug":"team"}],"users":[]})
                    }
                    path => panic!("Unexpected request {path}"),
                };
                Ok(Response::new(AsyncBody::from(data.to_string())))
            }
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    for update in [0, 1] {
        version.store(update, Ordering::SeqCst);
        loader.update(cx, |loader, cx| loader.refresh(None, cx));
        cx.run_until_parked();
        loader.read_with(cx, |loader, _| {
            let State::Ready(rows) = &loader.state else {
                panic!("expected pull requests")
            };
            assert_eq!(
                rows.first()
                    .and_then(|row| row.reviewers.as_ref()?.as_deref().ok()),
                Some("@team Pending · bob ✓")
            );
        });
        assert_eq!(reads.load(Ordering::SeqCst), 1 + update);
    }
}

#[gpui::test]
async fn invalid_enterprise_base_is_unsupported(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let client = FakeHttpClient::create(|_| async { panic!("unexpected request") });
    let (workspace, panel, cx) = setup(
        "git@ghe.internal:team/app.git",
        client,
        credentials.clone(),
        cx,
    )
    .await;
    cx.update(|_, cx| {
        GitHostingProviderRegistry::global(cx).register_hosting_provider(Arc::new(
            git_hosting_providers::Github::new(
                "Internal",
                "http://ghe.internal".parse().expect("URL"),
            ),
        ));
    });
    let loader = open(&workspace, &panel, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Unsupported)));
    change_remote(&workspace, "git@corp.example/gitlab:team/app.git", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Unsupported)));
    credentials.assert_reads(&[]);
}

#[gpui::test]
async fn inferred_enterprise_host_respects_gitlab_precedence(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri().host(), Some("gitlab.github.example"));
        let response = match request.uri().path() {
            "/api/v4/user" => json!({"id":1,"username":"alice"}),
            "/api/v4/projects/team%2Fapp/merge_requests" => json!([]),
            path => panic!("Unexpected request {path}"),
        };
        Ok(Response::new(AsyncBody::from(response.to_string())))
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let filesystem = project.read_with(cx, |project, _| project.fs().as_fake());
    filesystem.set_remote_for_repo(
        path!("/project/.git").as_ref(),
        "upstream",
        "git@gitlab.github.example:team/app.git",
    );
    cx.run_until_parked();
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Ready(_))));
}

#[gpui::test]
async fn follows_remote_changes_and_repository_removal(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|_| async { panic!("unexpected request") });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(
        "git@unsupported.example:octo/tools.git",
        client,
        credentials.clone(),
        cx,
    )
    .await;
    let loader = open(&workspace, &panel, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Unsupported)));
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    project.update(cx, |project, _| {
        project.fs().as_fake().set_remote_for_repo(
            path!("/project/.git").as_ref(),
            "upstream",
            REMOTE,
        );
    });
    cx.run_until_parked();
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
    project.update(cx, |project, cx| {
        let worktree = project.worktrees(cx).next().expect("project worktree");
        let id = worktree.read(cx).id();
        project.remove_worktree(id, cx);
    });
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.sections.is_empty()));
    credentials.assert_reads(&[]);
}

#[gpui::test]
async fn rejected_token_is_not_saved(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri(), "https://api.github.com/user");
        Ok(Response::builder().status(401).body(AsyncBody::empty())?)
    });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(REMOTE, client, credentials.clone(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "invalid", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(
        loader.state,
        State::Authentication
    )));
    assert!(credentials.state.lock().keys.is_empty());
    loader.update(cx, |loader, cx| loader.refresh(None, cx));
    cx.run_until_parked();
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
    credentials.assert_reads(&[]);
}

#[gpui::test]
async fn connect_and_refresh_only_while_visible(cx: &mut TestAppContext) {
    let requests = Arc::new(AtomicUsize::new(0));
    let client = FakeHttpClient::create({
        let requests = requests.clone();
        move |request| {
            let index = requests.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(request.method(), "GET");
                assert_eq!(
                    request.headers().get(header::AUTHORIZATION).expect("PAT"),
                    "Bearer sample"
                );
                if index == 0 {
                    assert_eq!(request.uri(), "https://api.github.com/user");
                    return Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)));
                }
                assert_eq!(
                    request.uri(),
                    "https://api.github.com/repos/octo/tools/pulls?state=open&sort=updated&direction=desc&per_page=100"
                );
                Ok(Response::new(AsyncBody::from(
                    r#"[
                    {"number":7,"title":"First","user":{"login":"bob"},"draft":true,"state":"open","updated_at":"today","html_url":"https://github.com/octo/tools/pull/7"},
                    {"number":3,"title":"Second","state":"open","updated_at":"today","html_url":"https://github.com/octo/tools/pull/3"}
                ]"#,
                )))
            }
        }
    });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(REMOTE, client, credentials.clone(), cx).await;
    panel.update_in(cx, |panel, window, cx| panel.set_active(true, window, cx));
    cx.executor().advance_clock(Duration::from_secs(601));
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.sections.is_empty()));
    credentials.assert_reads(&[]);
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let loader = open(&workspace, &panel, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
    connect(&panel, "sample", cx);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        credentials
            .state
            .lock()
            .keys
            .get(TOKEN_KEY)
            .map(Vec::as_slice),
        Some(b"sample".as_slice())
    );
    loader.read_with(cx, |loader, _| {
        let State::Ready(rows) = &loader.state else {
            panic!("expected pull requests")
        };
        let [first, second] = rows.as_slice() else {
            panic!("expected both rows")
        };
        assert_eq!(first.summary.title, "First");
        assert_eq!(first.metadata, "#7 · bob · Open");
        assert!(first.summary.draft);
        assert!(!second.summary.draft);
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<PullRequestPanel>(window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(299));
    open(&workspace, &panel, cx);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    credentials.assert_reads(&[TOKEN_KEY]);

    let release = credentials.defer_read(TOKEN_KEY);
    loader.update(cx, |loader, cx| loader.refresh(None, cx));
    cx.run_until_parked();
    loader.update(cx, |loader, cx| loader.refresh(None, cx));
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    credentials.assert_reads(&[TOKEN_KEY, TOKEN_KEY]);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<PullRequestPanel>(window, cx)
    });
    cx.run_until_parked();
    assert!(release.send(()).is_err());
    open(&workspace, &panel, cx);
    assert_eq!(requests.load(Ordering::SeqCst), 4);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.close_panel::<PullRequestPanel>(window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(900));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 4);
    credentials.assert_reads(&[TOKEN_KEY, TOKEN_KEY, TOKEN_KEY]);

    open(&workspace, &panel, cx);
    assert_eq!(requests.load(Ordering::SeqCst), 5);
    cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    cx.executor().advance_clock(Duration::from_secs(301));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 5);
    cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 6);

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.pull_request_panel.get_or_insert_default().dock =
                    Some(settings::DockPosition::Left);
            });
        });
    });
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace
            .left_dock()
            .read(cx)
            .visible_panel()
            .is_some_and(|active| active.panel_id() == panel.entity_id())
    }));
    cx.executor().advance_clock(Duration::from_secs(300));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 7);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.remove_panel(&panel, window, cx)
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(301));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 7);
}

#[gpui::test]
async fn zoom_and_inactive_workspaces_pause_refresh(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        Ok(Response::new(AsyncBody::from(match request.uri().path() {
            "/user" => r#"{"login":"alice"}"#,
            "/repos/octo/tools/pulls" => "[]",
            _ => panic!("unexpected request"),
        })))
    });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(REMOTE, client, credentials.clone(), cx).await;
    open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    let pane = workspace.update_in(cx, |workspace, window, cx| {
        let item = cx.new(workspace::item::test::TestItem::new);
        workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
        workspace.active_pane().clone()
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.toggle_zoom(&workspace::ToggleZoom, window, cx)
    });
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, _| workspace.zoomed_item().is_some()));
    cx.executor().advance_clock(Duration::from_secs(301));
    cx.run_until_parked();
    credentials.assert_reads(&[]);
    pane.update_in(cx, |pane, window, cx| {
        pane.toggle_zoom(&workspace::ToggleZoom, window, cx)
    });
    cx.run_until_parked();
    credentials.assert_reads(&[TOKEN_KEY]);

    let multi = workspace.read_with(cx, |workspace, _| {
        workspace
            .multi_workspace()
            .and_then(WeakEntity::upgrade)
            .expect("window workspace")
    });
    let other = Project::test(FakeFs::new(cx.executor()), [], cx).await;
    multi.update_in(cx, |multi, window, cx| {
        multi.open_sidebar(cx);
        multi.test_add_workspace(other, window, cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(301));
    cx.run_until_parked();
    credentials.assert_reads(&[TOKEN_KEY]);
    multi.update_in(cx, |multi, window, cx| {
        multi.activate(workspace, None, window, cx)
    });
    cx.run_until_parked();
    credentials.assert_reads(&[TOKEN_KEY, TOKEN_KEY]);
}

#[gpui::test]
async fn restores_the_selected_host_account_per_workspace(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        let login = match request.headers()[header::AUTHORIZATION].to_str()? {
            "Bearer personal" => "alice",
            "Bearer work" => "bob",
            other => panic!("Unexpected fake credential: {other}"),
        };
        let body = match request.uri().path() {
            "/user" => json!({"login":login}),
            "/repos/octo/tools/pulls" => {
                json!([{"number":1,"title":login,"state":"open","updated_at":"now","html_url":"https://github.com/octo/tools/pull/1"}])
            }
            path => panic!("Unexpected request {path}"),
        };
        Ok(Response::new(AsyncBody::from(body.to_string())))
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    workspace.update(cx, |workspace, _| workspace.set_random_database_id());
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "personal", cx);
    connect(&panel, "work", cx);
    let visible_to = |loader: &Entity<Loader>, cx: &VisualTestContext| {
        loader.read_with(cx, |loader, _| {
            let State::Ready(rows) = &loader.state else {
                panic!("expected pull requests")
            };
            rows.first().expect("private request").summary.title.clone()
        })
    };
    assert_eq!(visible_to(&loader, cx), "bob");
    let (multi, filesystem) = workspace.read_with(cx, |workspace, cx| {
        (
            workspace
                .multi_workspace()
                .and_then(WeakEntity::upgrade)
                .expect("workspace"),
            workspace.project().read(cx).fs().as_fake(),
        )
    });
    let project = Project::test(filesystem, [path!("/project").as_ref()], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let other = multi.update_in(cx, |multi, window, cx| {
        multi.open_sidebar(cx);
        multi.test_add_workspace(project, window, cx)
    });
    let second = other.update_in(cx, |workspace, window, cx| {
        workspace.set_random_database_id();
        let panel = PullRequestPanel::new(workspace, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let second_loader = open(&other, &second, cx);
    assert_eq!(visible_to(&second_loader, cx), "alice");
    multi.update_in(cx, |multi, window, cx| {
        multi.activate(workspace.clone(), None, window, cx)
    });
    cx.run_until_parked();
    add_repository(&workspace, REMOTE, cx).await;
    let sibling = panel
        .read_with(cx, |panel, _| panel.sections.last().cloned())
        .expect("other repository");
    loader.update(cx, |loader, cx| {
        loader.refresh(
            Some((
                &"https://github.com".into(),
                Choice::Login("missing".into()),
            )),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(visible_to(&sibling, cx), "bob");
    let restored = workspace.update_in(cx, |workspace, window, cx| {
        workspace.remove_panel(&panel, window, cx);
        let panel = PullRequestPanel::new(workspace, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let restored = open(&workspace, &restored, cx);
    assert_eq!(visible_to(&restored, cx), "bob");
    restored.update(cx, |loader, cx| {
        loader.refresh(
            Some((&"https://github.com".into(), Choice::Login("alice".into()))),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(visible_to(&restored, cx), "alice");
}

#[gpui::test]
async fn enterprise_authentication_and_reconnect(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let client = FakeHttpClient::create(move |request| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
            let authorization = request.headers().get(header::AUTHORIZATION).expect("PAT");
            if request.uri().host() == Some("api.github.com") {
                assert_eq!(authorization, "Bearer public");
                return Ok(Response::new(AsyncBody::from(match request.uri().path() {
                    "/user" => r#"{"login":"alice"}"#,
                    "/repos/octo/tools/pulls" => "[]",
                    _ => panic!("unexpected public request"),
                })));
            }
            assert_eq!(request.uri().host(), Some("github.example"));
            if request.uri().path() == "/api/v3/user" {
                assert!(authorization == "Bearer old" || authorization == "Bearer new");
                return Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)));
            }
            assert_eq!(request.uri().path(), "/api/v3/repos/team/app/pulls");
            if authorization == "Bearer old" {
                return Ok(Response::builder().status(401).body(AsyncBody::empty())?);
            }
            assert_eq!(authorization, "Bearer new");
            Ok(Response::new(AsyncBody::from("[]")))
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, credentials.clone(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "public", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Ready(_))));
    change_remote(&workspace, "https://github.example/team/app.git", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
    credentials.assert_reads(&[]);
    connect(&panel, "old", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(
        loader.state,
        State::Authentication
    )));
    assert_eq!(requests.load(Ordering::SeqCst), 4);
    cx.executor().advance_clock(Duration::from_secs(601));
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::SeqCst), 4);
    credentials.assert_reads(&[]);
    connect(&panel, "new", cx);
    assert!(loader.read_with(
        cx,
        |loader, _| matches!(&loader.state, State::Ready(rows) if rows.is_empty())
    ));
    let state = credentials.state.lock();
    assert_eq!(
        state.keys.get(TOKEN_KEY).map(Vec::as_slice),
        Some(b"public".as_slice())
    );
    assert_eq!(
        state
            .keys
            .get("zed-pull-requests:https://github.example/alice")
            .map(Vec::as_slice),
        Some(b"new".as_slice())
    );
}

#[gpui::test]
async fn reconnect_supersedes_a_pending_refresh(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        let authorization = request.headers().get(header::AUTHORIZATION).expect("PAT");
        if request.uri().path() == "/user" {
            return Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)));
        }
        assert_eq!(request.uri().path(), "/repos/octo/tools/pulls");
        if authorization == "Bearer old" {
            return Ok(Response::builder().status(404).body(AsyncBody::empty())?);
        }
        assert_eq!(authorization, "Bearer replacement");
        Ok(Response::new(AsyncBody::from("[]")))
    });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(REMOTE, client, credentials.clone(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "old", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::NotFound)));
    cx.executor().advance_clock(Duration::from_secs(299));
    show_connect(&panel, cx);
    cx.simulate_input("replacement");
    let release = credentials.defer_read(TOKEN_KEY);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    credentials.assert_reads(&[TOKEN_KEY]);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Ready(_))));
    assert!(release.send(()).is_err());
    assert_eq!(
        credentials
            .state
            .lock()
            .keys
            .get(TOKEN_KEY)
            .map(Vec::as_slice),
        Some(b"replacement".as_slice())
    );
}

#[gpui::test]
async fn switching_repositories_cancels_the_old_list(cx: &mut TestAppContext) {
    let executor = cx.executor();
    let client = FakeHttpClient::create(move |request| {
        let executor = executor.clone();
        async move {
            match request.uri().path() {
                "/user" => Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#))),
                "/repos/octo/tools/pulls" => {
                    executor.timer(Duration::from_secs(10)).await;
                    panic!("old request was not cancelled");
                }
                "/repos/octo/studio/pulls" => Ok(Response::new(AsyncBody::from(
                    r#"[{"number":9,"title":"Studio change","state":"open","updated_at":"today","html_url":"https://github.com/octo/studio/pull/9"}]"#,
                ))),
                _ => panic!("unexpected request"),
            }
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    assert!(loader.read_with(cx, |loader, _| loader.busy()));
    change_remote(&workspace, "git@github.com:octo/studio.git", cx);
    cx.executor().advance_clock(Duration::from_secs(11));
    cx.run_until_parked();
    loader.read_with(cx, |loader, _| {
        let State::Ready(rows) = &loader.state else {
            panic!("new list did not load")
        };
        assert!(matches!(rows.as_slice(), [row] if row.summary.title == "Studio change"));
    });
}

#[gpui::test]
async fn connect_rejects_a_hidden_panel_or_changed_host(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|_| async { panic!("unexpected request") });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    open(&workspace, &panel, cx);
    show_connect(&panel, cx);
    cx.simulate_input("sample");
    cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ConnectModal>(cx).is_some()
    }));
    cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
    change_remote(&workspace, "https://github.example/team/app.git", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ConnectModal>(cx).is_some()
    }));
}

#[gpui::test]
async fn reconnect_keeps_the_token_when_a_refresh_hits_the_rate_limit(cx: &mut TestAppContext) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let client = FakeHttpClient::create(move |request| {
        let index = counter.fetch_add(1, Ordering::SeqCst);
        async move {
            let authorization = request.headers().get(header::AUTHORIZATION).expect("PAT");
            if index < 4 {
                assert_eq!(authorization, "Bearer old");
            } else {
                assert_eq!(authorization, "Bearer replacement");
            }
            match (index, request.uri().path()) {
                (0 | 4, "/user") => Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#))),
                (1 | 3, "/repos/octo/tools/pulls") => {
                    Ok(Response::builder().status(404).body(AsyncBody::empty())?)
                }
                (2, "/repos/octo/tools/pulls") => Ok(Response::builder()
                    .status(429)
                    .header(header::RETRY_AFTER, "60")
                    .body(AsyncBody::empty())?),
                (5, "/repos/octo/tools/pulls") => Ok(Response::new(AsyncBody::from("[]"))),
                _ => panic!("unexpected request"),
            }
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "old", cx);
    show_connect(&panel, cx);
    cx.simulate_input("replacement");
    cx.executor().advance_clock(Duration::from_secs(300));
    cx.run_until_parked();
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::RateLimited)));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ConnectModal>(cx).is_some()
    }));
    assert_eq!(requests.load(Ordering::SeqCst), 3);

    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ConnectModal>(cx).is_none()
    }));
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Ready(_))));
    assert_eq!(requests.load(Ordering::SeqCst), 6);
}

#[gpui::test]
async fn rate_limits_pause_other_repositories_on_the_same_host(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        match request.uri().path() {
            "/user" => Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#))),
            "/repos/octo/tools/pulls" => {
                Ok(Response::builder().status(429).body(AsyncBody::empty())?)
            }
            _ => panic!("request during rate limit: {}", request.uri()),
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    add_repository(&workspace, "git@github.com:octo/studio.git", cx).await;
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.sections.len(), 2);
        assert!(
            panel
                .sections
                .iter()
                .all(|section| matches!(section.read(cx).state, State::RateLimited))
        );
    });
}

#[gpui::test]
async fn rate_limit_cache_evicts_the_oldest_origin(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri().path(), "/api/v3/user");
        Ok(Response::builder().status(429).body(AsyncBody::empty())?)
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let filesystem = project.read_with(cx, |project, _| project.fs().as_fake());
    let change_host = |index, cx: &mut VisualTestContext| {
        filesystem.set_remote_for_repo(
            path!("/project/.git").as_ref(),
            "origin",
            format!("https://github-{index}.example/team/app.git"),
        );
        cx.run_until_parked();
    };
    for index in 0..=16 {
        change_host(index, cx);
        assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
        connect(&panel, "sample", cx);
        assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::RateLimited)));
    }
    change_host(1, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::RateLimited)));
    change_host(0, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
}

#[gpui::test]
async fn rate_limit_survives_hiding_and_blocks_manual_refresh(cx: &mut TestAppContext) {
    let requests = Arc::new(AtomicUsize::new(0));
    let client = FakeHttpClient::create({
        let requests = requests.clone();
        move |request| {
            let index = requests.fetch_add(1, Ordering::SeqCst);
            async move {
                if index == 0 {
                    assert_eq!(request.uri().path(), "/user");
                    return Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)));
                }
                assert_eq!(request.uri().path(), "/repos/octo/tools/pulls");
                let response = match index {
                    1 => Response::builder()
                        .status(429)
                        .header(header::RETRY_AFTER, "650"),
                    2 => Response::builder()
                        .status(429)
                        .header(header::RETRY_AFTER, "7200"),
                    3 => Response::builder().status(404),
                    _ => panic!("unexpected request"),
                };
                Ok(response.body(AsyncBody::empty())?)
            }
        }
    });
    let (workspace, panel, cx) = setup(REMOTE, client, Arc::default(), cx).await;
    let loader = open(&workspace, &panel, cx);
    connect(&panel, "sample", cx);
    for (index, interval) in [(2, 650), (3, 3600)] {
        assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::RateLimited)));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.close_panel::<PullRequestPanel>(window, cx)
        });
        cx.executor().advance_clock(Duration::from_secs(100));
        open(&workspace, &panel, cx);
        loader.update(cx, |loader, cx| loader.refresh(None, cx));
        cx.executor()
            .advance_clock(Duration::from_secs(interval - 101));
        cx.run_until_parked();
        assert_eq!(requests.load(Ordering::SeqCst), index);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::NotFound)));
}
