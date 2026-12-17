use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use futures::{AsyncReadExt, executor::block_on};
use http_client::{AsyncBody, FakeHttpClient, RedirectPolicy, Response, http::header};
use serde_json::Value;

use super::*;

const HEAD: &str = "1111111111111111111111111111111111111111";
const BASE: &str = "2222222222222222222222222222222222222222";
const START: &str = "3333333333333333333333333333333333333333";
const PREFIX: &str = "/api/v4/projects/org%2Fgroup%2Fapp/merge_requests/7";

#[test]
fn rejects_redirects_even_on_the_same_gitlab_host() -> Result<()> {
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(request.uri(), "https://gitlab.com/api/v4/user");
        assert_eq!(
            request.extensions().get::<RedirectPolicy>(),
            Some(&RedirectPolicy::NoFollow)
        );
        Ok(Response::builder()
            .status(307)
            .header(header::LOCATION, "/api/v4/moved")
            .body(AsyncBody::empty())?)
    });
    let result =
        block_on(Gitlab::public_instance().authenticated_login(Some("sample"), client.as_ref()));
    assert!(result.is_err());
    Ok(())
}

#[test]
fn closed_merge_requests_skip_open_pages_under_the_instance_path() -> Result<()> {
    let provider = Gitlab::new("GitLab", "https://corp.example/gitlab".parse()?);
    let remote = ParsedGitRemote {
        owner: "team".into(),
        repo: "app".into(),
    };
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(
            request.uri().path(),
            "/gitlab/api/v4/projects/team%2Fapp/merge_requests"
        );
        let mut response = Response::builder();
        let state = if request.uri().query() == Some("page=2") {
            "merged"
        } else {
            response = response.header(header::LINK, "<https://corp.example/gitlab/api/v4/projects/team%2Fapp/merge_requests?page=2>; rel=\"next\"");
            "opened"
        };
        let item = json!({"iid":1,"title":"Fix","state":state,"updated_at":"now","web_url":"https://corp.example/gitlab/team/app/-/merge_requests/1"});
        Ok(response.body(AsyncBody::from(serde_json::to_string(&vec![
            item;
            if state == "opened" {
                100
            } else {
                1
            }
        ])?))?)
    });
    let page = block_on(provider.list_pull_requests(
        &remote,
        &PullRequestFilter {
            state: StateFilter::Closed,
            ..Default::default()
        },
        None,
        Some("sample"),
        client.as_ref(),
    ))?;
    assert!(matches!(page.items.as_slice(), [item] if item.state == PullRequestState::Merged));
    for url in [
        "http://localhost/gitlab",
        "https://corp.example/gitlab?project=1",
        "https://corp.example/gitlab#fragment",
    ] {
        let invalid = Gitlab::new("GitLab", url.parse()?);
        assert!(block_on(invalid.authenticated_login(Some("sample"), client.as_ref())).is_err());
    }
    Ok(())
}

#[test]
fn discussion_links_preserve_the_instance_and_nested_project() -> Result<()> {
    let provider = Gitlab::new("GitLab", "https://corp.example/gitlab".parse()?);
    let remote = ParsedGitRemote {
        owner: "team/group".into(),
        repo: "app#1".into(),
    };
    let client = FakeHttpClient::create(|request| async move {
        assert_eq!(
            request.uri().path(),
            "/gitlab/api/v4/projects/team%2Fgroup%2Fapp%231/merge_requests/7/discussions"
        );
        let body = json!([{"id":"abc","notes":[{"id":9,"body":"Note","system":false,"created_at":"today","position":{"new_path":"app","new_line":1}}]}]);
        Ok(Response::new(AsyncBody::from(body.to_string())))
    });
    let comments =
        block_on(provider.review_comments(&remote, 7, None, Some("sample"), client.as_ref()))?;
    assert_eq!(
        comments.items.first().context("note")?.url.as_str(),
        "https://corp.example/gitlab/team/group/app%231/-/merge_requests/7#note_9"
    );
    Ok(())
}

