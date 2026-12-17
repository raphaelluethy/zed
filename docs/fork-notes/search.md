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
