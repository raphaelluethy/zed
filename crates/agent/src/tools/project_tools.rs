use crate::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use agent_servers::project_tools::{self, DebuggerRequest, LspQuery};
use futures::FutureExt as _;
use gpui::{App, Entity, SharedString, Task};
use project::Project;
use std::sync::Arc;

pub struct LspQueryTool(pub Entity<Project>);

impl AgentTool for LspQueryTool {
    type Input = LspQuery;
    type Output = String;

    const NAME: &'static str = project_tools::LSP_QUERY;

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Search
    }

    fn allow_in_restricted_mode() -> bool {
        false
    }

    fn initial_title(
        &self,
        input: Result<LspQuery, serde_json::Value>,
        _: &mut App,
    ) -> SharedString {
        input
            .map(|input| input.summary())
            .unwrap_or_else(|_| "Query language server".into())
            .into()
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<LspQuery>,
        stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let query = input.recv().await.map_err(|error| error.to_string())?;
            let task = cx.update(|cx| {
                project_tools::check_access(&self.0, false, cx)?;
                Ok::<_, String>(query.run(self.0.clone(), cx))
            })?;
            futures::select_biased! {
                _ = stream.cancelled_by_user().fuse() => Err("Language server query cancelled".into()),
                result = task.fuse() => result,
            }
        })
    }
}

pub struct DebuggerTool(pub Entity<Project>);

impl AgentTool for DebuggerTool {
    type Input = DebuggerRequest;
    type Output = String;

    const NAME: &'static str = project_tools::DEBUGGER;

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Other
    }

    fn allow_in_restricted_mode() -> bool {
        false
    }

    fn initial_title(
        &self,
        input: Result<DebuggerRequest, serde_json::Value>,
        _: &mut App,
    ) -> SharedString {
        input
            .map(|input| input.summary())
            .unwrap_or_else(|_| "Use debugger".into())
            .into()
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<DebuggerRequest>,
        stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let request = input.recv().await.map_err(|error| error.to_string())?;
            let execute = async {
                let (guard, approval) = cx.update(|cx| {
                    project_tools::check_access(&self.0, true, cx)?;
                    let title = request.summary();
                    let context = ToolPermissionContext::new(Self::NAME, vec![title.clone()]);
                    Ok::<_, String>((
                        request.approval_guard(&self.0, cx),
                        stream.authorize(title, context, cx),
                    ))
                })?;
                approval.await.map_err(|error| error.to_string())?;
                guard()?;
                cx.update(|cx| request.run(self.0.clone(), cx)).await
            };
            futures::select_biased! {
                _ = stream.cancelled_by_user().fuse() => Err("Debugger request cancelled".into()),
                result = execute.fuse() => result,
            }
        })
    }
}
