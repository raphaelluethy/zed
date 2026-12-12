use dynamic_ui::code_graph;
use gpui::{App, Entity};
use project::Project;
use serde_json::{Map, Value, json};
use std::{
    io::{self, BufRead, Read as _, Write},
    path::PathBuf,
    sync::{Arc, OnceLock},
};

pub(crate) const NAME: &str = "zed-code-graph";
pub(crate) const STDIO_FLAG: &str = "--zed-code-graph-mcp";
pub(crate) const ACP_MCP_VERSION: &str = "2026-07-28";
static STDIO_COMMAND: OnceLock<PathBuf> = OnceLock::new();

/// Only the desktop executable handles this flag. Test runners and remote hosts
/// also link agent_servers and must never offer their own executable as a tool.
pub fn run_stdio_if_invoked() -> io::Result<bool> {
    if std::env::args_os().skip(1).eq([STDIO_FLAG]) {
        serve(io::stdin().lock(), io::stdout().lock())?;
        return Ok(true);
    }
    if let Ok(path) = std::env::current_exe() {
        STDIO_COMMAND.get_or_init(|| path);
    }
    Ok(false)
}

#[derive(Clone, Default)]
pub(crate) struct GraphServer {
    id: Arc<OnceLock<String>>,
}

pub(crate) enum Transport {
    Acp(String),
    Stdio(PathBuf),
}

pub(crate) type Reply = Result<Value, (i32, &'static str)>;

impl GraphServer {
    pub(crate) fn transport(
        &self,
        project: &Entity<Project>,
        cx: &App,
        acp: bool,
        stdio: bool,
    ) -> Option<Transport> {
        let project = project.read(cx);
        // Reserve the user's name even if their server is disabled or still starting.
        let configured = project
            .context_server_store()
            .read(cx)
            .server_ids()
            .iter()
            .any(|id| id.0.as_ref() == NAME);
        self.select(
            configured,
            acp,
            stdio && project.is_local(),
            STDIO_COMMAND.get(),
        )
    }

    fn select(
        &self,
        configured: bool,
        acp: bool,
        local_stdio: bool,
        command: Option<&PathBuf>,
    ) -> Option<Transport> {
        if configured {
            return None;
        }
        if acp {
            let id = self.id.get_or_init(|| uuid::Uuid::new_v4().to_string());
            return Some(Transport::Acp(id.clone()));
        }
        if local_stdio && let Some(command) = command.filter(|path| path.is_absolute()) {
            return Some(Transport::Stdio(command.clone()));
        }
        None
    }

    pub(crate) fn request(
        &self,
        id: &str,
        method: &str,
        params: Option<Map<String, Value>>,
    ) -> Result<Reply, agent_client_protocol::Error> {
        if !self.id.get().is_some_and(|issued| issued == id) {
            return Err(agent_client_protocol::Error::new(
                agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
                "Unknown MCP server",
            ));
        }
        Ok(acp_request(method, params))
    }
}

fn acp_request(method: &str, params: Option<Map<String, Value>>) -> Reply {
    dispatch(method, acp_params(method, params)?)
}

pub(crate) fn acp_params(
    method: &str,
    params: Option<Map<String, Value>>,
) -> Result<Map<String, Value>, (i32, &'static str)> {
    // ACP transports stateless MCP requests, with version negotiation per request.
    if method == "initialize" {
        return Err((-32601, "Native MCP does not use initialize"));
    }
    let mut params = params.unwrap_or_default();
    let metadata = params.remove("_meta").unwrap_or_default();
    let Some(version) = metadata["io.modelcontextprotocol/protocolVersion"].as_str() else {
        return Err((-32602, "Missing MCP protocol version"));
    };
    if version != ACP_MCP_VERSION {
        return Err((-32022, "Unsupported MCP protocol version"));
    }
    if !metadata["io.modelcontextprotocol/clientCapabilities"].is_object() {
        return Err((-32602, "Missing MCP client capabilities"));
    }
    Ok(params)
}

fn dispatch(method: &str, mut params: Map<String, Value>) -> Reply {
    match method {
        "initialize" | "server/discover" => {
            let mut result = json!({
                "serverInfo": {"name": NAME, "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}}
            });
            if method == "initialize" {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|version| {
                        matches!(*version, "2024-11-05" | "2025-03-26" | "2025-06-18")
                    })
                    .unwrap_or("2025-11-25");
                result["protocolVersion"] = json!(version);
            } else {
                result["supportedVersions"] = json!([ACP_MCP_VERSION]);
            }
            Ok(result)
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": [{
            "name": code_graph::TOOL_NAME,
            "description": format!("{} If your adapter hides tool results, include the returned zed-graph fence verbatim in the reply.", code_graph::DESCRIPTION),
            "inputSchema": code_graph::input_schema(),
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }]})),
        "tools/call" => {
            if params.get("name").and_then(Value::as_str) != Some(code_graph::TOOL_NAME) {
                return Err((-32602, "Unknown tool"));
            }
            let arguments = params
                .remove("arguments")
                .ok_or((-32602, "Missing tool arguments"))?;
            let (text, is_error) = match code_graph::render(arguments) {
                Ok(fence) => (fence, false),
                Err(error) => (error.to_string(), true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
        }
        _ => Err((-32601, "Method not found")),
    }
}

