# Git operations

## GO3: Undo a recorded operation

Use `git_ui::undo::run_recorded` for fork menu commands and handle the returned
task's error or `OperationOutcome`. The helper shows one Undo toast, even when
another view later continues a stopped operation. `git: undo` uses the active
repository. A toast targets its original repository and refuses to undo a newer
operation. Upstream commands do not create entries.

`Repository::run_recorded` reads HEAD before and after the command in one
local Git job. The log holds at most 50 entries and lives only as long as the
repository. A stop keeps the original tip until Continue or Skip finishes.
Abort drops the pending entry. If Git finishes outside the fork's job queue,
the next undo discards the pending entry rather than guessing which commit
finished the operation. A failed undo keeps the entry for retry.

Undo checks the checked-out ref and commit, then uses `update-ref` with the
expected old commit. Soft undo stops there. Mixed undo checks for staged
changes and restores only the index. Hard undo requires clean tracked files
and restores both the index and files. Git's two-tree `read-tree -m` refuses
to overwrite untracked files or conflicting edits made after the check.
Unrelated untracked files stay in place. A second `reset` would move the ref
again without comparing it. If `read-tree` fails, the job uses the reverse
compare-and-swap to roll back the ref. Undo cannot recover uncommitted edits
discarded by the original hard reset.

Undoing a detached checkout verifies the original branch still points to the
recorded commit. It uses `change_branch` without force to reattach. If another
worktree now uses that branch, undo restores the detached checkout for retry.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` loads the fork's undo backend and its tests
  and exports the trait, HEAD identity and restore modes. The fork keeps hard
  reset separate from the two modes supported by the upstream RPC.
- `crates/fs/src/fake_git_repo.rs` loads the fake undo backend.
- `crates/project/src/git_store.rs` loads the job and test modules and gives
  each `Repository` a lazy log. The fork's GB2a Continue, Skip and Abort jobs
  update pending entries without adding work to snapshot scans.
- `crates/git_ui/src/git_ui.rs` loads the helper and registers `git: undo` on
  each workspace through the existing observer.

Remote projects reject recording and undo. The upstream ref edit RPC cannot
compare a branch with its expected old commit. GO3 leaves that RPC unchanged.
