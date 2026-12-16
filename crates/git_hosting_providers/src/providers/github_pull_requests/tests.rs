use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result};
use futures::executor::block_on;
use git::{
    GitHostingProvider, ParsedGitRemote, pull_requests::*, repository::RepoPath, status::StatusCode,
};
use http_client::{AsyncBody, FakeHttpClient, RedirectPolicy, Response, http::header};
use serde_json::json;

use crate::Github;

fn remote() -> ParsedGitRemote {
    ParsedGitRemote {
        owner: "octo".into(),
        repo: "tools".into(),
    }
}

#[test]
fn token_scope_and_enterprise_origin() -> Result<()> {
    // Changing the process environment would race the other HTTP tests.
    if env::var("GITHUB_TOKEN").as_deref() != Ok("fake-public-token") {
        let output = block_on(
            util::command::new_command(env::current_exe()?)
                .arg("token_scope_and_enterprise_origin")
                .env("GITHUB_TOKEN", "fake-public-token")
                .output(),
        )?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return Ok(());
    }

    let public = Github::public_instance();
    let enterprise = Github::new("GitHub", "http://github.example:8080/ui/".parse()?);
    for (provider, token, endpoint, expected_auth) in [
        (
            &public,
            None,
            "https://api.github.com/user",
            Some("Bearer fake-public-token"),
        ),
        (
            &public,
            Some("explicit"),
            "https://api.github.com/user",
            Some("Bearer explicit"),
        ),
        (
            &enterprise,
            None,
            "http://github.example:8080/api/v3/user",
            None,
        ),
        (
            &enterprise,
            Some("private"),
            "http://github.example:8080/api/v3/user",
            Some("Bearer private"),
        ),
    ] {
        let client = FakeHttpClient::create(move |request| async move {
            assert_eq!(request.uri(), endpoint);
            assert_eq!(
                request
                    .headers()
                    .get(header::AUTHORIZATION)
                    .map(|value| value.to_str())
                    .transpose()?,
                expected_auth
            );
            Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)))
        });
        let host = provider.pull_requests().context("GitHub API")?;
        assert_eq!(
            block_on(host.authenticated_login(token, client.as_ref()))?,
            "alice"
        );
    }
    Ok(())
}

#[test]
fn redirects_and_pagination_cannot_forward_credentials() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    for (status, name, value) in [
        (302, header::LOCATION, "https://other.example/reviews"),
        (
            200,
            header::LINK,
            r#"<https://other.example/reviews>; rel="next""#,
        ),
        (
            200,
            header::LINK,
            r#"<http://api.github.com/reviews>; rel="next""#,
        ),
        (
            200,
            header::LINK,
            r#"<https://api.github.com:8443/reviews>; rel="next""#,
        ),
        (
            200,
            header::LINK,
            r#"<https://user@api.github.com/reviews>; rel="next""#,
        ),
    ] {
        let client = FakeHttpClient::create(move |request| {
            let name = name.clone();
            async move {
                assert_eq!(
                    request.uri().authority().context("authority")?,
                    "api.github.com"
                );
                assert_eq!(request.uri().scheme_str(), Some("https"));
                assert_eq!(
                    request
                        .headers()
                        .get(header::AUTHORIZATION)
                        .context("token")?,
                    "Bearer private"
                );
                assert_eq!(
                    request.extensions().get::<RedirectPolicy>(),
                    Some(&RedirectPolicy::NoFollow)
                );
                Ok(Response::builder()
                    .status(status)
                    .header(name, value)
                    .body(AsyncBody::from("[]"))?)
            }
        });
        assert!(
            block_on(host.reviews(&remote(), 42, None, Some("private"), client.as_ref())).is_err()
        );
    }
    Ok(())
}

