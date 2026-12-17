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

## AE2: Review writes reported by external agents

`agent.review_external_agent_edits` defaults to `false`. Each local ACP session
observes the setting so it can start or stop recording without restarting the
agent. With review off the adapter keeps only the settings observer. Disabling
the setting or releasing the thread or session cancels pending work. Remote
projects never install the observer. History and calls that began before
recording started stay out of review, including replayed v2 content chunks.

When a rewind or refusal removes entries, the adapter discards absence checks
only for the removed calls. A pending file review can combine reports from
both sides of the cutoff, so the adapter cancels all pending file reviews,
including those for earlier entries. Those edits stay on disk unreviewed.

An edit announcement starts tracking an already open file without changing the
agent's last read time. For other paths the adapter checks for absence in the
background. **Reject can delete a file only if all three checks pass**:

1. A check for this call found the file missing before completion. A permission
   prompt invalidates all pending absence checks on the connection, including
   checks in parent and child sessions. No checks start while a prompt is open.
2. The agent omitted v1 `oldText` or reported a v2 `Add`.
3. The reported creation accounts for the entire file after reversing later edits.

A completion-only `Add` cannot prove creation. If there's no reliable prior text
either, Zed skips the report. An explicit empty `oldText` describes an existing
file: Reject restores an empty file.

At completion, the adapter reads the diffs that `AcpThread` retained for the
call, even if the final update only changed its status. It groups reports by
normalized path and opens the buffer through the project. Before opening and
before each disk read, a background worker checks the file type, size and
canonical path against the worktree root. It compares a clean snapshot with
disk and reverses unique v1 text replacements or validated v2 Git patch hunks,
newest first. The adapter submits one versioned report per path to AE1.
`AcpThread::write_text_file` already calls
`buffer_edited` and saves the buffer. The shared AE1 reload check excludes those
writes. Dirty buffers, ambiguous matches and unsupported patches stay out of
review.

The adapter waits for `Reloaded`, another report, or a patch diff becoming
available. One five-second deadline covers opening, waiting and reconstruction.
Further reports never extend it. On timeout the adapter logs the path and drops
the batch. This replaces Lathe's 50 ms polling and unbounded settling loop.
The session permits four concurrent opens or reconstructions, up to 64 pending
paths, and at most 32 reports or 16 MiB per path.

Two limits remain:

- Locating each v2 hunk scans from the start of the file, so many hunks can take quadratic time.
- After the adapter handles a completed call's first diff report, it ignores later diff chunks for that call.

### Upstream integration points

- `crates/settings_content/src/agent.rs`, `crates/agent_settings/src/agent_settings.rs`,
  `assets/settings/default.json` and `docs/src/reference/all-settings.md` declare,
  load, default and document the setting.
- `crates/agent_servers/src/acp.rs` holds the session adapter, installs it for
  subagents, and routes v2 tool updates, content chunks and permission requests.
- `crates/agent_servers/src/acp/v1.rs` and `crates/agent_servers/src/acp/v2.rs`
  install the adapter and register the fake-agent tests. The v1 handler also
  passes on the call ID after a successful update. It invalidates absence checks
  both on receipt of a permission request and when the async task registers it.
- `crates/acp_thread/src/acp_thread.rs` shares `LegacyDiff.source` through an
  `Arc` at its declaration, construction and replacement (+3/−2). This lets the
  worker reverse v1 snippets without copying text on the main thread or forcing
  the deferred diff to build a multibuffer.
- `crates/acp_thread/src/diff.rs` retains the parsed new-file row of each hunk.
  The adapter can use the existing read-only diff without parsing a patch twice.
- `crates/agent_servers/Cargo.toml` and `Cargo.lock` add existing workspace
  dependencies for agent settings, the semaphore and multibuffer events.

The fork module `crates/agent_servers/src/acp/external_edits.rs` owns the work.
The AE1 module `crates/action_log/src/disk_writes.rs` exposes announcement
tracking and the reload check. AE2 changes no upstream protocol and fixes no
upstream Zed bug.

## AE3: Enable review in the Settings Editor

- `crates/settings_ui/src/page_data.rs` exposes the existing user setting
  `agent.review_external_agent_edits` next to **Single File Review**.
- `docs/src/ai/agent-panel.md` explains how to enable review in the Settings
  Editor or JSON, which edits qualify, and when Reject can delete a file.

AE3 leaves review off by default and fixes no upstream Zed bug.