#[test]
fn review_a_nested_self_hosted_merge_request() -> Result<()> {
    let provider = Gitlab::new("GitLab", "https://gitlab.example:8443".parse()?);
    let remote = ParsedGitRemote {
        owner: "org/group".into(),
        repo: "app".into(),
    };
    let writes = Arc::new(Mutex::new(Vec::new()));
    let draft = Arc::new(AtomicBool::new(false));
    let client = FakeHttpClient::create({
        let writes = writes.clone();
        let draft = draft.clone();
        move |mut request| {
            let writes = writes.clone();
            let draft = draft.load(Ordering::SeqCst);
            async move {
                assert_eq!(
                    request.uri().authority().context("authority")?.as_str(),
                    "gitlab.example:8443"
                );
                assert_eq!(request.headers()[header::AUTHORIZATION], "Bearer sample");
                assert_eq!(
                    request.extensions().get::<RedirectPolicy>(),
                    Some(&RedirectPolicy::NoFollow)
                );
                let data = if request.method() == Method::GET {
                    match request.uri().path() {
                        "/api/v4/user" => json!({"username":"bob","id":3}),
                        PREFIX => {
                            json!({"iid":7,"title":if draft {"Draft Fix"}else{"Fix"},"draft":draft,"updated_at":"now","created_at":"today","web_url":"https://gitlab.example:8443/org/group/app/-/merge_requests/7","state":"opened","target_branch":"main","source_branch":"topic","sha":HEAD,"diff_refs":{"head_sha":HEAD,"base_sha":BASE,"start_sha":START},"reviewers":[{"username":"carol","id":5}]})
                        }
                        path if path.ends_with("/approvals") => {
                            json!({"approved_by":[{"user":{"username":"bob","id":3}}]})
                        }
                        path if path.ends_with("/reviewers") => {
                            json!([{"state":"requested_changes","user":{"username":"carol","id":5}}])
                        }
                        path if path.ends_with("/discussions") => json!([{"id":"abc","notes":[
                            {"id":1,"body":"First","created_at":"today","system":false,"position":{"new_path":"new","old_path":"old","old_line":7}},
                            {"id":2,"body":"Reply","created_at":"today","system":false}]}]),
                        path => panic!("unexpected path: {path}"),
                    }
                } else {
                    let mut body = Vec::new();
                    request.body_mut().read_to_end(&mut body).await?;
                    let path = request
                        .uri()
                        .path()
                        .strip_prefix(PREFIX)
                        .context("merge request path")?;
                    writes.lock().expect("writes").push((
                        request.method().clone(),
                        path.to_owned(),
                        serde_json::from_slice::<Value>(&body)?,
                    ));
                    json!({})
                };
                Ok(Response::new(AsyncBody::from(data.to_string())))
            }
        }
    });
    let client = client.as_ref();
    let reviews = block_on(provider.reviews(&remote, 7, None, Some("sample"), client))?;
    assert!(
        reviews
            .items
            .iter()
            .any(|review| review.author.as_deref() == Some("carol")
                && review.state == ReviewState::ChangesRequested)
    );
    let detail = block_on(provider.get_pull_request(&remote, 7, Some("sample"), client))?;
    let refused = FakeHttpClient::create(|request| async move {
        assert!(request.uri().path().ends_with("/approve"));
        Ok(Response::builder().status(401).body(AsyncBody::empty())?)
    });
    let error = block_on(provider.submit_review(
        &remote,
        &detail,
        &ReviewAction::Approve,
        "",
        "sample",
        refused.as_ref(),
    ))
    .expect_err("approval refused");
    assert!(error.to_string().contains("approval rules"));
    let comments = block_on(provider.review_comments(&remote, 7, None, Some("sample"), client))?;
    assert_eq!(comments.items.len(), 2);
    assert!(
        comments
            .items
            .iter()
            .all(|comment| comment.thread_id == "abc"
                && comment.side == Some(DiffSide::Left)
                && comment.line == Some(7))
    );
    for (action, method, path, expected) in [
        (
            ReviewAction::Reply("abc".into()),
            Method::POST,
            "/discussions/abc/notes",
            json!({"body":"note"}),
        ),
        (
            ReviewAction::Comment {
                path: RepoPath::new("new")?,
                previous_path: Some(RepoPath::new("old")?),
                side: DiffSide::Left,
                line: 7,
                base_line: None,
            },
            Method::POST,
            "/discussions",
            json!({"body":"note","position":{"base_sha":BASE,"start_sha":START,"head_sha":HEAD,"old_path":"old","new_path":"new","old_line":7,"position_type":"text"}}),
        ),
        (
            ReviewAction::Comment {
                path: RepoPath::new("new")?,
                previous_path: Some(RepoPath::new("old")?),
                side: DiffSide::Right,
                line: 7,
                base_line: Some(5),
            },
            Method::POST,
            "/discussions",
            json!({"body":"note","position":{"base_sha":BASE,"start_sha":START,"head_sha":HEAD,"old_path":"old","new_path":"new","old_line":5,"new_line":7,"position_type":"text"}}),
        ),
        (
            ReviewAction::Approve,
            Method::POST,
            "/approve",
            json!({"sha":HEAD}),
        ),
        (
            ReviewAction::RequestChanges,
            Method::POST,
            "/notes",
            json!({"body":"Changes requested:\n\nnote"}),
        ),
        (ReviewAction::Retract, Method::POST, "/unapprove", json!({})),
        (
            ReviewAction::Close,
            Method::PUT,
            "",
            json!({"state_event":"close"}),
        ),
        (
            ReviewAction::Reopen,
            Method::PUT,
            "",
            json!({"state_event":"reopen"}),
        ),
        (
            ReviewAction::Merge { squash: true },
            Method::PUT,
            "/merge",
            json!({"sha":HEAD,"squash":true}),
        ),
        (
            ReviewAction::Merge { squash: false },
            Method::PUT,
            "/merge",
            json!({"sha":HEAD,"squash":false}),
        ),
        (
            ReviewAction::SetDraft(true),
            Method::PUT,
            "",
            json!({"title":"Draft: Fix"}),
        ),
        (
            ReviewAction::SetDraft(false),
            Method::PUT,
            "",
            json!({"title":"Fix"}),
        ),
        (
            ReviewAction::RequestReviewers(vec![ReviewerCandidate {
                login: "alice".into(),
                id: 7,
            }]),
            Method::PUT,
            "",
            json!({"reviewer_ids":[5,7]}),
        ),
    ] {
        draft.store(
            matches!(action, ReviewAction::SetDraft(false)),
            Ordering::SeqCst,
        );
        let detail = block_on(provider.get_pull_request(&remote, 7, Some("sample"), client))?;
        block_on(provider.submit_review(&remote, &detail, &action, "note", "sample", client))?;
        let mut sent = std::mem::take(&mut *writes.lock().expect("writes"));
        assert!(
            sent.contains(&(method, path.to_owned(), expected)),
            "{sent:?}"
        );
        sent.retain(|(_, url, _)| url != path);
        match action {
            ReviewAction::Approve => assert_eq!(
                sent,
                [(Method::POST, "/notes".to_owned(), json!({"body":"note"}))]
            ),
            ReviewAction::RequestChanges => {
                assert_eq!(sent, [(Method::POST, "/unapprove".to_owned(), json!({}))])
            }
            _ => assert!(sent.is_empty()),
        }
    }
    Ok(())
}