#[test]
fn distinguishes_rate_limits_from_authentication_and_permissions() -> Result<()> {
    let provider = Github::new("Work", "https://code.example:9443".parse()?);
    let host = provider.pull_requests().context("GitHub API")?;
    for (status, headers, message) in [
        (403, Some(("x-ratelimit-remaining", "0")), "quota exhausted"),
        (403, Some(("retry-after", "61")), "slow down"),
        (403, None, "You have exceeded a secondary rate limit."),
        (429, None, "slow down"),
        (401, None, "Bad credentials"),
        (404, None, "Not Found"),
        (
            403,
            None,
            "Resource not accessible by personal access token",
        ),
    ] {
        let client = FakeHttpClient::create(move |request| async move {
            assert_eq!(request.uri(), "https://code.example:9443/api/v3/user");
            let mut response = Response::builder().status(status);
            if let Some((name, value)) = headers {
                response = response.header(name, value);
            }
            Ok(response.body(AsyncBody::from(json!({"message": message}).to_string()))?)
        });
        let error = block_on(host.authenticated_login(Some("private"), client.as_ref()))
            .expect_err("error response");
        let typed = error.downcast_ref::<PullRequestError>();
        if status == 401 {
            assert!(
                matches!(typed, Some(PullRequestError::Authentication { host }) if host == "code.example:9443")
            );
        } else if status == 404 {
            assert!(
                matches!(typed, Some(PullRequestError::NotFound { host }) if host == "code.example:9443")
            );
        } else if message.starts_with("Resource") {
            assert!(typed.is_none());
            assert!(error.to_string().contains(message));
        } else {
            let Some(PullRequestError::RateLimited { host, retry_after }) = typed else {
                anyhow::bail!("expected rate limit, got {error}");
            };
            assert_eq!(host, "code.example:9443");
            assert_eq!(
                *retry_after,
                (headers == Some(("retry-after", "61"))).then_some(Duration::from_secs(61))
            );
        }
    }
    Ok(())
}

const HEAD: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
const BASE: &str = "cd34cd34cd34cd34cd34cd34cd34cd34cd34cd34";

#[test]
fn loads_three_file_pages_on_demand_with_fresh_credentials() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let calls = Arc::new(AtomicUsize::new(0));
    let client = FakeHttpClient::create({
        let calls = calls.clone();
        move |request| {
            let page = calls.fetch_add(1, Ordering::Relaxed);
            async move {
                let (url, link) = match page {
                    0 => (
                        "https://api.github.com/repos/octo/tools/pulls/42/files?per_page=100",
                        r#"<https://api.github.com/repositories/18/pulls/42/files?after=a%2Fb>; rel="next", <?end>; rel="last""#,
                    ),
                    1 => (
                        "https://api.github.com/repositories/18/pulls/42/files?after=a%2Fb",
                        r#"<?start>; rel="prev", <?after=z>; rel="next""#,
                    ),
                    2 => (
                        "https://api.github.com/repositories/18/pulls/42/files?after=z",
                        r#"<?start>; rel="first""#,
                    ),
                    _ => anyhow::bail!("unexpected extra page"),
                };
                assert_eq!(request.uri(), url);
                assert_eq!(
                    request
                        .headers()
                        .get(header::AUTHORIZATION)
                        .context("token")?
                        .to_str()?,
                    format!("Bearer token-{page}")
                );
                let file = json!([{
                    "filename": format!("new/{page}.rs"), "previous_filename": "old.rs",
                    "status": "renamed", "additions": 4, "deletions": 3, "sha": HEAD
                }]);
                Ok(Response::builder()
                    .header(header::LINK, link)
                    .body(AsyncBody::from(file.to_string()))?)
            }
        }
    });
    let mut cursor = None;
    for index in 0..3 {
        let page = block_on(host.pull_request_files(
            &remote(),
            42,
            cursor.as_ref(),
            Some(&format!("token-{index}")),
            client.as_ref(),
        ))?;
        assert_eq!(calls.load(Ordering::Relaxed), index + 1);
        let file = page.items.first().context("file")?;
        assert_eq!(file.path, RepoPath::new(&format!("new/{index}.rs"))?);
        assert_eq!(file.previous_path, Some(RepoPath::new("old.rs")?));
        assert_eq!(file.blob_id, Some(HEAD.parse()?));
        assert_eq!(file.status, StatusCode::Renamed);
        assert_eq!(file.diff_stat.deleted, 3);
        assert!(file.patch.is_none());
        cursor = page.next_page;
        assert_eq!(cursor.is_some(), index < 2);
        if let Some(cursor) = &cursor {
            assert!(
                block_on(host.pull_request_files(
                    &remote(),
                    43,
                    Some(cursor),
                    Some("other"),
                    client.as_ref()
                ))
                .is_err()
            );
        }
    }
    Ok(())
}

