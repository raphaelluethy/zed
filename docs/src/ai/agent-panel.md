---
title: AI Coding Agent - Zed Agent Panel
description: Use Zed's AI coding agent to generate, refactor, and debug code with tool calling and multi-model support.
---

# Agent Panel

The Agent Panel is where you interact with AI agents that can read, write, and run code in your project.
It's the core of Zed's AI code editing experience — use it for code generation, refactoring, debugging, documentation, and general questions.

Open it with {#action agent::NewThread} from [the Command Palette](../command-palette.md) or click the ✨ icon in the status bar.

To work alongside your files, choose **Open Agent Panel in Tab** from the panel's `…` menu or the **View** menu, or run {#action agent::OpenAgentPanelInTab}.
The tab keeps your current thread and unsent prompt. You can drag it to another pane, and running the action again focuses the same tab.
Closing the tab returns the Agent Panel to its dock. Any running turn continues.

## Getting Started {#getting-started}

If you're using the Agent Panel for the first time, configure either a model for the [Zed Agent](./zed-agent.md) or an [External Agent](./external-agents.md).

- Use [LLM Providers](./llm-providers.md) for Zed-hosted models, API access, subscriptions, gateways, and local models.
- Use [External Agents](./external-agents.md) for ACP-integrated agents.
- Use [AI Quick Start](./quick-start.md) if you are not sure which path to choose.

## Overview {#overview}

With an LLM provider or External Agent configured, type in the message editor and press `enter` to submit.
Expand the editor with {#kb agent::ExpandMessageEditor} if you need more room.

Responses stream in with indicators showing [which tools](./tools.md) the model is using.
The sections below cover what you can do from here.

> Note that some Agent Panel features may not be available for every External Agent. Restoring threads from history, token usage display, and similar features depend on the agent integration.
> Their availability varies depending on the agent.

### Creating New Threads {#new-thread}

By default, the Agent Panel uses Zed's first-party agent.

Start a new thread with {#kb agent::NewThread}, or open the "New Thread…" menu using the agent selector button on the left (in the empty state) or the `+` icon in the top-right of the panel toolbar. You can also open that menu with {#kb agent::ToggleNewThreadMenu}.

From the "New Thread…" menu you can:

- Pick **Zed Agent** or any installed [External Agent](./external-agents.md) to start a new thread with that agent.
- Choose **New From Summary** to start a fresh Zed Agent thread seeded with a summary of the current conversation — useful for compacting long threads as you approach the context window limit.
- Choose **Terminal** to open a terminal thread directly in the Agent Panel — see [Terminal Threads](#terminal-threads) for details.

{#action agent::NewExternalAgentThread} creates a new thread with the specified External Agent id.

You can also start a new thread from the [Threads Sidebar](./parallel-agents.md#threads-sidebar), scoped to a specific project — see [Running Multiple Threads](./parallel-agents.md#running-multiple-threads).

### Managing Multiple Threads {#multiple-threads}

You can run multiple agent threads at once, each working independently with its own agent, context window, and conversation history. Open the Threads Sidebar with {#kb multi_workspace::ToggleWorkspaceSidebar} to see all your threads grouped by project. Click any thread to switch to it, or use the thread switcher ({#kb agents_sidebar::ToggleThreadSwitcher}) to cycle between recent threads without opening the sidebar.

Threads you're no longer working on can be archived by hovering over them in the sidebar and clicking the archive icon, or selecting them and pressing {#kb agent::ArchiveSelectedThread}. The Thread History holds all your threads across all projects, sorted chronologically, and you can restore them at any time.

If two threads might edit the same files, you can isolate one in a new Git worktree. Use the worktree picker in the title bar to pick which worktree the agent runs in, or create a new one. See [Worktree Isolation](./parallel-agents.md#worktree-isolation) for details.

For more details on the Threads Sidebar and managing multiple projects, see [Parallel Agents](./parallel-agents.md).

### Editing Messages {#editing-messages}

Any message that you send to the model is editable.
You can click on the card that contains your message and re-submit it with an adjusted prompt and/or new pieces of context.

### Queueing Messages

Messages sent while the agent is in the generating state get, by default, queued.

By default, queued messages get sent once the agent finishes generating. If you want a queued message to reach the Zed Agent sooner—interrupting it at its next step (usually between a tool call and a response) rather than waiting for it to finish—toggle "Steer" on that message. Steering is only available for the Zed Agent, since Zed can't detect turn boundaries for external agents.

You can edit or remove (an individual or all) queued messages.
You can also still interrupt the agent immediately if you want by either clicking on the stop button or by clicking the "Send Now" (double-enter) on a queued message.

### Language servers and debugging {#project-tools}

In a trusted project, select a function and ask “Which paths lead here? Use the language server and draw a clickable call graph.” The **Ask** and **Write** profiles include [`lsp_query`](./tools.md#lsp_query). Results depend on the capabilities of the language server for that file.

For runtime questions, start a local debugging session, pause at a breakpoint and choose **Write**. Try “Show the stack and explain how we reached this line. Leave the program paused.” The [`debugger` tool](./tools.md#debugger) asks for one-time approval before sharing variable values, changing breakpoints or controlling execution. [Compatible external agents](./external-agents.md#project-tools) ask for approval on every call.

### Interactive code graphs {#code-graphs}

Ask “Map how checkout decides whether delivery is free. Link each step to its source.” The agent needs access to the relevant project files to identify the right lines.

The built-in Ask and Write profiles include `render_code_graph`. You can also enable it in a custom profile. [Compatible external agents](./external-agents.md#interactive-graphs) receive the same tool through MCP. Existing Mermaid blocks still render.

Hover over a node to highlight its connections. Drag the background to pan, use **−** and **+** to zoom, or click the percentage to fit the graph to the available width.

Choose **Open Graph in Tab** to explore the map in the editor. From a graph or Agent tab, click a linked node to switch to its file and line in the same pane. Use the **Back** arrow to return to the map with your selection and zoom intact. The default editor shortcuts are Ctrl+Alt+Minus on Linux, Alt+Left on Windows and Ctrl+Minus on macOS. If the Agent Panel is docked, it stays visible while the file opens in the editor.

The agent supplies the map and line numbers. Check the surrounding code if the file has changed. Links must resolve to an existing regular file in the project. Ambiguous paths and links through symlinks are rejected.

Agents can include a `zed-graph` fenced block in an ordinary Markdown reply. For example, this graph shows how a Go program chooses a delivery fee.

````markdown
```zed-graph
{
  "title": "Delivery pricing",
  "nodes": [
    {"id":"cart","label":"Calculate shipping","file":"main.go","line":7},
    {"id":"fee","label":"Check cart total","file":"delivery.go","line":10},
    {"id":"free","label":"Free delivery","detail":"Return $0","file":"delivery.go","line":11},
    {"id":"standard","label":"Standard fee","detail":"Return $5","file":"delivery.go","line":13}
  ],
  "edges": [
    {"from":"cart","to":"fee","label":"calls"},
    {"from":"fee","to":"free","label":"$50 or more"},
    {"from":"fee","to":"standard","label":"Under $50"}
  ]
}
```
````

Give each node a unique `id` and a `label`. An optional `detail` adds a short description. Use project-relative paths with forward slashes and count lines from 1. Omit `file` and `line` for conceptual steps. Edges connect node IDs and can have labels.

For file metrics, ask for a bar chart. Use `"kind": "bar"`, supply a nonnegative numeric `value` per node and omit the edges. The optional `unit` applies to all bars. Click a bar to open its source. The agent supplies the measurements.

````markdown
```zed-graph
{
  "title": "Go source size",
  "kind": "bar",
  "unit": "lines",
  "nodes": [
    {"id":"tests","label":"Delivery tests","file":"delivery_test.go","line":5,"value":26},
    {"id":"fee","label":"Delivery rules","file":"delivery.go","line":9,"value":14},
    {"id":"cart","label":"Checkout","file":"main.go","line":5,"value":13}
  ]
}
```
````

Ask “Show the thresholds in a table and link each rule to its implementation.” A table accepts one to six columns. The first column uses the node label. Supply a string in `cells` for each remaining column.

````markdown
```zed-graph
{
  "kind": "table",
  "title": "Delivery rules",
  "columns": ["Cart total", "Delivery"],
  "nodes": [
    {"id":"low","label":"Below $50","cells":["Standard"],"file":"delivery.go"},
    {"id":"high","label":"$50 or more","cells":["Free"],"file":"delivery.go"}
  ]
}
```
````

For a line chart or scatter plot, set `kind` to `line` or `scatter`. Each node takes numeric `x` and `value` coordinates. Line charts connect points in the supplied order. You can give each axis a unit and attach a file and line to any point.

````markdown
```zed-graph
{
  "kind": "line",
  "title": "Sample build times",
  "x_unit": "run",
  "unit": "seconds",
  "nodes": [
    {"id":"a","label":"Cold","x":1,"value":18},
    {"id":"b","label":"Warm","x":2,"value":6},
    {"id":"c","label":"Incremental","x":3,"value":4}
  ]
}
```
````

Each graph accepts up to 64 KiB of JSON, 64 nodes and 128 edges. Incomplete or invalid graphs remain visible as source code.

### Interactive agent responses {#a2ui}

An agent can reply with a native [A2UI](https://a2ui.org/concepts/messages/) form. Checkboxes and short text fields update the form locally. A button puts a JSON `action` in the empty message editor for you to review and send. It includes the event's resolved context. Leave secrets out of forms.

For example, ask the agent to reply with **only** this fenced block, then handle the action in your next message.

````markdown
```a2ui
{"version":"1.0","createSurface":{"surfaceId":"review","dataModel":{"tests":true},"components":[
  {"id":"root","component":"Column","children":["title","tests","submit"]},
  {"id":"title","component":"Text","text":"Review options","variant":"h3"},
  {"id":"tests","component":"CheckBox","label":"Include tests","value":{"@path":"/tests"}},
  {"id":"submit","component":"Button","child":"label","action":{"event":{"name":"review","context":{"tests":{"@path":"/tests"}}}}},
  {"id":"label","component":"Text","text":"Prepare review"}
]}}
```
````

Agents can also send an ACP text resource with MIME type `application/a2ui+json`. Each block accepts a JSON object, array, or newline-separated messages. In later replies, use the same `surfaceId` with `updateComponents`, `updateDataModel`, or `deleteSurface`. For example, send `{"version":"1.0","updateDataModel":{"surfaceId":"review","path":"/tests","value":false}}` in a new `a2ui` fence. The latest message shows the live form. Restoring history replays agent messages and discards local edits.

Zed supports a subset of the Basic catalog for 1.0 and v0.9.x (use `path` instead of `@path` for v0.9.x). Use `Card`, `Column`, `Row`, `Divider`, plain `Text`, bound `CheckBox` and `TextField`, and event `Button` with a `Text` child. Zed does not run functions, fetch media, or share the full model. Invalid or unsupported blocks show their source. Limits include 64 KiB and 64 messages per block, 128 blocks totaling 256 KiB per thread, and eight live surfaces with up to 128 components each.

This fork also supports `Table` and `Chart` as Zed extensions to A2UI. A surface can include up to four graphs or tables. Use a [graph object](#code-graphs) as `data` or bind it to a model path. For example, this table can be refreshed by sending `updateDataModel` for `/files`.

````markdown
```a2ui
{"version":"1.0","createSurface":{
  "surfaceId":"changes",
  "dataModel":{"files":{"kind":"table","columns":["File","Status"],"nodes":[
    {"id":"fee","label":"delivery.go","cells":["Modified"],"file":"delivery.go"}
  ]}},
  "components":[{"id":"root","component":"Table","data":{"@path":"/files"}}]
}}
```
````

### Context Menu {#context-menu}

Right-click on any agent response in the thread view to access a context menu with the following actions:

- **Copy**: Copies the currently selected text as plain text (available when text is selected).
- **Copy as Markdown**: Copies the currently selected text as Markdown (available when text is selected).
- **Copy This Agent Response**: Copies the full text of the agent response you right-clicked on.
- **Scroll to Top / Scroll to Bottom**: Scrolls to the beginning or end of the thread, depending on your current position.
- **Open Thread as Markdown**: Opens the entire thread as a Markdown file in a new tab.

### Navigating the Thread {#navigating-the-thread}

In long conversations, use the scroll arrow buttons at the bottom of the panel to jump to your most recent prompt or to the very beginning of the thread. You can also scroll the thread using arrow keys, Page Up/Down, Home/End, and Shift+Page Up/Down to jump between messages, when the thread pane is focused.

When focus is in the message editor, you can also use {#kb agent::ScrollOutputPageUp}, {#kb agent::ScrollOutputPageDown}, {#kb agent::ScrollOutputToTop}, {#kb agent::ScrollOutputToBottom}, {#kb agent::ScrollOutputLineUp}, and {#kb agent::ScrollOutputLineDown} to navigate the thread, or {#kb agent::ScrollOutputToPreviousMessage} and {#kb agent::ScrollOutputToNextMessage} to jump between your prompts.

### Thread titles {#thread-titles}

Thread titles are auto-generated based on the content of the conversation.
But you can also edit them manually by clicking the title and typing, or regenerate them by clicking the "Regenerate Thread Title" button in the ellipsis menu in the top right of the panel.
To stop Zed Agent thread titles from being generated automatically, set `agent.auto_generate_thread_titles` to `false`. Threads then use the first line of your first message as their title.

### Following the Agent {#following-the-agent}

Follow the agent as it reads and edits files by clicking the crosshair icon at the bottom left of the panel.
Your editor will jump to each file the agent touches.

You can also hold `cmd`/`ctrl` when submitting a message to automatically follow.

### Keeping the System Awake {#prevent-idle-sleep}

While an agent thread is running, Zed asks the operating system not to idle-sleep, so long-running turns are not interrupted when you step away.
The display can still turn off and the screen can still lock; only system sleep is held back, and only while a thread is generating, not while it waits for your confirmation.

Turn this off with the `agent.prevent_idle_sleep` setting.
If the operating system rejects the request, Zed logs the reason and continues without it.

### Get Notified {#get-notified}

If you send a prompt to the Agent and then put Zed in the background, you can choose to be notified when its generation wraps up via:

- a visual desktop notification from your operating system
- a sound notification

These notifications can be used together or individually, and you can use the `agent.notify_when_agent_waiting` and `agent.play_sound_when_agent_done` settings keys to customize that, including turning both off entirely.

In the Settings Editor, set **Notify When Agent Waiting** to **Always** or **Never**.
Notifications appear only when the agent's status is not visible in the active window.
Your operating system controls their placement and whether they are allowed to appear.
The older `primary_screen` and `all_screens` values still enable notifications, but no longer control which screen displays them.

### Reviewing Changes {#reviewing-changes}

Once the agent has made changes to your project, the panel will surface which files, how many of them, and how many lines have been edited.

To see which files specifically have been edited, expand the accordion bar that shows up right above the message editor or click the `Review Changes` button ({#kb agent::OpenAgentDiff}), which opens a special multi-buffer tab with all changes.

You can accept or reject each individual change hunk, or the whole set of changes made by the agent.

Edit diffs can also appear inline in individual files with the same
keep/reject hunk controls as the multi-buffer review pane. This temporarily overrides the buffer's git diff while review is active. Enable it by setting `agent.single_file_review` to `true` in your settings.

## Terminal Threads {#terminal-threads}

The Agent Panel can host Terminal Threads alongside your agent threads. For opening, closing, notifications, terminal titles, and CLI/TUI-specific setup, see [Terminal Threads](./terminal-threads.md).

## Adding Context {#adding-context}

The agent can search your codebase to find relevant context, but providing it explicitly improves response quality and reduces latency.

Add context by typing `@` in the message editor.
You can mention files, directories, symbols, previous threads, [skills](./skills.md), diagnostics, branch diffs, and URLs to fetch.

When you paste multi-line code selections copied from a buffer, Zed automatically formats them as @-mentions with the file context.
To paste content without this automatic formatting, use {#kb agent::PasteRaw} to paste raw text directly.

### Selection as Context

Additionally, you can also select text in a buffer or terminal and add it as context by using the {#kb agent::AddSelectionToThread} keybinding, running the {#action agent::AddSelectionToThread} action, or choosing the "Selection" item in the `+` menu in the message editor.

### Images as Context

It's also possible to attach images in your prompt for providers that support vision models.
OpenAI GPT-4o and later, Anthropic Claude 3 and later, Google Gemini 1.5 and 2.0, and Bedrock vision models (Claude 3+, Amazon Nova Pro and Lite, Meta Llama 3.2 Vision, Mistral Pixtral) all support image inputs.

To add an image, you can either search in your project's folder by @-mentioning it, or drag it from your file system directly into the Agent Panel message editor.
Copying an image and pasting it is also supported.

## Token Usage and Compaction {#token-usage}

Zed surfaces how many tokens you are consuming for your currently active thread near the profile selector in the panel's message editor.

Zed automatically compacts long Zed Agent threads as they approach the configured token threshold. Compaction summarizes earlier messages and replaces them in the model context with that summary, leaving more room for the next turn. The thread shows a **Context Compacted** entry that you can expand to inspect the summary. You can compact manually by typing `/compact` in the message editor.

If the selected model's context window is too small for automatic compaction (less than 80000 tokens), a banner appears above the message editor as you approach the token limit. Use **Start New Thread** from that banner, or choose **New From Summary** from the New Thread menu (the `+` button on the top right), to continue in a new thread seeded with a summary. You can also @-mention a past thread in a new one.

Configure automatic compaction with `agent.auto_compact`. See [Agent Settings](./agent-settings.md#automatic-compaction) for options.

## Changing Models {#changing-models}

After you've configured your LLM providers—either via [API access](./use-api-access.md) or through [Zed-hosted models](../account/zed-hosted-models.md)—you can switch between their models by clicking on the model selector on the message editor or by using the {#kb agent::ToggleModelSelector} keybinding.

Picking a model in the Zed Agent also saves it as `agent.default_model`, so new threads start with it. Thinking, effort, and fast mode changes are saved too when the thread is on your default model.

To change the model, profile, or thinking effort for the current thread only, pick it with {#kb menu::SecondaryConfirm} instead of `Enter`, or hold `Cmd` on macOS (`Ctrl` on Linux and Windows) while you click it. The thread is then thread-only: nothing you change in it is saved as a default, and a dot appears next to the selectors. To leave thread-only mode, click the dot and choose Reset to Defaults ({#action agent::ResetThreadToDefaults}) to go back to your defaults, or Save as Default ({#action agent::SaveThreadAsDefaults}) to make what the thread is on your new defaults.

> The same model can be offered via multiple providers - for example, Claude Sonnet 4.5 is available via Zed Pro, OpenRouter, Anthropic directly, and more.
> Make sure you've selected the correct model **_provider_** for the model you'd like to use, delineated by the logo to the left of the model in the model selector.

### Favoriting Models

You can mark specific models as favorites either through the model selector, by clicking on the star icon button that appears as you hover the model, or through your settings via the `agent.favorite_models` settings key.

Cycle through your favorites with {#kb agent::CycleFavoriteModels} without opening the model selector. This also saves the model as your default, unless the thread is thread-only.

## Using Tools and Profiles {#using-tools}

The Agent Panel supports tool calling, which enables agentic editing. Zed includes [built-in tools](./tools.md) for searching your codebase, editing files, running terminal commands, and more.

Use [Agent Profiles](./agent-profiles.md) to choose which built-in tools and MCP tools are available in a Zed Agent thread. Use [Tool Permissions](./tool-permissions.md) to control whether permission-gated tool calls are allowed, denied, or confirmed.

You can add external tools with [MCP Servers](./mcp.md).

### Model Support {#model-support}

Tool calling needs to be individually supported by each model and model provider.
Therefore, despite the presence of built-in tools, some models may not have the ability to pick them up.
You should see a "No tools" label if you select a model that falls into this case.

All [Zed-hosted models](../account/zed-hosted-models.md) support tool calling out-of-the-box.

### MCP Servers {#mcp-servers}

Similarly to the built-in tools, some models may not support all tools included in a given MCP Server.
Zed's UI will inform you about this via a warning icon that appears close to the model selector.

## Errors and Debugging {#errors-and-debugging}

If you hit an error or unusual LLM behavior, open the thread as Markdown with {#action agent::OpenActiveThreadAsMarkdown} and attach it to your GitHub issue.

You can also open threads as Markdown by clicking on the file icon button, to the right of the thumbs down button, when focused on the panel's editor.

## Feedback {#feedback}

You can rate agent responses to help improve Zed's system prompt and tools.

> **Warning:** Rating an AI response sends the conversation thread to Zed. The
> conversation thread includes your messages, AI responses, and thread metadata.
> See [Feedback and Training Data](./ai-improvement.md) and
> [AI Privacy](./privacy-and-security.md) for more information.
> **_If you don't want data persisted on Zed's servers, don't rate_**.
> We will not collect data for improving Zed's agent experience without you
> explicitly rating responses.

To help improve Zed's system prompt and tools, rate responses with the thumbs up/down controls at the end of each response.
In case of a thumbs down, a new text area will show up where you can add more specifics about what happened.

You can provide feedback on the thread at any point after the agent responds, and multiple times within the same thread.
