# Extension management

## EM1: Disable extensions and control automatic updates

Keep installation, activation and update policy separate. Like Lathe, Zed still checks disabled extensions for updates so enabling one later gives you the latest compatible version. An explicit `auto_update_extensions` entry always wins, including the `false` that the version selector writes when you pin a version.

Upstream files to check during a sync:

- `crates/settings_content/src/extension.rs` declares `disabled_extensions` and `extension_auto_update` for settings files and the schema.
- `crates/extension_host/src/extension_settings.rs` reads both settings and resolves update preferences. With no overrides, updates stay on.
- `crates/extension_host/src/extension_host.rs` prepares the in-memory index after upstream removes suppressed extensions. The existing load/unload diff, grammar registration and recursive remote sync use active entries. The store still publishes changes to installed versions while disabled. It skips the update request when no extension qualifies.
- `crates/extension_host/src/extension_store_test.rs` initializes the in-memory mark in existing fixtures and includes the activation tests.
- `crates/extensions_ui/src/extensions_ui.rs` adds management actions to the gallery menu and gives local-only extensions a menu.
- `crates/extensions_ui/src/components/extension_card.rs` displays the Disabled chip and Enable button and disables Configure while the extension is inactive.
- `docs/src/extensions/installing-extensions.md` explains the controls and JSON settings.
- `docs/src/reference/all-settings.md` records defaults and precedence.

`extension_activation.rs` observes changes to the disabled map and uses the store's debounced reload. With an empty map, activation preparation returns in constant time. Otherwise it marks disabled extensions and removes their languages, themes and icon themes from the in-memory index so upstream lookups work unchanged. A rebuild restores any active fallback providers before removing those entries. Shared grammars only need a replacement path.

`extension_management.rs` builds the shared menu entries and writes preferences through the settings file queue. A development extension has only the local activation toggle. Its gallery counterpart has no management actions.

## EM2: Recommend extensions for trusted projects

Each visible worktree can recommend extensions in its root `.zed/settings.json`. Upstream's trust handling determines which files reach the settings store. Collaboration guests never subscribe. For remote projects the client installs extensions and upstream syncs eligible ones to the server.

Upstream files to check during a sync:

- `crates/settings_content/src/project.rs` parses `recommended_extensions` in the project section. The user extension section doesn't apply to project files.
- `crates/settings/src/vscode_import.rs` leaves the new project field unset on import.
- `crates/project/src/project.rs` exposes the project's settings observer so a workspace can subscribe to its own `LocalSettingsUpdated` events.
- `crates/extension_host/src/extension_host.rs` exposes the existing latest-version install as a task. Other callers still detach it. Install All awaits each task and reports failed IDs after trying the rest.
- `crates/extensions_ui/Cargo.toml` uses `serde_json` to encode connection identities. It and `Cargo.lock` list the workspace dependencies for building a test extension archive in memory.
- `crates/extensions_ui/src/extensions_ui.rs` registers the workspace observer and handles comma-separated `id:` searches in both local and remote results.
- `docs/src/extensions/installing-extensions.md` explains the prompt and dismissal.
- `docs/src/reference/all-settings.md` documents the project setting, limit and user opt-out.

The fork's `extension_management/recommendations.rs` coalesces workspace open, worktree changes and local settings updates over 250 ms. Without recommendations, the check reads one in-memory settings entry per visible root and stops. Otherwise, `extension_activation.rs` lets it wait for the first index and exclude suppressed IDs. Disabled extensions remain installed in that index.

Only a visible prompt subscribes to `ExtensionsUpdated`. It drops IDs installed elsewhere and closes when none remain. Zed skips IDs the user has set to install automatically and checks `suggest_extensions` again before showing the prompt.

The notification and KV store share a key made from the root path and explicit local, SSH, WSL or Docker identity. Dismiss and Install All close matching prompts in every window. Zed reads and writes KV in the background. The saved value is the sorted, deduplicated list of valid recommended IDs, including installed ones. Installing one extension therefore leaves a dismissal intact.

A per-project guard prevents overlapping Install All runs across windows. Serial installs wait for each index reload, so N successful installs cost N index rebuilds.

`extension_management.rs` limits lists to 100 entries. The gallery API doesn't search multiple exact IDs in one query, so for multiple IDs View Extensions fetches versions in batches of four and shows each ID's latest compatible release. Single IDs still use upstream's search. Neither path runs an update check.

## EM1: Restart language servers after re-enabling an extension {#em1-lsp-reenable}

Unloading an extension shuts down its local servers without changing the user's start preferences. This fixes an upstream bug: even an upgrade without disabling the extension could block automatic restarts. A headless server built from the fork also shuts down adapters on upgrade and uninstall without recording a stop override. An explicit Stop Language Server still holds across reloads.

Upgrades and uninstalls send `StopLanguageServers` to remote and collaboration hosts exactly as upstream does. Only disable skips that request. Otherwise a guest disabling an extension would stop the host's server for everyone. The host treats the request as an explicit Stop and records a `false` start override, which blocks automatic starts until a manual restart.

On SSH remotes running upstream's pinned remote server, the server's own extension sync still records that override when it removes the adapter. Re-enabling the extension there requires a manual language server restart.