fn stdio_reply(line: &[u8]) -> Option<Value> {
    let error = |id: Value, code: i32, message: &str| json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}});
    let Ok(mut request) = serde_json::from_slice::<Value>(line) else {
        return Some(error(Value::Null, -32700, "Parse error"));
    };
    if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
        return Some(error(Value::Null, -32600, "Invalid request"));
    }
    let id = request.get_mut("id")?.take();
    if !id.is_string() && !id.is_i64() && !id.is_u64() {
        return Some(error(Value::Null, -32600, "Invalid request ID"));
    }
    let params = match request["params"].take() {
        Value::Object(params) => params,
        Value::Null => Map::new(),
        _ => return Some(error(id, -32602, "Invalid params")),
    };
    Some(match dispatch(request["method"].as_str()?, params) {
        Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
        Err((code, message)) => error(id, code, message),
    })
}

fn serve(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    // Allow a JSON-RPC envelope and escaping while bounding the allocation before parsing.
    const MAX_LINE: usize = 8 * code_graph::MAX_BYTES;
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = input
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        if count > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP request too large",
            ));
        }
        if let Some(reply) = stdio_reply(&line) {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_graph_transport_respects_capabilities_and_name_collisions() {
        let server = GraphServer::default();
        let executable = std::env::current_exe().expect("test executable");
        let command = Some(&executable);
        assert!(server.select(true, true, true, command).is_none());
        assert!(server.select(false, false, false, command).is_none());
        assert!(server.select(false, false, true, None).is_none());
        assert!(matches!(server.select(false, false, true, command),
            Some(Transport::Stdio(path)) if path == executable));
        assert!(server.request(NAME, "tools/list", None).is_err());

        let Some(Transport::Acp(id)) = server.select(false, true, true, command) else {
            panic!("Expected native ACP transport");
        };
        assert!(matches!(server.select(false, true, false, None),
            Some(Transport::Acp(next)) if next == id));
        assert!(
            GraphServer::default()
                .request(&id, "tools/list", None)
                .is_err()
        );
        assert!(matches!(
            server.request(&id, "tools/list", None),
            Ok(Err((-32602, _)))
        ));
        let params = json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": ACP_MCP_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }});
        let result = server
            .request(&id, "server/discover", params.as_object().cloned())
            .expect("native server")
            .expect("MCP discovery");
        assert_eq!(result["supportedVersions"], json!([ACP_MCP_VERSION]));
    }

    #[test]
    fn code_graph_stdio_round_trip() -> anyhow::Result<()> {
        let graph =
            json!({"nodes":[{"id":"main", "label":"Start", "file":"src/main.rs", "line":1}]});
        let mut requests = Vec::new();
        for request in [
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"method":"notifications/initialized"}),
            json!({"id":2,"method":"tools/list"}),
            json!({"id":"render","method":"tools/call","params":{"name":code_graph::TOOL_NAME,"arguments":graph}}),
            json!({"id":4,"method":"tools/call","params":{"name":code_graph::TOOL_NAME,"arguments":{"nodes":[]}}}),
            json!({"id":5,"method":"tools/call","params":{"name":"read_file"}}),
            json!({"id":6,"method":"resources/read"}),
        ] {
            let mut request = request;
            request["jsonrpc"] = json!("2.0");
            writeln!(requests, "{request}")?;
        }
        let mut output = Vec::new();
        serve(requests.as_slice(), &mut output)?;
        let replies = serde_json::Deserializer::from_slice(&output)
            .into_iter::<Value>()
            .collect::<Result<Vec<_>, _>>()?;
        let [init, list, render, invalid, unknown, unsupported] = replies.as_slice() else {
            anyhow::bail!("Expected exactly one reply per request and none for notifications");
        };
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["capabilities"], json!({"tools":{}}));
        assert_eq!(
            list["result"]["tools"][0]["inputSchema"],
            code_graph::input_schema()
        );
        assert_eq!(list["result"]["tools"][0]["name"], code_graph::TOOL_NAME);
        assert_eq!(render["id"], "render");
        assert_eq!(
            render["result"]["content"][0]["text"],
            code_graph::render(graph)?
        );
        assert_eq!(invalid["result"]["isError"], true);
        assert_eq!(unknown["error"]["code"], -32602);
        assert_eq!(unsupported["error"]["code"], -32601);
        Ok(())
    }

    #[test]
    fn code_graph_stdio_rejects_invalid_or_oversized_frames() {
        assert_eq!(
            stdio_reply(b"{").expect("parse error")["error"]["code"],
            -32700
        );
        assert_eq!(
            stdio_reply(b"[]").expect("invalid request")["error"]["code"],
            -32600
        );
        let oversized = vec![b' '; 8 * code_graph::MAX_BYTES + 1];
        let error = serve(oversized.as_slice(), io::sink()).expect_err("bounded input");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
