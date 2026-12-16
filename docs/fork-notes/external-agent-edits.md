# External agent edits

## AE1: Attribute on-disk writes to the agent

Upstream file: `crates/action_log/src/action_log.rs`. A disk reload reaches
`ActionLog` as a user edit before an external agent reports the write. Upstream
rebases that edit into the text that Reject would restore. The child module
`disk_writes.rs` handles attribution and tests. No upstream bug or protocol
change is involved.

- `handle_buffer_event` makes one call when recording is on. A clean `Edited`
  followed by `Reloaded` identifies a reload. An intervening `Saved` rules out
  typing followed by a reload that changed nothing.
- `track_edits` handles `AgentOnDisk` on the existing diff queue. The worker
  normalizes CRLF to LF and matches the report before updating the diff.
- `update_diff` records the old and new bases together before replacing the
  tracked snapshot. It needs the queued `ChangeAuthor` because Keep and a disk
  report can both change the base at the same buffer version. Keep invalidates
  the history, while a report must preserve earlier entries for out-of-order
  reports. `TrackedBuffer` alone cannot distinguish them.

Recording defaults to off. Call `set_record_user_updates(true, cx)` on each log
before the reload. Once the buffer matches disk, capture its snapshot and version
together. Reconstruct `before_text` off the main thread, then call
`agent_wrote_file(buffer, before_text, expected_version, cx)` with that version.
The task returns `false` if the buffer changed, even if the user saved it.
The result covers only this log. Linked logs check reports independently.

Pass `None` **only for a proven new file**: Reject may delete it. Tracked
buffers refuse `None`. Pass `Some(Rope)` for an existing file, even an empty
one, and treat unknown prior existence as existing. Reject preserves the whole
new file if the user edited it, as it does for native agent creations.

An unmatched report stays out of review. An untracked buffer uses the supplied
text directly. For tracked buffers the worker searches up to 32 consecutive
reloads newest first and restores the earlier diff base, preserving previous
unreviewed edits. Typing, Keep, native agent edits and disabling recording
discard the history.

History and pending reports each hold at most 32 entries and 16 MiB per
buffer. The combined 32 MiB limit counts logical text bytes, not resident
memory. History counts the pre-reload text and both diff bases, so it counts
shared chunks more than once. It drops the oldest entries first. A single
oversized entry breaks the chain and clears the history.

Pending reports count the supplied `before_text` bytes. A report that would
exceed either pending limit returns `false` without displacing queued work.
The log never attributes a write whose supplied prior text exceeds 16 MiB.

Upstream already tracks each buffer independently. Keeping the budgets local
avoids scanning every tracked buffer on a reload or letting one large file
evict another file's history. There is no global cap.
