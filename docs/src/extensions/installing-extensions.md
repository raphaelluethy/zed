---
title: Installing Extensions
description: "Browse, install, and manage extensions from the Zed Extension Gallery."
---

# Installing Extensions {#installing-extensions}

Extensions add functionality to Zed, including languages, themes, and AI tools. Browse and install them from the Extension Gallery.

Open the Extension Gallery with {#kb zed::Extensions}, or select "Zed > Extensions" from the menu bar.

## Recommending Extensions for a Project {#recommended-extensions}

To recommend extensions to contributors, add their IDs to `.zed/settings.json` at the root of the project and commit the file. For example:

```json [settings]
{
  "recommended_extensions": ["emmet", "gleam"]
}
```

When you trust the project, Zed offers to install missing extensions. Choose **View Extensions** to review them in the gallery or **Install All** to install them one at a time. Zed skips extensions you've set to install automatically and leaves disabled extensions disabled.

Choose **Dismiss** to skip this project's recommendations in all windows, even after you restart Zed or install one of them yourself. If the project changes the list, Zed asks again. Reordering the list has no effect.

Zed ignores lists with more than 100 entries. For remote projects, Zed installs extensions on your computer and syncs those that run on the server. Collaboration guests don't see the prompt. To turn off these prompts and file-based suggestions, set [`suggest_extensions`](../reference/all-settings.md#suggest-extensions) to `false` in your user settings.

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
