use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use futures::executor::block_on;
use git::{
    GitHostingProvider, ParsedGitRemote, pull_requests::*, repository::RepoPath, status::StatusCode,
};
use http_client::{
    AsyncBody, FakeHttpClient, RedirectPolicy, RequestTimeout, Response, http::header,
};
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
    if env::var_os("TEST_GITHUB_TOKEN_SCOPE").is_none() {
        for fallback in ["fake-public-token", "", "   "] {
            let output = block_on(
                util::command::new_command(env::current_exe()?)
                    .arg("token_scope_and_enterprise_origin")
                    .env("TEST_GITHUB_TOKEN_SCOPE", "1")
                    .env("GITHUB_TOKEN", fallback)
                    .output(),
            )?;
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
        }
        return Ok(());
    }

    let public = Github::public_instance();
    let enterprise = Github::new("GitHub", "https://github.example:8080/ui/".parse()?);
    let fallback =
        (env::var("GITHUB_TOKEN")? == "fake-public-token").then_some("Bearer fake-public-token");
    for (provider, token, endpoint, expected_authorization) in [
        (&public, None, "https://api.github.com/user", fallback),
        (&public, Some(""), "https://api.github.com/user", fallback),
        (
            &public,
            Some("   "),
            "https://api.github.com/user",
            fallback,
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
            "https://github.example:8080/api/v3/user",
            None,
        ),
        (
            &enterprise,
            Some("private"),
            "https://github.example:8080/api/v3/user",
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
                expected_authorization
            );
            Ok(Response::new(AsyncBody::from(r#"{"login":"alice"}"#)))
        });
        let host = provider.pull_requests().context("GitHub API")?;
        assert_eq!(
            block_on(host.authenticated_login(token, client.as_ref()))?,
            "alice"
        );
    }
    let gitlab = crate::Gitlab::new("GitLab", "https://gitlab.example:8443".parse()?);
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri(), "https://gitlab.example:8443/api/v4/user");
        assert!(!request.headers().contains_key(header::AUTHORIZATION));
        assert_eq!(request.headers()[header::ACCEPT], "application/json");
        Ok(Response::new(AsyncBody::from(
            r#"{"id":1,"username":"alice"}"#,
        )))
    });
    assert_eq!(
        block_on(gitlab.authenticated_login(None, client.as_ref()))?,
        "alice"
    );
    Ok(())
}

