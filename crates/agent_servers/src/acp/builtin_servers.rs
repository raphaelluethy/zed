use super::{ClientContext, ForegroundWork, enqueue_request, respond_err, session_thread};
use crate::{
    code_graph_mcp::{ACP_MCP_VERSION, GraphServer, Reply, acp_params},
    project_tools::{self, DebuggerRequest, LspQuery},
};
use acp_thread::{AcpThread, ThreadStatus};
use agent_client_protocol::{JsonRpcResponse, Protocol, Responder, v2::schema as acp};
use futures::channel::mpsc;
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project::Project;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};
use util::ResultExt as _;

pub(super) const PROJECT_SERVER: &str = "zed-project";

#[derive(Clone, Default)]
pub(super) struct BuiltinServers {
    pub graph: GraphServer,
    project: Arc<OnceLock<Binding>>,
}

struct Binding {
    id: String,
    project: WeakEntity<Project>,
    local: bool,
}

fn enabled(project: &Entity<Project>, cx: &App) -> bool {
    project_tools::check_access(project, false, cx).is_ok()
        && !project
            .read(cx)
            .context_server_store()
            .read(cx)
            .server_ids()
            .iter()
            .any(|id| id.0.as_ref() == PROJECT_SERVER)
}

pub(super) struct Request<'a> {
    pub server: &'a str,
    pub session: Option<acp::SessionId>,
    pub method: &'a str,
    pub params: Option<Map<String, Value>>,
}

impl BuiltinServers {
    pub fn project_id(&self, project: &Entity<Project>, cx: &App) -> Option<String> {
        if !enabled(project, cx) {
            return None;
        }
        let binding = self.project.get_or_init(|| Binding {
            id: uuid::Uuid::new_v4().to_string(),
            project: project.downgrade(),
            local: project.read(cx).is_local(),
        });
        (binding.project.entity_id() == project.entity_id()).then(|| binding.id.clone())
    }

