---
title: Installing Extensions
description: "Browse, install, and manage extensions from the Zed Extension Gallery."
---

# Installing Extensions {#installing-extensions}

Extensions add functionality to Zed, including languages, themes, and AI tools. Browse and install them from the Extension Gallery.

Open the Extension Gallery with {#kb zed::Extensions}, or select "Zed > Extensions" from the menu bar.

## Disabling Extensions {#disabling-extensions}

Choose **Disable** from an installed extension's `⋯` menu to stop using it without uninstalling it. Zed unloads the extension and stops syncing it to remote servers. Select **Enable** on the extension card to load it again.

If the extension provides snippets, you can still use them until you restart Zed.

By default, Zed enables all installed extensions. To disable one in `settings.json`, set its ID to `true` in `disabled_extensions`. Remove the entry or set it to `false` to enable it again.

```json [settings]
{
  "disabled_extensions": {
    "html": true
  }
}
```

## Automatic Updates {#automatic-updates}

Zed automatically updates installed extensions by default, even while they're disabled. Choose **Turn Off Auto-Update** or **Turn On Auto-Update** from an extension's `⋯` menu to change its update policy. Development extensions don't receive automatic updates.

Set `extension_auto_update` in `settings.json` to change the default. Entries in `auto_update_extensions` override it. For example, to update only the HTML extension:

```json [settings]
{
  "extension_auto_update": false,
  "auto_update_extensions": {
    "html": true
  }
}
```

Choosing **Install Another Version...** turns off automatic updates for that extension. To resume updates, choose **Turn On Auto-Update**.

## Installation Location

- On macOS, extensions are installed in `~/Library/Application Support/Zed/extensions`.
- On Linux, they are installed in either `$XDG_DATA_HOME/zed/extensions` or `~/.local/share/zed/extensions`.
- On Windows, the directory is `%LOCALAPPDATA%\Zed\extensions`.

This directory contains two subdirectories:

- `installed`, which contains the source code for each extension.
- `work` which contains files created by the extension itself, such as downloaded language servers.

## Auto-installing

To automate extension installation/uninstallation see the docs for [auto_install_extensions](../reference/all-settings.md#auto-install-extensions).