#[test]
fn allows_http_only_for_local_instances() -> Result<()> {
    for instance in [
        "http://github.example",
        "http://github.com",
        "http://localhost.example",
    ] {
        let provider = Github::new("GitHub", instance.parse()?);
        let host = provider.pull_requests().context("GitHub API")?;
        let client = FakeHttpClient::create(|_| async { anyhow::bail!("unexpected HTTP request") });
        let error = block_on(host.authenticated_login(Some("private"), client.as_ref()))
            .expect_err("insecure instance");
        assert_eq!(error.to_string(), "Invalid GitHub instance URL");
    }
    for instance in [
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
        "http://localhost:8080",
    ] {
        let provider = Github::new("GitHub", instance.parse()?);
        let host = provider.pull_requests().context("GitHub API")?;
        let client = FakeHttpClient::create(move |request| async move {
            assert_eq!(request.uri().to_string(), format!("{instance}/api/v3/user"));
            Ok(Response::new(AsyncBody::from(r#"{"login":"local"}"#)))
        });
        assert_eq!(
            block_on(host.authenticated_login(None, client.as_ref()))?,
            "local"
        );
    }
    Ok(())
}

#[test]
fn redirects_and_pagination_cannot_forward_credentials() -> Result<()> {
    let provider = Github::new("Work", "https://code.example".parse()?);
    let host = provider.pull_requests().context("GitHub API")?;
    for target in [
        "https://other.example/api/v3/reviews",
        "http://code.example/api/v3/reviews",
        "https://code.example:8443/api/v3/reviews",
        "https://user@code.example/api/v3/reviews",
        "/api/v30/reviews",
        "/api/v3/../reviews",
    ] {
        for redirect in [true, false] {
            let client = FakeHttpClient::create(move |request| async move {
                assert_eq!(
                    request.uri(),
                    "https://code.example/api/v3/repos/octo/tools/pulls/42/reviews?per_page=100"
                );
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
                let response = if redirect {
                    Response::builder()
                        .status(302)
                        .header(header::LOCATION, target)
                } else {
                    Response::builder().header(header::LINK, format!(r#"<{target}>; rel="next""#))
                };
                Ok(response.body(AsyncBody::from("[]"))?)
            });
            let error =
                block_on(host.reviews(&remote(), 42, None, Some("private"), client.as_ref()))
                    .expect_err("unsafe target");
            assert_eq!(
                error.to_string(),
                "Refusing a URL outside the GitHub API base"
            );
        }
    }
    Ok(())
}

#[test]
fn follows_renames_and_resolves_links_against_the_final_url() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(
            request.extensions().get::<RequestTimeout>(),
            Some(&RequestTimeout(Duration::from_secs(30)))
        );
        assert_eq!(
            request.extensions().get::<RedirectPolicy>(),
            Some(&RedirectPolicy::NoFollow)
        );
        assert_eq!(
            request
                .headers()
                .get(header::AUTHORIZATION)
                .context("token")?,
            "Bearer private"
        );
        let response = match request.uri().path_and_query().context("path")?.as_str() {
            "/repos/octo/tools/pulls/42/reviews?per_page=100" => {
                Response::builder().status(301).header(
                    header::LOCATION,
                    "https://api.github.com/repositories/9/pulls/42/reviews",
                )
            }
            "/repositories/9/pulls/42/reviews" => Response::builder()
                .status(307)
                .header(header::LOCATION, "?page=1"),
            "/repositories/9/pulls/42/reviews?page=1" => {
                Response::builder().header(header::LINK, r#"<?page=2>; REL="Next""#)
            }
            "/repositories/9/pulls/42/reviews?page=2" => Response::builder(),
            path => anyhow::bail!("unexpected request to {path}"),
        };
        Ok(response.body(AsyncBody::from("[]"))?)
    });
    let first = block_on(host.reviews(&remote(), 42, None, Some("private"), client.as_ref()))?;
    let cursor = first.next_page.context("relative next link")?;
    let second = block_on(host.reviews(
        &remote(),
        42,
        Some(&cursor),
        Some("private"),
        client.as_ref(),
    ))?;
    assert!(second.next_page.is_none());
    Ok(())
}

#[test]
fn stops_redirect_loops_and_repeated_pages() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let calls = Arc::new(AtomicUsize::new(0));
    let client = FakeHttpClient::create({
        let calls = calls.clone();
        move |_| {
            let count = calls.fetch_add(1, Ordering::Relaxed);
            async move {
                assert!(count < 4);
                Ok(Response::builder()
                    .status(301)
                    .header(header::LOCATION, "?again")
                    .body(AsyncBody::empty())?)
            }
        }
    });
    let error = block_on(host.authenticated_login(Some("test"), client.as_ref()))
        .expect_err("redirect loop");
    assert_eq!(error.to_string(), "Too many GitHub redirects");
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    let client = FakeHttpClient::create(|_| async {
        Ok(Response::builder().status(301).body(AsyncBody::empty())?)
    });
    let error = block_on(host.authenticated_login(Some("test"), client.as_ref()))
        .expect_err("missing location");
    assert_eq!(error.to_string(), "Missing GitHub redirect location");
    let client = FakeHttpClient::create(|_| async {
        Ok(Response::builder()
            .header(header::LINK, "<?per_page=100>; rel=next")
            .body(AsyncBody::from("[]"))?)
    });
    let error = block_on(host.reviews(&remote(), 42, None, Some("test"), client.as_ref()))
        .expect_err("same page");
    assert_eq!(error.to_string(), "Repeated GitHub pagination link");
    Ok(())
}

#[test]
fn bounds_success_and_error_bodies() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    for (status, limit) in [(200, 16 * 1024 * 1024), (500, 64 * 1024)] {
        for size in [limit, limit + 1] {
            let client = FakeHttpClient::create(move |_| async move {
                let mut body = br#"{"login":"alice","message":"error"}"#.to_vec();
                body.resize(size, b' ');
                Ok(Response::builder()
                    .status(status)
                    .body(AsyncBody::from(body))?)
            });
            let result = block_on(host.authenticated_login(Some("test"), client.as_ref()));
            if size > limit {
                assert_eq!(
                    result.expect_err("oversized response").to_string(),
                    format!("GitHub response exceeds {limit} bytes")
                );
            } else if status == 200 {
                assert_eq!(result?, "alice");
            } else {
                assert!(
                    result
                        .expect_err("server error")
                        .to_string()
                        .ends_with(": error")
                );
            }
        }
    }
    Ok(())
}

#[test]
fn rejects_oversized_content_length_only_for_unencoded_bodies() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let oversized = 16 * 1024 * 1024 + 1;
    for (length, encoded) in [(oversized, false), (oversized, true), (1, false)] {
        let client = FakeHttpClient::create(move |_| async move {
            let mut response = Response::builder().header(header::CONTENT_LENGTH, length);
            if encoded {
                response = response.header(header::CONTENT_ENCODING, "gzip");
            }
            Ok(response.body(AsyncBody::from(r#"{"login":"alice"}"#))?)
        });
        let result = block_on(host.authenticated_login(Some("test"), client.as_ref()));
        if encoded || length == 1 {
            assert_eq!(result?, "alice");
        } else {
            assert_eq!(
                result.expect_err("declared length").to_string(),
                "GitHub response exceeds 16777216 bytes"
            );
        }
    }
    Ok(())
}

#[test]
fn surfaces_timeouts_while_reading_the_body() -> Result<()> {
    use futures::TryStreamExt as _;

    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let client = FakeHttpClient::create(|_| async {
        let stream = futures::stream::iter([
            Ok(b"{"),
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "request timed out",
            )),
        ]);
        Ok(Response::new(AsyncBody::from_reader(
            stream.into_async_read(),
        )))
    });
    let error =
        block_on(host.authenticated_login(Some("test"), client.as_ref())).expect_err("timeout");
    assert_eq!(error.to_string(), "request timed out");
    Ok(())
}

#[test]
fn preserves_typed_errors_for_oversized_proxy_pages() -> Result<()> {
    let provider = Github::new("Work", "https://code.example:9443".parse()?);
    let host = provider.pull_requests().context("GitHub API")?;
    let filter = PullRequestFilter {
        author: Some("alice".into()),
        ..Default::default()
    };
    for status in [401, 404, 422, 429, 403] {
        let client = FakeHttpClient::create(move |_| async move {
            let body = "<html>SSO</html>".repeat(5000);
            let mut response = Response::builder()
                .status(status)
                .header(header::CONTENT_LENGTH, body.len());
            if status == 403 {
                response = response.header(header::RETRY_AFTER, "90");
            }
            Ok(response.body(AsyncBody::from(body))?)
        });
        let error = block_on(host.list_pull_requests(
            &remote(),
            &filter,
            None,
            Some("test"),
            client.as_ref(),
        ))
        .expect_err("proxy error");
        let origin = match (status, error.downcast::<PullRequestError>()?) {
            (401, PullRequestError::Authentication { host }) => host,
            (404 | 422, PullRequestError::NotFound { host }) => host,
            (403 | 429, PullRequestError::RateLimited { host, retry_after }) => {
                assert_eq!(
                    retry_after,
                    (status == 403).then_some(Duration::from_secs(90))
                );
                host
            }
            (_, error) => anyhow::bail!("unexpected error for {status}: {error}"),
        };
        assert_eq!(origin, "code.example:9443");
    }
    Ok(())
}

#[test]
fn uses_rate_limit_reset_unless_retry_after_is_available() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let start = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let reset = start.as_secs() + 120;
    for (timestamp, retry) in [(reset, None), (0, None), (reset, Some(15))] {
        let client = FakeHttpClient::create(move |_| async move {
            let mut response = Response::builder()
                .status(403)
                .header("x-ratelimit-remaining", "0")
                .header("x-ratelimit-reset", timestamp);
            if let Some(seconds) = retry {
                response = response.header(header::RETRY_AFTER, seconds);
            }
            Ok(response.body(AsyncBody::empty())?)
        });
        let error = block_on(host.authenticated_login(Some("test"), client.as_ref()))
            .expect_err("rate limit");
        let PullRequestError::RateLimited {
            retry_after: Some(delay),
            ..
        } = error.downcast()?
        else {
            anyhow::bail!("expected a retry interval");
        };
        if timestamp == reset && retry.is_none() {
            let end = SystemTime::now().duration_since(UNIX_EPOCH)?;
            assert!((start + delay..=end + delay).contains(&Duration::from_secs(reset)));
        } else {
            assert_eq!(delay, Duration::from_secs(retry.unwrap_or_default()));
        }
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
                    "status": "renamed", "additions": 4, "deletions": 3, "sha": HEAD, "patch": "+new"
                }, {
                    "filename": "script", "status": "changed", "additions": 0, "deletions": 0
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
        assert_eq!(file.diff_stat.added, 4);
        assert_eq!(file.diff_stat.deleted, 3);
        assert_eq!(file.patch.as_deref(), Some("+new"));
        let script = page.items.last().context("mode-only change")?;
        assert_eq!(script.status, StatusCode::Modified);
        assert!(script.patch.is_none());
        cursor = page.next_page;
        assert_eq!(cursor.is_some(), index < 2);
        if let Some(cursor) = &cursor {
            let error = block_on(host.pull_request_files(
                &remote(),
                43,
                Some(cursor),
                Some("other"),
                client.as_ref(),
            ))
            .expect_err("different pull request");
            assert_eq!(error.to_string(), "Page belongs to a different request");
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
fn submit_reviews_and_retract_only_the_viewers_verdict() -> Result<()> {
    use futures::AsyncReadExt;
    for (action, method, path, expected) in [
        (
            ReviewAction::Reply("7".into()),
            "POST",
            "comments/7/replies",
            json!({"body":"note"}),
        ),
        (
            ReviewAction::Comment {
                path: RepoPath::new("file")?,
                previous_path: None,
                line: 8,
                base_line: None,
                side: DiffSide::Left,
            },
            "POST",
            "comments",
            json!({"body":"note","path":"file","side":"LEFT","line":8,"commit_id":HEAD}),
        ),
        (
            ReviewAction::Approve,
            "POST",
            "reviews",
            json!({"event":"APPROVE","body":"note","commit_id":HEAD}),
        ),
        (
            ReviewAction::RequestChanges,
            "POST",
            "reviews",
            json!({"event":"REQUEST_CHANGES","body":"note","commit_id":HEAD}),
        ),
        (
            ReviewAction::Retract,
            "PUT",
            "reviews/8/dismissals",
            json!({"event":"DISMISS","message":"Review retracted by its author."}),
        ),
        (
            ReviewAction::Merge { squash: false },
            "PUT",
            "merge",
            json!({"sha":HEAD,"merge_method":"merge"}),
        ),
        (
            ReviewAction::Merge { squash: true },
            "PUT",
            "merge",
            json!({"sha":HEAD,"merge_method":"squash"}),
        ),
        (ReviewAction::Close, "PATCH", "", json!({"state":"closed"})),
        (ReviewAction::Reopen, "PATCH", "", json!({"state":"open"})),
        (
            ReviewAction::RequestReviewers(vec![ReviewerCandidate {
                login: "bob".into(),
                id: 7,
            }]),
            "POST",
            "requested_reviewers",
            json!({"reviewers":["bob"]}),
        ),
        (
            ReviewAction::SetDraft(true),
            "POST",
            "/graphql",
            json!("convertPullRequestToDraft"),
        ),
        (
            ReviewAction::SetDraft(false),
            "POST",
            "/graphql",
            json!("markPullRequestReadyForReview"),
        ),
    ] {
        let writes = Arc::new(AtomicUsize::new(0));
        let count = writes.clone();
        let client = FakeHttpClient::create(move |mut request| {
            let expected = expected.clone();
            let count = count.clone();
            async move {
                assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer test");
                let response = match (request.method().as_str(), request.uri().path()) {
                    ("GET", "/user") => json!({"login":"bob"}),
                    ("GET", "/repos/octo/tools/pulls/42") => {
                        let mut detail = pull(42);
                        detail["created_at"] = json!("today");
                        detail["node_id"] = json!("PR_42");
                        detail
                    }
                    ("GET", "/repos/octo/tools/pulls/42/reviews") => json!([
                        {"id":8,"user":{"login":"bob"},"state":"APPROVED"},
                        {"id":9,"user":{"login":"bob"},"state":"COMMENTED"},
                        {"id":10,"user":{"login":"carol"},"state":"APPROVED"}]),
                    _ => {
                        assert_eq!(request.method(), method);
                        assert_eq!(
                            request.extensions().get::<RedirectPolicy>(),
                            Some(&RedirectPolicy::NoFollow)
                        );
                        let mut body = Vec::new();
                        request.body_mut().read_to_end(&mut body).await?;
                        let actual = serde_json::from_slice::<serde_json::Value>(&body)?;
                        count.fetch_add(1, Ordering::SeqCst);
                        if let Some(mutation) = expected.as_str() {
                            assert_eq!(request.uri().path(), path);
                            assert_eq!(actual["variables"]["id"], "PR_42");
                            assert!(
                                actual["query"]
                                    .as_str()
                                    .context("query")?
                                    .contains(mutation)
                            );
                            json!({"data":{(mutation):{"pullRequest":{"isDraft":mutation=="convertPullRequestToDraft"}}}})
                        } else {
                            assert_eq!(
                                request.uri().path(),
                                format!("/repos/octo/tools/pulls/42/{path}").trim_end_matches('/')
                            );
                            assert_eq!(actual, expected);
                            json!({"merged":true})
                        }
                    }
                };
                Ok(Response::new(AsyncBody::from(response.to_string())))
            }
        });
        let provider = Github::public_instance();
        let detail =
            block_on(provider.get_pull_request(&remote(), 42, Some("test"), client.as_ref()))?;
        block_on(provider.submit_review(
            &remote(),
            &detail,
            &action,
            "note",
            "test",
            client.as_ref(),
        ))?;
        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }
    Ok(())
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
                json!([pull(1), {
                    "number": 2, "html_url": "https://github.com/octo/tools/pull/2",
                    "title": "Update docs", "state": "open", "head": {"sha": BASE},
                    "updated_at": "2026-10-22T00:00:00Z"
                }])
            }
            "/search/issues" => {
                assert!(url.query_pairs().any(|(key, value)| key == "q"
                    && value
                        == "repo:octo/tools is:pr is:closed author:alice review-requested:BOB"));
                json!({"incomplete_results":false,"items":[{
                    "number": 3, "html_url": "https://github.com/octo/tools/pull/3",
                    "title": "Fix the build", "state": "closed", "user": {"login":"Alice"},
                    "updated_at":"2026-11-12T15:23:00Z", "pull_request":{"merged_at":"2026-11-12T15:23:00Z"}
                }, {
                    "number": 4, "html_url": "https://github.com/octo/tools/pull/4",
                    "title": "Superseded", "state": "closed", "pull_request":{"merged_at": null},
                    "updated_at":"2026-10-22T00:00:00Z"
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
    assert_eq!(summary.pull_request.number, 1);
    assert_eq!(
        summary.pull_request.url.as_str(),
        "https://github.com/octo/tools/pull/1"
    );
    assert_eq!(summary.title, "Fix the build");
    assert_eq!(summary.author.as_deref(), Some("Alice"));
    assert_eq!(summary.updated_at, "2026-11-12T15:23:00Z");
    assert_eq!(summary.state, PullRequestState::Open);
    assert_eq!(summary.head_sha, Some(HEAD.parse()?));
    assert!(summary.draft);
    assert_eq!(
        first.items.last().context("SHA-only head")?.head_sha,
        Some(BASE.parse()?)
    );
    let filter = PullRequestFilter {
        author: Some("alice".into()),
        review_requested: Some("BOB".into()),
        state: StateFilter::Closed,
    };
    let filtered =
        block_on(host.list_pull_requests(&remote(), &filter, None, Some("test"), client.as_ref()))?;
    let summary = filtered.items.first().context("match")?;
    assert_eq!(summary.pull_request.number, 3);
    assert_eq!(
        summary.pull_request.url.as_str(),
        "https://github.com/octo/tools/pull/3"
    );
    assert_eq!(summary.title, "Fix the build");
    assert_eq!(summary.author.as_deref(), Some("Alice"));
    assert_eq!(summary.updated_at, "2026-11-12T15:23:00Z");
    assert!(!summary.draft);
    assert_eq!(summary.state, PullRequestState::Merged);
    assert!(summary.head_sha.is_none());
    assert_eq!(
        filtered.items.last().context("unmerged pull")?.state,
        PullRequestState::Closed
    );
    Ok(())
}

#[test]
fn validates_repository_names_before_listing_or_searching() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    let client = FakeHttpClient::create(|_| async { anyhow::bail!("unexpected request") });
    for name in ["", ".", "..", "a b", "a\tb"] {
        for remote in [
            ParsedGitRemote {
                owner: name.into(),
                ..remote()
            },
            ParsedGitRemote {
                repo: name.into(),
                ..remote()
            },
        ] {
            for author in [None, Some("alice".into())] {
                let filter = PullRequestFilter {
                    author,
                    ..Default::default()
                };
                let error = block_on(host.list_pull_requests(
                    &remote,
                    &filter,
                    None,
                    Some("test"),
                    client.as_ref(),
                ))
                .expect_err("invalid name");
                assert_eq!(error.to_string(), "Invalid GitHub repository owner or name");
            }
        }
    }
    Ok(())
}

#[test]
fn distinguishes_inaccessible_search_from_incomplete_and_out_of_range_results() -> Result<()> {
    let provider = Github::new("Work", "https://code.example:8443".parse()?);
    let host = provider.pull_requests().context("GitHub API")?;
    let filter = PullRequestFilter {
        author: Some("alice".into()),
        state: StateFilter::All,
        ..Default::default()
    };
    let remote = remote();
    let rejected = FakeHttpClient::create(|_| async {
        Ok(Response::builder().status(422).body(AsyncBody::empty())?)
    });
    let error =
        block_on(host.list_pull_requests(&remote, &filter, None, Some("test"), rejected.as_ref()))
            .expect_err("inaccessible repo");
    assert!(
        matches!(error.downcast_ref::<PullRequestError>(), Some(PullRequestError::NotFound { host }) if host == "code.example:8443")
    );
    for incomplete in [true, false] {
        let client = FakeHttpClient::create(move |request| async move {
            let url = url::Url::parse(&request.uri().to_string())?;
            assert_eq!(url.path(), "/api/v3/search/issues");
            assert!(url.query_pairs().any(|(key, value)| key == "q" && value == "repo:octo/tools is:pr author:alice"));
            Ok(Response::builder()
                .header(header::LINK, "<?page=2>; rel=next")
                .body(AsyncBody::from(
                    json!({"incomplete_results": incomplete, "items": []}).to_string(),
                ))?)
        });
        let result = block_on(host.list_pull_requests(
            &remote,
            &filter,
            None,
            Some("test"),
            client.as_ref(),
        ));
        if incomplete {
            assert_eq!(
                result.expect_err("incomplete").to_string(),
                "GitHub returned incomplete search results. Try again."
            );
        } else {
            let cursor = result?.next_page.context("second page")?;
            let error = block_on(host.list_pull_requests(
                &remote,
                &filter,
                Some(&cursor),
                Some("test"),
                rejected.as_ref(),
            ))
            .expect_err("out of range");
            assert!(error.downcast_ref::<PullRequestError>().is_none());
            assert!(error.to_string().contains("422"));
        }
    }
    Ok(())
}

#[test]
fn requires_only_the_head_sha_for_sparse_pull_request_details() -> Result<()> {
    let provider = Github::public_instance();
    let host = provider.pull_requests().context("GitHub API")?;
    for sha in [Some(HEAD), None] {
        let client = FakeHttpClient::create(move |_| async move {
            let detail = json!({
                "number": 42, "html_url": "https://github.com/octo/tools/pull/42",
                "title": "Fix the build", "state": "open", "body": null,
                "updated_at": "2026-11-12T15:23:00Z", "created_at": "2026-10-20T00:00:00Z",
                "head": {"ref": "fix", "sha": sha}, "base": {"ref": "main"}, "additions": 4
            });
            Ok(Response::new(AsyncBody::from(detail.to_string())))
        });
        let result = block_on(host.get_pull_request(&remote(), 42, Some("test"), client.as_ref()));
        if sha.is_some() {
            let detail = result?;
            assert!(detail.body.is_empty());
            assert_eq!(detail.head_sha, HEAD.parse()?);
            assert_eq!(detail.summary.head_sha, Some(detail.head_sha));
            assert_eq!(detail.base_sha, None);
            assert_eq!(detail.commits, None);
            assert_eq!(detail.changed_files, None);
            assert_eq!(detail.diff_stat, None);
        } else {
            assert_eq!(
                result.expect_err("missing head SHA").to_string(),
                "Missing pull request head SHA"
            );
        }
    }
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
                        "body": "Build fix", "mergeable": false, "commits": 5, "changed_files": 8, "additions": 7, "deletions": 2
                    }),
                    &mut detail,
                );
                detail
            }
            "/repos/octo/tools/pulls/42/comments" => json!([{
                "id": 10, "path": "src/foo.rs", "body": "Please change this",
                "line": 15, "original_line": 18, "side": "LEFT", "user": {"login": "bob"},
                "created_at": "2026-10-21T00:00:00Z", "html_url": "https://github.com/octo/tools/pull/42#discussion_r10"
            }, {
                "id": 22, "in_reply_to_id": 10, "path": "src/foo.rs", "body": "Agreed",
                "line": null, "original_line": 18, "side": "LEFT", "user": null,
                "created_at": "2026-10-22T00:00:00Z", "html_url": "https://github.com/octo/tools/pull/42#discussion_r22"
            }]),
            "/repos/octo/tools/pulls/42/reviews" => {
                json!([{"id": 5, "state": "CHANGES_REQUESTED", "user": {"login":"bob"},
                    "body":"Needs work", "submitted_at":"2026-10-21T01:00:00Z"}])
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
    assert_eq!(detail.summary.pull_request.number, 42);
    assert_eq!(
        detail.summary.pull_request.url.as_str(),
        "https://github.com/octo/tools/pull/42"
    );
    assert_eq!(detail.summary.title, "Fix the build");
    assert_eq!(detail.summary.author.as_deref(), Some("Alice"));
    assert_eq!(detail.summary.updated_at, "2026-11-12T15:23:00Z");
    assert!(detail.summary.draft);
    assert_eq!(detail.summary.state, PullRequestState::Merged);
    assert_eq!(detail.summary.head_sha, Some(detail.head_sha));
    assert_eq!(detail.head_sha, HEAD.parse()?);
    assert_eq!(detail.base_sha, Some(BASE.parse()?));
    assert_eq!(detail.created_at, "2026-10-20T00:00:00Z");
    assert_eq!(detail.source_branch, "fix");
    assert_eq!(detail.target_branch, "main");
    assert_eq!(detail.body, "Build fix");
    assert_eq!(detail.mergeable, Some(false));
    assert_eq!(detail.commits, Some(5));
    assert_eq!(detail.changed_files, Some(8));
    let stats = detail.diff_stat.context("diff stats")?;
    assert_eq!(stats.added, 7);
    assert_eq!(stats.deleted, 2);
    let comments = block_on(host.review_comments(&remote, 42, None, token, client))?;
    let [comment, reply] = comments.items.as_slice() else {
        anyhow::bail!("expected a comment and a reply");
    };
    assert_eq!(comment.id, 10);
    assert_eq!(comment.thread_id, "10");
    assert_eq!(comment.author.as_deref(), Some("bob"));
    assert_eq!(comment.body, "Please change this");
    assert_eq!(comment.created_at, "2026-10-21T00:00:00Z");
    assert_eq!(
        comment.url.as_str(),
        "https://github.com/octo/tools/pull/42#discussion_r10"
    );
    assert_eq!(comment.path, RepoPath::new("src/foo.rs")?);
    assert_eq!(comment.line, Some(15));
    assert_eq!(comment.original_line, Some(18));
    assert_eq!(comment.side, Some(DiffSide::Left));
    assert_eq!(reply.id, 22);
    assert_eq!(reply.thread_id, comment.thread_id);
    assert_eq!(reply.author, None);
    assert_eq!(reply.line, None);
    let reviews = block_on(host.reviews(&remote, 42, None, token, client))?;
    let review = reviews.items.first().context("review")?;
    assert_eq!(review.id, 5);
    assert_eq!(review.author.as_deref(), Some("bob"));
    assert_eq!(review.state, ReviewState::ChangesRequested);
    assert_eq!(review.body, "Needs work");
    assert_eq!(review.submitted_at.as_deref(), Some("2026-10-21T01:00:00Z"));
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
                        json!({"check_runs":[{"name":"build", "status":"in_progress", "html_url":"https://ci.example/build"}]}),
                        Some("runs"),
                    ),
                    ("status", Some("per_page=100")) => (
                        json!({"statuses":[{"context":"lint","state":"error", "target_url":"https://ci.example/lint"}]}),
                        Some("statuses"),
                    ),
                    ("check-runs", Some("runs")) => (
                        json!({"check_runs":[{"name":"docs", "status":"completed", "conclusion":"skipped"},
                            {"name":"approval", "status":"completed", "conclusion":"action_required"}]}),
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
            first.items,
            [
                Check {
                    name: "build".into(),
                    state: CheckState::Pending,
                    url: Some("https://ci.example/build".parse()?)
                },
                Check {
                    name: "lint".into(),
                    state: CheckState::Failed,
                    url: Some("https://ci.example/lint".parse()?)
                }
            ]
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
        assert_eq!(
            second.items.last().context("approval")?.state,
            CheckState::Failed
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
