use std::sync::Arc;

use agent_client_protocol::v2::schema as acp;
use dynamic_ui::code_graph;
use gpui::{App, SharedString, Task};
use language_model::LanguageModelToolResultContent;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AgentTool, ToolCallEventStream, ToolInput};

pub struct RenderCodeGraphTool;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderCodeGraphOutput {
    Displayed,
    Error(String),
}

impl From<RenderCodeGraphOutput> for LanguageModelToolResultContent {
    fn from(output: RenderCodeGraphOutput) -> Self {
        match output {
            RenderCodeGraphOutput::Displayed => {
                "Displayed the interactive visualization in Zed.".into()
            }
            RenderCodeGraphOutput::Error(error) => error.into(),
        }
    }
}

impl AgentTool for RenderCodeGraphTool {
    type Input = Value;
    type Output = RenderCodeGraphOutput;

    const NAME: &'static str = code_graph::TOOL_NAME;

    fn description() -> SharedString {
        code_graph::DESCRIPTION.into()
    }

    fn input_schema() -> schemars::Schema {
        code_graph::schema()
    }

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Other
    }

    fn initial_title(&self, _: Result<Value, Value>, _: &mut App) -> SharedString {
        "Render code graph".into()
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<Value>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<Self::Output, Self::Output>> {
        cx.spawn(async move |_| {
            let input = input
                .recv()
                .await
                .map_err(|error| RenderCodeGraphOutput::Error(error.to_string()))?;
            display(input, event_stream)
                .map_err(|error| RenderCodeGraphOutput::Error(format!("{error:#}")))?;
            Ok(RenderCodeGraphOutput::Displayed)
        })
    }

    fn replay(
        &self,
        input: Value,
        output: Self::Output,
        event_stream: ToolCallEventStream,
        _: &mut App,
    ) -> anyhow::Result<()> {
        if matches!(output, RenderCodeGraphOutput::Displayed) {
            display(input, event_stream)?;
        }
        Ok(())
    }
}

// The input is already persisted with the call. Send the full result only
// to the UI so it doesn't consume model context or get stored twice.
fn display(input: Value, stream: ToolCallEventStream) -> anyhow::Result<()> {
    let markdown = code_graph::render(input)?;
    stream.update_fields(|update| update.content(vec![acp::ToolCallContent::from(markdown)]));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;

    #[gpui::test]
    async fn test_render_code_graph_emits_and_replays_one_visible_result(cx: &mut TestAppContext) {
        let tool = Arc::new(RenderCodeGraphTool);
        let input = json!({"kind":"bar","nodes":[{"id":"a","label":"A","value":42}]});
        let expected = code_graph::render(input.clone()).expect("valid graph");
        let (stream, mut events) = ToolCallEventStream::test();
        let output = cx
            .update(|cx| tool.clone().run(ToolInput::resolved(&input), stream, cx))
            .await
            .expect("graph should render");
        let content = events
            .expect_update_fields()
            .await
            .content
            .take()
            .expect("visible content");
        assert_eq!(content, vec![acp::ToolCallContent::from(expected)]);

        let (stream, mut events) = ToolCallEventStream::test();
        cx.update(|cx| tool.replay(input, output, stream, cx))
            .expect("graph should replay");
        assert_eq!(
            events.expect_update_fields().await.content.take(),
            Some(content)
        );
    }

    #[gpui::test]
    async fn test_render_code_graph_rejects_invalid_input(cx: &mut TestAppContext) {
        let input = json!({"nodes":[{"id":"a","label":"A","file":"../secret"}]});
        let (stream, _events) = ToolCallEventStream::test();
        let result = cx
            .update(|cx| Arc::new(RenderCodeGraphTool).run(ToolInput::resolved(input), stream, cx))
            .await;
        assert!(matches!(result, Err(RenderCodeGraphOutput::Error(_))));
    }

    #[test]
    fn render_code_graph_matches_mcp_schema() {
        let tool = RenderCodeGraphTool.erase();
        assert_eq!(tool.name().as_ref(), code_graph::TOOL_NAME);
        assert_eq!(tool.input_schema(), code_graph::input_schema());
    }
}
