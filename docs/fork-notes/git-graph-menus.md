# Git graph and menus

## GM1: Mark and compare commits

The graph keeps marks separate from the commit shown in the details panel.
Lathe stores row numbers, so marks drift when HEAD moves. The fork stores
commit IDs and drops missing IDs only after the graph finishes loading. It
clears all marks on a repository switch or a plain click.

Compare Commits uses the older commit as the base, regardless of click order.
When neither commit is an ancestor of the other, graph row order determines
the base. [GB1](./git-backend.md) compares the two trees directly.
Remote repositories keep View Diff but cannot load a comparison. Swap cancels
the current load, clears both editor sides and reloads in the same tab.

Upstream files to check during a sync:

- `crates/git_ui/src/git_graph.rs` routes clicks and reloads to `git_graph/marks.rs`,
  highlights the refs, graph and table columns, and passes the selected pair
  to the commit menu. Its test module loads the graph interaction tests.
- `crates/git_ui/src/commit_context_menu.rs` carries the pair on the graph
  menu source and calls the comparison builder after View Diff. Only the
  graph shows Compare Commits.
- `crates/git_ui/src/commit_view.rs` delegates the header and tab text to
  `commit_view/compare_commits.rs`. A comparison leaves the single-commit SHA
  empty so History highlights neither commit. `CommitViewToolbar` hides Show
  in Git Graph and the provider link. Open File at Head uses the file path,
  not the SHA. The comparison starts with an empty diff, replaces the tab's
  load task before it runs and reuses `append_commit_file` for each changed
  file. `clone_on_split` copies the comparison and gives the new editor and
  view the same independent multibuffer so Swap only changes that pane.
  Splits preserve the style and share the file buffers and diffs. A split
  starts a new load only if the original comparison is still loading.
  In the test module, `init_test` and `open_test_commit_view` are
  `pub(super)` so the comparison tests can exercise the size limit and
  cancellation without allocating large blobs.
- `docs/src/git.md` describes the gestures and comparison direction.

GM1 fixes no upstream bug.

## GM2: Branch actions

Right-click a branch or open its submenu under `+N`. Check Out Branch uses
Zed's tracking checkout for remote branches. Only the current branch offers
Rename. Branch from Here creates a ref without switching branches. Local
repositories check the literal ref with `git check-ref-format`. Remote projects
use the host's create-only ref edit, so the client doesn't need Git installed.

Merge, rebase and delete require a local project. Before deleting a local
branch, Zed checks that no worktree uses it and its upstream (or HEAD if the
upstream is missing) contains its tip. Git checks the expected tip again when
deleting the ref. Deleting a remote-tracking branch never pushes to the remote.
Undo recreates the deleted ref at its recorded commit if the name is still
free. For local branches it also restores tracking and other local branch
settings using [Git Flow's rollback](./git-operations.md), without switching
branches. Git deletes the reflog, so Undo cannot restore it. The branch picker
keeps its own delete command.

Upstream files to check during a sync:

- `crates/git_ui/src/git_ui.rs` registers `branch_context_menu`.
- `crates/git_ui/src/git_graph.rs` passes the repository and commit to the
  shared menu for both visible and hidden refs and loads the menu tests.
- `crates/project/src/git_store.rs` registers `fork_branches` for branch
  creation and the `BranchListChanged` event.
- `docs/src/git.md` explains branch actions and what Undo restores.

GM2 fixes no upstream bug.

## GM3: Branch or check out a commit

`crates/git_ui/src/commit_context_menu.rs` calls the fork builder before
Custom Commands in the Git Graph and Git Panel. Branch from Here uses GM2's
create-only prompt, including on remote projects. Check Out Commit (Detached)
records the previous HEAD for Undo and requires a local repository. The
existing Copy SHA still copies the full commit ID. This is the only upstream
file GM3 touches. GM3 fixes no upstream bug.

## GM4: Change history from the commit menu

The menu names the checked-out branch, or HEAD for a detached checkout.
Cherry-pick, revert, rebase, soft, mixed and hard reset, and drop all use
the local undo log. Hard reset and drop ask for confirmation. Undo moves
the branch back but cannot recover uncommitted edits lost to a hard reset.

Lathe can rewrite a branch when the selected commit is outside its history.
The fork builds a complete rebase plan starting at the commit's parent.
The selected commit must be first, and the rebase backend rejects merges.
Root commits have no parent. The plan drops only the selected commit and
picks every later one. A stopped rebase keeps its undo record until it
finishes or the user aborts it.

Upstream files to check during a sync:

- `crates/git_ui/src/commit_context_menu.rs` declares the `operations`
  module. The menu reuses GM3's builder and repository snapshot.
- `docs/src/git.md` explains the commit menu, reset modes and limits on Undo.
- `README.md` lists the branch and commit menus under Inspired by Lathe.

GM4 fixes no upstream bug.
