use std::{cell::RefCell, collections::VecDeque, rc::Rc, sync::Arc, time::Duration};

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
use util::ResultExt as _;
use zeroize::Zeroizing;

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const MAX_RATE_LIMITS: usize = 16;
const ACCOUNTS: &str = "pull_request_panel.accounts";
const BINDINGS: &str = "pull_request_panel.bindings";

// Two workspaces can add different accounts to the same host concurrently.
#[derive(Default)]
struct AccountUpdates(Arc<async_lock::Mutex<()>>);
impl gpui::Global for AccountUpdates {}

pub(super) enum Choice {
    Token(Zeroizing<String>),
    Login(SharedString),
}

pub(super) struct Accounts {
    pub workspace: gpui::WeakEntity<workspace::Workspace>,
    pub hosts: VecDeque<(SharedString, Vec<SharedString>)>,
}

pub(super) struct Switched {
    pub origin: SharedString,
    pub login: SharedString,
    source: gpui::EntityId,
}

impl gpui::EventEmitter<Switched> for Accounts {}

impl Accounts {
    pub fn logins(&self, origin: &SharedString) -> &[SharedString] {
        self.hosts
            .iter()
            .find(|(host, _)| host == origin)
            .map(|(_, logins)| logins.as_slice())
            .unwrap_or_default()
    }
}

pub(super) struct Target {
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    pub remote: ParsedGitRemote,
    pub origin: SharedString,
    pub label: SharedString,
}

impl Target {
    fn resolve(url: &str, cx: &App) -> Option<Self> {
        let (provider, mut remote) =
            parse_git_remote_url(GitHostingProviderRegistry::global(cx), url).or_else(|| {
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
        if base.scheme() != "https" || base.query().is_some() || base.fragment().is_some() {
            return None;
        }
        let prefix = base.path().trim_matches('/');
        if !prefix.is_empty() && url.starts_with("https://") {
            remote.owner = remote.owner.strip_prefix(prefix)?.strip_prefix('/')?.into();
        }
        Some(Self {
            origin: base.as_str().trim_end_matches('/').to_owned().into(),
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
        choice: Option<Choice>,
        accounts: Entity<Accounts>,
        source: gpui::EntityId,
        cx: &mut AsyncApp,
    ) -> Result<Option<Session>> {
        let (credentials, database, client) = cx.update(|cx| {
            (
                zed_credentials_provider::global(cx),
                KeyValueStore::global(cx),
                cx.http_client(),
            )
        });
        let (binding, current) = accounts.read_with(cx, |accounts, cx| {
            let id = accounts
                .workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).database_id());
            (
                id.map(|id| format!("{}:{}", i64::from(id), self.origin)),
                accounts.logins(&self.origin).first().cloned(),
            )
        });
        let switching = choice.is_some();
        let adding = matches!(choice, Some(Choice::Token(_)));
        let read_token = async |login: &str, cx: &AsyncApp| {
            let stored = credentials
                .read_credentials(&self.credential_key(login), cx)
                .await
                .context("Could not read the personal access token")?;
            anyhow::Ok(
                stored
                    .map(|(_, bytes)| String::from_utf8(bytes).map(Zeroizing::new))
                    .transpose()?
                    .filter(|token| !token.trim().is_empty()),
            )
        };
        let (selected, new_token) = if let Some(Choice::Token(token)) = choice {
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
                        ensure!(
                            !login.is_empty() && !login.contains(char::is_whitespace),
                            "Invalid account login"
                        );
                        anyhow::Ok((login, token))
                    }
                })
                .await?;
            credentials
                .write_credentials(&self.credential_key(&login), &login, token.as_bytes(), cx)
                .await
                .context("Could not save the personal access token")?;
            (Some(login), Some(token))
        } else if let Some(Choice::Login(login)) = choice {
            let token = read_token(&login, cx)
                .await?
                .context("Missing personal access token. Reconnect this account.")?;
            (Some(login), Some(token))
        } else {
            (current, None)
        };
        let origin = self.origin.clone();
        let updates = cx.update(|cx| cx.default_global::<AccountUpdates>().0.clone());
        let logins = cx
            .background_spawn(async move {
                let _guard = if switching {
                    Some(updates.lock().await)
                } else {
                    None
                };
                let names = database.scoped(ACCOUNTS).read(&origin)?.unwrap_or_default();
                let mut logins = names
                    .lines()
                    .map(|name| SharedString::from(name.to_owned()))
                    .collect::<Vec<_>>();
                let login = match (selected, &binding) {
                    (Some(login), _) => Some(login),
                    (None, Some(key)) => {
                        database.scoped(BINDINGS).read(key)?.map(SharedString::from)
                    }
                    _ => None,
                };
                if let Some(login) = login {
                    if adding && !logins.contains(&login) {
                        logins.push(login.clone());
                        database
                            .scoped(ACCOUNTS)
                            .write(origin.to_string(), logins.join("\n"))
                            .await
                            .context("Could not save the account login")?;
                    }
                    if switching && let Some(key) = binding {
                        database
                            .scoped(BINDINGS)
                            .write(key, login.to_string())
                            .await
                            .context("Could not save the workspace account")?;
                    }
                    logins.retain(|name| name != &login);
                    logins.insert(0, login);
                }
                anyhow::Ok(logins)
            })
            .await?;
        let Some(login) = logins.first().cloned() else {
            return Ok(None);
        };
        accounts.update(cx, |accounts, cx| {
            accounts.hosts.retain(|(host, _)| host != &self.origin);
            accounts.hosts.push_front((self.origin.clone(), logins));
            accounts.hosts.truncate(32);
            if switching {
                cx.emit(Switched {
                    origin: self.origin.clone(),
                    login: login.clone(),
                    source,
                });
            }
        });
        let token = if let Some(token) = new_token {
            token
        } else {
            let Some(token) = read_token(&login, cx).await? else {
                return Ok(None);
            };
            token
        };
        Ok(Some(Session {
            target: self,
            accounts,
            login,
            token: Arc::new(token),
            client,
        }))
    }
}

