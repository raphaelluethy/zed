# Git operations

## GO3: Undo a recorded operation

GM2 through GM4 wire the fork's menus to `git_ui::undo::run_recorded`.
Until those slices land, `git: undo` has nothing to undo. Upstream commands do
not create entries. The helper shows one Undo toast, even when another view
later continues a stopped operation. `git: undo` uses the active repository.
A toast targets its original repository and refuses to undo a newer operation.

`Repository::run_recorded` reads HEAD before and after the command in one
local Git job. The log holds at most 50 entries and lives only as long as the
repository. A stop keeps the original tip until Continue or Skip finishes.
Abort drops the pending entry. If Git finishes outside the fork's job queue,
the next undo or recorded command reports that and discards the pending entry.
A failed undo keeps the entry for retry.

A failed pick or revert keeps one entry while Git's sequencer is active,
even if the first commit failed. If Git could not apply a commit, Continue
refuses to drop it. Skip explicitly drops that commit and updates the entry.
If you commit a resolution manually and then use Continue, undo returns to
your manual commit. You can no longer undo earlier picks in that sequence
through Zed. If `git reset --merge` clears the conflict without moving HEAD,
Skip keeps one undo entry for the entire sequence.

Abort in Zed removes the entry. An external `--quit` keeps only
applied changes, and an external abort after partial progress fails the
expected-tip check. Errors never trigger a success toast.

Undo checks HEAD before and after `update-ref` compares and swaps the tip.
This narrows the window for a concurrent checkout but cannot close it.
Soft undo stops there. Mixed undo checks for staged changes and restores only
the index. Hard undo requires clean tracked files and restores both the index
and files. Undo checks added paths and their parents before moving the ref
and again before `read-tree -m -u`. Undo forces `diff-tree` to include
submodules even when Git config sets `diff.ignoreSubmodules` or a submodule
sets `ignore = all` in `.gitmodules` or `.git/config`. Git alone can overwrite
ignored files. Undo refuses to replace a directory containing a submodule or
write parent files into a populated submodule. Unrelated untracked files stay
in place. On case-insensitive filesystems, undo refuses case-only renames to
avoid overwriting local files.

A second `reset` would move the ref again without comparing it. If a check
or `read-tree` fails after the swap, the job uses the reverse compare-and-swap
to roll back the ref. Undo cannot recover uncommitted edits discarded by the
original hard reset.

Undoing a detached checkout also requires clean tracked files. Undo verifies
that the original branch still points to the recorded commit and uses
`change_branch` without force to reattach. If another worktree now uses that
branch, undo restores the detached checkout for retry.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` loads the fork's undo backend and its tests
  and exports the trait, HEAD identity and restore modes. The fork keeps hard
  reset separate from the two modes supported by the upstream RPC.
- `crates/fs/src/fake_git_repo.rs` loads the fake undo backend.
- `crates/project/src/git_store.rs` loads the job and test modules and gives
  each `Repository` a lazy log. The fork's GB2a Continue, Skip and Abort jobs
  update pending entries without adding work to snapshot scans.
- `crates/git_ui/src/git_ui.rs` loads the helper and registers `git: undo` on
  each workspace through the existing observer. `git::Undo` uses upstream's
  `git` action namespace, so an upstream action of the same name would collide.

Remote projects reject recording and undo. The upstream ref edit RPC cannot
compare a branch with its expected old commit. GO3 leaves that RPC unchanged.
