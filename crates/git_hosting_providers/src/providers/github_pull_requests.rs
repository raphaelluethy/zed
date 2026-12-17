#[cfg(test)]
mod tests;

use std::{
    net::{Ipv4Addr, Ipv6Addr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{AsyncReadExt, try_join};
use git::{
    GitHostingProvider, Oid, ParsedGitRemote, PullRequest,
    pull_requests::*,
    repository::RepoPath,
    status::{DiffStat, StatusCode},
};
use gpui::SharedString;
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt, RedirectPolicy, Request, StatusCode as HttpStatus,
    http::{HeaderMap, HeaderValue, Method, header},
};
use serde::{
    Deserialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Value, json};
use url::{Host, Url};
use urlencoding::encode;

use super::Github;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Api<'a> {
    client: &'a dyn HttpClient,
    host: String,
    pub(super) base: Url,
    github: bool,
    authorization: Option<HeaderValue>,
}

impl Github {
    pub fn validate_pull_request_base_url(instance: &Url) -> Result<()> {
        let loopback = matches!(
            instance.host(),
            Some(
                Host::Domain("localhost")
                    | Host::Ipv4(Ipv4Addr::LOCALHOST)
                    | Host::Ipv6(Ipv6Addr::LOCALHOST)
            )
        );
        ensure!(
            (instance.scheme() == "https" || (instance.scheme() == "http" && loopback))
                && instance.has_host()
                && instance.username().is_empty()
                && instance.password().is_none(),
            "Invalid GitHub instance URL"
        );
        Ok(())
    }
}

impl<'a> Api<'a> {
    pub(super) fn gitlab(
        provider: &super::Gitlab,
        token: Option<&str>,
        client: &'a dyn HttpClient,
    ) -> Result<Self> {
        let instance = provider.base_url();
        Github::validate_pull_request_base_url(&instance).context("Invalid GitLab instance URL")?;
        ensure!(
            instance.scheme() == "https"
                && instance.query().is_none()
                && instance.fragment().is_none(),
            "Invalid GitLab instance URL"
        );
        let mut base = instance.clone();
        base.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid GitLab instance URL"))?
            .pop_if_empty()
            .extend(["api", "v4", ""]);
        Self::new(client, instance, base, token, false)
    }

    fn github(provider: &Github, token: Option<&str>, client: &'a dyn HttpClient) -> Result<Self> {
        let instance = provider.base_url();
        Github::validate_pull_request_base_url(&instance)?;
        let public = instance.scheme() == "https"
            && instance.host_str() == Some("github.com")
            && instance.port().is_none();
        let base = if public {
            Url::parse("https://api.github.com/")?
        } else {
            instance.join("/api/v3/")?
        };
        let token = token.filter(|token| !token.trim().is_empty());
        let fallback = if public && token.is_none() {
            std::env::var("GITHUB_TOKEN")
                .ok()
                .filter(|token| !token.trim().is_empty())
        } else {
            None
        };
        Self::new(client, instance, base, token.or(fallback.as_deref()), true)
    }

    fn new(
        client: &'a dyn HttpClient,
        instance: Url,
        base: Url,
        token: Option<&str>,
        github: bool,
    ) -> Result<Self> {
        let authorization = token
            .filter(|token| !token.trim().is_empty())
            .map(|token| {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
                value.set_sensitive(true);
                anyhow::Ok(value)
            })
            .transpose()?;
        Ok(Self {
            client,
            github,
            host: instance.authority().to_owned(),
            base,
            authorization,
        })
    }

    fn repository(&self, remote: &ParsedGitRemote, path: &str) -> Result<Url> {
        validate_repository(remote)?;
        Ok(self.base.join(&format!(
            "repos/{}/{}/{path}",
            encode(&remote.owner),
            encode(&remote.repo)
        ))?)
    }

