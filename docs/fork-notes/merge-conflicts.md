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
only that file's index stages. Switching files cancels the load and releases
clean editors. Dirty editors keep the shared project buffers alive and
participate in the workspace's save and close prompts. If another tool stages
a dirty file, the tab keeps the selected editor open and drops the side panes.
Dirty files no longer in conflict appear in path order after the conflicts.

Binary and oversized files use whole-file actions. During a rebase, ours is
the rebase target and theirs is the replayed commit. An absent side means deletion.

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

## MC3a: Resolve text conflicts in three panes

**Ours** and **Theirs** show read-only copies of Git's filtered index stages.
The tab decodes both on a background thread with the project buffer's encoding
and normalizes line endings before building the two ropes. **Result** edits
the same buffer as an ordinary tab. The first frame reserves all three pane
widths and draws Result. The next frame fills in the read-only editors.
GPUI caches each editor separately. Only the selected file keeps side panes.

The checkboxes above a conflict take either side, both (ours first), or
neither (restore the original markers, including any diff3 base). The header
checkboxes toggle one side across all conflicts. **Reset** restores all
checkbox resolutions. Each click is one undo step. None of these actions
saves or stages the file.

`conflict_resolution/merge_editor.rs` keeps the opening snapshot and the
`ConflictRegion` anchors for each result. Reloading the file discards the old
choices and uses the new markers for Reset. The editor checks the text before
replacing a region so a manual edit or an inline resolution takes precedence.
Undo and redo use the buffer's edit IDs to distinguish choices that produced
the same text. The tab keeps up to 4,096 changed regions of checkbox history,
always retaining the latest operation. The buffer owns the full undo history.

Upstream files to check during a sync:

- `crates/git_ui/Cargo.toml` declares the existing `text` dependency so the tab
  can read undo counts from `text::Operation::Undo`.
- `Cargo.lock` records that dependency for `git_ui`.
- `crates/git_ui/src/conflict_view.rs` (+6/−1) lets Result add checkboxes to
  the existing inline button blocks. The editor builds controls only for
  visible rows. This reuses the same `ConflictSet` and avoids inserting a
  second set of blocks when opening a large merge. Ordinary editors don't
  register `MergeControls` and keep their single row for every conflict.
  Result reserves two rows even when it hides the checkboxes, so starting
  or finishing a Git operation doesn't move the text under the cursor.

MC3a fixes no upstream bug. It leaves the inline actions and remote protocol unchanged.

## MC3b: Navigate conflicts

Use the arrows in the file header to move between conflicts, or click the
counter to cycle back to the first. The gutter stripe follows the selected
conflict in every pane. Other conflicts appear dimmer in the side panes.
Vertical scrolling follows the corresponding lines, accounting for the
marker and control rows. Each editor keeps its own horizontal position.

MC3b changes no upstream files and fixes no upstream bug.

## MC3c: Compare stages with Result

**Show Base** opens a fourth read-only pane when Git has a common ancestor.
Each visible stage highlights changes from Result outside conflict regions.
The editor compares snapshots after the first draw and waits 150 ms after
an edit before comparing again. Switching files or reloading drops the task.

An inverted `BufferDiff` on a singleton multibuffer preserved the stage text,
but the spike returned no changed words for replacements with unequal line
counts and empty stage ranges for marker lines. The panes use
`language::line_diff` instead. For replacements of at most eight lines and
512 bytes on each side, `language::word_diff_ranges` adds word highlights.
Larger changes keep the line highlight.

MC3c changes no upstream files and fixes no upstream bug.

## MC4: Merge text without conflict markers

Git can leave a text file marked `-merge` or `merge=binary` unchanged in the working tree.
The stage loader checks the `merge` attribute alongside `ls-files`. On other
paths, the tab leaves `git checkout --ours` resolutions alone.
When Result has no unsaved changes or conflict markers and matches Ours,
the merge editor applies clean changes and inserts markers where both sides
changed the same lines differently. Undo reverses the entire merge in one
step. Nothing is saved or staged automatically. A manual resolution stays
intact, even if it differs from Ours by just one character.

MC4 changes no upstream files and fixes no upstream bug.

## MC5: External merges

`--merge` uses its own IPC request because bincode accepts trailing bytes.
An older app would silently drop an extra field on `Open` and could report
success without opening the merge editor. It rejects the unknown `Merge`
variant instead. The CLI exits with status 1 if the connection closes
without a result. Ordinary requests keep their existing wire format.

### Upstream files

- `crates/cli/src/main.rs` parses the four paths and delegates the merge to the CLI's merge module.
- `crates/cli/src/cli.rs` appends `CliRequest::Merge` after `DebugState`.
- `crates/zed/src/zed/open_listener.rs` routes merge requests to a separate wait loop.
- `crates/git_ui/src/git_ui.rs` exports the merge tool entry point. `crates/git_ui/Cargo.toml` makes the filesystem dependency available outside tests.
- `docs/src/git.md` explains how to configure and use the merge tool. `README.md` links to those instructions.

The fork's `fork_operations.rs` shares the stage size limit and binary check
with the tool. MC5 fixes no upstream bug and changes no remote protocol.

## `git_store` follow-up: Consecutive conflicts in the same file

If a rebase or cherry-pick stops on the same file in two consecutive commits,
**Continue** can miss an unsaved edit in an ordinary editor after the user
stages the file at the second stop.

Upstream `MergeDetails::update` in `crates/project/src/git_store.rs` records
heads only for paths absent from `merge_heads_by_conflicted_path`. The path
keeps the first stop's head. After staging at the second stop, the next scan
removes the path because the heads differ and the index no longer shows a
conflict. `has_conflict` then returns false. Neither MC2 nor MC3a fixes this.
