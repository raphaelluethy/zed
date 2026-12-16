# Extension management

## EM1: Disable extensions and control automatic updates

Keep installation, activation and update policy separate. Like Lathe, Zed still checks disabled extensions for updates so enabling one later gives you the latest compatible version. An explicit `auto_update_extensions` entry always wins, including the `false` that the version selector writes when you pin a version.

Upstream files to check during a sync:

- `crates/settings_content/src/extension.rs` declares `disabled_extensions` and `extension_auto_update` for settings files and the schema.
- `crates/extension_host/src/extension_settings.rs` reads both settings and resolves update preferences. With no overrides, updates stay on.
- `crates/extension_host/src/extension_host.rs` marks disabled entries in memory, runs the existing load/unload diff over active entries, and excludes disabled providers from theme lookup, grammar registration and recursive remote sync. The store still publishes changes to installed versions while disabled. It skips the update request when no extension qualifies.
- `crates/extension_host/src/extension_store_test.rs` initializes the in-memory mark in existing fixtures and includes the activation tests.
- `crates/extensions_ui/src/extensions_ui.rs` adds management actions to the gallery menu and gives local-only extensions a menu.
- `crates/extensions_ui/src/components/extension_card.rs` displays the Disabled chip and Enable button and disables Configure while the extension is inactive.
- `docs/src/extensions/installing-extensions.md` explains the controls and JSON settings.
- `docs/src/reference/all-settings.md` records defaults and precedence.

The new `extension_activation.rs` adapter observes changes to the disabled map and uses the store's debounced reload. `index.json` keeps upstream's format and original winners when several extensions provide the same name. A rebuild temporarily retains displaced languages, themes and icon themes so an active provider can take over in memory. Shared grammars only need a replacement path.

A cached index cannot tell us which providers it displaced. On a cached launch, the store queues one asynchronous rebuild only if a disabled extension owns a language, theme or icon theme and an active extension provides the same category. Grammar names alone never trigger a rebuild. With nothing disabled, startup makes no extra filesystem reads. `extension_management.rs` writes card preferences through the normal settings file queue.

Upstream's snippet registry has no unregister operation. As with uninstalling an extension, disabling it leaves its loaded snippets available until restart.
