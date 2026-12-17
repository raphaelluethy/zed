# Search {#search}

## SE1: Host search delegates outside their modals {#se1}

The host owns dismissal. Detached delegates use invalid weak handles so they
cannot dismiss a modal or report an action as a command palette invocation.

For SE2, construct the command delegate before Search Everywhere takes focus.
It captures the actions available to the focused element immediately. Build the
symbols picker only when needed because its initial query contacts language
servers. The file finder replays the latest query when navigation history
loads, but it does not replay confirmations. Wait for a match before forwarding
confirmation.

Subscribe to project events with `cx.subscribe_in` on the SE2 host entity.
Pass the host's picker to `FileFinderDelegate::handle_project_event` from the
callback. Capturing a strong `Entity<Picker<_>>` in the callback can keep the
picker alive after the host closes. Use `Picker::uniform_list` and `set_query`
even for the hidden finder. `Picker::refresh` reads the query from the input
editor, which a nonsearchable picker lacks.

Check these upstream files when syncing:

- `crates/file_finder/src/file_finder.rs` shares history loading and delegate
  initialization with `FileFinderDelegate::new_detached`. The
  `pending_history_query` hook in `update_matches` starts the detached history
  load and saves the latest query. Compare the modal's `subscribe_to_updates`
  with `handle_project_event` in `detached.rs` to keep history pruning and
  worktree refresh timing in sync.
- `crates/command_palette/src/command_palette.rs` shares `available_commands`
  with `CommandPaletteDelegate::for_focused`. Keep filtering and any future
  command providers there. The telemetry guard in `confirm` limits the
  `Action Invoked` event to the command palette modal.
- `crates/project_symbols/src/project_symbols.rs` exposes
  `ProjectSymbolsDelegate::new` and `symbol_for_match`. The accessor maps
  filtered rows to the language server's results for detached hosts.

## Picker preview dependencies {#picker-preview}

The fork's a792237caf1dde6b8af12f3ebe3a3ffd7cea7adb removed the last `util` use from
`crates/picker_preview/src/picker_preview.rs`, and #31 then dropped `util` from
`crates/picker_preview/Cargo.toml` so `cargo shear` stays clean. Upstream still
uses `util::ResultExt` there. If an upstream sync brings that code back, re-add
`util.workspace = true` to the crate's dependencies.

## SE2: Search Everywhere {#se2}

`crates/search_everywhere` owns the modal, tabs, grouping and tests. It captures
commands before moving focus and subscribes to project events on the visible
picker. Each hidden picker owns its search. Only All and Types need a row map.
All shows five rows per source and links to each full list. Types filters the
first 100 symbol matches, so a more specific query can reveal missing types.

Each source keeps its last results visible while it searches. Enter confirms
the selected row immediately. Only an empty list with a pending search waits
for the first result. Editing the query, switching tabs, moving the selection
or closing the modal cancels that wait. File Finder's create suggestion never
counts as a result.

The All tab uses one-line rows until it has symbol matches. Then every row
grows to fit the second line for symbol locations because `uniform_list`
measures a single row. Symbol names use the buffer font, so that height adds
`buffer_font_size` to the padding and location line, with 3.25 rems as the
minimum. Single-source tabs use the source's natural row height.

Check these upstream files when syncing. Counts include tests:

- `Cargo.toml` registers the member and workspace dependency (two lines).
  `Cargo.lock` records its dependencies (26 lines). `crates/zed/Cargo.toml` adds the
  dependency and `crates/zed/src/main.rs` calls `init` (one line each).
  `crates/zed/src/zed.rs` lists `search_everywhere` in the action namespace
  test (one line).
- `crates/command_palette/src/command_palette.rs` keeps the standalone
  palette's eager usage lookup and synchronous first result (+12/−5). The
  `use_command_history` guard moved from `command_usage` to `usage_loader` in
  `src/detached.rs` so the matching task can read usage in the background.
  Search Everywhere records the command invocation with an empty query.
  It counts toward usage ranking, but `list_recent_queries` excludes empty
  queries, so Up in the command palette recalls only palette searches.
- `crates/project_symbols/src/project_symbols.rs` keeps the standalone
  picker's initial empty search and eager filtering (+10/−1). An empty query
  cancels a detached request without refiltering the last results. Clearing
  the visible input drops the symbols picker. `src/detached.rs` tracks the
  latest request through cancellation and clears stale results on failure.
- `crates/picker/src/picker.rs` makes `scroll_to_item_index` public (one
  line). When live results remove the selected row, Search Everywhere scrolls
  back to the top without marking the selection as moved.
- `assets/keymaps/default-linux.json` (eight lines),
  `assets/keymaps/default-macos.json` and `assets/keymaps/default-windows.json`
  (nine each) bind double `Shift` in Workspace and tab navigation inside
  Search Everywhere. Preserve the JetBrains command palette override.
- `docs/src/finding-navigating.md` describes the tabs, symbol limit and
  JetBrains opt-in binding (21 lines).

Delegate tests live in fork-only files: `crates/command_palette/src/tests/detached.rs`
and `crates/project_symbols/src/detached/tests.rs`. The upstream delegate tests
are unchanged.

The detached history change reduced median open-to-first-draw time from
54.3 ms to 40.7 ms over 20 warm runs in a Linux GPUI test window. The
unoptimized test used a fake filesystem with Zed's tracked paths (3,047
visible files including fixtures), 419 available actions and an in-memory
database. These timings compare the two paths, not production frame rates.

## SE3: Search Everywhere preview {#se3}

The visible picker uses `uniform_list_with_preview`. Variable-height rows
slowed scrolling even at All's 21-row limit and with the same row heights.
Keep the space for two-line symbols in All. The preview creates its editor
on first use, loads only the selected file or symbol and cancels the previous
load when the target changes. Actions and Show all clear the previous preview.

Upstream files to check when syncing:

- `crates/picker/src/picker.rs` exposes `matches_updated` so results arriving
  after the query task finishes can reveal the selection and refresh the
  preview without restarting the query.
- `Cargo.lock` records `picker_preview` for `search_everywhere`. The manifest,
  modal, tests and indexed file lookup in `crates/file_finder/src/detached.rs`
  are fork-only.
- `docs/src/finding-navigating.md` describes the preview controls.

## SE4: Stream project symbols {#se4}

Search Everywhere shows each server's results as soon as they arrive. A new
query or dismissal drops the stream and cancels outstanding requests. Local
servers share one `project symbols` worker per debounced query. Label adapters
return non-`Send` futures, which GPUI's reusable executor cannot accept.
Keeping the worker in the stream lets cancellation drop those futures without
a separate task queue or cancellation protocol. Remote projects use upstream's
existing RPC and compute labels on the main thread in one batch.

When later batches change the ranking, keep a manual selection by path, range,
name, container, kind and source language server. In All, a selected symbol
that falls below the first five takes the last visible symbol slot while it
remains in the top 100.

Check these upstream files when syncing:

- `crates/project/src/lsp_store.rs` registers `symbols_stream` and shares the
  outside-project signature calculation with its worker. Keep the child
  module's server selection and path lookup in sync with `symbols()` and
  `WorktreeStore::find_worktree`. The parity test compares both search paths.
- `crates/project_symbols/Cargo.toml` moves `futures` into regular dependencies.
  `crates/project_symbols/src/project_symbols.rs` sends only detached queries
  to `src/detached.rs`. It ranks each batch against the previous top 100 on
  a background thread. Keep visible files ahead of ignored and external files.
  The standalone picker still calls `filter`; detached queries bypass both
  `block_on` calls.
- `README.md` links to Search Everywhere from the Inspired by Lathe list.
