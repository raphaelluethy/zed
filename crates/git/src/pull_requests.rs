use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use gpui::SharedString;
use http_client::HttpClient;
use url::Url;

use crate::{
    Oid, ParsedGitRemote, PullRequest,
    repository::RepoPath,
    status::{DiffStat, StatusCode},
};

#[derive(Debug, thiserror::Error)]
pub enum PullRequestError {
    #[error("Authentication failed for {host}")]
    Authentication { host: String },
    #[error("Resource not found or not accessible on {host}")]
    NotFound { host: String },
    #[error("Rate limit reached on {host}")]
    RateLimited {
        host: String,
        retry_after: Option<Duration>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StateFilter {
    #[default]
    Open,
    /// Includes merged pull requests.
    Closed,
    All,
}

#[derive(Clone, Debug, Default)]
pub struct PullRequestFilter {
    pub state: StateFilter,
    pub author: Option<SharedString>,
    /// Login of a reviewer with an outstanding request.
    pub review_requested: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Debug)]
pub struct PullRequestSummary {
    pub pull_request: PullRequest,
    pub title: SharedString,
    pub author: Option<SharedString>,
    pub state: PullRequestState,
    pub draft: bool,
    pub updated_at: SharedString,
    /// Search results may omit the commit needed to load checks.
    pub head_sha: Option<Oid>,
}

#[derive(Clone, Debug)]
pub struct PullRequestDetail {
    pub summary: PullRequestSummary,
    pub node_id: Option<SharedString>,
    pub body: SharedString,
    pub created_at: SharedString,
    pub source_branch: SharedString,
    pub target_branch: SharedString,
    pub head_sha: Oid,
    /// The base commit the host reports. On GitHub this is the target branch
    /// tip, which can differ from the merge base.
    pub base_sha: Option<Oid>,
    /// GitLab also needs the target tip at the start of this diff version.
    pub start_sha: Option<Oid>,
    pub mergeable: Option<bool>,
    pub commits: Option<u32>,
    pub changed_files: Option<u32>,
    pub diff_stat: Option<DiffStat>,
}

#[derive(Clone, Debug)]
pub struct PullRequestFile {
    pub path: RepoPath,
    pub previous_path: Option<RepoPath>,
    pub status: StatusCode,
    pub blob_id: Option<Oid>,
    pub diff_stat: DiffStat,
    pub patch: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub enum ReviewAction {
    Reply(SharedString),
    Comment {
        path: RepoPath,
        previous_path: Option<RepoPath>,
        line: u32,
        /// One-based base line for unchanged context, which GitLab needs alongside the head line.
        base_line: Option<u32>,
        side: DiffSide,
    },
    Approve,
    RequestChanges,
    Retract,
    Merge {
        squash: bool,
    },
    SetDraft(bool),
    Close,
    Reopen,
    RequestReviewers(Vec<ReviewerCandidate>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReviewerCandidate {
    pub login: SharedString,
    pub id: u64,
}

#[derive(Clone, Debug)]
pub struct ReviewComment {
    pub id: u64,
    /// Group comments by this opaque ID and pass it back to the host for replies.
    pub thread_id: SharedString,
    pub author: Option<SharedString>,
    pub body: SharedString,
    pub created_at: SharedString,
    pub url: Url,
    pub path: RepoPath,
    /// One-based. Outdated and file-level comments may have no current line.
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub side: Option<DiffSide>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewState {
    Pending,
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

#[derive(Clone, Debug)]
pub struct Review {
    pub id: u64,
    pub author: Option<SharedString>,
    pub body: SharedString,
    pub state: ReviewState,
    pub submitted_at: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestedReviewer {
    User(SharedString),
    Team(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Pending,
    Succeeded,
    Failed,
    Neutral,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: SharedString,
    pub state: CheckState,
    pub url: Option<Url>,
}

#[derive(Clone, Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass this back with the same request to load the next page, even if this page was empty.
    pub next_page: Option<PageCursor>,
}

#[derive(Clone, Debug)]
pub struct PageCursor(Vec<(Url, Url)>);

impl PageCursor {
    pub fn new(endpoint: Url, next: Url) -> Result<Self> {
        anyhow::ensure!(
            next.scheme() == endpoint.scheme()
                && next.authority() == endpoint.authority()
                && next.username().is_empty()
                && next.password().is_none(),
            "Refusing a pagination link outside the pull request host"
        );
        Ok(Self(vec![(endpoint, next)]))
    }

    pub fn url_for(&self, endpoint: &Url) -> Option<&Url> {
        // Hosts may use a numeric repository ID in the next link instead of owner/name.
        self.0
            .iter()
            .find(|(original, _)| original == endpoint)
            .map(|(_, next)| next)
    }

    /// A single list can combine multiple independently paginated endpoints.
    pub fn merge(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }
}

/// Run these futures on a background executor. Credentials belong to the caller;
/// providers must not retain them between requests, including page loads.
#[async_trait]
pub trait PullRequestHost: Send + Sync {
    /// GitHub uses search for author and review-request filters, limiting each
    /// query to 1,000 results across all pages.
    async fn list_pull_requests(
        &self,
        remote: &ParsedGitRemote,
        filter: &PullRequestFilter,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<PullRequestSummary>>;

    async fn get_pull_request(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<PullRequestDetail>;

    async fn reviewer_candidates(
        &self,
        remote: &ParsedGitRemote,
        cursor: Option<&PageCursor>,
        token: &str,
        client: &dyn HttpClient,
    ) -> Result<Page<ReviewerCandidate>>;

    async fn submit_review(
        &self,
        remote: &ParsedGitRemote,
        detail: &PullRequestDetail,
        action: &ReviewAction,
        body: &str,
        token: &str,
        client: &dyn HttpClient,
    ) -> Result<()>;

    async fn merge_base(
        &self,
        remote: &ParsedGitRemote,
        detail: &PullRequestDetail,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Oid>;

    /// Return the immutable blob ID and UTF-8 contents at the given commit.
    async fn file_content(
        &self,
        remote: &ParsedGitRemote,
        revision: Oid,
        path: &RepoPath,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<(Oid, String)>;

    async fn pull_request_files(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<PullRequestFile>>;

    async fn review_comments(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<ReviewComment>>;

    async fn reviews(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<Review>>;

    async fn requested_reviewers(
        &self,
        remote: &ParsedGitRemote,
        number: u32,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<RequestedReviewer>>;

    async fn checks(
        &self,
        remote: &ParsedGitRemote,
        head_sha: Oid,
        cursor: Option<&PageCursor>,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<Page<Check>>;

    async fn authenticated_login(
        &self,
        token: Option<&str>,
        client: &dyn HttpClient,
    ) -> Result<SharedString>;
}