fn pull(number: u32) -> serde_json::Value {
    json!({
        "number": number, "html_url": format!("https://github.com/octo/tools/pull/{number}"),
        "title": "Fix the build", "state": "open", "draft": true,
        "updated_at": "2026-11-12T15:23:00Z", "user": {"login": "Alice"},
        "head": {"ref": "fix", "sha": HEAD}, "base": {"ref": "main", "sha": BASE}
    })
}

#[test]
fn lists_open_by_default_and_searches_by_author_and_requested_reviewer() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let client = FakeHttpClient::create(|request| async move {
        let url = url::Url::parse(&request.uri().to_string())?;
        let pulls = match url.path() {
            "/repos/octo/tools/pulls" => {
                assert!(
                    url.query_pairs()
                        .any(|(key, value)| key == "state" && value == "open")
                );
                json!([pull(1)])
            }
            "/search/issues" => {
                assert!(url.query_pairs().any(|(key, value)| key == "q"
                    && value
                        == "repo:octo/tools is:pr is:closed author:alice review-requested:BOB"));
                json!({"incomplete_results":false,"items":[{
                    "number": 3, "html_url": "https://github.com/octo/tools/pull/3",
                    "title": "Fix the build", "state": "closed", "user": {"login":"Alice"},
                    "updated_at":"2026-11-12T15:23:00Z", "pull_request":{"merged_at":"2026-11-12T15:23:00Z"}
                }]})
            }
            path => anyhow::bail!("unexpected request to {path}"),
        };
        Ok(Response::new(AsyncBody::from(pulls.to_string())))
    });
    let first = block_on(host.list_pull_requests(
        &remote(),
        &PullRequestFilter::default(),
        None,
        Some("test"),
        client.as_ref(),
    ))?;
    let summary = first.items.first().context("open pull")?;
    assert_eq!(summary.head_sha, Some(HEAD.parse()?));
    assert!(summary.draft);
    let filter = PullRequestFilter {
        author: Some("alice".into()),
        review_requested: Some("BOB".into()),
        state: StateFilter::Closed,
    };
    let filtered =
        block_on(host.list_pull_requests(&remote(), &filter, None, Some("test"), client.as_ref()))?;
    let summary = filtered.items.first().context("match")?;
    assert_eq!(summary.pull_request.number, 3);
    assert_eq!(summary.state, PullRequestState::Merged);
    assert!(summary.head_sha.is_none());
    Ok(())
}

#[test]
fn loads_metadata_and_review_data_independently() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let client = FakeHttpClient::create(|request| async move {
        let body = match request.uri().path() {
            "/repos/octo/tools/pulls/42" => {
                let mut detail = pull(42);
                util::merge_json_value_into(
                    json!({
                        "created_at": "2026-10-20T00:00:00Z", "state": "closed", "merged_at": "2026-11-12T15:23:00Z",
                        "body": null, "commits": 5, "changed_files": 8, "additions": 7, "deletions": 2
                    }),
                    &mut detail,
                );
                detail
            }
            "/repos/octo/tools/pulls/42/comments" => json!([{
                "id": 22, "in_reply_to_id": 10, "path": "src/foo.rs", "body": "Agreed",
                "line": null, "original_line": 18, "side": "LEFT", "user": null,
                "created_at": "2026-10-22T00:00:00Z", "html_url": "https://github.com/octo/tools/pull/42#discussion_r22"
            }]),
            "/repos/octo/tools/pulls/42/reviews" => {
                json!([{"id": 5, "state": "CHANGES_REQUESTED", "user": {"login":"bob"}}])
            }
            "/repos/octo/tools/pulls/42/requested_reviewers" => {
                json!({"users": [{"login":"alice"}], "teams": [{"slug":"core"}]})
            }
            path => anyhow::bail!("unexpected request to {path}"),
        };
        Ok(Response::new(AsyncBody::from(body.to_string())))
    });
    let remote = remote();
    let client = client.as_ref();
    let token = Some("test");
    let detail = block_on(host.get_pull_request(&remote, 42, token, client))?;
    assert_eq!(detail.summary.state, PullRequestState::Merged);
    assert_eq!(detail.base_sha, BASE.parse()?);
    assert_eq!(detail.diff_stat.added, 7);
    assert!(detail.body.is_empty());
    let comments = block_on(host.review_comments(&remote, 42, None, token, client))?;
    let comment = comments.items.first().context("comment")?;
    assert_eq!(comment.parent_id, Some(10));
    assert_eq!(comment.line, None);
    assert_eq!(comment.original_line, Some(18));
    assert_eq!(comment.side, Some(DiffSide::Left));
    let reviews = block_on(host.reviews(&remote, 42, None, token, client))?;
    assert_eq!(
        reviews.items.first().context("review")?.state,
        ReviewState::ChangesRequested
    );
    let reviewers = block_on(host.requested_reviewers(&remote, 42, None, token, client))?;
    assert_eq!(
        reviewers.items,
        [
            RequestedReviewer::User("alice".into()),
            RequestedReviewer::Team("core".into())
        ]
    );
    Ok(())
}

