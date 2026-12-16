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
