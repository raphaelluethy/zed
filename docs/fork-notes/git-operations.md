# Git operations

## GO3: Undo a recorded operation

GO5 and the GM2 through GM4 menus use `git_ui::undo::run_recorded`.
GO4 uses the same helper for opt-in discard backups. Upstream commands do
not create entries by default. The helper shows one Undo toast, even when
another view later continues a stopped operation. `git: undo` uses the active repository.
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

## GO5: Start and finish Git Flow branches

In a local repository, search the command palette for `git flow` to start or
finish a feature, release or hotfix. Start asks for the name without the
prefix. Finish uses the checked-out branch. Nothing pushes to a remote.

- Zed requires `gitflow.branch.master` and `gitflow.branch.develop` instead of
  guessing from existing branches. Run `git flow init` yourself if needed.
- Only missing prefixes get defaults: `feature/`, `release/`, `hotfix/` and
  an empty `gitflow.prefix.versiontag`.
- Features and releases start from development. Hotfixes start from production.
  A feature merges into development. A release or hotfix merges into production
  first and tags that commit with an annotated tag. Development receives the
  topic branch itself, not the production merge commit, so production-only
  changes stay out of development.

The local job checks the working tree, branch and tag names, refs and target
worktrees before switching. Finish also checks the author and committer
identities. Git 2.38 and later preview each merge with
`merge-tree --write-tree`. Earlier versions detect conflicts during the merge.
Finish reads up to 64 KiB of local topic branch configuration for Undo. If
the configuration exceeds that limit, Zed stops before switching branches.

Finish commits each non-fast-forward merge even when the target branch sets
`mergeOptions` to `--no-commit`. Zed rechecks the worktrees and
deletes the local topic branch only if no worktree has it checked out and
it still points to the merged commit. Zed then removes the branch's local
configuration. You do not need to push the topic's commits first.

Zed stops and shows the error if tagging, the worktree recheck, branch
deletion or configuration removal fails. Lathe ignores tag and delete errors.
After a partial finish, choose **Undo** in the toast or run `git: undo`.
If a merge stopped, abort it first. Undo checks the checkout, branch tips,
worktrees and tag object before returning to the original branch. It restores
the targets and removes the tag in one `update-ref` transaction. Undo recreates
a deleted branch at its old commit and restores the local branch configuration
(upstream, description) unless it would overwrite newer settings. If a config
lock interrupts rollback, retry Undo after Git releases the lock. Zed checks
the branch tip and the settings it already restored before continuing. Undo
cannot restore the branch's reflog.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` loads and exports the Git Flow backend.
- `crates/git_ui/src/git_ui.rs` loads the commands and registers the six
  `git_flow` actions on the existing workspace observer.

The other hooks are in fork files: GB2a shares its merge result handling and
GO3 stores a single entry for the whole job. The upstream switch helpers allow
Git to overwrite ignored files, so Git Flow uses `--no-overwrite-ignore` without
changing those helpers. GO5 fixes no upstream bug and adds no RPC.

## GO4: Back up discarded files

**Panels > Git Panel > Stash Before Discard** is off by default. When enabled,
each confirmed discard runs as one local `RecordedOperation::Discard` job.
The job checks for unsaved buffers, backs up the selection, then checks out
tracked paths and moves new files to the system trash. Unstaged rows use the
index, including newly added files with unstaged edits. A failed backup stops
the discard. Remote projects reject the job rather than discard without undo.

During a merge or rebase you can discard unrelated files. The panel rejects
conflicted selections before confirmation. Checkout requires trust because
Git can run smudge filters. Only a checkout from HEAD needs a first commit.
GO3 keeps a stopped operation above the discard so Continue and Abort can
still find it. Undo skips a pending stop only to restore a discard.

`git stash create` processes unrelated tracked files, and `git write-tree`
on the real index fails when any file has conflicts. Instead, two writes to
a temporary index save just the selected stage-zero entries and raw working
files, including untracked files. Neither write changes `refs/stash`.
When Undo rewrites index entries, `git add -N` entries become ordinary
empty blobs, and Git loses the `skip-worktree` and `assume-unchanged` flags.
Undo checks the selected files and staging against their post-discard state
and checks the branch when the discard depended on HEAD. If a check fails,
retry after resolving the mismatch or choose **Drop Undo Entry** to reach
older entries. A partial undo removes the entry automatically.

Both dropping an entry and a partial failure leave a recovery ref named in
the error. Inspect it with `git ls-tree -r <ref>`. Use `git show <ref>:<path>`
for working bytes and `git show <ref>^:<path>` for staged bytes.
Recover promptly: on the first discard of a session, Zed removes backups
older than seven days under `refs/zed/discard/<worktree-hash>/` if it can
lock the worktree exclusively. Each active session holds a shared lock.
Dropping an entry or a partial undo restarts the seven days. If Git cannot
refresh the date, Zed warns that the clock still runs from the discard.
Normal undo and eviction release refs by expected commit ID. Closing a
repository or quitting batches deletions with `git update-ref --stdin`.
One missing or moved ref aborts the entire deletion batch, leaving the
other refs for a later sweep.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` loads the discard backend and exports its
  selection and backup types. `crates/git/Cargo.toml` makes `tempfile` available
  outside tests to prepare restores without overwriting newly created files.
- `crates/git_ui/src/git_panel.rs` passes the confirmed selection to the
  adapter before staging, checkout or trash. Bulk tracked restore and bulk
  untracked trash bypass the selection handler and need their own hooks.
- `assets/settings/default.json`, `crates/settings_content/src/settings_content.rs`
  and `crates/git_ui/src/git_panel_settings.rs` define and read the default.
  `crates/settings_ui/src/page_data.rs` registers the toggle and
  `docs/src/reference/all-settings.md` describes it.

GO4 changes no upstream behavior with the setting off. Unlike Lathe's stash
push, the backup keeps staged edits intact during an unstaged discard, covers
trash operations, and never relies on a stash message or position for undo.
