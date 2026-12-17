# Zed

[![Zed](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/zed-industries/zed/main/assets/badge/v0.json)](https://zed.dev)
[![CI](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml/badge.svg)](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml)

Welcome to Zed, a high-performance, multiplayer code editor from the creators of [Atom](https://github.com/atom/atom) and [Tree-sitter](https://github.com/tree-sitter/tree-sitter).

## What's in this fork

- [Interactive code graphs](#interactive-code-graphs): agents draw clickable dependency maps, charts and tables that link to source lines.
- [Agent tabs](#agent-tabs): move an Agent Panel thread into an editor tab.
- [Language server and debugger tools for agents](#language-server-and-debugger-tools-for-agents): agents query symbols, references, call paths and diagnostics, and inspect paused debug sessions.
- [Language servers](#language-servers): extension servers get type hierarchies, selection ranges, symbol IDs, library sources and inline completions.
- [Editor and installation](#editor-and-installation): cursor thickness and animation settings, and a side-by-side **Ved** install.
- [Pull request review](#inspired-by-lathe): review GitHub pull requests and GitLab merge requests in Zed.
- [Git Graph and Git Panel actions](#inspired-by-lathe): compare commits, merge, rebase, cherry-pick, revert, reset and drop commits with **Undo**, plus interactive rebase.
- [Git Explorer and Git Activity](#inspired-by-lathe): browse branches, worktrees and stashes, and track running Git operations.
- [Merge conflict editor](#inspired-by-lathe): resolve conflicts in a dedicated tab with word-level diffs and an optional base pane.
- [Search Everywhere](#inspired-by-lathe): find files, symbols and actions from one picker with previews.
- [Extension controls](#inspired-by-lathe): disable extensions, set auto-update per extension and let projects recommend extensions.
- [External agent edit review](#inspired-by-lathe): **Keep** or **Reject** edits that external agents write to disk.

### Interactive code graphs

Ask “Map the dependencies behind this feature and link each step to its source.” The built-in Ask and Write profiles and compatible ACP agents share the `render_code_graph` tool.

Choose **Open Graph in Tab** to pan and zoom in the editor. Click a linked step to jump to its file and line in the same pane. Use the **Back** arrow to return to the map. You can also click linked table rows, bars and points on line or scatter plots. The [dynamic_ui crate](./crates/dynamic_ui) renders graphs, charts and tables natively in GPUI.

[Watch the agent reply pipeline walkthrough with a scripted agent (28s, MP4)](./.github/assets/interactive-code-graphs.mp4?raw=1) · [Try the graph and table examples](./docs/src/ai/agent-panel.md#interactive-code-graphs-code-graphs)

![An interactive map of the agent reply pipeline beside a linked table of source files](./.github/assets/agent-graphs-and-tables.png)

### Agent tabs

Choose **Open Agent Panel in Tab** from the Agent Panel’s **…** menu to move the current thread into an editor tab. Drag the tab to another pane or close it to return to the dock. Your draft and any running turn stay with the thread.

### Language server and debugger tools for agents

In **Ask** or **Write**, try “Find the callers of this function and draw a clickable map.” The agent can query Zed’s language servers for symbols, references, call paths, type hierarchies and diagnostics. The separate rename tool remains enabled in Write.

In **Write**, pause a local debugging session and ask “Why did we stop here? Show the call stack and inspect the locals.” The built-in agent follows your debugger tool permissions. Compatible ACP agents use their own tool policies.

[Watch a scripted ACP agent find a Rust definition and set a breakpoint in Zed (21s, MP4)](./.github/assets/agent-project-tools.mp4?raw=1)

[See the tool examples](./docs/src/ai/tools.md#lsp_query) · [Use these tools with ACP agents](./docs/src/ai/external-agents.md#language-servers-and-debugging-project-tools) · [Reuse an ACP Registry icon](./docs/src/ai/external-agents.md#reuse-an-acp-registry-icon-custom-agent-registry-icon)

### Language servers

Language server extensions can use the same LSP features as built-in servers. Install your preferred extension and select its server ID in [language settings](./docs/src/configuring-languages.md#configuring-language-servers).

- Navigate type hierarchies with **Go to Supertype** and **Go to Subtype**, expand selections using server-provided ranges, and copy a symbol’s identifier with **Copy Symbol ID**.
- Open read-only library sources such as `jar:` and `jrt:` documents, resolve workspace symbols on demand, and undo edits made by completion commands.
- Use local servers for notebook synchronization, debugger inline values and inline completions. To enable inline completions, set `"edit_predictions": { "provider": "lsp" }`.

Go to Supertype, Go to Subtype and Copy Symbol ID have no default key binding. To try them, add this to your `keymap.json` (on Linux and Windows, use `ctrl-k` instead of `cmd-k`). Expand and shrink selection use the server’s selection ranges when it provides them, and the syntax tree otherwise, so their default bindings already use them.

```json
[
  {
    "context": "Editor",
    "bindings": {
      "cmd-k [": "editor::GoToSupertype",
      "cmd-k ]": "editor::GoToSubtype",
      "cmd-k y": "editor::CopySymbolId",
      "cmd-k =": "editor::SelectLargerSyntaxNode",
      "cmd-k -": "editor::SelectSmallerSyntaxNode"
    }
  }
]
```

Support depends on the server’s capabilities. The [LSP coverage notes](./crates/lsp/README.md) describe registration, save and file operations, partial results and remaining limits.

### Editor and installation

- Adjust `cursor_bar_thickness` or `cursor_underline_thickness`. Set `"cursor_animation": { "enabled": true, "short_moves_only": true }` to animate small cursor movements while keeping longer jumps immediate.
- Install the fork as **Ved** alongside Zed Nightly, with a red icon, no auto-updates, and the `zed` command. It still signs in to your Zed account and uses Zed's Nightly remote server, on [Linux](./docs/src/development/linux.md) or [macOS](./docs/src/development/macos.md).

### Inspired by Lathe

These features take their idea from [Lathe](https://github.com/paterschris/lathe) ([feature list](https://github.com/paterschris/lathe/blob/main/docs/features.md)). We rebuilt them on Zed's own panels, editors and Git support instead of copying Lathe's code.

- Review GitHub pull requests and GitLab merge requests in the [Pull Requests panel](./docs/src/git.md#pull-request-panel-pull-request-panel). Switch accounts per workspace.
- Read diffs and comment threads, reply, approve changes or request revisions.
- [Disable an extension](./docs/src/extensions/installing-extensions.md#disabling-extensions-disabling-extensions) without uninstalling it, and turn [auto-update](./docs/src/extensions/installing-extensions.md#automatic-updates-automatic-updates) on or off per extension.
- Let a project [recommend extensions](./docs/src/extensions/installing-extensions.md#recommending-extensions-for-a-project-recommended-extensions), which Zed offers to install when you trust it.
- Use [Search Everywhere](./docs/src/finding-navigating.md#search-everywhere-search-everywhere) to find files, symbols and actions, and preview files and symbol definitions before opening them.
- [Compare any two commits](./docs/src/git.md#compare-commits-compare-commits) from the Git Graph.
- Use the [right-click menus](./docs/src/git.md#branch-and-commit-menus) in the Git Graph and Git Panel to merge, rebase, cherry-pick, revert, reset, drop a commit or delete a branch, with **Undo** for each action.
- Drag a branch in the Git Graph to preview a rebase, or use [interactive rebase](./docs/src/git.md#interactive-rebase-interactive-rebase) to reorder, reword or squash commits.
- [Stash selected files](./docs/src/git.md#creating-stashes) from the Git Panel.
- Browse branches, worktrees and stashes in the Git Panel's [Explorer tab](./docs/src/git.md#git-explorer-git-explorer). Right-click a row for actions.
- Switch repositories, fetch or pull them all, and stage or unstage individual hunks in the [Git Panel](./docs/src/git.md#git-panel).
- Track running operations in the [Git Activity panel](./docs/src/git.md#git-activity-git-activity).
- Start and finish Git Flow features, releases and hotfixes from the command palette, with **Undo**.
- Back up files you discard in the Git Panel and restore them with **Undo** (off by default; turn on **Stash Before Discard** in the Settings Editor).
- Resolve merge, rebase, cherry-pick and revert conflicts in a dedicated tab, then **Continue**, **Abort** or, outside merges, **Skip**.
- Jump between conflicts and pick a side for each one. Compare both versions with the result using word-level diffs and an optional base pane.
- Merge text files marked `-merge` even when Git leaves no conflict markers, or [use Ved as Git's external merge tool](./docs/src/git.md#use-ved-as-gits-merge-tool-external-merge-tool).
- [Review edits that external agents write to disk](./docs/src/ai/agent-panel.md#review-external-agent-edits-review-external-agent-edits) with **Keep** and **Reject** (off by default; turn on **Review External Agent Edits** in the Settings Editor).

![Zed screenshot](./assets/readme/screenshot.png)

---

## Upstream Zed

### Installation

On macOS, Linux, and Windows you can [download Zed directly](https://zed.dev/download) or install Zed via your local package manager ([macOS](https://zed.dev/docs/installation#macos)/[Linux](https://zed.dev/docs/linux#installing-via-a-package-manager)/[Windows](https://zed.dev/docs/windows#package-managers)).

Other platforms are not yet available:

- Web ([tracking discussion](https://github.com/zed-industries/zed/discussions/26195))

### Developing Zed

- [Building Zed for macOS](./docs/src/development/macos.md)
- [Building Zed for Linux](./docs/src/development/linux.md)
- [Building Zed for Windows](./docs/src/development/windows.md)

### Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for ways you can contribute to Zed.

Also... we're hiring! Check out our [jobs](https://zed.dev/jobs) page for open roles.

### Licensing

Zed source code is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked.

License information for third party dependencies must be correctly provided for CI to pass.

We use [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) to automatically comply with open source licenses. If CI is failing, check the following:

- Is it showing a `no license specified` error for a crate you've created? If so, add `publish = false` under `[package]` in your crate's Cargo.toml.
- Is the error `failed to satisfy license requirements` for a dependency? If so, first determine what license the project has and whether this system is sufficient to comply with this license's requirements. If you're unsure, ask a lawyer. Once you've verified that this system is acceptable add the license's SPDX identifier to the `accepted` array in `script/licenses/zed-licenses.toml`.
- Is `cargo-about` unable to find the license for a dependency? If so, add a clarification field at the end of `script/licenses/zed-licenses.toml`, as specified in the [cargo-about book](https://embarkstudios.github.io/cargo-about/cli/generate/config.html#crate-configuration).

## Sponsorship

Zed is developed by **Zed Industries, Inc.**, a for-profit company.

If you’d like to financially support the project, you can do so via GitHub Sponsors.
Sponsorships go directly to Zed Industries and are used as general company revenue.
There are no perks or entitlements associated with sponsorship.
