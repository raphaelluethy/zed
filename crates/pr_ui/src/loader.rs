use std::{collections::VecDeque, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use git::{
    GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote, parse_git_remote_url,
    pull_requests::{
        CheckState, Page, PageCursor, PullRequestError, PullRequestFilter, PullRequestHost,
        PullRequestState, PullRequestSummary, StateFilter,
    },
};
use git_hosting_providers::{Github, Gitlab};
use gpui::{App, AppContext, AsyncApp, Context, Entity, Instant, SharedString, Subscription, Task};
use project::git_store::Repository;
use settings::SettingsStore;
use zeroize::Zeroizing;

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const MAX_RATE_LIMITS: usize = 16;
const ACCOUNTS: &str = "pull_request_panel.accounts";

pub(super) struct Target {
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    pub remote: ParsedGitRemote,
    pub origin: SharedString,
    pub label: SharedString,
}

impl Target {
    fn resolve(url: &str, cx: &App) -> Option<Self> {
        let (provider, remote) = parse_git_remote_url(GitHostingProviderRegistry::global(cx), url)
            .or_else(|| {
                // Remote projects don't register inferred enterprise providers on the client.
                if let Ok(gitlab) = Gitlab::from_remote_url(url) {
                    let remote = gitlab.parse_remote_url(url)?;
                    return Some((Arc::new(gitlab), remote));
                }
                let github = Github::from_remote_url(url).ok()?;
                let base = github.base_url();
                if base.path() != "/" || base.query().is_some() || base.fragment().is_some() {
                    return None;
                }
                let remote = github.parse_remote_url(url)?;
                Some((Arc::new(github), remote))
            })?;
        provider.pull_requests()?;
        let base = provider.base_url();
        Github::validate_pull_request_base_url(&base).ok()?;
        Some(Self {
            origin: base.origin().ascii_serialization().into(),
            label: format!("{}/{}", remote.owner, remote.repo).into(),
            provider,
            remote,
        })
    }

    fn credential_key(&self, login: &str) -> String {
        format!(
            "zed-pull-requests:{}/{}",
            self.origin,
            urlencoding::encode(login)
        )
    }

    async fn connect(
        self: Arc<Self>,
        new_token: Option<Zeroizing<String>>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Session>> {
        let (credentials, database, client) = cx.update(|cx| {
            (
                zed_credentials_provider::global(cx),
                KeyValueStore::global(cx),
                cx.http_client(),
            )
        });
        let (login, token) = if let Some(token) = new_token {
            let (login, token) = cx
                .background_spawn({
                    let provider = self.provider.clone();
                    let client = client.clone();
                    async move {
                        let login = provider
                            .pull_requests()
                            .context("Unsupported host")?
                            .authenticated_login(Some(&token), client.as_ref())
                            .await?;
                        ensure!(!login.is_empty(), "Missing account login");
                        anyhow::Ok((login, token))
                    }
                })
                .await?;
            credentials
                .write_credentials(&self.credential_key(&login), &login, token.as_bytes(), cx)
                .await
                .context("Could not save the personal access token")?;
            database
                .scoped(ACCOUNTS)
                .write(self.origin.to_string(), login.to_string())
                .await
                .context("Could not save the account login")?;
            (login, token)
        } else {
            let origin = self.origin.clone();
            let Some(login) = cx
                .background_spawn(async move { database.scoped(ACCOUNTS).read(&origin) })
                .await
                .context("Could not read the account login")?
            else {
                return Ok(None);
            };
            let Some((_, token)) = credentials
                .read_credentials(&self.credential_key(&login), cx)
                .await
                .context("Could not read the personal access token")?
            else {
                cx.update(|cx| KeyValueStore::global(cx))
                    .scoped(ACCOUNTS)
                    .delete(self.origin.to_string())
                    .await
                    .context("Could not clear the saved account login")?;
                return Ok(None);
            };
            let token = Zeroizing::new(String::from_utf8(token)?);
            if token.trim().is_empty() {
                return Ok(None);
            }
            (login.into(), token)
        };
        Ok(Some(Session {
            target: self,
            login,
            token: Arc::new(token),
            client,
        }))
    }
}

#[derive(Clone)]
pub(super) struct Session {
    pub target: Arc<Target>,
    pub login: SharedString,
    pub token: Arc<Zeroizing<String>>,
    pub client: Arc<dyn http_client::HttpClient>,
}

impl Session {
    pub fn host(&self) -> Result<&dyn PullRequestHost> {
        self.target
            .provider
            .pull_requests()
            .context("Unsupported host")
    }

    async fn checks(&self, sha: git::Oid) -> Result<Option<(SharedString, ui::Color)>> {
        let mut cursor = None;
        let (mut total, mut failed, mut pending) = (0, 0, 0);
        for _ in 0..20 {
            let page = self
                .host()?
                .checks(
                    &self.target.remote,
                    sha,
                    cursor.as_ref(),
                    Some(&self.token),
                    self.client.as_ref(),
                )
                .await?;
            for check in page.items {
                match check.state {
                    CheckState::Failed => failed += 1,
                    CheckState::Pending => pending += 1,
                    CheckState::Neutral => continue,
                    CheckState::Succeeded => {}
                }
                total += 1;
            }
            cursor = page.next_page;
            if cursor.is_none() {
                return Ok(if failed > 0 {
                    Some((format!("{failed}/{total} failed").into(), ui::Color::Error))
                } else if pending > 0 {
                    Some((
                        format!("{pending}/{total} running").into(),
                        ui::Color::Warning,
                    ))
                } else if total > 0 {
                    Some((format!("{total} checks ✓").into(), ui::Color::Success))
                } else {
                    None
                });
            }
        }
        anyhow::bail!("Too many checks")
    }
}

pub(super) struct Row {
    pub summary: PullRequestSummary,
    pub metadata: SharedString,
    pub checks: Option<(SharedString, ui::Color)>,
    pub reviewers: Option<Result<SharedString>>,
    task: Option<Task<()>>,
}

impl From<PullRequestSummary> for Row {
    fn from(summary: PullRequestSummary) -> Self {
        let state = match summary.state {
            PullRequestState::Open => "Open",
            PullRequestState::Closed => "Closed",
            PullRequestState::Merged => "Merged",
        };
        let author = summary.author.as_deref().unwrap_or("Unknown author");
        Self {
            metadata: format!("#{} · {author} · {state}", summary.pull_request.number).into(),
            summary,
            checks: None,
            reviewers: None,
            task: None,
        }
    }
}

pub(super) enum State {
    Unsupported,
    Loading,
    Disconnected,
    Authentication,
    NotFound,
    RateLimited,
    Failed(SharedString),
    Ready(Vec<Row>),
}

pub(super) struct Loader {
    pub repository: Entity<Repository>,
    limit: Arc<async_lock::Semaphore>,
    pub session: Option<Session>,
    pub filter: StateFilter,
    pub next: Option<PageCursor>,
    pub height: Option<gpui::Pixels>,
    subscriptions: Vec<Subscription>,
    remote_url: Option<String>,
    pub target: Option<Arc<Target>>,
    pub state: State,
    request: Option<Task<()>>,
    timer: Option<Task<()>>,
    refresh_at: Option<Instant>,
    rate_limits: VecDeque<(SharedString, Instant)>,
}

impl Loader {
    pub fn new(repository: Entity<Repository>, limit: Arc<async_lock::Semaphore>) -> Self {
        Self {
            repository,
            limit,
            session: None,
            filter: StateFilter::Open,
            next: None,
            height: None,
            subscriptions: Vec::new(),
            remote_url: None,
            target: None,
            state: State::Unsupported,
            request: None,
            timer: None,
            refresh_at: None,
            rate_limits: VecDeque::new(),
        }
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            self.subscriptions.clear();
            if let State::Ready(rows) = &mut self.state {
                for row in rows {
                    row.task = None;
                }
            }
            self.remote_url = None;
            self.timer = None;
            self.request = None;
        } else if self.subscriptions.is_empty() {
            self.subscriptions
                .push(cx.observe(&self.repository, |this, _, cx| this.check_remote(cx)));
            self.subscriptions
                .push(cx.observe_global::<SettingsStore>(|this, cx| this.sync_repository(cx)));
            self.sync_repository(cx);
        }
    }

    fn check_remote(&mut self, cx: &mut Context<Self>) {
        let repository = self.repository.read(cx);
        let remote = repository
            .remote_upstream_url
            .as_ref()
            .or(repository.remote_origin_url.as_ref());
        if remote != self.remote_url.as_ref() {
            self.sync_repository(cx);
        }
    }

    fn sync_repository(&mut self, cx: &mut Context<Self>) {
        self.remote_url = self.repository.read(cx).default_remote_url();
        let target = self
            .remote_url
            .as_deref()
            .and_then(|url| Target::resolve(url, cx));
        let Some(target) = target else {
            self.request = None;
            self.timer = None;
            self.refresh_at = None;
            self.target = None;
            self.session = None;
            self.state = State::Unsupported;
            cx.notify();
            return;
        };
        if self.target.as_ref().is_none_or(|current| {
            current.remote != target.remote || current.origin != target.origin
        }) {
            self.request = None;
            self.timer = None;
            self.refresh_at = None;
            self.session = None;
            self.target = Some(Arc::new(target));
            self.state = State::Loading;
        }
        if self.request.is_none()
            && self.timer.is_none()
            && !matches!(self.state, State::Disconnected | State::Authentication)
        {
            if let Some(deadline) = self
                .refresh_at
                .filter(|time| *time > cx.background_executor().now())
            {
                self.schedule(deadline, cx);
            } else {
                self.start_request(None, None, cx);
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.request.is_some() || matches!(self.state, State::RateLimited)
    }

    pub fn refresh(
        &mut self,
        credentials: Option<(&SharedString, Zeroizing<String>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.subscriptions.is_empty() {
            return false;
        }
        // An SSH repository snapshot can change its URL without emitting a Git event.
        self.check_remote(cx);
        if let Some((origin, token)) = credentials {
            if self
                .target
                .as_ref()
                .is_none_or(|target| &target.origin != origin)
            {
                return false;
            }
            self.start_request(Some(token), None, cx)
        } else {
            self.request.is_none() && self.start_request(None, None, cx)
        }
    }

    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.busy() && self.next.is_some() {
            self.start_request(None, self.next.clone(), cx);
        }
    }

    pub fn load_metadata(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let (Some(session), State::Ready(rows)) = (&self.session, &mut self.state) else {
            return;
        };
        if self.subscriptions.is_empty() {
            return;
        }
        for index in range {
            let Some(row) = rows.get_mut(index) else {
                continue;
            };
            let sha = row.summary.head_sha.filter(|_| row.checks.is_none());
            let number = row.summary.pull_request.number;
            let authored =
                row.summary.author.as_ref() == Some(&session.login) && row.reviewers.is_none();
            if row.task.is_some() || (!authored && sha.is_none()) {
                continue;
            }
            let session = session.clone();
            let limit = self.limit.clone();
            row.task = Some(cx.spawn(async move |this, cx| {
                let (checks, reviewers) = cx
                    .background_spawn(async move {
                        let _permit = limit.acquire().await;
                        let reviewers = if authored {
                            Some(session.reviewers(number).await)
                        } else {
                            None
                        };
                        let checks = match sha {
                            Some(sha) => session.checks(sha).await.unwrap_or_else(|_| {
                                Some(("Checks unavailable".into(), ui::Color::Muted))
                            }),
                            None => None,
                        };
                        (checks, reviewers)
                    })
                    .await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        if let State::Ready(rows) = &mut this.state
                            && let Some(row) = rows
                                .iter_mut()
                                .find(|row| row.summary.pull_request.number == number)
                        {
                            if sha.is_some() {
                                row.checks = checks;
                            }
                            if authored {
                                row.reviewers = reviewers;
                            }
                            cx.notify();
                        }
                    });
                }
            }));
        }
    }

    fn start_request(
        &mut self,
        token: Option<Zeroizing<String>>,
        cursor: Option<PageCursor>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.target.clone() else {
            return false;
        };
        let now = cx.background_executor().now();
        self.rate_limits.retain(|(_, deadline)| *deadline > now);
        if let Some((_, deadline)) = self
            .rate_limits
            .iter()
            .find(|(origin, _)| *origin == target.origin)
        {
            self.state = State::RateLimited;
            self.schedule(*deadline, cx);
            cx.notify();
            return false;
        }
        self.timer = None;
        self.refresh_at = None;
        if !matches!(self.state, State::Ready(_)) || token.is_some() {
            self.state = State::Loading;
        }
        let filter = PullRequestFilter {
            state: self.filter,
            ..Default::default()
        };
        let limit = self.limit.clone();
        let append = cursor.is_some();
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let _permit = limit.acquire().await;
                let Some(session) = target.clone().connect(token, cx).await? else {
                    return Ok(None);
                };
                cx.background_spawn(async move {
                    let mut page = session
                        .host()?
                        .list_pull_requests(
                            &session.target.remote,
                            &filter,
                            cursor.as_ref(),
                            Some(&session.token),
                            session.client.as_ref(),
                        )
                        .await?;
                    // On smaller repositories the first page already contains every authored PR.
                    if !append
                        && page.next_page.is_some()
                        && let Ok(own) = session
                            .host()?
                            .list_pull_requests(
                                &session.target.remote,
                                &PullRequestFilter {
                                    author: Some(session.login.clone()),
                                    ..filter
                                },
                                None,
                                Some(&session.token),
                                session.client.as_ref(),
                            )
                            .await
                    {
                        page.items.extend(own.items);
                    }
                    Ok(Some((session, page)))
                })
                .await
            }
            .await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.finish(&target, result, append, cx));
            }
        }));
        cx.notify();
        true
    }

    fn finish(
        &mut self,
        target: &Target,
        result: Result<Option<(Session, Page<PullRequestSummary>)>>,
        append: bool,
        cx: &mut Context<Self>,
    ) {
        self.request = None;
        let now = cx.background_executor().now();
        let mut deadline = now + REFRESH_INTERVAL;
        self.next = None;
        let previous = self.session.take();
        self.state = match result {
            Ok(None) => State::Disconnected,
            Ok(Some((session, page))) => {
                let mut rows = if previous.is_some_and(|old| old.login == session.login)
                    && let State::Ready(rows) = &mut self.state
                {
                    std::mem::take(rows)
                } else {
                    Vec::new()
                };
                let mut cached = std::collections::BTreeMap::new();
                if !append {
                    for row in rows.drain(..).take(100) {
                        if let Some(reviewers) = row.reviewers.filter(Result::is_ok) {
                            cached.insert(
                                (row.summary.pull_request.number, row.summary.updated_at),
                                reviewers,
                            );
                        }
                    }
                }
                let mut numbers = rows
                    .iter()
                    .map(|row| row.summary.pull_request.number)
                    .collect::<std::collections::BTreeSet<_>>();
                rows.extend(
                    page.items
                        .into_iter()
                        .filter(|item| numbers.insert(item.pull_request.number))
                        .map(|item| {
                            let reviewers =
                                cached.remove(&(item.pull_request.number, item.updated_at.clone()));
                            Row {
                                reviewers,
                                ..Row::from(item)
                            }
                        }),
                );
                rows.sort_by_key(|row| row.summary.author.as_ref() != Some(&session.login));
                self.session = Some(session);
                self.next = page.next_page;
                State::Ready(rows)
            }
            Err(error) => match error.downcast_ref::<PullRequestError>() {
                Some(PullRequestError::Authentication { .. }) => State::Authentication,
                Some(PullRequestError::NotFound { .. }) => State::NotFound,
                Some(PullRequestError::RateLimited { retry_after, .. }) => {
                    deadline = now
                        + retry_after
                            .unwrap_or(REFRESH_INTERVAL)
                            .clamp(Duration::from_secs(30), Duration::from_secs(3600));
                    if self.rate_limits.len() == MAX_RATE_LIMITS {
                        self.rate_limits.pop_front();
                    }
                    self.rate_limits
                        .push_back((target.origin.clone(), deadline));
                    State::RateLimited
                }
                None => State::Failed(error.to_string().into()),
            },
        };
        if !matches!(self.state, State::Disconnected | State::Authentication) {
            self.schedule(deadline, cx);
        }
        cx.notify();
    }

    fn schedule(&mut self, deadline: Instant, cx: &mut Context<Self>) {
        self.refresh_at = Some(deadline);
        let timer = cx
            .background_executor()
            .timer(deadline.saturating_duration_since(cx.background_executor().now()));
        self.timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    this.timer = None;
                    this.sync_repository(cx);
                });
            }
        }));
    }
}
