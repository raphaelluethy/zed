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