#[test]
fn checks_load_concurrently_and_resume_only_unfinished_feeds() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let calls = Arc::new(AtomicUsize::new(0));
    let client = FakeHttpClient::create({
        let calls = calls.clone();
        move |request| {
            calls.fetch_add(1, Ordering::Relaxed);
            async move {
                let mut yielded = false;
                futures::future::poll_fn(|cx| {
                    if yielded {
                        return std::task::Poll::Ready(());
                    }
                    yielded = true;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                })
                .await;
                let path = request
                    .uri()
                    .path()
                    .strip_prefix(&format!("/repos/octo/tools/commits/{HEAD}/"))
                    .context("head checks")?;
                let (body, next) = match (path, request.uri().query()) {
                    ("check-runs", Some("per_page=100")) => (
                        json!({"check_runs":[{"name":"build", "status":"in_progress"}]}),
                        Some("runs"),
                    ),
                    ("status", Some("per_page=100")) => (
                        json!({"statuses":[{"context":"lint","state":"error"}]}),
                        Some("statuses"),
                    ),
                    ("check-runs", Some("runs")) => (
                        json!({"check_runs":[{"name":"docs", "status":"completed", "conclusion":"skipped"}]}),
                        None,
                    ),
                    ("status", Some("statuses")) => (json!({"statuses":[]}), Some("last")),
                    ("status", Some("last")) => (
                        json!({"statuses":[{"context":"deploy","state":"success"}]}),
                        None,
                    ),
                    _ => anyhow::bail!("unexpected checks page"),
                };
                let mut response = Response::builder();
                if let Some(next) = next {
                    response = response.header(header::LINK, format!(r#"<?{next}>; rel="next""#));
                }
                Ok(response.body(AsyncBody::from(body.to_string()))?)
            }
        }
    });
    let remote = remote();
    let client = client.as_ref();
    let head = HEAD.parse()?;
    block_on(async {
        let mut first = host.checks(&remote, head, None, Some("test"), client);
        assert!(futures::poll!(&mut first).is_pending());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let first = first.await?;
        assert_eq!(
            first
                .items
                .iter()
                .map(|check| check.state)
                .collect::<Vec<_>>(),
            [CheckState::Pending, CheckState::Failed]
        );
        let second = host
            .checks(
                &remote,
                head,
                first.next_page.as_ref(),
                Some("test"),
                client,
            )
            .await?;
        assert_eq!(
            second.items.first().context("skipped run")?.state,
            CheckState::Neutral
        );
        let last = host
            .checks(
                &remote,
                head,
                second.next_page.as_ref(),
                Some("test"),
                client,
            )
            .await?;
        assert_eq!(
            last.items.first().context("last status")?.state,
            CheckState::Succeeded
        );
        assert!(last.next_page.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        Ok(())
    })
}
