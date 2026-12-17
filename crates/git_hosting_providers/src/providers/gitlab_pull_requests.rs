#[cfg(test)]
mod tests;

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use git::{
    GitHostingProvider, Oid, ParsedGitRemote, PullRequest,
    pull_requests::*,
    repository::RepoPath,
    status::{DiffStat, StatusCode},
};
use gpui::SharedString;
use http_client::{HttpClient, http::Method};
use serde::Deserialize;
use serde_json::json;
use url::Url;
use urlencoding::encode;

use super::{Gitlab, github_pull_requests::Api};

impl Api<'_> {
    fn project(&self, remote: &ParsedGitRemote, path: &str) -> Result<Url> {
        let name = format!("{}/{}", remote.owner, remote.repo);
        ensure!(
            !name.split('/').any(|part| matches!(part, "" | "." | "..")),
            "Invalid GitLab project"
        );
        Ok(self
            .base
            .join(&format!("projects/{}/{path}", encode(&name)))?)
    }
}

#[derive(Deserialize)]
struct User {
    username: SharedString,
    id: u64,
}

#[derive(Deserialize)]
struct Reviewer {
    user: User,
    state: String,
}

#[derive(Deserialize)]
struct MergeRequest {
    iid: u32,
    web_url: String,
    title: SharedString,
    author: Option<User>,
    state: String,
    #[serde(default)]
    draft: bool,
    updated_at: SharedString,
    sha: Option<Oid>,
}

impl MergeRequest {
    fn summary(self) -> Result<PullRequestSummary> {
        Ok(PullRequestSummary {
            pull_request: PullRequest {
                number: self.iid,
                url: self.web_url.parse()?,
            },
            title: self.title,
            author: self.author.map(|user| user.username),
            state: match self.state.as_str() {
                "opened" | "locked" => PullRequestState::Open,
                "closed" => PullRequestState::Closed,
                "merged" => PullRequestState::Merged,
                state => bail!("Unknown merge request state: {state}"),
            },
            draft: self.draft,
            updated_at: self.updated_at,
            head_sha: self.sha,
        })
    }
}

