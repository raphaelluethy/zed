# Extension API {#extension-api}

## EA1a: Load Lathe extensions and check grants {#ea1a}

Only a `lathe:api-version` custom section opts an extension into the Lathe
host. The host requires Zed API 0.6 or later. It binds the 0.1 world for
0.1.x and the full 0.2.0-alpha.5 `guest` world for 0.2.0. The marker does not
encode prerelease labels. The host accepts an earlier alpha if its imports
and exports are structurally compatible with alpha.5. It instantiates the
component before rejecting an alpha with missing guest exports, but does not
call the extension's initializer in that case. See the
[WIT source and revision](../../crates/lathe_extension_host/wit/PROVENANCE.md).

The host reads `lathe_capabilities` from the marked extension's `extension.toml`.
The bytes-only loader has no manifest path and grants nothing. A protected call
requires both a declaration and a current grant for the extension ID. Install
the UI's `Hooks` once on `WasmHost::lathe_hooks`. Already loaded extensions see
the change on their next call. Headless hosts leave the hook unset.

Unported calls return `not available yet` after any permission check. Workspace
management and language server `execute-command` return `unsupported`. Call
guest exports through `with_bindings`: Lathe could lose the bindings when a
caller canceled a future. A drop guard now restores them before the next call.

Check these upstream files when syncing:

- `Cargo.toml` and `Cargo.lock` register the host crate and the two test
  extensions. `crates/extension_host/Cargo.toml` links the host without pulling
  the editor, workspace or database into the remote server.
- `crates/extension/src/extension_builder.rs` preserves `lathe:api-version`
  when stripping custom sections. Upstream strips unknown markers by design.
- `crates/extension_host/src/wasm_host.rs` checks both markers in one pass,
  forwards the Wasm path for marked loads and holds the hook handle and optional
  store state. Keep its loader in sync with the public Zed version parser
  re-exported from `extension`.
- `crates/extension_host/src/wasm_host/wit.rs` routes marked components to
  `wit/lathe.rs`. When Zed adds a linker, update that file's release gate and
  version selection too. Each Zed and Lathe version pair gets its own cached
  linker. The shared Zed linkers never gain Lathe imports.
- `crates/extension_host/src/wasm_host/wit/since_v0_8_0.rs` initializes the
  optional state to `None` in an existing test.

EA1a fixes no upstream Zed bugs.

## EA1b: Run commands and manage permissions {#ea1b}

During initialization, a marked extension can register commands through the
0.1 `commands` import. The palette shows `<extension name>: <title>`. Bind
{#action extension::RunCommand} with `extension_id` and `command_id` in a
keymap. Lathe's `command` spelling also works. The palette borrows cached
commands from additive providers alongside window actions. Vim keeps its
single interceptor. The palette still filters, ranks and records usage.

At launch `lathe_extensions::init` registers workspace actions, stores one
inert initializer function pointer and subscribes to extension removals.
An extension can be uninstalled without ever loading, for
example when `disabled_extensions` excludes it. Uninstall clears decisions
immediately and queues one background KV delete by ID. A read that started
before removal cannot restore a grant after deletion.

The first marked load installs the hooks and command provider. Before guest
initialization, the host resolves the extension directory and loads decisions
off the UI thread if the manifest declares supported capabilities. Each KV row
stores the canonical source directory and decisions for one extension ID. If
the directory changes, Zed clears both Allow and Deny and rewrites the row.
This covers switching dev folders or moving to a registry build, even while
Zed was closed. Rebuilds, upgrades in place and symlinks to the same directory
preserve decisions. If a KV read fails, Zed logs the error and loads the
extension without grants.

Guest calls run on the host's Tokio queue through `with_bindings`. Dropping a
temporary clone during registration must not close that queue. On unload the
registry closes the old instance even if another caller still holds a clone.

Only {#action extension::RunCommand} can prompt. Initialization and background
callbacks log each denied capability once per load. The first undecided request
fails immediately so a user decision cannot block the extension's other
calls. The notification names the extension and the capabilities it requested.
Allow or Deny applies only to those shown. Run the command again after
allowing access or clearing the notification. Undeclared capabilities never
prompt. Use {#action lathe_extensions::ManagePermissions} to toggle a loaded
extension's declared permissions. The next call sees the change while the KV
write is pending. EA1a's unported operations still return `not available yet`
after the permission check.

Upstream files to check when syncing EA1b:

- `Cargo.toml` (+2/−0), `Cargo.lock` (+37/−0) and `crates/zed/Cargo.toml`
  (+1/−0) link the UI crate only into the desktop app.
- `crates/zed/src/main.rs` (+1/−0) registers the UI after the extension store
  and palette. `crates/zed/src/zed.rs` (+2/−0) expects the two action namespaces.
- `crates/command_palette_hooks/src/command_palette_hooks.rs` (+3/−0) exports
  the provider API in `crates/command_palette_hooks/src/providers.rs` (new,
  +31/−0). `crates/command_palette/src/command_palette.rs` (+7/−0)
  includes providers in `available_commands` for both palette modes.
- `crates/extension_host/src/wasm_host.rs` (+19/−2) prepares marked loads,
  retains their declarations and commands, and leaves their channel open until
  unload. Ordinary Zed extensions keep the upstream drop behavior.

## EA2: Read and edit the invoking buffer {#ea2}

Each command captures the editor and its single buffer before it enters the
extension queue. Changing tabs won't redirect an edit. `active-buffer` returns
`none` for other items and for editors with multiple excerpts. The UI clones
Zed's text snapshot and collects file metadata and selections. A background
task copies the text for Wasm and checks edit and selection ranges against
UTF-8 boundaries. Zed refuses reads over 16 MiB before copying the text.
Lathe copied the text on the UI thread.

Read with `buffer:read` before using `buffer:write`. An edit or selection
change consumes the latest snapshot. The UI checks the buffer version again
immediately before applying the change. It rejects overlapping edits and
read-only writes and isolates each edit batch as one undo step.

The only upstream change is `Cargo.lock` (+3/−0). The host uses `futures` for
per-call requests. Only the UI links `editor`, `language` and `text` for them.
