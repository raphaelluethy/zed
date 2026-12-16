# Git explorer and panel

## GE1: Stash selected files

**Stash Selected Files** appears in the Changes context menu for marked rows in
a writable working tree. The action expands marked folders and deduplicates file
paths before opening the stash message prompt. It refuses to stash if the active
repository changes while the prompt is open.

Upstream files to check during a sync:

- `crates/git_ui/src/git_panel.rs` connects the menu and action to the existing
  stash modal. `StashKind::Selected` owns the repository ID and paths, so the
  modal can move them into the existing job on confirmation or drop them on
  dismissal. The panel's test module also loads the selection tests.
- `crates/fs/src/fake_git_repo.rs` records paths and messages for tests. Upstream's
  test backend leaves `stash_paths` unimplemented.
- `docs/src/git.md` describes the menu entry and Git's path and staging behavior.

The existing `Repository::stash_entries` uses the same `Stash` RPC on remote
projects. Git includes selected untracked files and both staged and unstaged
changes to a selected file. Git leaves unrelated staged changes in place but also
copies them into the stash snapshot.

Git refuses to stash while any file has unresolved merge conflicts, even outside
the selection. The action checks the cached conflict count before prompting.

Upstream passes paths to `git stash push` as pathspecs, so a filename such as
`[ab].txt` can also match `a.txt`. GE1 refuses the whole selection if a path
starts with `:` or contains `*`, `?`, `[` or a backslash. Check both local and
upstream remote backends for literal path handling before removing this guard.