#[derive(Clone)]
pub(super) struct Session {
    pub accounts: Entity<Accounts>,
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

    async fn list(
        &self,
        filter: &PullRequestFilter,
        cursor: Option<&PageCursor>,
    ) -> Result<Page<PullRequestSummary>> {
        self.host()?
            .list_pull_requests(
                &self.target.remote,
                filter,
                cursor,
                Some(&self.token),
                self.client.as_ref(),
            )
            .await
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

#[derive(Default, Clone)]
pub(super) struct RateLimits(Rc<RefCell<VecDeque<(SharedString, Instant)>>>);

impl RateLimits {
    fn deadline(&self, origin: &SharedString, now: Instant) -> Option<Instant> {
        let mut limits = self.0.borrow_mut();
        limits.retain(|(_, deadline)| *deadline > now);
        limits
            .iter()
            .find(|(host, _)| host == origin)
            .map(|(_, deadline)| *deadline)
    }

    fn record(
        &self,
        origin: &SharedString,
        now: Instant,
        error: &anyhow::Error,
    ) -> Option<Instant> {
        let PullRequestError::RateLimited { retry_after, .. } = error.downcast_ref()? else {
            return None;
        };
        let deadline = now
            + retry_after
                .unwrap_or(REFRESH_INTERVAL)
                .clamp(Duration::from_secs(30), Duration::from_secs(3600));
        let deadline = self
            .deadline(origin, now)
            .map_or(deadline, |old| old.max(deadline));
        let mut limits = self.0.borrow_mut();
        limits.retain(|(host, _)| host != origin);
        limits.push_front((origin.clone(), deadline));
        limits.truncate(MAX_RATE_LIMITS);
        Some(deadline)
    }
}

pub(super) struct Loader {
    accounts: Entity<Accounts>,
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
    rate_limits: RateLimits,
    pub page_error: Option<SharedString>,
    depth: usize,
}

impl Loader {
    pub fn new(
        repository: Entity<Repository>,
        limit: Arc<async_lock::Semaphore>,
        rate_limits: RateLimits,
        accounts: Entity<Accounts>,
    ) -> Self {
        Self {
            accounts,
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
            rate_limits,
            page_error: None,
            depth: 1,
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
            self.subscriptions.push(cx.subscribe(
                &self.accounts,
                |this, _, event: &Switched, cx| {
                    if event.source != cx.entity_id()
                        && this
                            .target
                            .as_ref()
                            .is_some_and(|target| target.origin == event.origin)
                    {
                        this.state = State::Loading;
                        this.session = None;
                        this.start_request(None, None, cx);
                    }
                },
            ));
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
        credentials: Option<(&SharedString, Choice)>,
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
        if self.subscriptions.is_empty()
            || self
                .rate_limits
                .deadline(&session.target.origin, cx.background_executor().now())
                .is_some()
        {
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
            let limits = self.rate_limits.clone();
            row.task = Some(cx.spawn(async move |this, cx| {
                let _permit = limit.acquire().await;
                let origin = session.target.origin.clone();
                if limits.deadline(&origin, cx.background_executor().now()).is_some() {
                    return;
                }
                let (checks, reviewers) = cx
                    .background_spawn(async move {
                        let reviewers = if authored {
                            Some(session.reviewers(number).await)
                        } else {
                            None
                        };
                        let checks = match sha {
                            Some(sha) if !matches!(&reviewers, Some(Err(error)) if matches!(error.downcast_ref(), Some(PullRequestError::RateLimited { .. }))) => session.checks(sha).await,
                            _ => Ok(None),
                        };
                        (checks, reviewers)
                    })
                    .await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        let now = cx.background_executor().now();
                        if let Some(deadline) = checks.as_ref().err().or_else(|| reviewers.as_ref()?.as_ref().err()).and_then(|error| limits.record(&origin, now, error)) {
                            this.page_error = Some("Rate limit reached. Refresh will retry automatically.".into());
                            this.schedule(deadline, cx);
                            cx.notify();
                            return;
                        }
                        if let State::Ready(rows) = &mut this.state
                            && let Some(row) = rows
                                .iter_mut()
                                .find(|row| row.summary.pull_request.number == number)
                        {
                            if sha.is_some() {
                                row.checks = checks.unwrap_or_else(|_| Some(("Checks unavailable".into(), ui::Color::Muted)));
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
        choice: Option<Choice>,
        cursor: Option<PageCursor>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.target.clone() else {
            return false;
        };
        let now = cx.background_executor().now();
        if let Some(deadline) = self.rate_limits.deadline(&target.origin, now) {
            if matches!(self.state, State::Ready(_)) {
                self.page_error =
                    Some("Rate limit reached. Refresh will retry automatically.".into());
            } else {
                self.state = State::RateLimited;
            }
            self.schedule(deadline, cx);
            cx.notify();
            return false;
        }
        self.page_error = None;
        self.timer = None;
        self.refresh_at = None;
        if !matches!(self.state, State::Ready(_)) || choice.is_some() {
            self.state = State::Loading;
            self.depth = 1;
        }
        let filter = PullRequestFilter {
            state: self.filter,
            ..Default::default()
        };
        let limit = self.limit.clone();
        let accounts = self.accounts.clone();
        let source = cx.entity_id();
        let append = cursor.is_some();
        let depth = if append { 1 } else { self.depth };
        let paged = self.next.is_some() || depth > 1;
        let limits = self.rate_limits.clone();
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let _permit = limit.acquire().await;
                if let Some(deadline) =
                    limits.deadline(&target.origin, cx.background_executor().now())
                {
                    return Err(PullRequestError::RateLimited {
                        host: target.origin.to_string(),
                        retry_after: Some(
                            deadline.saturating_duration_since(cx.background_executor().now()),
                        ),
                    }
                    .into());
                }
                let Some(session) = target.clone().connect(choice, accounts, source, cx).await?
                else {
                    return Ok(None);
                };
                // Search has a smaller quota. Only race it with refreshes of known multi-page lists.
                let author_filter = PullRequestFilter {
                    author: Some(session.login.clone()),
                    ..filter.clone()
                };
                let search = (!append && paged)
                    .then(|| limit.try_acquire_arc())
                    .flatten()
                    .map(|permit| {
                        let session = session.clone();
                        let filter = author_filter.clone();
                        cx.background_spawn(async move {
                            let _permit = permit;
                            session.list(&filter, None).await.log_err()
                        })
                    });
                cx.background_spawn(async move {
                    let mut page = session.list(&filter, cursor.as_ref()).await?;
                    let paged = page.next_page.is_some();
                    for _ in 1..depth {
                        let Some(next) = page.next_page.as_ref() else {
                            break;
                        };
                        let more = session.list(&filter, Some(next)).await?;
                        page.items.extend(more.items);
                        page.next_page = more.next_page;
                    }
                    if !append && paged {
                        let own = match search {
                            Some(search) => search.await,
                            None => session.list(&author_filter, None).await.log_err(),
                        };
                        if let Some(own) = own {
                            page.items.extend(own.items);
                        }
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
        if let Err(error) = &result {
            let limited = self.rate_limits.record(&target.origin, now, error);
            deadline = limited.unwrap_or(deadline);
            if (append || self.depth > 1 || limited.is_some())
                && matches!(self.state, State::Ready(_))
            {
                self.page_error = Some(error.to_string().into());
                self.schedule(deadline, cx);
                cx.notify();
                return;
            }
        }
        self.next = None;
        let previous = self.session.take();
        self.state = match result {
            Ok(None) => State::Disconnected,
            Ok(Some((session, page))) => {
                if append {
                    self.depth += 1;
                }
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
                Some(PullRequestError::RateLimited { .. }) => State::RateLimited,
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
