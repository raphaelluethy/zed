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

The host waits for the first file search before replaying Enter on the default
selection. Editing the query, switching tabs, moving the selection or closing
the modal cancels that intent. File Finder's create suggestion never counts as
a search result. The helpers in `crates/file_finder/src/detached.rs` and
`crates/command_palette/src/detached.rs` expose readiness without changing the
standalone pickers (zero upstream lines for the getters).

Check these upstream files when syncing:

- `Cargo.toml` registers the member and workspace dependency (two lines).
  `Cargo.lock` records its dependencies. `crates/zed/Cargo.toml` adds the
  dependency and `crates/zed/src/main.rs` calls `init` (one line each).
  `crates/zed/src/zed.rs` lists `search_everywhere` in the action namespace
  test (one line).
- `crates/command_palette/src/command_palette.rs` keeps the standalone
  palette's eager usage lookup and synchronous first result. Detached pickers
  read usage in the matching task and skip the synchronous wait and local
  query history load (ten added lines, six removed). Both paths still record
  invocations. Read usage on each query so removing a history entry updates
  the ranking immediately.
- `crates/project_symbols/src/project_symbols.rs` adds two opt-in hooks for
  detached pickers. Skip the empty query that `Picker::uniform_list` sends on
  construction and clear old results on cancellation (eight lines). Track the
  latest request until its future drops, including on error (four lines).
  `src/detached.rs` holds the implementation. Keep the standalone picker's
  initial empty search. SE4 should revisit `filter`'s synchronous fuzzy match.
- `assets/keymaps/default-linux.json` (eight lines),
  `assets/keymaps/default-macos.json` and `assets/keymaps/default-windows.json`
  (nine each) bind double `Shift` in Workspace and tab navigation inside
  Search Everywhere. Preserve the JetBrains command palette override.
- `docs/src/finding-navigating.md` describes the tabs, symbol limit and
  JetBrains opt-in binding.

The detached history change reduced median open-to-first-draw time from
54.3 ms to 40.7 ms over 20 warm runs in a Linux GPUI test window. The
unoptimized test used a fake filesystem with Zed's tracked paths (3,047
visible files including fixtures), 419 available actions and an in-memory
database. These timings compare the two paths, not production frame rates.
