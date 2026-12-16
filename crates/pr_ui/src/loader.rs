use std::{collections::VecDeque, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use git::{
    GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote, parse_git_remote_url,
    pull_requests::{PullRequestError, PullRequestFilter, PullRequestState, PullRequestSummary},
};
use git_hosting_providers::{Github, Gitlab};
use gpui::{App, AppContext, AsyncApp, Context, Entity, Instant, SharedString, Subscription, Task};
use project::git_store::{GitStore, GitStoreEvent};
use settings::SettingsStore;
use zeroize::Zeroizing;

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const MAX_RATE_LIMITS: usize = 16;
const ACCOUNTS: &str = "pull_request_panel.accounts";

pub(super) struct Target {
    provider: Arc<dyn GitHostingProvider + Send + Sync>,
    remote: ParsedGitRemote,
    pub origin: SharedString,
    pub label: SharedString,
}

impl Target {
    fn resolve(url: &str, cx: &App) -> Option<Self> {
        let (provider, remote) = parse_git_remote_url(GitHostingProviderRegistry::global(cx), url)
            .or_else(|| {
                // Remote projects don't register inferred enterprise providers on the client.
                if Gitlab::from_remote_url(url).is_ok() {
                    return None;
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

    async fn load(
        self: Arc<Self>,
        new_token: Option<Zeroizing<String>>,
        cx: &mut AsyncApp,
    ) -> Result<State> {
        let (credentials, database, client) = cx.update(|cx| {
            (
                zed_credentials_provider::global(cx),
                KeyValueStore::global(cx),
                cx.http_client(),
            )
        });
        let token = if let Some(token) = new_token {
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
            token
        } else {
            let origin = self.origin.clone();
            let Some(login) = cx
                .background_spawn(async move { database.scoped(ACCOUNTS).read(&origin) })
                .await
                .context("Could not read the account login")?
            else {
                return Ok(State::Disconnected);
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
                return Ok(State::Disconnected);
            };
            let token = Zeroizing::new(String::from_utf8(token)?);
            if token.trim().is_empty() {
                return Ok(State::Disconnected);
            }
            token
        };

        cx.background_spawn(async move {
            let page = self
                .provider
                .pull_requests()
                .context("Unsupported host")?
                .list_pull_requests(
                    &self.remote,
                    &PullRequestFilter::default(),
                    None,
                    Some(&token),
                    client.as_ref(),
                )
                .await?;
            Ok(State::Ready(
                page.items.into_iter().map(Row::from).collect(),
            ))
        })
        .await
    }
}

pub(super) struct Row {
    pub title: SharedString,
    pub metadata: SharedString,
    pub draft: bool,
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
            title: summary.title,
            metadata: format!("#{} · {author} · {state}", summary.pull_request.number).into(),
            draft: summary.draft,
        }
    }
}

pub(super) enum State {
    NoRepository,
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
    store: Entity<GitStore>,
    subscriptions: Vec<Subscription>,
    repository_subscription: Option<Subscription>,
    remote_url: Option<String>,
    pub target: Option<Arc<Target>>,
    pub state: State,
    request: Option<Task<()>>,
    timer: Option<Task<()>>,
    refresh_at: Option<Instant>,
    rate_limits: VecDeque<(SharedString, Instant)>,
}

impl Loader {
    pub fn new(store: Entity<GitStore>) -> Self {
        Self {
            store,
            subscriptions: Vec::new(),
            repository_subscription: None,
            remote_url: None,
            target: None,
            state: State::NoRepository,
            request: None,
            timer: None,
            refresh_at: None,
            rate_limits: VecDeque::new(),
        }
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            self.subscriptions.clear();
            self.repository_subscription = None;
            self.remote_url = None;
            self.timer = None;
            self.request = None;
        } else if self.subscriptions.is_empty() {
            self.subscriptions
                .push(cx.subscribe(&self.store, |this, _, event, cx| match event {
                    GitStoreEvent::ActiveRepositoryChanged(_) => this.watch_repository(cx),
                    GitStoreEvent::RepositoryUpdated(_, _, true) => this.check_remote(cx),
                    _ => {}
                }));
            self.subscriptions
                .push(cx.observe_global::<SettingsStore>(|this, cx| this.sync_repository(cx)));
            self.watch_repository(cx);
        }
    }

    fn watch_repository(&mut self, cx: &mut Context<Self>) {
        // A local scan that changes only the remote URL emits no RepositoryEvent.
        self.repository_subscription = self
            .store
            .read(cx)
            .active_repository()
            .map(|repository| cx.observe(&repository, |this, _, cx| this.check_remote(cx)));
        self.sync_repository(cx);
    }

    fn check_remote(&mut self, cx: &mut Context<Self>) {
        if let Some(repository) = self.store.read(cx).active_repository() {
            let repository = repository.read(cx);
            let remote = repository
                .remote_upstream_url
                .as_ref()
                .or(repository.remote_origin_url.as_ref());
            if remote != self.remote_url.as_ref() {
                self.sync_repository(cx);
            }
        }
    }

    fn sync_repository(&mut self, cx: &mut Context<Self>) {
        let repository = self.store.read(cx).active_repository();
        self.remote_url = repository
            .as_ref()
            .and_then(|repository| repository.read(cx).default_remote_url());
        let target = self
            .remote_url
            .as_deref()
            .and_then(|url| Target::resolve(url, cx));
        let Some(target) = target else {
            self.request = None;
            self.timer = None;
            self.refresh_at = None;
            self.target = None;
            self.state = if repository.is_some() {
                State::Unsupported
            } else {
                State::NoRepository
            };
            cx.notify();
            return;
        };
        if self.target.as_ref().is_none_or(|current| {
            current.remote != target.remote || current.origin != target.origin
        }) {
            self.request = None;
            self.timer = None;
            self.refresh_at = None;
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
                self.start_request(None, cx);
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
            self.start_request(Some(token), cx)
        } else {
            self.request.is_none() && self.start_request(None, cx)
        }
    }

    fn start_request(&mut self, token: Option<Zeroizing<String>>, cx: &mut Context<Self>) -> bool {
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
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = target.clone().load(token, cx).await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.finish(&target, result, cx));
            }
        }));
        cx.notify();
        true
    }

    fn finish(&mut self, target: &Target, result: Result<State>, cx: &mut Context<Self>) {
        self.request = None;
        let now = cx.background_executor().now();
        let mut deadline = now + REFRESH_INTERVAL;
        self.state = match result {
            Ok(state) => state,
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