#[async_trait]
impl PullRequestHost for Gitlab {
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
        let api = Api::gitlab(self, Some(token), client)?;
        let number = detail.summary.pull_request.number;
        let endpoint =
            |suffix: &str| api.project(remote, &format!("merge_requests/{number}{suffix}"));
        let head = detail.head_sha.to_string();
        let (method, url, data) = match action {
            ReviewAction::Reply(thread) => {
                ensure!(
                    !thread.is_empty() && thread.chars().all(|c| c.is_ascii_hexdigit()),
                    "Invalid discussion ID"
                );
                (
                    Method::POST,
                    endpoint(&format!("/discussions/{thread}/notes"))?,
                    json!({"body":body}),
                )
            }
            ReviewAction::Comment {
                path,
                previous_path,
                line,
                side,
                base_line,
            } => {
                let field = if *side == DiffSide::Left {
                    "old_line"
                } else {
                    "new_line"
                };
                let base = detail.base_sha.context("Missing diff base")?.to_string();
                let start = detail
                    .start_sha
                    .context("Missing target commit")?
                    .to_string();
                let mut position = json!({
                    "position_type":"text", "base_sha":base,"head_sha":head,"start_sha":start,
                    "old_path":previous_path.as_ref().unwrap_or(path).as_unix_str(),"new_path":path.as_unix_str(),(field):line
                });
                if let Some(old_line) = base_line {
                    position["old_line"] = json!(old_line);
                }
                (
                    Method::POST,
                    endpoint("/discussions")?,
                    json!({"body":body,"position":position}),
                )
            }
            ReviewAction::Approve | ReviewAction::RequestChanges => {
                let approve = matches!(action, ReviewAction::Approve);
                if approve {
                    api.write(Method::POST, endpoint("/approve")?, json!({"sha":head}))
                        .await.map_err(|error| {
                            if matches!(error.downcast_ref(), Some(PullRequestError::Authentication { .. })) {
                                anyhow::anyhow!("GitLab refused approval. You may have already approved, or approval rules may prevent it.")
                            } else { error }
                        })?;
                } else {
                    // GitLab has no REST request-changes verdict. Only withdraw an existing approval.
                    let login = self.authenticated_login(Some(token), client).await?;
                    let reviews = self
                        .reviews(remote, number, None, Some(token), client)
                        .await?;
                    if reviews.items.iter().any(|review| {
                        review.state == ReviewState::Approved
                            && review.author.as_ref() == Some(&login)
                    }) {
                        api.write(Method::POST, endpoint("/unapprove")?, json!({}))
                            .await?;
                    }
                }
                if !body.trim().is_empty() {
                    let body = if approve {
                        body.to_owned()
                    } else {
                        format!("Changes requested:\n\n{body}")
                    };
                    api.write(Method::POST, endpoint("/notes")?, json!({"body":body}))
                        .await
                        .context("Approval state updated, but posting the note failed")?;
                }
                return Ok(());
            }
            ReviewAction::Retract => (Method::POST, endpoint("/unapprove")?, json!({})),
            ReviewAction::Merge { squash } => (
                Method::PUT,
                endpoint("/merge")?,
                json!({"sha":head,"squash":squash}),
            ),
            ReviewAction::Reopen | ReviewAction::Close => (
                Method::PUT,
                endpoint("")?,
                json!({"state_event":if matches!(action,ReviewAction::Close){"close"}else{"reopen"}}),
            ),
            ReviewAction::RequestReviewers(users) => {
                let url = endpoint("")?;
                let (current, _, _) = api.get::<Assignments>(&url, None).await?;
                let mut ids = current
                    .reviewers
                    .into_iter()
                    .map(|user| user.id)
                    .collect::<std::collections::BTreeSet<_>>();
                ids.extend(users.iter().map(|user| user.id));
                (Method::PUT, url, json!({"reviewer_ids":ids}))
            }
            ReviewAction::SetDraft(draft) => {
                let url = endpoint("")?;
                let (current, _, _) = api.get::<MergeRequest>(&url, None).await?;
                ensure!(
                    current.title == detail.summary.title && current.draft != *draft,
                    "The title or draft status changed. Reopen the merge request."
                );
                let title = if *draft {
                    format!("Draft: {}", current.title)
                } else {
                    let lower = current.title.to_ascii_lowercase();
                    let prefix = [
                        "draft:", "draft ", "[draft]", "(draft)", "wip:", "wip ", "[wip]", "(wip)",
                    ]
                    .into_iter()
                    .find(|prefix| lower.starts_with(prefix))
                    .context("Unknown GitLab draft prefix")?;
                    current.title[prefix.len()..].trim_start().to_owned()
                };
                (Method::PUT, url, json!({"title":title}))
            }
        };
        api.write(method, url, data).await?;
        Ok(())
    }

    async fn reviewer_candidates(
        &self,
        remote: &ParsedGitRemote,
        cursor: Option<&PageCursor>,
        token: &str,
        client: &dyn HttpClient,
    ) -> Result<Page<ReviewerCandidate>> {
        let api = Api::gitlab(self, Some(token), client)?;
        let (users, next_page) = api
            .page::<Vec<User>>(&api.project(remote, "members/all?per_page=100")?, cursor)
            .await?;
        let items = users
            .into_iter()
            .map(|user| ReviewerCandidate {
                login: user.username,
                id: user.id,
            })
            .collect();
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
        struct Approval {
            user: User,
        }
        #[derive(Deserialize)]
        struct Approvals {
            approved_by: Vec<Approval>,
        }
        let api = Api::gitlab(self, token, client)?;
        let mut items = Vec::new();
        let review = |user: User, state| Review {
            id: user.id,
            author: Some(user.username),
            body: SharedString::default(),
            state,
            submitted_at: None,
        };
        if cursor.is_none() {
            let url = api.project(remote, &format!("merge_requests/{number}/approvals"))?;
            let (approvals, _, _) = api.get::<Approvals>(&url, None).await?;
            items.extend(
                approvals
                    .approved_by
                    .into_iter()
                    .map(|approval| review(approval.user, ReviewState::Approved)),
            );
        }
        let url = api.project(remote, &format!("merge_requests/{number}/reviewers"))?;
        let (reviewers, next_page) = api.page::<Vec<Reviewer>>(&url, cursor).await?;
        items.extend(
            reviewers
                .into_iter()
                .filter(|reviewer| reviewer.state == "requested_changes")
                .map(|reviewer| review(reviewer.user, ReviewState::ChangesRequested)),
        );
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
        let api = Api::gitlab(self, token, client)?;
        let url = api.project(remote, &format!("merge_requests/{number}/reviewers"))?;
        let (reviewers, next_page) = api.page::<Vec<Reviewer>>(&url, cursor).await?;
        let items = reviewers
            .into_iter()
            .filter(|reviewer| matches!(reviewer.state.as_str(), "unreviewed" | "review_started"))
            .map(|reviewer| RequestedReviewer::User(reviewer.user.username))
            .collect();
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
        #[derive(Deserialize)]
        struct Status {
            name: SharedString,
            status: String,
            target_url: Option<String>,
            #[serde(default)]
            allow_failure: bool,
        }
        let api = Api::gitlab(self, token, client)?;
        let url = api.project(
            remote,
            &format!("repository/commits/{head_sha}/statuses?per_page=100"),
        )?;
        let (statuses, next_page) = api.page::<Vec<Status>>(&url, cursor).await?;
        let items = statuses
            .into_iter()
            .map(|status| Check {
                name: status.name,
                state: match status.status.as_str() {
                    "success" => CheckState::Succeeded,
                    "failed" | "canceled" if !status.allow_failure => CheckState::Failed,
                    "manual" | "skipped" | "failed" | "canceled" => CheckState::Neutral,
                    _ => CheckState::Pending,
                },
                url: status.target_url.and_then(|url| url.parse().ok()),
            })
            .collect();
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
        struct Position {
            new_path: Option<String>,
            old_path: Option<String>,
            new_line: Option<u32>,
            old_line: Option<u32>,
        }
        #[derive(Deserialize)]
        struct Note {
            id: u64,
            body: SharedString,
            created_at: SharedString,
            author: Option<User>,
            position: Option<Position>,
            system: bool,
        }
        #[derive(Deserialize)]
        struct Discussion {
            id: SharedString,
            notes: Vec<Note>,
        }
        let api = Api::gitlab(self, token, client)?;
        let url = api.project(
            remote,
            &format!("merge_requests/{number}/discussions?per_page=100"),
        )?;
        // The web route needs separate namespace segments, unlike the API's single project ID.
        let mut discussion_url = self.base_url();
        discussion_url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid GitLab instance URL"))?
            .pop_if_empty()
            .extend(remote.owner.split('/'))
            .extend([
                remote.repo.as_ref(),
                "-",
                "merge_requests",
                &number.to_string(),
            ]);
        let (discussions, next_page) = api.page::<Vec<Discussion>>(&url, cursor).await?;
        let mut items = Vec::new();
        for discussion in discussions {
            let Some(position) = discussion
                .notes
                .iter()
                .find_map(|note| note.position.as_ref())
            else {
                continue;
            };
            let Some(path) = position.new_path.as_ref().or(position.old_path.as_ref()) else {
                continue;
            };
            let path = RepoPath::new(path)?;
            let line = position.new_line.or(position.old_line);
            let side = if position.new_line.is_some() {
                DiffSide::Right
            } else {
                DiffSide::Left
            };
            for note in discussion.notes.into_iter().filter(|note| !note.system) {
                let mut url = discussion_url.clone();
                url.set_fragment(Some(&format!("note_{}", note.id)));
                items.push(ReviewComment {
                    id: note.id,
                    thread_id: discussion.id.clone(),
                    author: note.author.map(|user| user.username),
                    body: note.body,
                    created_at: note.created_at,
                    url,
                    path: path.clone(),
                    line,
                    side: Some(side),
                    original_line: None,
                });
            }
        }
        Ok(Page { items, next_page })
    }

    async fn authenticated_login(
        &self,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<SharedString> {
        let api = Api::gitlab(self, token, client)?;
        let (user, _, _) = api.get::<User>(&api.base.join("user")?, None).await?;
        Ok(user.username)
    }

    async fn list_pull_requests(
        &self,
        remote: &ParsedGitRemote,
        filter: &PullRequestFilter,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<PullRequestSummary>> {
        let api = Api::gitlab(self, token, client)?;
        let mut url = api.project(
            remote,
            "merge_requests?scope=all&order_by=updated_at&sort=desc&per_page=100",
        )?;
        if filter.state == StateFilter::Open {
            url.query_pairs_mut().append_pair("state", "opened");
        }
        if let Some(author) = &filter.author {
            url.query_pairs_mut().append_pair("author_username", author);
        }
        if let Some(reviewer) = &filter.review_requested {
            url.query_pairs_mut()
                .append_pair("reviewer_username", reviewer);
        }
        let mut next_page = cursor.cloned();
        let mut items = Vec::new();
        for _ in 0..5 {
            let (requests, next) = api
                .page::<Vec<MergeRequest>>(&url, next_page.as_ref())
                .await?;
            next_page = next;
            for request in requests {
                let summary = request.summary()?;
                if filter.state != StateFilter::Closed || summary.state != PullRequestState::Open {
                    items.push(summary);
                }
            }
            if filter.state != StateFilter::Closed || !items.is_empty() || next_page.is_none() {
                break;
            }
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
        struct Refs {
            base_sha: Oid,
            start_sha: Oid,
            head_sha: Oid,
        }
        #[derive(Deserialize)]
        struct Detail {
            #[serde(flatten)]
            request: MergeRequest,
            description: Option<SharedString>,
            created_at: SharedString,
            source_branch: SharedString,
            target_branch: SharedString,
            diff_refs: Option<Refs>,
            changes_count: Option<String>,
        }
        let api = Api::gitlab(self, token, client)?;
        let (detail, _, _) = api
            .get::<Detail>(
                &api.project(remote, &format!("merge_requests/{number}"))?,
                None,
            )
            .await?;
        let refs = detail
            .diff_refs
            .context("GitLab is still preparing the diff")?;
        let summary = detail.request.summary()?;
        ensure!(
            summary.head_sha.is_none_or(|head| head == refs.head_sha),
            "GitLab is updating the diff"
        );
        Ok(PullRequestDetail {
            summary,
            node_id: None,
            body: detail.description.unwrap_or_default(),
            created_at: detail.created_at,
            source_branch: detail.source_branch,
            target_branch: detail.target_branch,
            head_sha: refs.head_sha,
            base_sha: Some(refs.base_sha),
            start_sha: Some(refs.start_sha),
            mergeable: None,
            commits: None,
            changed_files: detail.changes_count.and_then(|count| count.parse().ok()),
            diff_stat: None,
        })
    }

    async fn merge_base(
        &self,
        _: &ParsedGitRemote,
        detail: &PullRequestDetail,
        _: Option<&str>,
        _: &dyn HttpClient,
    ) -> Result<Oid> {
        detail.base_sha.context("Missing GitLab diff base")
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
        struct File {
            blob_id: Oid,
            content: String,
        }
        let api = Api::gitlab(self, token, client)?;
        let url = api.project(
            remote,
            &format!(
                "repository/files/{}?ref={revision}",
                encode(path.as_unix_str())
            ),
        )?;
        let (file, _, _) = api.get::<File>(&url, None).await?;
        Ok((
            file.blob_id,
            String::from_utf8(STANDARD.decode(file.content.replace(['\r', '\n'], ""))?)
                .context("Not a UTF-8 file")?,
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
        struct Diff {
            old_path: String,
            new_path: String,
            new_file: bool,
            deleted_file: bool,
            renamed_file: bool,
            diff: Option<SharedString>,
        }
        let api = Api::gitlab(self, token, client)?;
        let url = api.project(
            remote,
            &format!("merge_requests/{number}/diffs?per_page=100"),
        )?;
        let (files, next_page) = api.page::<Vec<Diff>>(&url, cursor).await?;
        let mut items = Vec::new();
        for file in files {
            let mut diff_stat = DiffStat::default();
            for line in file.diff.as_deref().unwrap_or_default().lines() {
                if line.starts_with('+') {
                    diff_stat.added += 1;
                }
                if line.starts_with('-') {
                    diff_stat.deleted += 1;
                }
            }
            items.push(PullRequestFile {
                path: RepoPath::new(&file.new_path)?,
                previous_path: file
                    .renamed_file
                    .then(|| RepoPath::new(&file.old_path))
                    .transpose()?,
                status: if file.new_file {
                    StatusCode::Added
                } else if file.deleted_file {
                    StatusCode::Deleted
                } else if file.renamed_file {
                    StatusCode::Renamed
                } else {
                    StatusCode::Modified
                },
                blob_id: None,
                diff_stat,
                patch: file.diff,
            });
        }
        Ok(Page { items, next_page })
    }
}

#[derive(Deserialize)]
struct Assignments {
    reviewers: Vec<User>,
}
