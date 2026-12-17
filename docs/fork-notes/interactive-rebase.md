# Interactive rebase

## IR1: Edit a rebase plan

The commit menu loads a local [GB2b plan](./git-backend.md) into a virtual
list. Git determines which commits to replay. The graph can show commits
from other branches between those rows. Zed refuses merges and validates the
edited order before queuing a write. Plans include only subjects. Reword
editors follow commit IDs. The job loads the body only for each subject the
user rewrites. GB2b passes messages through files that survive a stop, never
as shell commands.

The [operation bar](./merge-conflicts.md) handles an edit stop. An amend
changes detached HEAD, so Undo checks the rebase marker before carrying the
original tip through Continue. Git writes keep running to release their locks.
Reads cancel when the dialog closes. Zed bounds subprocess output.

## IR2: Preview a drag

Dragging a row means the current branch, after Git verifies ancestry. Zed
ignores drops on the same commit and refuses to leave a detached HEAD.
Dragging a local branch name selects that branch. The preview records both
the checkout and source tip. On confirmation, the job checks both again,
refuses a dirty tree and passes the source to Git in the same rebase command.
Undo and Abort leave the source branch checked out. Zed disables
`rebase.updateRefs` so other branches stay put.

## IR3: Squash marked commits

The oldest marked commit's parent supplies the base. Zed checks that the
plan contains every marked commit and groups them in replay order. The first
stays on Pick. The others start on Squash. Unmarked commits keep their order.

## Upstream files to check during a sync

- `crates/git_ui/src/git_ui.rs` registers the dialog module.
- `crates/git_ui/src/git_graph.rs` attaches drag handlers to ref chips, table
  rows and graph columns. The graph passes its squash entry to the commit menu.
- `crates/git_ui/src/commit_context_menu.rs` places the optional squash entry
  after Compare Commits. The Git Panel has no graph selection.
- `docs/src/git.md` describes the gestures, actions, limits and recovery.
- `README.md` credits Lathe and links to the guide.

The remaining changes extend fork modules and their tests. This area fixes
no upstream bugs and adds no protocol messages, settings or key bindings.