    pub fn respond<T: JsonRpcResponse, P: Protocol>(
        &self,
        request: Request<'_>,
        responder: Responder<T, P>,
        dispatch: &mpsc::UnboundedSender<ForegroundWork>,
        response: fn(Reply) -> T,
    ) -> Result<(), agent_client_protocol::Error> {
        let Some(binding) = self
            .project
            .get()
            .filter(|binding| binding.id == request.server)
        else {
            return match self
                .graph
                .request(request.server, request.method, request.params)
            {
                Ok(reply) => responder.respond(response(reply)),
                Err(error) => responder.respond_with_error(error),
            };
        };
        let mut params = match acp_params(request.method, request.params) {
            Ok(params) => params,
            Err(error) => return responder.respond(response(Err(error))),
        };
        let reply = match request.method {
            "ping" => Ok(json!({})),
            "server/discover" => Ok(json!({
                "serverInfo": {"name": PROJECT_SERVER, "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}},
                "supportedVersions": [ACP_MCP_VERSION]
            })),
            "tools/list" => {
                let mut tools = vec![tool::<LspQuery>(project_tools::LSP_QUERY, true)];
                if binding.local {
                    tools.push(tool::<DebuggerRequest>(project_tools::DEBUGGER, false));
                }
                Ok(json!({"tools": tools}))
            }
            "tools/call" => {
                let Some(session) = request.session else {
                    return responder.respond(response(Err((
                        -32602,
                        "Project tools require a session ID",
                    ))));
                };
                let arguments = params.remove("arguments").unwrap_or_default();
                let operation = match params.get("name").and_then(Value::as_str) {
                    Some(project_tools::LSP_QUERY) => {
                        serde_json::from_value(arguments).map(Operation::Query)
                    }
                    Some(project_tools::DEBUGGER) if binding.local => {
                        serde_json::from_value(arguments).map(Operation::Debug)
                    }
                    _ => return responder.respond(response(Err((-32602, "Unknown project tool")))),
                };
                let Ok(operation) = operation else {
                    return responder
                        .respond(response(Err((-32602, "Invalid project tool arguments"))));
                };
                let call = Call {
                    project: binding.project.clone(),
                    operation,
                    session,
                    response,
                };
                enqueue_request(dispatch, call, responder, run);
                return Ok(());
            }
            _ => Err((-32601, "Method not found")),
        };
        responder.respond(response(reply))
    }
}

fn tool<T: schemars::JsonSchema>(name: &str, read_only: bool) -> Value {
    let mut schema = language_model::tool_schema::root_schema_for::<T>().to_value();
    let description = schema["description"].take();
    language_model::tool_schema::normalize_tool_schema(&mut schema);
    json!({
        "name": name,
        "inputSchema": schema,
        "description": description,
        "annotations": {"readOnlyHint": read_only}
    })
}

enum Operation {
    Query(LspQuery),
    Debug(DebuggerRequest),
}

struct Call<T> {
    project: WeakEntity<Project>,
    session: acp::SessionId,
    operation: Operation,
    response: fn(Reply) -> T,
}

fn active_project(
    thread: &WeakEntity<AcpThread>,
    expected: &WeakEntity<Project>,
    cx: &App,
) -> Result<Entity<Project>, String> {
    let thread = thread.upgrade().ok_or("Agent session closed")?;
    let thread = thread.read(cx);
    let project = thread.project();
    if expected.entity_id() != project.entity_id()
        || thread.parent_session_id().is_some()
        || thread.status() != ThreadStatus::Generating
        || !enabled(project, cx)
    {
        return Err("Project tools require an active top-level turn in the trusted project".into());
    }
    Ok(project.clone())
}

fn run<T: JsonRpcResponse, P: Protocol>(
    call: Call<T>,
    responder: Responder<T, P>,
    cx: &mut AsyncApp,
    context: &ClientContext,
) {
    let thread = match session_thread(context, &call.session) {
        Ok(thread) => thread,
        Err(error) => return respond_err(responder, error),
    };
    let cancellation = responder.cancellation();
    let response = call.response;
    cx.spawn(async move |cx| {
        // An external agent's own MCP policy cannot grant access to Zed's live project.
        let mut pending = None;
        let execute = async {
            let project = cx.update(|cx| active_project(&thread, &call.project, cx))?;
            let (title, guard) = match &call.operation {
                Operation::Query(query) => (query.summary(), None),
                Operation::Debug(request) => {
                    let guard = cx.update(|cx| request.approval_guard(&project, cx));
                    (request.summary(), Some(guard))
                }
            };
            let request = acp::RequestPermissionRequest::new(
                call.session,
                title,
                project_tools::permission_options(),
            )
            .description("Share the result of this operation with the external agent.".to_owned());
            let (id, approval) = thread
                .update(cx, |thread, cx| thread.request_permission(request, cx))
                .and_then(|result| result)
                .map_err(|error| error.to_string())?;
            pending = Some(id);
            let outcome = approval.await;
            pending = None;
            if !matches!(
                outcome,
                acp::RequestPermissionOutcome::Selected(selection)
                    if selection.option_id.0.as_ref() == project_tools::ALLOW_ONCE
            ) {
                return Err("Project tool request not approved".to_string());
            }
            if let Some(guard) = guard {
                guard()?;
            }
            let task = cx.update(|cx| {
                let project = active_project(&thread, &call.project, cx)?;
                Ok::<_, String>(match call.operation {
                    Operation::Query(query) => query.run(project, cx),
                    Operation::Debug(request) => request.run(project, cx),
                })
            })?;
            let result = task.await;
            cx.update(|cx| active_project(&thread, &call.project, cx))?;
            result
        };
        let result = cancellation
            .run_until_cancelled(async { Ok(execute.await) })
            .await;
        match result {
            Ok(result) => {
                let is_error = result.is_err();
                let text = result.unwrap_or_else(|error| error);
                let output = json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": is_error
                });
                responder.respond(response(Ok(output))).log_err();
            }
            Err(error) => {
                if let Some(id) = pending {
                    thread
                        .update(cx, |thread, cx| thread.cancel_permission_request(id, cx))
                        .log_err();
                }
                respond_err(responder, error);
            }
        }
    })
    .detach();
}
