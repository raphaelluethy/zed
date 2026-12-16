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
