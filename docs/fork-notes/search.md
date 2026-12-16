# Search {#search}

## SE1: Host search delegates outside their modals {#se1}

The host owns dismissal. The file finder and command palette keep an optional
weak handle so only their own modals receive dismissal events.

When Search Everywhere opens, build the hidden actions picker before the
host takes focus. The picker's initial empty query captures actions for the
currently focused element. Build the symbols picker only when needed because
its initial query contacts language servers.

Check these upstream files when syncing:

- `crates/file_finder/src/file_finder.rs` shares history loading and delegate
  initialization with `FileFinderDelegate::new_detached`. The modal and host
  forward project events to `handle_project_event` so both prune stale history
  and debounce worktree entry updates. Use `Picker::uniform_list` and
  `set_query` even when the picker is hidden. `Picker::refresh` reads the
  query from the input editor, which a nonsearchable picker lacks.
- `crates/command_palette/src/command_palette.rs` shares `available_commands`
  with `CommandPaletteDelegate::for_focused`. Keep filtering and any future
  command providers there. Capture the actions before the host takes focus.
- `crates/project_symbols/src/project_symbols.rs` exposes
  `ProjectSymbolsDelegate::new` and `symbol_for_match`. Use the latter for
  preview and confirmation because a filtered row can point to a different
  index in the language server's results.
