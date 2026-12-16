# Merge conflicts

## MC2: Resolve conflicts in a local repository

Open the tab from the notification, **Resolve** in the Git panel's Conflicts
section, or {#action git::ResolveConflicts}. The notification opens the
repository that stopped, even if another repository is active. Remote projects
keep the upstream inline controls and do not register the action.

Each local workspace subscribes to `GitStore` when it opens. The notification
listener does O(1) work per event and runs no Git commands or file operations.
On `RepositoryEvent::StatusesChanged`, it reads `merge.operation` and the
current unmerged count from the snapshot.
`ConflictsUpdated` describes edits to open buffers, so it would miss a merge
started in a terminal with no files open. An operation can stop several times.
Changing `operation_head` invalidates the selected file but does not repeat
the notification. The next operation gets a new notification after the old one
ends or the operation kind changes.

The list skips status subtrees with no unmerged paths. Selecting a file loads
only that file's index stages. The tab retains their sizes and presence, then
drops the bytes. Switching files cancels the load and releases clean editors.
Dirty editors keep the shared project buffers alive and participate in the
workspace's save and close prompts. Binary and oversized files use whole-file
actions. During a rebase, ours is the rebase target and theirs is the replayed
commit. An absent side means deletion.

The editor uses the existing `ConflictSet` and inline controls. **Mark Resolved**
requires a saved buffer. It checks a text snapshot off the UI thread for
opening, closing and diff3 base markers of seven or more characters, even
without labels. This catches incomplete blocks that `ConflictSet` cannot
display. A line of equals signs alone can underline a Markdown heading.
The warning identifies the first matching line and directs users to stage
the file from the Git panel if that line is intentional.

The tab checks the file's modification time, path and buffer version before
calling `stage_entries`, which would otherwise save dirty buffers. The check
and staging are not atomic: an autosave or external write between the final
check and the queued `git add` can change what Git stages.

**Continue** never stages files. It waits for zero unmerged paths. Continue,
Skip and Abort check for unsaved resolutions in the tab and in ordinary
editors before running. The Git panel's own staging controls remain unchanged.

Upstream files to check during a sync:

- `crates/git_ui/src/git_ui.rs` loads `conflict_resolution` and registers the
  action and local notification listener in the existing workspace observer.
- `crates/git_ui/src/git_panel.rs` adds the local Resolve button to the
  Conflicts header. Keep it separate from the collapse and staging controls.

MC2 fixes no upstream bug. It uses the local operations in [GB2a](git-backend.md).
