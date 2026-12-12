# LSP client interoperability

The client targets the [LSP 3.18 specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.18/specification/). Compare method names and capability paths with Microsoft's [3.18 protocol model](https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/lsp/3.18/metaModel/metaModel.json). The pinned Rust types omit some 3.18 fields, so the initialization wire format also carries folding refresh and multi-range formatting support.

## Core behavior

- Initialization offers UTF-16 positions. A different encoding from the server fails initialization to prevent edits at incorrect offsets.
- Navigation supports location links and dynamic registration for declaration, definition, implementation, type definition, references and linked editing. Local type hierarchy preserves each server's opaque items through follow-up requests.
- A server advertising `rangesSupport` receives a single `textDocument/rangesFormatting` request for multiple selections. Other servers receive individual range requests. A folding refresh invalidates the requesting server's cached ranges.
- Save participants run on the host before persistence, including direct buffer saves and Save As. Save As uses the open document URI for save participants and the destination URI for creation hooks. The client discards stale edits and limits each save or file operation to 1.5 seconds of server request time.
- Create, copy, restore, rename, trash and delete operations match file or folder filters on the host. Renames match either path. Independent dynamic registrations can share an ID across methods. External filesystem events follow the watched-files path and respect each watcher’s event mask.
- Configuration requests preserve item order and return null for missing sections. Exact keys take precedence over dotted lookup. An absent or empty section returns the scoped settings object.
- A failed workspace edit returns `applied: false` and a reason. Earlier operations in the same edit may already have succeeded. The client does not promise rollback.
- JSON-RPC requests keep string and integer IDs distinct. Server telemetry events are discarded before RPC logging.

## Coverage boundaries

The project associates buffers with servers by language and worktree. Dynamic selectors for `didOpen` and `didClose` do not independently control that association. Raw filesystem writes and server-initiated resource operations bypass user file operation hooks. Type hierarchy navigation currently requires a local project. General partial result streaming is not enabled across all requests. Editor-specific features and vendor-specific launch requirements need separate validation.

## Regression checks

Run `cargo test -p lsp --lib` for framing, cancellation, shutdown, initialization, folder changes and opaque hierarchy items. Run `cargo test -p project --features test-support --test integration dynamic_registration` for project routing, save participants, stale workspace edits, and user-initiated file operations.
