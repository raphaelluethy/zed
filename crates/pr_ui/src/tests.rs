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

async fn setup<'a>(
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

fn open(
    workspace: &Entity<Workspace>,
    panel: &Entity<PullRequestPanel>,
    cx: &mut VisualTestContext,
) -> Entity<Loader> {
    workspace.update_in(cx, Workspace::open_panel::<PullRequestPanel>);
    cx.run_until_parked();
    panel
        .read_with(cx, |panel, _| panel.loader.clone())
        .expect("visible panel has a loader")
}

fn connect(panel: &Entity<PullRequestPanel>, token: &str, cx: &mut VisualTestContext) {
    panel.update_in(cx, |panel, window, cx| panel.connect(window, cx));
    cx.run_until_parked();
    cx.simulate_input(token);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
}

#[gpui::test]
async fn follows_remote_changes_and_repository_removal(cx: &mut TestAppContext) {
    let client = FakeHttpClient::create(|_| async { panic!("unexpected request") });
    let credentials = Arc::new(FakeCredentialsProvider::default());
    let (workspace, panel, cx) = setup(
        "git@gitlab.com:octo/tools.git",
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
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::NoRepository)));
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
    assert!(panel.read_with(cx, |panel, _| panel.loader.is_none()));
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
        assert_eq!(first.title, "First");
        assert_eq!(first.metadata, "#7 · bob · Open");
        assert!(first.draft);
        assert!(!second.draft);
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
}

#[gpui::test]
async fn enterprise_authentication_and_reconnect(cx: &mut TestAppContext) {
    let credentials = Arc::new(FakeCredentialsProvider::default());
    credentials
        .state
        .lock()
        .keys
        .insert(TOKEN_KEY.into(), b"public".to_vec());
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri().host(), Some("github.example"));
        let authorization = request.headers().get(header::AUTHORIZATION).expect("PAT");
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
    });
    let (workspace, panel, cx) = setup(
        "https://github.example/team/app.git",
        client,
        credentials.clone(),
        cx,
    )
    .await;
    let loader = open(&workspace, &panel, cx);
    assert!(loader.read_with(cx, |loader, _| matches!(loader.state, State::Disconnected)));
    connect(&panel, "old", cx);
    assert!(loader.read_with(cx, |loader, _| matches!(
        loader.state,
        State::Authentication
    )));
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
