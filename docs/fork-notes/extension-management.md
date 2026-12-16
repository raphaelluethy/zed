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

`index.json` keeps upstream's format and records only the winning provider for each name. Before filtering the cache, the store requests a rebuild only if a disabled extension owns a language, theme or icon theme and an active extension provides the same category. If the cache is also stale, the reload loop combines both requests into one rebuild. Grammar names alone never trigger a rebuild.

`extension_management.rs` builds the shared menu entries and writes preferences through the settings file queue. A development extension has only the local activation toggle. Its gallery counterpart has no management actions.

Upstream's snippet registry has no unregister operation. As with uninstalling an extension, disabling it leaves its loaded snippets available until restart.

## EM2: Recommend extensions for trusted projects

Each visible worktree can recommend extensions in its root `.zed/settings.json`. Upstream's trust handling determines which files reach the settings store. Collaboration guests never subscribe. For remote projects the client installs extensions and upstream syncs eligible ones to the server.

Upstream files to check during a sync:

- `crates/settings_content/src/project.rs` parses `recommended_extensions` in the project section. The user extension section doesn't apply to project files.
- `crates/settings/src/vscode_import.rs` leaves the new project field unset on import.
- `crates/project/src/project.rs` exposes the project's settings observer so a workspace can subscribe to its own `LocalSettingsUpdated` events.
- `crates/extension_host/src/extension_host.rs` exposes the existing latest-version install as a task. Other callers still detach it. Install All awaits each task and reports failed IDs after trying the rest.
- `crates/extensions_ui/Cargo.toml` uses `serde_json` to encode connection identities. It and `Cargo.lock` list the workspace dependencies for building a test extension archive in memory.
- `crates/extensions_ui/src/extensions_ui.rs` registers the workspace observer and handles comma-separated `id:` searches in both local and remote results.
- `crates/extensions_ui/src/extension_suggestions.rs` shares the existing GPUI test setup and disk installation helper.
- `docs/src/extensions/installing-extensions.md` explains the prompt and dismissal.
- `docs/src/reference/all-settings.md` documents the project setting, limit and user opt-out.

The fork's `extension_management/recommendations.rs` coalesces workspace open, worktree changes and local settings updates over 250 ms. Without recommendations, the check reads one in-memory settings entry per visible root and stops. Otherwise, `extension_activation.rs` lets it wait for the first index and exclude suppressed IDs. Disabled extensions remain installed in that index.

Only a visible prompt subscribes to `ExtensionsUpdated`. It drops IDs installed elsewhere and closes when none remain. Zed skips IDs the user has set to install automatically and checks `suggest_extensions` again before showing the prompt.

The notification and KV store share a key made from the root path and explicit local, SSH, WSL or Docker identity. Dismiss and Install All close matching prompts in every window. Only one Install All run can hold a given key at a time. Zed reads and writes KV in the background. The saved value is the sorted, deduplicated list of valid recommended IDs, including installed ones. Installing one extension therefore leaves a dismissal intact.

`extension_management.rs` limits lists to 100 entries. The gallery API doesn't search multiple exact IDs in one query, so for multiple IDs View Extensions fetches versions in batches of four and shows each ID's latest compatible release. Single IDs still use upstream's search. Neither path runs an update check.