    fn validate_url(&self, url: &Url) -> Result<()> {
        ensure!(
            url.scheme() == self.base.scheme()
                && url.authority() == self.base.authority()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path().starts_with(self.base.path()),
            "Refusing a URL outside the {} API base",
            if self.github { "GitHub" } else { "GitLab" }
        );
        Ok(())
    }

    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        endpoint: &Url,
        cursor: Option<&PageCursor>,
    ) -> Result<(T, HeaderMap, Url)> {
        let mut url = match cursor {
            Some(cursor) => cursor
                .url_for(endpoint)
                .context("Page belongs to a different request")?,
            None => endpoint,
        }
        .clone();
        let mut redirects = 0;
        let (parts, body) = loop {
            self.validate_url(&url)?;
            let mut request = Request::get(url.as_str())
                .follow_redirects(RedirectPolicy::NoFollow)
                .timeout(REQUEST_TIMEOUT)
                .header(
                    header::ACCEPT,
                    if self.github {
                        "application/vnd.github+json"
                    } else {
                        "application/json"
                    },
                );
            if let Some(authorization) = &self.authorization {
                request = request.header(header::AUTHORIZATION, authorization);
            }
            let response = self.client.send(request.body(AsyncBody::empty())?).await?;
            if !matches!(
                response.status(),
                HttpStatus::MOVED_PERMANENTLY
                    | HttpStatus::FOUND
                    | HttpStatus::SEE_OTHER
                    | HttpStatus::TEMPORARY_REDIRECT
                    | HttpStatus::PERMANENT_REDIRECT
            ) {
                break response.into_parts();
            }
            ensure!(self.github, "Refusing GitLab redirect");
            ensure!(redirects < MAX_REDIRECTS, "Too many GitHub redirects");
            let location = response
                .headers()
                .get(header::LOCATION)
                .context("Missing GitHub redirect location")?
                .to_str()?;
            url = url.join(location)?;
            url.set_fragment(None);
            redirects += 1;
        };
        if !parts.status.is_success() {
            // Search rejects inaccessible repositories and out-of-range pages with the same status.
            let first_search_page = cursor.is_none()
                && endpoint.path().strip_prefix(self.base.path()) == Some("search/issues");
            return Err(response_error(
                &self.host,
                parts.status,
                &parts.headers,
                first_search_page,
                body,
            )
            .await);
        }
        let bytes = read_body(body, &parts.headers, MAX_RESPONSE_BYTES).await?;
        let value = serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid response for {}", url.path()))?;
        Ok((value, parts.headers, url))
    }

    pub(super) async fn write(&self, method: Method, url: Url, body: Value) -> Result<Value> {
        self.validate_url(&url)?;
        let request = Request::builder()
            .method(method)
            .uri(url.as_str())
            .follow_redirects(RedirectPolicy::NoFollow)
            .timeout(REQUEST_TIMEOUT)
            .header(
                header::AUTHORIZATION,
                self.authorization
                    .as_ref()
                    .context("Connect an account first")?,
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(AsyncBody::from(serde_json::to_vec(&body)?))?;
        let (parts, body) = self.client.send(request).await?.into_parts();
        if !parts.status.is_success() {
            return Err(
                response_error(&self.host, parts.status, &parts.headers, false, body).await,
            );
        }
        let bytes = read_body(body, &parts.headers, MAX_RESPONSE_BYTES).await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub(super) async fn page<T: DeserializeOwned>(
        &self,
        endpoint: &Url,
        cursor: Option<&PageCursor>,
    ) -> Result<(T, Option<PageCursor>)> {
        let (page, headers, url) = self.get(endpoint, cursor).await?;
        let next = next_link(&headers, &url)?
            .map(|next| {
                self.validate_url(&next)?;
                PageCursor::new(endpoint.clone(), next)
            })
            .transpose()?;
        Ok((page, next))
    }
}

fn validate_repository(remote: &ParsedGitRemote) -> Result<()> {
    for name in [remote.owner.as_ref(), remote.repo.as_ref()] {
        ensure!(
            !matches!(name, "" | "." | "..") && !name.contains(char::is_whitespace),
            "Invalid GitHub repository owner or name"
        );
    }
    Ok(())
}

fn next_link(headers: &HeaderMap, current: &Url) -> Result<Option<Url>> {
    for header in headers.get_all(header::LINK) {
        for link in header.to_str()?.split('<').skip(1) {
            let (target, parameters) =
                link.split_once('>').context("Invalid GitHub Link header")?;
            for parameter in parameters.trim_end().trim_end_matches(',').split(';') {
                if let Some((name, relations)) = parameter.split_once('=')
                    && name.trim().eq_ignore_ascii_case("rel")
                    && relations
                        .trim()
                        .trim_matches('"')
                        .split_ascii_whitespace()
                        .any(|relation| relation.eq_ignore_ascii_case("next"))
                {
                    let mut next = current.join(target)?;
                    next.set_fragment(None);
                    ensure!(&next != current, "Repeated GitHub pagination link");
                    return Ok(Some(next));
                }
            }
        }
    }
    Ok(None)
}

async fn read_body(body: AsyncBody, headers: &HeaderMap, limit: usize) -> Result<Vec<u8>> {
    let mut initial = 8192;
    if !headers.contains_key(header::CONTENT_ENCODING)
        && let Some(length) = headers.get(header::CONTENT_LENGTH)
        && let Ok(length) = length.to_str()?.parse::<u64>()
    {
        ensure!(
            length <= limit as u64,
            "GitHub response exceeds {limit} bytes"
        );
        initial = length as usize + 1;
    }

    // read_to_end doubles the allocation just to probe for EOF at the limit.
    let mut body = body.take(limit as u64 + 1);
    let mut bytes = vec![0; initial];
    let mut filled = 0;
    loop {
        debug_assert!(bytes.capacity() <= limit + 1);
        let count = body.read(&mut bytes[filled..]).await?;
        if count == 0 {
            bytes.truncate(filled);
            return Ok(bytes);
        }
        filled += count;
        ensure!(filled <= limit, "GitHub response exceeds {limit} bytes");
        if filled == bytes.len() {
            let capacity = (filled * 2).min(limit) + 1;
            bytes.try_reserve_exact(capacity - filled)?;
            bytes.resize(capacity, 0);
        }
    }
}

async fn response_error(
    host: &str,
    status: HttpStatus,
    headers: &HeaderMap,
    first_search_page: bool,
    body: AsyncBody,
) -> anyhow::Error {
    if status == HttpStatus::UNAUTHORIZED {
        return PullRequestError::Authentication {
            host: host.to_owned(),
        }
        .into();
    }
    if status == HttpStatus::NOT_FOUND
        || (first_search_page && status == HttpStatus::UNPROCESSABLE_ENTITY)
    {
        return PullRequestError::NotFound {
            host: host.to_owned(),
        }
        .into();
    }
    let exhausted = headers
        .get("x-ratelimit-remaining")
        .is_some_and(|value| value == "0");
    if status == HttpStatus::TOO_MANY_REQUESTS
        || (status == HttpStatus::FORBIDDEN
            && (exhausted || headers.contains_key(header::RETRY_AFTER)))
    {
        return rate_limit_error(host, headers);
    }

    #[derive(Deserialize)]
    struct ErrorBody {
        message: String,
    }
    let bytes = match read_body(body, headers, MAX_ERROR_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => return error,
    };
    let Ok(ErrorBody { message }) = serde_json::from_slice(&bytes) else {
        return anyhow::anyhow!("Request to {host} failed ({status})");
    };
    if status == HttpStatus::FORBIDDEN
        && message
            .to_ascii_lowercase()
            .contains("secondary rate limit")
    {
        return rate_limit_error(host, headers);
    }
    anyhow::anyhow!("Request to {host} failed ({status}): {message}")
}

fn rate_limit_error(host: &str, headers: &HeaderMap) -> anyhow::Error {
    let retry_after = headers
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .map(Duration::from_secs)
        .or_else(|| {
            let reset = headers
                .get("x-ratelimit-reset")?
                .to_str()
                .ok()?
                .parse()
                .ok()?;
            let reset = UNIX_EPOCH.checked_add(Duration::from_secs(reset))?;
            Some(reset.duration_since(SystemTime::now()).unwrap_or_default())
        });
    PullRequestError::RateLimited {
        host: host.to_owned(),
        retry_after,
    }
    .into()
}

#[derive(Deserialize)]
struct User {
    login: SharedString,
}

#[derive(Deserialize)]
struct HeadSha {
    sha: Option<Oid>,
}

#[derive(Deserialize)]
struct Pull {
    number: u32,
    html_url: String,
    title: SharedString,
    user: Option<User>,
    state: String,
    merged_at: Option<IgnoredAny>,
    #[serde(default)]
    draft: bool,
    updated_at: SharedString,
    head: Option<HeadSha>,
    pull_request: Option<SearchPull>,
}

#[derive(Deserialize)]
struct SearchPull {
    merged_at: Option<IgnoredAny>,
}

impl Pull {
    fn summary(self) -> Result<PullRequestSummary> {
        let merged_at = self
            .merged_at
            .or_else(|| self.pull_request.and_then(|pull| pull.merged_at));
        let state = match self.state.as_str() {
            "closed" if merged_at.is_some() => PullRequestState::Merged,
            "closed" => PullRequestState::Closed,
            "open" => PullRequestState::Open,
            state => bail!("Unknown pull request state: {state}"),
        };
        Ok(PullRequestSummary {
            pull_request: PullRequest {
                number: self.number,
                url: self.html_url.parse()?,
            },
            title: self.title,
            author: self.user.map(|user| user.login),
            state,
            draft: self.draft,
            updated_at: self.updated_at,
            head_sha: self.head.and_then(|head| head.sha),
        })
    }
}

#[async_trait]
impl PullRequestHost for Github {
    async fn list_pull_requests(
        &self,
        remote: &ParsedGitRemote,
        filter: &PullRequestFilter,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<PullRequestSummary>> {
        let api = Api::github(self, token, client)?;
        let state = match filter.state {
            StateFilter::Open => "open",
            StateFilter::Closed => "closed",
            StateFilter::All => "all",
        };
        // Search includes team review requests and avoids scanning unrelated pages.
        // Use the ordinary list for unfiltered reads: search has a separate, smaller quota.
        let (pulls, next_page) = if filter.author.is_some() || filter.review_requested.is_some() {
            #[derive(Deserialize)]
            struct SearchResults {
                items: Vec<Pull>,
                incomplete_results: bool,
            }
            validate_repository(remote)?;
            let mut query = format!("repo:{}/{} is:pr", remote.owner, remote.repo);
            if filter.state != StateFilter::All {
                query.push_str(&format!(" is:{state}"));
            }
            for (qualifier, login) in [
                ("author", &filter.author),
                ("review-requested", &filter.review_requested),
            ] {
                if let Some(login) = login {
                    ensure!(
                        !login.is_empty() && !login.contains(char::is_whitespace),
                        "Expected a GitHub login"
                    );
                    query.push_str(&format!(" {qualifier}:{login}"));
                }
            }
            let mut endpoint = api
                .base
                .join("search/issues?sort=updated&order=desc&per_page=100")?;
            endpoint.query_pairs_mut().append_pair("q", &query);
            let (results, next) = api.page::<SearchResults>(&endpoint, cursor).await?;
            ensure!(
                !results.incomplete_results,
                "GitHub returned incomplete search results. Try again."
            );
            (results.items, next)
        } else {
            let endpoint = api.repository(
                remote,
                &format!("pulls?state={state}&sort=updated&direction=desc&per_page=100"),
            )?;
            api.page::<Vec<Pull>>(&endpoint, cursor).await?
        };
        let mut items = Vec::with_capacity(pulls.len());
        for pull in pulls {
            items.push(pull.summary()?);
        }
        Ok(Page { items, next_page })
    }

    async fn get_pull_request(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<PullRequestDetail> {
        #[derive(Deserialize)]
        struct Branch {
            r#ref: SharedString,
            sha: Option<Oid>,
        }

        #[derive(Deserialize)]
        struct Detail {
            number: u32,
            node_id: Option<SharedString>,
            html_url: String,
            title: SharedString,
            user: Option<User>,
            state: String,
            merged_at: Option<IgnoredAny>,
            #[serde(default)]
            draft: bool,
            updated_at: SharedString,
            head: Option<Branch>,
            base: Branch,
            body: Option<SharedString>,
            created_at: SharedString,
            mergeable: Option<bool>,
            commits: Option<u32>,
            changed_files: Option<u32>,
            additions: Option<u32>,
            deletions: Option<u32>,
        }

        let api = Api::github(self, token, client)?;
        let endpoint = api.repository(remote, &format!("pulls/{number}"))?;
        let (detail, _, _) = api.get::<Detail>(&endpoint, None).await?;
        let head = detail.head.context("Missing pull request head")?;
        let head_sha = head.sha.context("Missing pull request head SHA")?;
        let summary = Pull {
            number: detail.number,
            html_url: detail.html_url,
            title: detail.title,
            user: detail.user,
            state: detail.state,
            merged_at: detail.merged_at,
            draft: detail.draft,
            updated_at: detail.updated_at,
            head: Some(HeadSha { sha: head.sha }),
            pull_request: None,
        }
        .summary()?;
        Ok(PullRequestDetail {
            summary,
            node_id: detail.node_id,
            source_branch: head.r#ref,
            target_branch: detail.base.r#ref,
            head_sha,
            base_sha: detail.base.sha,
            start_sha: None,
            body: detail.body.unwrap_or_default(),
            created_at: detail.created_at,
            mergeable: detail.mergeable,
            commits: detail.commits,
            changed_files: detail.changed_files,
            diff_stat: detail
                .additions
                .zip(detail.deletions)
                .map(|(added, deleted)| DiffStat { added, deleted }),
        })
    }

    async fn reviewer_candidates(
        &self,
        remote: &ParsedGitRemote,
        cursor: Option<&PageCursor>,
        token: &str,
        client: &dyn HttpClient,
    ) -> Result<Page<ReviewerCandidate>> {
        #[derive(Deserialize)]
        struct Collaborator {
            login: SharedString,
            id: u64,
        }
        let api = Api::github(self, Some(token), client)?;
        let url = api.repository(remote, "collaborators?per_page=100")?;
        let (users, next_page) = api.page::<Vec<Collaborator>>(&url, cursor).await?;
        let items = users
            .into_iter()
            .map(|user| ReviewerCandidate {
                login: user.login,
                id: user.id,
            })
            .collect();
        Ok(Page { items, next_page })
    }

    async fn submit_review(
        &self,
        remote: &ParsedGitRemote,
        detail: &PullRequestDetail,
        action: &ReviewAction,
        body: &str,
        token: &str,
        client: &dyn HttpClient,
    ) -> Result<()> {
        ensure!(!token.trim().is_empty(), "Connect an account first");
        let api = Api::github(self, Some(token), client)?;
        let number = detail.summary.pull_request.number;
        let commit = detail.head_sha.to_string();
        let (method, path, data) = match action {
            ReviewAction::Merge { squash } => (
                Method::PUT,
                "merge".into(),
                json!({"sha":commit,"merge_method":if *squash {"squash"} else {"merge"}}),
            ),
            ReviewAction::Reopen | ReviewAction::Close => (
                Method::PATCH,
                String::new(),
                json!({"state":if matches!(action, ReviewAction::Close) {"closed"} else {"open"}}),
            ),
            ReviewAction::RequestReviewers(users) => (
                Method::POST,
                "requested_reviewers".into(),
                json!({"reviewers":users.iter().map(|user|&user.login).collect::<Vec<_>>()}),
            ),
            ReviewAction::SetDraft(draft) => {
                let id = detail
                    .node_id
                    .as_ref()
                    .context("Missing GitHub pull request ID")?;
                let mutation = if *draft {
                    "convertPullRequestToDraft"
                } else {
                    "markPullRequestReadyForReview"
                };
                let query = format!(
                    "mutation($id: ID!) {{ {mutation}(input: {{pullRequestId: $id}}) {{ pullRequest {{ isDraft }} }} }}"
                );
                // Enterprise GraphQL is /api/graphql, outside the REST /api/v3/ prefix.
                let mut api = api;
                api.base = api.base.join("../")?;
                let result = api
                    .write(
                        Method::POST,
                        api.base.join("graphql")?,
                        json!({"query":query,"variables":{"id":id}}),
                    )
                    .await?;
                ensure!(
                    result["data"][mutation]["pullRequest"]["isDraft"] == *draft,
                    "{}",
                    result["errors"][0]["message"]
                        .as_str()
                        .unwrap_or("GitHub could not update draft status")
                );
                return Ok(());
            }
            ReviewAction::Reply(thread) => (
                Method::POST,
                format!("comments/{}/replies", thread.parse::<u64>()?),
                json!({"body":body}),
            ),
            ReviewAction::Comment {
                path, line, side, ..
            } => {
                let side = if *side == DiffSide::Left {
                    "LEFT"
                } else {
                    "RIGHT"
                };
                (
                    Method::POST,
                    "comments".into(),
                    json!({"body":body,"path":path.as_unix_str(),"line":line,"side":side,"commit_id":commit}),
                )
            }
            ReviewAction::Approve | ReviewAction::RequestChanges => {
                let event = if matches!(action, ReviewAction::Approve) {
                    "APPROVE"
                } else {
                    "REQUEST_CHANGES"
                };
                (
                    Method::POST,
                    "reviews".into(),
                    json!({"body":body,"event":event,"commit_id":commit}),
                )
            }
            ReviewAction::Retract => {
                let login = self.authenticated_login(Some(token), client).await?;
                let mut cursor = None;
                let mut latest = None;
                for _ in 0..50 {
                    let page = self
                        .reviews(remote, number, cursor.as_ref(), Some(token), client)
                        .await?;
                    for review in page.items {
                        if review.author.as_ref() == Some(&login) {
                            match review.state {
                                ReviewState::Approved | ReviewState::ChangesRequested => {
                                    latest = Some(review.id)
                                }
                                ReviewState::Dismissed => latest = None,
                                _ => {}
                            }
                        }
                    }
                    cursor = page.next_page;
                    if cursor.is_none() {
                        break;
                    }
                }
                ensure!(cursor.is_none(), "Too many reviews");
                let id = latest.context("You have no active verdict to retract")?;
                (
                    Method::PUT,
                    format!("reviews/{id}/dismissals"),
                    json!({"message":"Review retracted by its author.","event":"DISMISS"}),
                )
            }
        };
        let url = api.repository(
            remote,
            format!("pulls/{number}/{path}").trim_end_matches('/'),
        )?;
        let result = api.write(method, url, data).await?;
        if matches!(action, ReviewAction::Merge { .. }) {
            ensure!(
                result["merged"] == true,
                "{}",
                result["message"]
                    .as_str()
                    .unwrap_or("GitHub could not merge this pull request")
            );
        }
        Ok(())
    }

    async fn merge_base(
        &self,
        remote: &ParsedGitRemote,
        detail: &PullRequestDetail,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Oid> {
        #[derive(Deserialize)]
        struct Comparison {
            merge_base_commit: HeadSha,
        }
        let api = Api::github(self, token, client)?;
        let base = detail.base_sha.context("Missing target commit")?;
        let url = api.repository(
            remote,
            &format!("compare/{base}...{}?per_page=1", detail.head_sha),
        )?;
        let (comparison, _, _) = api.get::<Comparison>(&url, None).await?;
        comparison
            .merge_base_commit
            .sha
            .context("Missing merge base")
    }

    async fn file_content(
        &self,
        remote: &ParsedGitRemote,
        revision: Oid,
        path: &RepoPath,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<(Oid, String)> {
        #[derive(Deserialize)]
        struct Content {
            sha: Oid,
            encoding: String,
            content: String,
        }
        let api = Api::github(self, token, client)?;
        let mut url = api.repository(remote, "contents/")?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid API URL"))?
            .pop_if_empty()
            .extend(path.as_unix_str().split('/'));
        url.query_pairs_mut()
            .append_pair("ref", &revision.to_string());
        let (file, _, _) = api.get::<Content>(&url, None).await?;
        ensure!(
            file.encoding == "base64",
            "File too large for the GitHub contents API"
        );
        let bytes = STANDARD.decode(file.content.replace(['\r', '\n'], ""))?;
        Ok((
            file.sha,
            String::from_utf8(bytes).context("Not a UTF-8 file")?,
        ))
    }

    async fn pull_request_files(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<PullRequestFile>> {
        #[derive(Deserialize)]
        struct File {
            filename: String,
            previous_filename: Option<String>,
            sha: Option<Oid>,
            status: String,
            additions: u32,
            deletions: u32,
            patch: Option<SharedString>,
        }

        let api = Api::github(self, token, client)?;
        let endpoint = api.repository(remote, &format!("pulls/{number}/files?per_page=100"))?;
        let (files, next_page) = api.page::<Vec<File>>(&endpoint, cursor).await?;
        let mut items = Vec::with_capacity(files.len());
        for file in files {
            items.push(PullRequestFile {
                path: RepoPath::new(&file.filename)?,
                previous_path: file
                    .previous_filename
                    .as_ref()
                    .map(RepoPath::new)
                    .transpose()?,
                status: match file.status.as_str() {
                    "added" => StatusCode::Added,
                    "removed" => StatusCode::Deleted,
                    "renamed" => StatusCode::Renamed,
                    // GitHub's "changed" includes mode-only changes that keep the file type.
                    "modified" | "changed" => StatusCode::Modified,
                    "copied" => StatusCode::Copied,
                    "unchanged" => StatusCode::Unmodified,
                    status => bail!("Unknown pull request file status: {status}"),
                },
                diff_stat: DiffStat {
                    added: file.additions,
                    deleted: file.deletions,
                },
                blob_id: file.sha,
                patch: file.patch,
            });
        }
        Ok(Page { items, next_page })
    }

    async fn review_comments(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<ReviewComment>> {
        #[derive(Deserialize)]
        struct Comment {
            id: u64,
            in_reply_to_id: Option<u64>,
            user: Option<User>,
            body: SharedString,
            created_at: SharedString,
            html_url: String,
            path: String,
            line: Option<u32>,
            original_line: Option<u32>,
            side: Option<String>,
        }

        let api = Api::github(self, token, client)?;
        let endpoint = api.repository(remote, &format!("pulls/{number}/comments?per_page=100"))?;
        let (comments, next_page) = api.page::<Vec<Comment>>(&endpoint, cursor).await?;
        let mut items = Vec::with_capacity(comments.len());
        for comment in comments {
            items.push(ReviewComment {
                id: comment.id,
                thread_id: comment
                    .in_reply_to_id
                    .unwrap_or(comment.id)
                    .to_string()
                    .into(),
                author: comment.user.map(|user| user.login),
                body: comment.body,
                created_at: comment.created_at,
                url: comment.html_url.parse()?,
                path: RepoPath::new(&comment.path)?,
                line: comment.line,
                original_line: comment.original_line,
                side: match comment.side.as_deref() {
                    Some("LEFT") => Some(DiffSide::Left),
                    Some("RIGHT") => Some(DiffSide::Right),
                    _ => None,
                },
            });
        }
        Ok(Page { items, next_page })
    }

    async fn reviews(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<Review>> {
        #[derive(Deserialize)]
        struct GithubReview {
            id: u64,
            user: Option<User>,
            body: Option<SharedString>,
            state: String,
            submitted_at: Option<SharedString>,
        }

        let api = Api::github(self, token, client)?;
        let endpoint = api.repository(remote, &format!("pulls/{number}/reviews?per_page=100"))?;
        let (reviews, next_page) = api.page::<Vec<GithubReview>>(&endpoint, cursor).await?;
        let mut items = Vec::with_capacity(reviews.len());
        for review in reviews {
            items.push(Review {
                id: review.id,
                author: review.user.map(|user| user.login),
                body: review.body.unwrap_or_default(),
                submitted_at: review.submitted_at,
                state: match review.state.as_str() {
                    "APPROVED" => ReviewState::Approved,
                    "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
                    "COMMENTED" => ReviewState::Commented,
                    "PENDING" => ReviewState::Pending,
                    "DISMISSED" => ReviewState::Dismissed,
                    state => bail!("Unknown review state: {state}"),
                },
            });
        }
        Ok(Page { items, next_page })
    }

    async fn requested_reviewers(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<RequestedReviewer>> {
        #[derive(Deserialize)]
        struct Team {
            slug: SharedString,
        }
        #[derive(Deserialize)]
        struct Reviewers {
            users: Vec<User>,
            teams: Vec<Team>,
        }

        let api = Api::github(self, token, client)?;
        let endpoint = api.repository(
            remote,
            &format!("pulls/{number}/requested_reviewers?per_page=100"),
        )?;
        let (reviewers, next_page) = api.page::<Reviewers>(&endpoint, cursor).await?;
        let mut items = Vec::with_capacity(reviewers.users.len() + reviewers.teams.len());
        items.extend(
            reviewers
                .users
                .into_iter()
                .map(|user| RequestedReviewer::User(user.login)),
        );
        items.extend(
            reviewers
                .teams
                .into_iter()
                .map(|team| RequestedReviewer::Team(team.slug)),
        );
        Ok(Page { items, next_page })
    }

    async fn checks(
        &self,
        remote: &ParsedGitRemote,
        head_sha: Oid,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<Check>> {
        #[derive(Default, Deserialize)]
        struct Runs {
            check_runs: Vec<Run>,
        }
        #[derive(Deserialize)]
        struct Run {
            name: SharedString,
            status: String,
            conclusion: Option<String>,
            html_url: Option<String>,
        }
        #[derive(Default, Deserialize)]
        struct CombinedStatus {
            statuses: Vec<Status>,
        }
        #[derive(Deserialize)]
        struct Status {
            context: SharedString,
            state: String,
            target_url: Option<String>,
        }

        let api = Api::github(self, token, client)?;
        let runs = api.repository(
            remote,
            &format!("commits/{head_sha}/check-runs?per_page=100"),
        )?;
        let status = api.repository(remote, &format!("commits/{head_sha}/status?per_page=100"))?;
        let load_runs = cursor.is_none_or(|cursor| cursor.url_for(&runs).is_some());
        let load_status = cursor.is_none_or(|cursor| cursor.url_for(&status).is_some());
        let ((runs, next_runs), (status, next_status)) = match (load_runs, load_status) {
            (true, true) => try_join!(
                api.page::<Runs>(&runs, cursor),
                api.page::<CombinedStatus>(&status, cursor)
            )?,
            (true, false) => (api.page(&runs, cursor).await?, Default::default()),
            (false, true) => (Default::default(), api.page(&status, cursor).await?),
            (false, false) => bail!("Page belongs to a different request"),
        };
        let next_page = [next_runs, next_status]
            .into_iter()
            .flatten()
            .reduce(PageCursor::merge);
        let mut items = Vec::with_capacity(runs.check_runs.len() + status.statuses.len());
        for run in runs.check_runs {
            items.push(Check {
                name: run.name,
                state: match (run.status.as_str(), run.conclusion.as_deref()) {
                    ("completed", Some("success")) => CheckState::Succeeded,
                    (
                        "completed",
                        Some("failure" | "timed_out" | "startup_failure" | "action_required"),
                    ) => CheckState::Failed,
                    ("completed", _) => CheckState::Neutral,
                    _ => CheckState::Pending,
                },
                url: run.html_url.and_then(|url| url.parse().ok()),
            });
        }
        for status in status.statuses {
            items.push(Check {
                name: status.context,
                state: match status.state.as_str() {
                    "success" => CheckState::Succeeded,
                    "failure" | "error" => CheckState::Failed,
                    _ => CheckState::Pending,
                },
                url: status.target_url.and_then(|url| url.parse().ok()),
            });
        }
        Ok(Page { items, next_page })
    }

    async fn authenticated_login(
        &self,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<SharedString> {
        let api = Api::github(self, token, client)?;
        let (user, _, _) = api.get::<User>(&api.base.join("user")?, None).await?;
        Ok(user.login)
    }
}
