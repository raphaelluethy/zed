# Dynamic UI

This crate shares validation and rendering across the built-in agent and external agents. See the [Agent Panel examples](../../docs/src/ai/agent-panel.md#interactive-code-graphs-code-graphs) for the wire formats.

- `code_graph` owns the `render_code_graph` schema, payload limits and conversion to a portable Markdown fence. Both the native tool and the ACP bridge use it.
- `a2ui` applies messages to bounded, thread-local surfaces. Its Zed-specific `Chart` and `Table` components use the same graph parser.
- The optional `renderer` feature adds GPUI controls, graph layout, editor navigation and tabs. The host implements `GraphHost` and `FormHost` to connect a thread to its workspace and message editor. The crate has no dependency on the agent or its transports.

Keep transport and transcript handling in their host crates. A new chart kind needs a schema entry, validation, rendering and test cases here. The UI only resolves project files on click. Graph views cache their parsed input and layout while visible.

Run `cargo test -p dynamic_ui --lib` for protocol tests and `cargo test -p dynamic_ui --features renderer --lib` for layout tests. Run `cargo test -p agent_ui --lib code_graph` and `cargo test -p agent_ui --lib a2ui` for the host integration.
