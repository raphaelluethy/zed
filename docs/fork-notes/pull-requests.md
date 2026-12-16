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
fallback. The client refuses redirects and cross-origin pagination links.
For a nonstandard scheme or port, configure the provider's base URL explicitly.
Upstream `Github::from_remote_url` infers only the hostname and assumes HTTPS.

Each collection returns one page per call. Pass `next_page` back with the same
request and the current account's token. Checks load one page each of check
runs and commit statuses concurrently, then resume only unfinished lists.
Author and review-request filters use [GitHub search](https://docs.github.com/en/rest/search/search#about-search),
which has a separate rate limit, caps results at 1,000 and omits the head SHA.
Unfiltered lists use the repository endpoint. No read needs a new RPC.
