# Pull requests

## PR1: Read pull requests from GitHub

The existing provider registry exposes an optional `PullRequestHost`. The
capability does no work at startup. Callers run reads on a background executor
with their HTTP client and an optional personal access token. They request the
viewer login explicitly. The provider stores neither credentials nor logins.

Upstream files to check during a sync:

- `crates/git/src/git.rs` exports the host-neutral `pull_requests` module.
- `crates/git/src/hosting_provider.rs` adds `pull_requests()`, which returns
  `None` unless a provider opts in.
- `crates/git_hosting_providers/src/providers.rs` loads `github_pull_requests`.
- `crates/git_hosting_providers/src/providers/github.rs` returns `Some(self)`
  from the new hook. The existing avatar and permalink methods stay unchanged.

The upstream avatar client builds `api.{host}`, uses `GITHUB_TOKEN` for any
host and follows redirects. The separate pull request client preserves the
enterprise origin and uses `/api/v3/`. Only public GitHub gets the environment
fallback. The client requires HTTPS except on `localhost`, `127.0.0.1` and
`::1`. For a custom port, configure the provider's base URL explicitly.
Upstream `Github::from_remote_url` infers only the hostname and assumes HTTPS.

To support renamed private repositories, the client sends authorization on up
to three redirects within the same API origin and path. It rejects redirects
and pagination links outside that boundary. Each request, including each
redirect hop, has a 30-second timeout. The client skips bodies for errors it
can identify from the status and headers. It limits other error bodies to
64 KiB and successful responses to 16 MiB.

Each collection returns one page per call. Pass `next_page` back with the same
request and the current account's token. Checks load one page each of check
runs and commit statuses concurrently, then resume only unfinished lists.
Author and review-request filters use [GitHub search](https://docs.github.com/en/rest/search/search#about-search),
which has a separate rate limit, caps results at 1,000 and omits the head SHA.
Unfiltered lists use the repository endpoint. No read needs a new RPC.

## PR2a: Pull Request Panel

`pr_ui` registers an empty dock panel. A restored dock can select a panel while
closed, so the panel checks visibility after the dock finishes updating. Only
then does it subscribe to Git changes, resolve the active repository's default
remote and load credentials. It uses the same snapshot for local and remote
projects. The client makes all HTTP requests. On SSH projects, upstream's
`apply_remote_update` emits no event when only the remote URL changes. The
panel picks up the new URL on the next refresh or Git event.

Connect validates a personal access token with one `/user` request. The scoped
key-value store maps the provider origin to the active login. The credentials
provider stores the token under that origin and login. The panel never requests
an environment token. One list call supplies all rows, including draft status.
Reopening the panel on the same repository reuses the last page for five
minutes. Hiding the panel cancels requests and timers. Rate limits survive
hiding and switching repositories. The loader remembers up to 16 origins and
bounds the retry delay to 30 seconds through one hour.

Upstream files to check during a sync:

- `Cargo.toml` and `Cargo.lock` add the `pr_ui` workspace crate.
- `crates/zed/Cargo.toml` links it. `crates/zed/src/zed.rs` registers the panel
  and includes its action namespace in the test.
- `crates/settings_content/src/settings_content.rs` adds `pull_request_panel`
  to the settings schema and deserializer using `PanelSettingsContent`.
- `crates/settings/src/vscode_import.rs` leaves this field unset on import.
- `assets/settings/default.json` sets the dock, width and status bar button.
  At 360 px the panel matches the Git Panel and fits more of each title.
- `crates/settings_ui/src/page_data.rs` includes the panel settings section
  defined in `crates/settings_ui/src/page_data/pull_request_panel.rs`.
- `crates/git_hosting_providers/src/providers/github_pull_requests.rs` shares
  PR1's instance URL validation with the panel so it checks the host before
  offering Connect or looking up credentials.
- `docs/src/git.md` explains connection and refresh behavior.

No upstream bug fix or protocol change was needed.

## PR2b: Repository sections

Each repository has its own loader, state filter, page cursor and list. The
panel shares four request slots across sections. Rows load checks when the
list renders them. Hiding the panel cancels those reads too. Upstream changes:
`Cargo.lock` records the shared semaphore dependency and `docs/src/git.md`
describes the controls.

## PR3a: Review tab

The view loads the file list and compares one selected file at a time with
Zed's `BufferDiff`. GitHub's compare endpoint supplies the merge base. Each
tab caches up to 16 blobs by SHA and 64 path lookups. The view owns the tasks
so closing the tab cancels downloads. `crates/git_hosting_providers/Cargo.toml`
adds the workspace base64 decoder for file contents. `Cargo.lock` records
the dependencies and `docs/src/git.md` describes the tab.

## PR3b: Review threads

The view groups inline comments by thread, adds files that only have comments
and places editor blocks below the corresponding base or head lines. File-level
and outdated threads appear together under “Outside this file’s diff” at the
end, even if the file no longer loads. No upstream hooks changed.

## PR4: Submit a review

The review tab sends a single action on explicit submission. GitHub receives
the displayed head SHA for new comments and verdicts. Retract looks up the
signed-in user's latest active verdict and requests dismissal. Writes never
follow redirects. `docs/src/git.md` describes the controls and permissions.

## PR5: Author actions and reviewers

The tab confirms every change before sending it. Merge and squash use the
reviewed head SHA. Only draft changes use GitHub GraphQL. The reviewer picker
adds requests without removing existing reviewers. `crates/picker/src/picker.rs`
lets delegates opt into checkboxes and plain-click toggling (+9/−2 production
lines, +14 test lines). Other pickers keep
their existing click behavior. `Cargo.lock` records the picker dependency and
`docs/src/git.md` describes the actions.

## PR6: Your pull requests

Each section puts the signed-in author's rows first. When the repository has
more pages, the loader also queries by author. On later refreshes the two
requests run in parallel when a slot is free. GitHub Search omits the head
SHA, so rows from Search alone have no checks chip. Visible rows load reviewers
through the same four slots as checks. A refresh reuses up to 100 summaries
for the same login, pull request number and `updated_at`. No upstream hooks
changed.

## PR7: GitLab merge requests

`crates/git_hosting_providers/src/providers.rs` loads `gitlab_pull_requests`.
`crates/git_hosting_providers/src/providers/gitlab.rs` opts into the pull request
hook (+4 lines). GitLab uses the same response limits and timeouts as GitHub, rejects all
redirects and never reads `GITHUB_TOKEN`. The panel uses registered providers
first, then infers self-hosted instances from hostnames containing `gitlab`.
Configure a provider for other hostnames or custom ports. Nested namespaces
form one encoded project ID. `docs/src/git.md` explains how GitLab approvals
and notes differ from GitHub reviews.

## PR8: Workspace accounts

The panel lists logins by origin in the scoped key-value store. A single PR2a
login remains the default for workspaces without a selection. Saved workspaces
bind each origin to a login by workspace database ID. Temporary workspaces
keep the selection in memory. The panel caches up to 32 origins. Tokens stay
in the credentials provider under the same origin and login keys as before.
`docs/src/git.md` describes the account menu and the effect on open tabs.
