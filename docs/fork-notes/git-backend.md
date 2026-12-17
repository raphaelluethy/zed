# Git backend

## GB1: Hard reset, detached checkout and range diff

These operations run only in local repositories. The upstream server understands
only soft and mixed resets, so `ResetMode` and the `GitReset` RPC stay unchanged.
Checkout passes `--detach` even when the revision names a branch. Range diff
compares the two trees directly, without looking up their merge base. Unlike
Lathe, the fork rejects option-like revisions on both sides of the diff.

Range diffs allow up to 256 MiB of blob content across both sides. The reader
checks each size header before allocating the blob. If a blob would exceed the
limit, the whole comparison fails with `RangeDiffTooLarge`. Its `total_bytes`
includes that blob but excludes any later files. Single-commit diffs stay
uncapped.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` adds the `ForkGitOperations` supertrait and
  loads the real implementation and its tests. The fork shares the raw diff
  parser and binary detection but owns its `cat-file --batch` loop so it can
  enforce the byte limit before allocation and skip `cat-file` for blob-free diffs.
  When upstream changes `load_commit`, `load_commit_object` or `read_commit_blob`,
  check `load_range_files` in `repository/fork_operations.rs` and run
  `cargo test -p git range_diff_matches_load_commit` to compare both readers.
- `crates/fs/src/fake_git_repo.rs` loads the fake implementation for tests.
- `crates/project/src/git_store.rs` loads the local repository methods and
  their tests. Mutations use the existing job queue and request a status scan.
  Range diffs share the object read limit with single-commit diffs and decode
  file contents on a background thread.

GB1 fixes no upstream bug.

## GB2a: Merge, cherry-pick, revert and conflict resolution

Local mutations run in the repository job queue with the project environment.
They request a status scan even on failure. Git runs without an editor, and the
backend rejects option-like revisions, including later entries in a commit list.
Reverting a merge commit would require a mainline parent, which this API does
not accept. Remote repositories reject the new operations and report no active
operation. The RPCs stay unchanged.

`Stopped` means Git reached a new stop, including an empty cherry-pick or a
successful interactive rebase step that reached another `edit`. Continue
rejects unresolved conflicts. If Continue fails on the same `CHERRY_PICK_HEAD`,
the caller gets Git's diagnostic. A commit hook can fail and leave a marker
behind, so the backend checks the index before treating a failed command as a
conflict. A merge has no step to skip.

The background snapshot checks the worktree's own Git directory. It checks
`rebase-merge` and `rebase-apply/rebasing` first, then `MERGE_HEAD`,
`CHERRY_PICK_HEAD` and `REVERT_HEAD`. The `rebasing` marker distinguishes
`git rebase --apply` from `git am` even during cleanup. The snapshot reuses Git
events and merge-head lookup. Two consecutive `edit` stops can both have clean
worktrees, so a change in the stopped commit also emits `StatusesChanged`.

**Known gap:** Using the panel's Commit button or `git commit` instead of
Continue during a multi-commit cherry-pick or revert can leave only
`sequencer/todo`. The snapshot does not read that file, so it shows no
operation. Git's error on a subsequent sequence may be the only indication
that commits remain. Run `git cherry-pick --continue` or `git revert --continue`
in a terminal to finish.

Callers such as MC2 must load stages on demand when the user selects a file.
Never preload stages for every conflicted file. `load_conflict_stages` reads
literal index paths and skips submodule stages.
Only trusted repositories run Git's checkout filters. In untrusted repositories
the reader returns raw blobs without line ending or encoding conversion. LFS
pointers stay as pointers because Git skips smudge filters.

The reader shares the object read limiter with range diffs. It checks the
stored size before starting a filter and caps the combined output at 32 MiB
per path. `ConflictStagesTooLarge` identifies the path and limit. The reader
retains only the first 64 KiB of each filter's diagnostic output.

Whole-file resolution needs only index metadata, so it also works for
oversized and binary files. Ours means index stage 2 and
theirs means stage 3, even during a rebase. Choosing a missing side stages a
deletion. The backend refuses stale resolutions and submodule conflicts.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` re-exports the fork's operation and conflict
  types alongside `ForkGitOperations`.
- `crates/fs/src/fake_git_repo.rs` gives `FakeGitRepositoryState` one defaulted
  field for simulated operations and conflict stages.
- `crates/project/src/git_store.rs` adds `operation` and `operation_head` to
  `MergeDetails` and includes their changes in the existing change flag. If
  `revparse_batch` changes order, update the corresponding head selection in
  `git_store/fork_operations.rs`.

GB2a fixes no upstream bug.

## GB2b: Rebase

`rebase(target)` replays the current branch. `rebase_branch(target, source)`
switches to `source` and rebases it in one Git command. Both use GB2a's local
job queue, operation state and conflict handling. Remote repositories reject
all four rebase methods without queuing jobs.

`rebase_plan(upstream)` resolves the two tips and the checked-out ref, then
reads `upstream..HEAD` with `rev-list --reverse --topo-order`. It includes
merge commits so callers can warn about them. Plans over 10,000 commits or
16 MiB of Git output return `RebasePlanTooLarge` instead of a partial list.

`rebase_interactive` refuses to flatten merges. Pass the original plan and a
separate list of `(Oid, RebaseAction)` pairs in replay order. Every commit must
appear once, including explicit drops. Reword messages can use up to 1 MiB each
and 8 MiB total. The queued job validates the actions before starting Git or
writing files. One `rev-parse` checks HEAD, the upstream ID and the checked-out
ref against the plan. The job pins the upstream by ID and sets
`rebase.missingCommitsCheck=error` so Git also checks the replacement todo.
If the start fails, the job aborts only when its sequence editor marked this
run, `rebase-merge/onto` matches the planned upstream and Git has no `done`
file. It refuses to start when either rebase directory already exists. If the
abort fails, Zed warns the user to retry Abort and keeps both Git errors.
Continue and Skip set the same missing-commit check so Git refuses a rejected todo
after a failed or cancelled abort. Git checks the `rebase-merge/dropped`
marker, so a terminal rebase that already accepted omissions can still resume.

If a user removes a commit with `git rebase --edit-todo` in a terminal during
a conflict and has `rebase.missingCommitsCheck=error` set, Skip can report
`Stopped` instead of Git's missing-commits message. Git keeps the commit.

The sequence editor copies the todo from a quoted environment variable. A
reword reads the message from `<worktree git dir>/zed-rebase/<run>/<commit ID>`.
Two `exec` steps compare HEAD before and after the pick so an empty or skipped
pick cannot amend its predecessor. GB2a's Continue, Skip and Abort keep those
files through stops and remove them when the rebase ends. If a terminal finishes
the rebase, the next rebase started here clears leftover files.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` loads the rebase implementation and tests and
  re-exports the types. `ForkRebase` extends the existing supertrait chain in
  `repository/fork_operations.rs` without changing `GitRepository`.
- `crates/fs/src/fake_git_repo.rs` loads the fake rebase implementation.
- `crates/project/src/git_store.rs` loads the local methods and queue tests.
  No snapshot or RPC changes are needed.

GB2b fixes no upstream bug.
