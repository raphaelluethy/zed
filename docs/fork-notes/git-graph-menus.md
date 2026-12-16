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
- `crates/git_ui/src/commit_context_menu.rs` carries the pair in the menu
  data and calls the comparison builder after View Diff.
- `crates/git_ui/src/git_panel.rs` and its menu test in `crates/git_ui/src/git_ui.rs`
  pass no pair. Only the graph shows Compare Commits.
- `crates/git_ui/src/commit_view.rs` delegates the header and tab text to
  `commit_view/compare_commits.rs`. A comparison leaves the single-commit SHA
  empty so History highlights neither commit. `CommitViewToolbar` hides Show
  in Git Graph and the provider link. Open File at Head uses the file path,
  not the SHA. The comparison starts with an empty diff, replaces the tab's
  load task before it runs and reuses
  `append_commit_file` for each changed file. Splits inherit the current diff
  style and load independently so swapping one side cannot change the other.
  In the test module, `init_test` and `open_test_commit_view` are
  `pub(super)` so the comparison tests can exercise the size limit and
  cancellation without allocating large blobs.
- `crates/git_ui/Cargo.toml` and `Cargo.lock` add `git_hosting_providers` as
  a test dependency to check the toolbar with the GitHub provider.
- `docs/src/git.md` describes the gestures and comparison direction.

GM1 fixes no upstream bug.
