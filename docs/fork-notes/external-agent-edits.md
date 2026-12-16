# External agent edits

## AE1: Attribute on-disk writes to the agent

Upstream file: `crates/action_log/src/action_log.rs`. A disk reload reaches
`ActionLog` as a user edit before an external agent reports the write. Upstream
rebases that edit into the text that Reject would restore. Two hooks let the
child module `disk_writes.rs` distinguish reloads from typing:

- `handle_buffer_event` records the version on `BufferEvent::Reloaded` only
  while recording is on. Checking for a clean buffer later could mistake saved
  typing for a reload.
- `track_edits` passes the existing rebase to `TrackedBuffer::spawn_rebase`.
  Without per-buffer state it runs the upstream task directly. A `Copy` author
  marker orders reports with edits on the existing diff queue.

The child module also owns the tests. No upstream bug or protocol change is involved.

Call `set_record_user_updates(true, cx)` before the reload. Recording defaults to
off. Once the buffer matches disk, call `agent_wrote_file(buffer, before_text, cx)`.
Build `before_text` off the main thread. Pass `None` **only for a proven new
file**: Reject may delete it. Pass `Some(Rope)` for an existing file, even an
empty one, and treat unknown prior existence as existing.

The returned task reports whether the log accepted the write. A dirty buffer or
an unmatched report stays out of review. An untracked buffer uses the supplied
text directly. For tracked buffers the worker searches up to 32 consecutive
reloads newest first and restores the earlier diff base, preserving previous
unreviewed edits. Typing, Keep, native agent edits and disabling recording
discard the history.
