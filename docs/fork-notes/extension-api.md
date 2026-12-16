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