- `crates/extension_host/src/extension_host.rs` (+8/−1) selects the disable path only for an extension that remains installed but inactive.
- `crates/extension/src/extension_host_proxy.rs` (+22/−0) adds and forwards `remove_disabled_language_server`. Its default delegates to ordinary removal.
- `crates/language_extension/src/extension_lsp_adapter.rs` (+15/−2) keeps the existing workspace and headless removal paths and delegates disable to the fork's `extension_lsp_adapter/disabled.rs`. It leaves a built-in server running when the registry rejected an extension's same-name adapter.
- `crates/project/src/lsp_store.rs` (+1/−0) includes the fork's `lsp_store/extension_shutdown.rs` (+30/−0). It shuts down local servers without writing an override and reuses upstream's remote stop request.
- `crates/extension_host/src/extension_store_test.rs` (+5/−2) appends the local checks after upstream's reload and explicit restart. The fork's `extension_store_test/activation/language_servers.rs` checks registration for open and new Gleam buffers, an explicit stop and the requests a mock host receives.

## EM1: Remove snippets on unload {#em1-snippet-removal}

Disabling an extension removes its language and global snippets. Re-enabling reads the files again. The fork intentionally fixes an upstream bug: uninstalling an extension or upgrading to a version that drops a snippet file left its snippets available until restart. An upgrade that keeps the same file path replaces its snippets in place, so `InsertSnippet` still picks the same provider when names overlap.

- `crates/extension/src/extension_host_proxy.rs` (+7/−0) and `crates/snippet_provider/src/extension_snippet.rs` (+5/−1) forward file removal through the same proxy as registration.
- `crates/snippet_provider/src/registry.rs` (+7/−0) removes the exact path and preserves the order of other files in the same language.
- `crates/extension_host/src/extension_host.rs` (+6/−0) collects paths from the old manifest and unregisters only those absent from the new list in the existing background task. It needs no access to the deleted files.

The fork's `extension_activation.rs` (+13/−1) supplies the removal paths. `extension_store_test/activation.rs` (+77/−0) checks the order of three providers across upgrade, disable, re-enable and uninstall.

## EM1: Avoid redundant index rebuilds {#em1-index-rebuilds}

`index.json` keeps upstream's winners and adds an optional `displaced` field. It records earlier providers of the same language, theme or icon theme names and the IDs disabled at rebuild time. The fork omits the field when no names collide and nothing is disabled. Upstream ignores the extra field. The fork restores the last active provider from the cache without scanning extension directories.

The watcher skips edits inside disabled extensions but still handles extension folders appearing or disappearing. Direct edits can leave installed metadata stale until re-enable or another rebuild. Zed's own upgrades explicitly request a reload, so their metadata stays current.

If the disabled IDs changed while Zed was closed, the store rebuilds once before activating newly enabled extensions. This prevents stale names from loading after a skipped edit. A cache without `displaced` counts as having no disabled IDs, so upstream caches need no rebuild at default settings.

- `crates/extension_host/src/extension_host.rs` (+12/−12) filters watcher events before enqueueing, captures settings before the background scan and saves `displaced`. Both callers pass only the index and context to `extensions_updated` again.
- `crates/extension_host/src/extension_store_test.rs` (+5/−0) initializes the optional field in upstream fixtures.
- The fork's `extension_activation.rs` (+67/−46) shares the disabled map with the watcher and consumes `displaced` during activation. `extension_store_test/activation.rs` (+197/−26) covers directory changes, skipped edits, offline re-enable, upgrades, cache migration and fallbacks.

## EM1: Stop local debug sessions when their provider disappears {#em1-debug-sessions}

Disabling or uninstalling an extension stops its running local debug sessions if no extension still provides the adapter name. This fixes an upstream bug: uninstall removed the adapter but left its sessions running. The debug console names the provider and adapter before the session takes the same shutdown path as Stop. Local changes leave remote and collaboration sessions alone.

The session starts listening at `boot`. If the user disables the extension while `get_binary` downloads the adapter, the session can miss the removal and start anyway. An upgrade keeps sessions running if an extension registers the adapter again. If the new WASM drops the adapter or fails to load, sessions stop.

Upstream's `DapRegistry` stores only the last adapter registered under each name. Installing a second provider keeps the first provider's session running. Disabling the first provider then removes the second provider's registration too, because upstream unregisters by name.

- `crates/dap/src/adapters.rs` (+4/−0) gives `DebugAdapter::extension_id()` a default of `None`. Built-in adapters need no changes.
- `crates/debug_adapter_extension/src/extension_dap_adapter.rs` (+4/−0) returns the manifest ID. `crates/debug_adapter_extension/src/debug_adapter_extension.rs` (+6/−2) protects a same-name built-in only when the extension declared the adapter but never registered it.
- `crates/project/src/debugger/session.rs` (+13/−0, including two test-only lines) subscribes at boot and drops the subscription on shutdown. A child or restarted session can finish connecting after shutdown because it doesn't store its boot task. The session closes that client before it can enter `Running`. The fork's `session/extension_adapter.rs` waits for `ExtensionsInstalledChanged` before checking for a provider and lets tests pause a connected client before initialization.
- `crates/extension_host/Cargo.toml` and `Cargo.lock` (+1/−0 each) add the existing debug adapter proxy to tests only. `crates/extension_host/src/extension_store_test.rs` (+3/−3) lets the fake extension take an ID. The fork's `extension_store_test/activation/debug_sessions.rs` exercises disable, uninstall, provider replacement and a built-in name collision.
