# Git explorer and panel

## GE1: Stash selected files

**Stash Selected Files** appears in the Changes context menu for marked rows in
a writable working tree. The action expands marked folders and deduplicates file
paths before opening the stash message prompt. It refuses to stash if the active
repository changes while the prompt is open.

Upstream files to check during a sync:

- `crates/git_ui/src/git_panel.rs` connects the menu and action to the existing
  stash modal. The panel holds the repository ID and paths so the modal stays
  unchanged. Each selected stash replaces the pending selection. Confirming any
  stash takes it, but only `StashKind::Selected` uses it. The panel's test module
  also loads the selection tests.
- `crates/fs/src/fake_git_repo.rs` records paths and messages for tests. Upstream's
  test backend leaves `stash_paths` unimplemented.
- `docs/src/git.md` describes the menu entry and Git's path and staging behavior.

The existing `Repository::stash_entries` uses the same `Stash` RPC on remote
projects. Git includes selected untracked files and both staged and unstaged
changes to a selected file. Git leaves unrelated staged changes in place but also
copies them into the stash snapshot. If you edit or discard those changes or
switch branches, applying or popping the stash can restore them or cause conflicts
in files outside the selection.

Like **Stash All**, `stash_paths` passes paths as command-line arguments, so a
large selection can exceed the operating system's command-line length limit.
We leave that limit to upstream so both actions use the same Git backend locally
and remotely.

Git refuses to stash while any file has unresolved merge conflicts, even outside
the selection. The action checks the cached conflict count before prompting and
again on confirmation. It drops paths that no longer have changes or that Git
now ignores. It never adds new paths or sends an empty selection to Git.

As with upstream's `stash_all`, the working tree can change between the cached
status check and the Git job. If a selected untracked file disappears in that
interval, Git can create a stash, report a path error and leave the tree dirty.

Upstream passes paths to `git stash push` as pathspecs, so a filename such as
`[ab].txt` can also match `a.txt`. GE1 refuses the whole selection if a path
starts with `:` or contains `*`, `?`, `[` or a backslash. This includes Next.js
paths such as `pages/[id].tsx` until upstream's `stash_paths` passes paths
literally on both local and remote repositories.

## GE2: Git Explorer tab {#ge2-git-explorer}

Explorer builds its tree from the active repository's branch list, linked
worktrees and stash entries. It waits for the first visit to create the view.
While another tab is active or the dock is closed, repository updates only mark
the tree dirty. The next render picks up the latest snapshot. The filter searches
full names independently of folder expansion.

Explorer splits remote refs at the first slash after `refs/remotes/`, just as
`Branch::remote_name` does. If a remote name contains `/`, Explorer displays
the remaining parts of that name as folders under the first part.

Upstream files to check during a sync:

- `crates/git_ui/src/git_panel.rs` adds the tab, action, focus routing, dock
  visibility hook and test module. History must test for its own tab explicitly.
  Branch mode still belongs to Changes.
  Check `GitPanel::render` for new Changes-row actions and add them to Explorer's swallow list.
- `crates/git_ui/src/git_graph.rs` lets Explorer reveal a commit without moving
  focus, including when the selected commit has scrolled out of view. Existing
  callers keep the original focus behavior.
- `docs/src/git.md` describes the indicators, navigation and filter.

The view reuses the worktree picker's `SwitchWorktree` action and the stash
picker's `CommitView`. Guests can browse the replicated snapshot but cannot
switch worktrees. Explorer makes no separate Git requests.

## GE3: Repositories {#ge3-repositories}

- `crates/git_ui/src/git_panel.rs` registers the batch actions, forwards store
  events and shows a collapsed section above the tabs for projects with at
  least two repositories. Both actions share the panel's remote operation guard.
- `crates/fs/src/fake_git_repo.rs` (+16/−3) lets a test request credentials
  during a fetch. With no prompt set, the fake fetch succeeds as before.
- `docs/src/git.md` explains list order, cancellation and failure reporting.

## GE4: Inline hunks {#ge4-inline-hunks}

The trailing chevron keeps filenames aligned and leaves file icons visible.
While scrolling Changes, the median frame took 3.4225 ms before GE3–7,
3.8380 ms with a chevron on every file (+12.14%), 3.5505 ms with a chevron
in the icon slot on hover or selection (+3.74%) and 3.4886 ms with the same
control on the right (+1.93%). The headless GPUI test used 512 changed files
and 10,000 branches in `release-fast` on Linux. Each median covers 16
interleaved runs of 200 draws after 20 warmup frames.

- `crates/git_ui/src/git_panel.rs` adds a nonselectable hunk row to the existing
  list, projects it below its file in flat and tree views, and delegates the
  toggle and row rendering to `inline_hunks.rs`. The list maps the pointer to
  one visible row so only hovered and selected files build a toggle. A status
  refresh cancels pending loads. Loaded rows stay open until their buffer or
  diff changes, their file leaves the section, or the user leaves Changes.
  Opening a ninth expansion evicts the oldest. Each shows up to 200 hunks
  across both diffs and a count of any remaining hunks.
- `assets/keymaps/default-linux.json`, `assets/keymaps/default-macos.json` and
  `assets/keymaps/default-windows.json` bind `git_panel::ToggleHunks` to Alt-H
  only in `GitPanel && ChangesList`. Option-H can type `˙` on macOS, so keep
  the binding out of text inputs. Left and Right still navigate the list.
- `crates/git_ui/src/solo_diff_view.rs` exposes `buffer_diff_for_diff_base`
  within the crate so both views use the same HEAD-to-index and
  index-to-worktree diffs. The panel uses the project's hunk actions.
- `docs/src/git.md` explains how to stage and unstage one line range.

## GE5: Branch status {#ge5-branch-status}

`crates/git_ui/src/git_panel.rs` registers the status item when it creates the
panel and loads the tests. The item reads the active branch and pending
operation during rendering. It uses the same remote button as the panel, with
its own menu handle so the two popovers open independently. `docs/src/git.md`
explains the counts and actions.

## GE6: Git Activity {#ge6-git-activity}

The fork registers `git_panel::ToggleActivityFocus` in upstream's `git_panel`
namespace. Check for a name collision if upstream adds an action with that name.

- `crates/project/src/git_store.rs` exposes `Repository::active_jobs()` as a
  borrowed iterator without changing `current_job`.
- `crates/git_ui/src/git_panel.rs` registers the panel and its tests. The panel
  observes repositories while visible because job updates notify the repository
  without emitting `JobsUpdated`. Its one-second timer stops when the list is
  empty or the panel is hidden.
- `crates/settings_content/src/settings_content.rs` registers the separate
  `git_activity_panel` settings and includes them in deserialization. The dock
  observes settings changes to move the panel.
- `crates/settings/src/vscode_import.rs` leaves these settings at their defaults
  when importing a VS Code configuration.
- `docs/src/git.md` describes the panel, dock and initial size.

## GE7: Explorer context menus {#ge7-explorer-context-menus}

Explorer builds the menu on right-click. It passes the exact local or remote
branch to `GitMenu::branch_entries` in `branch_context_menu.rs`, dispatches the
worktree picker's actions and uses the existing stash operations. It looks up
the stash by object ID again after confirmation because new stashes change the
indices. Guests can copy names, paths and messages and view stash diffs.

The only upstream files touched are `docs/src/git.md` for the menu actions
and `README.md` for the Git Panel credits. All Rust changes are in Explorer.
