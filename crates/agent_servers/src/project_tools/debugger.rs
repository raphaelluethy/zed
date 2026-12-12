mod breakpoints;

use super::check_access;
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use dap::{
    SteppingGranularity,
    client::{DebugAdapterClient, SessionId},
    requests::{Request, Scopes, StackTrace, Threads, Variables},
};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, AsyncApp, Entity, Subscription, Task};
use project::{
    Project,
    debugger::session::{Session, SessionEvent, SessionStateEvent, ThreadId, ThreadStatus},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use util::truncate_and_trailoff;

const MAX_ROWS: usize = 64;
const MAX_BYTES: usize = 16 * 1024;

/// Inspect or control Zed's existing debugger. Start with sessions, then threads.
/// Use stack, scopes, and variables only while stopped. Refresh IDs after resuming.
/// The variables operation reads a non-expensive scope and may expose secrets.
/// Breakpoint changes persist in the project. This tool cannot launch or evaluate code.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebuggerRequest {
    operation: Operation,
    /// From sessions. Required except for sessions and breakpoint operations.
    session_id: Option<u32>,
    /// From threads. Required for stack, scopes, variables and execution controls.
    thread_id: Option<i64>,
    /// From stack. Required for scopes and variables.
    frame_id: Option<u64>,
    /// A positive reference returned by scopes. Required for variables.
    variables_reference: Option<u64>,
    /// Existing project-relative file for set_breakpoint or remove_breakpoint.
    path: Option<String>,
    /// One-based source line for set_breakpoint or remove_breakpoint.
    line: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Sessions,
    Threads,
    Stack,
    Scopes,
    Variables,
    Pause,
    Continue,
    StepOver,
    StepIn,
    StepOut,
    ListBreakpoints,
    SetBreakpoint,
    RemoveBreakpoint,
}

impl DebuggerRequest {
    pub fn is_read_only(&self) -> bool {
        matches!(
            self.operation,
            Operation::Sessions
                | Operation::Threads
                | Operation::Stack
                | Operation::Scopes
                | Operation::Variables
                | Operation::ListBreakpoints
        )
    }

    pub fn is_sensitive(&self) -> bool {
        !self.is_read_only() || self.operation == Operation::Variables
    }

    pub fn summary(&self) -> String {
        let action = match self.operation {
            Operation::Sessions => return "List debugger sessions".into(),
            Operation::ListBreakpoints => return "List project breakpoints".into(),
            Operation::SetBreakpoint | Operation::RemoveBreakpoint => {
                let action = if self.operation == Operation::SetBreakpoint {
                    "Set"
                } else {
                    "Remove"
                };
                let path = truncate_and_trailoff(self.path.as_deref().unwrap_or_default(), 1024);
                let line = self.line.unwrap_or_default();
                return format!("{action} persistent breakpoint at {path:?}:{line}");
            }
            Operation::Threads => "List threads",
            Operation::Stack => "Read stack",
            Operation::Scopes => "List scopes",
            Operation::Variables => "Read variable values (may contain secrets)",
            Operation::Pause => "Pause execution",
            Operation::Continue => "Continue program",
            Operation::StepOver => "Step over",
            Operation::StepIn => "Step in",
            Operation::StepOut => "Step out",
        };
        let mut summary = action.to_string();
        if let Some(session) = self.session_id {
            summary.push_str(&format!(" in session {session}"));
        }
        if let Some(thread) = self.thread_id {
            summary.push_str(&format!(", thread {thread}"));
        }
        if let Some(frame) = self.frame_id {
            summary.push_str(&format!(", frame {frame}"));
        }
        if let Some(reference) = self.variables_reference {
            summary.push_str(&format!(", scope {reference}"));
        }
        summary
    }

    /// Call after approval, outside an app update. A breakpoint or step may
    /// have been reached while the approval dialog was visible.
    pub fn approval_guard(
        &self,
        project: &Entity<Project>,
        cx: &mut App,
    ) -> impl FnOnce() -> Result<(), String> + 'static + use<> {
        let pending = match self.operation {
            Operation::Sessions
            | Operation::ListBreakpoints
            | Operation::SetBreakpoint
            | Operation::RemoveBreakpoint => None,
            _ => Some(LiveSession::new(project, self.session_id, cx).map(|live| {
                let thread = self
                    .thread_id
                    .map(ThreadId)
                    .map(|id| (id, live.session.read(cx).thread_status(id)));
                (live, thread)
            })),
        };
        let cx = cx.to_async();
        move || {
            if let Some(pending) = pending {
                let (live, thread) = pending.map_err(|error| error.to_string())?;
                live.check_current(&cx).map_err(|error| error.to_string())?;
                if let Some((id, status)) = thread {
                    live.check_thread(id, status, &cx)
                        .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        }
    }

    pub fn run(self, project: Entity<Project>, cx: &mut App) -> Task<Result<String, String>> {
        if let Err(error) = check_access(&project, true, cx) {
            return Task::ready(Err(error));
        }
        match self.operation {
            Operation::ListBreakpoints => return Task::ready(breakpoints::list(&project, cx)),
            Operation::SetBreakpoint | Operation::RemoveBreakpoint => {
                let (Some(path), Some(line)) = (self.path.as_deref(), self.line) else {
                    return Task::ready(Err("Provide a file path and a one-based line".into()));
                };
                if line == 0
                    || path.is_empty()
                    || path.len() > 1024
                    || path.chars().any(char::is_control)
                {
                    return Task::ready(Err("Invalid breakpoint path or line".into()));
                }
                return breakpoints::set(
                    &project,
                    path,
                    line,
                    self.operation == Operation::SetBreakpoint,
                    cx,
                );
            }
            Operation::Sessions => {
                let store = project.read(cx).dap_store();
                let sessions = store.read(cx).sessions().map(|session| {
                    let session = session.read(cx);
                    let state = if session.is_terminated() {
                        "terminated"
                    } else if !session.is_started() {
                        "starting"
                    } else if session.any_stopped_thread() {
                        "stopped"
                    } else {
                        "running"
                    };
                    json!({
                        "session_id": session.session_id().0,
                        "label": session.label().map(|label| truncate_and_trailoff(&label, 200)),
                        "adapter": truncate_and_trailoff(&session.adapter(), 128),
                        "state": state,
                    })
                });
                return Task::ready(Ok(rows(sessions)));
            }
            _ => {}
        }
        let live = match LiveSession::new(&project, self.session_id, cx) {
            Ok(live) => live,
            Err(error) => return Task::ready(Err(error.to_string())),
        };
        cx.spawn(async move |cx| {
            let timer = cx.background_executor().timer(Duration::from_secs(10));
            let request = self.session_request(&live, cx);
            futures::pin_mut!(request);
            match select(request, timer).await {
                Either::Left((result, _)) => {
                    result.map_err(|error| truncate_and_trailoff(&format!("{error:#}"), 1024))
                }
                Either::Right(_) => {
                    Err("Debugger request timed out. Check the session and retry.".into())
                }
            }
        })
    }

    async fn session_request(&self, live: &LiveSession, cx: &mut AsyncApp) -> Result<String> {
        live.check_current(cx)?;
        let threads = live
            .request::<Threads>(dap::ThreadsArgument {}, None, cx)
            .await?
            .threads;
        if self.operation == Operation::Threads {
            return Ok(live.session.read_with(cx, |session, _| {
                rows(threads.iter().map(|thread| {
                    json!({
                        "thread_id": thread.id,
                        "name": truncate_and_trailoff(&thread.name, 200),
                        "state": session.thread_status(ThreadId(thread.id)).label()
                    })
                }))
            }));
        }
        let thread = ThreadId(self.thread_id.context("Provide thread_id from threads")?);
        ensure!(
            threads.iter().any(|candidate| candidate.id == thread.0),
            "Unknown thread. List threads again."
        );
        let expected = if self.operation == Operation::Pause {
            ThreadStatus::Running
        } else {
            ThreadStatus::Stopped
        };
        live.check_thread(thread, expected, cx)?;

        if !self.is_read_only() {
            // Use Session's controls so stepping and continuation also update
            // Zed's thread state. These enqueue commands without waiting for a stop.
            live.session.update(cx, |session, cx| {
                let granularity = SteppingGranularity::Statement;
                match self.operation {
                    Operation::Pause => session.pause_thread(thread, cx),
                    Operation::Continue => session.continue_program(thread, cx),
                    Operation::StepOver => session.step_over(thread, granularity, cx),
                    Operation::StepIn => session.step_in(thread, granularity, cx),
                    Operation::StepOut => session.step_out(thread, granularity, cx),
                    _ => bail!("Unsupported execution command"),
                }
                anyhow::Ok(())
            })?;
            return Ok(format!(
                "Requested {}. Check threads for the new state.",
                self.summary()
            ));
        }

        let stack = live
            .request::<StackTrace>(
                dap::StackTraceArguments {
                    thread_id: thread.0,
                    start_frame: Some(0),
                    levels: Some((MAX_ROWS + 1) as u64),
                    format: None,
                },
                Some(thread),
                cx,
            )
            .await?;
        if self.operation == Operation::Stack {
            return Ok(rows(stack.stack_frames.iter().map(|frame| {
                let path = frame
                    .source
                    .as_ref()
                    .and_then(|source| source.path.as_deref().or(source.name.as_deref()));
                json!({
                    "frame_id": frame.id,
                    "name": truncate_and_trailoff(&frame.name, 200),
                    "path": path.map(|path| truncate_and_trailoff(path, 512)),
                    "line": frame.line,
                    "column": frame.column,
                })
            })));
        }

        let frame_id = self.frame_id.context("Provide frame_id from stack")?;
        ensure!(
            stack
                .stack_frames
                .iter()
                .take(MAX_ROWS)
                .any(|frame| frame.id == frame_id),
            "Frame is unavailable on this thread. Read stack again."
        );
        let scopes = live
            .request::<Scopes>(dap::ScopesArguments { frame_id }, Some(thread), cx)
            .await?
            .scopes;
        if self.operation == Operation::Scopes {
            return Ok(rows(scopes.iter().map(|scope| {
                json!({
                    "name": truncate_and_trailoff(&scope.name, 200),
                    "variables_reference": scope.variables_reference,
                    "expensive": scope.expensive,
                })
            })));
        }
        let reference = self
            .variables_reference
            .filter(|reference| *reference > 0)
            .context("Provide a positive variables_reference from scopes")?;
        let scope = scopes
            .iter()
            .find(|scope| scope.variables_reference == reference)
            .context("Reference is not a scope for the current frame. List scopes again.")?;
        ensure!(
            !scope.expensive,
            "Expensive scopes are unavailable to the debugger tool"
        );
        let variables = live
            .request::<Variables>(
                dap::VariablesArguments {
                    variables_reference: reference,
                    filter: None,
                    // Zed advertises supportsVariablePaging = false.
                    start: None,
                    count: None,
                    format: None,
                },
                Some(thread),
                cx,
            )
            .await?
            .variables;
        Ok(rows(variables.iter().map(|variable| {
            let lazy = variable
                .presentation_hint
                .as_ref()
                .is_some_and(|hint| hint.lazy == Some(true));
            let value = if lazy {
                "<lazy>".to_owned()
            } else {
                truncate_and_trailoff(&variable.value, 512)
            };
            json!({
                "name": truncate_and_trailoff(&variable.name, 200),
                "type": variable.type_.as_ref().map(|kind| truncate_and_trailoff(kind, 128)),
                "value": value,
            })
        })))
    }
}

struct LiveSession {
    project: Entity<Project>,
    session: Entity<Session>,
    client: Arc<DebugAdapterClient>,
    changed: Rc<Cell<bool>>,
    _subscriptions: [Subscription; 2],
}

impl LiveSession {
    fn new(project: &Entity<Project>, id: Option<u32>, cx: &mut App) -> Result<Self> {
        check_access(project, true, cx).map_err(anyhow::Error::msg)?;
        let id = SessionId(id.context("Provide session_id from sessions")?);
        let session = project
            .read(cx)
            .dap_store()
            .read(cx)
            .session_by_id(id)
            .context("Debug session unavailable. List sessions again.")?;
        let state = session.read(cx);
        ensure!(
            state.is_started() && !state.is_terminated(),
            "Debug session is not running"
        );
        ensure!(
            state.active_snapshot_index().is_none(),
            "Switch the debugger to the live state first"
        );
        let client = state
            .adapter_client()
            .context("Debug adapter unavailable")?;

        // A stop can reuse both frame IDs and variable references. Reject replies
        // crossing a stop even when the thread is stopped again by the time we read it.
        let changed = Rc::new(Cell::new(false));
        let events = cx.subscribe(&session, {
            let changed = changed.clone();
            move |_, event: &SessionEvent, _| {
                if matches!(
                    event,
                    SessionEvent::Stopped(_) | SessionEvent::HistoricSnapshotSelected
                ) {
                    changed.set(true);
                }
            }
        });
        let state_events = cx.subscribe(&session, {
            let changed = changed.clone();
            move |_, event: &SessionStateEvent, _| {
                if matches!(
                    event,
                    SessionStateEvent::Shutdown(_) | SessionStateEvent::Restart
                ) {
                    changed.set(true);
                }
            }
        });
        Ok(Self {
            project: project.clone(),
            session,
            client,
            changed,
            _subscriptions: [events, state_events],
        })
    }

    fn check_current(&self, cx: &AsyncApp) -> Result<()> {
        let current = cx.update(|cx| {
            check_access(&self.project, true, cx).map_err(anyhow::Error::msg)?;
            let store = self.project.read(cx).dap_store();
            let current_session = store.read(cx).session_by_id(self.client.id());
            let session = self.session.read(cx);
            anyhow::Ok(
                current_session.as_ref() == Some(&self.session)
                    && session.is_started()
                    && !session.is_terminated()
                    && session.active_snapshot_index().is_none()
                    && session
                        .adapter_client()
                        .is_some_and(|client| Arc::ptr_eq(&client, &self.client)),
            )
        })?;
        ensure!(
            current && !self.changed.get(),
            "Debugger state changed. Refresh sessions and threads."
        );
        Ok(())
    }

    fn check_thread(&self, thread: ThreadId, expected: ThreadStatus, cx: &AsyncApp) -> Result<()> {
        let state = self
            .session
            .read_with(cx, |session, _| session.thread_status(thread));
        ensure!(
            state == expected,
            "Thread {} is {}. Expected {}.",
            thread.0,
            state.label(),
            expected.label()
        );
        Ok(())
    }

    async fn request<R: Request + 'static>(
        &self,
        arguments: R::Arguments,
        stopped: Option<ThreadId>,
        cx: &mut AsyncApp,
    ) -> Result<R::Response> {
        let client = self.client.clone();
        let response = cx
            .background_spawn(async move { client.request::<R>(arguments).await })
            .await
            .with_context(|| format!("Debugger {} failed", R::COMMAND))?;
        self.check_current(cx)?;
        if let Some(thread) = stopped {
            self.check_thread(thread, ThreadStatus::Stopped, cx)?;
        }
        Ok(response)
    }
}

fn rows(items: impl Iterator<Item = Value>) -> String {
    let mut output = String::new();
    for (index, item) in items.enumerate() {
        let row = item.to_string();
        if index == MAX_ROWS || output.len() + row.len() + 64 > MAX_BYTES {
            output.push_str("More results omitted.\n");
            break;
        }
        output.push_str(&row);
        output.push('\n');
    }
    if output.is_empty() {
        output.push_str("No results.");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use dap::{adapters::DebugAdapterBinary, messages::Events};
    use gpui::TestAppContext;
    use project::debugger::test::intercept_debug_sessions;
    use settings::SettingsStore;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn debugger_tool_bounds_output_and_marks_sensitive_requests() -> Result<()> {
        let records = rows((0..200).map(|_| json!({"name":"🦀".repeat(200)})));
        assert!(records.len() <= MAX_BYTES);
        assert!(records.contains("omitted"));
        for (operation, read_only, sensitive) in [
            ("stack", true, false),
            ("variables", true, true),
            ("continue", false, true),
            ("list_breakpoints", true, false),
            ("set_breakpoint", false, true),
        ] {
            let request: DebuggerRequest = serde_json::from_value(json!({
                "operation":operation, "path":"main.rs\nextra", "line":3
            }))?;
            assert_eq!(request.is_read_only(), read_only);
            assert_eq!(request.is_sensitive(), sensitive);
            assert!(!request.summary().contains('\n'));
        }
        assert!(
            serde_json::from_value::<DebuggerRequest>(json!({"operation":"evaluate"})).is_err()
        );
        assert!(
            serde_json::from_value::<DebuggerRequest>(
                json!({"operation":"variables","expression":"f()"})
            )
            .is_err()
        );
        Ok(())
    }

    #[gpui::test]
    #[expect(clippy::result_large_err)]
    async fn debugger_tool_inspects_stopped_session_and_steps(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
        });
        let filesystem = fs::FakeFs::new(cx.executor());
        filesystem
            .insert_tree(util::path!("/project"), json!({"main.rs":"fn main() {}"}))
            .await;
        let project = Project::test(filesystem, [util::path!("/project").as_ref()], cx).await;
        let (store, worktree) = project.read_with(cx, |project, cx| {
            (
                project.dap_store(),
                project.visible_worktrees(cx).next().expect("test worktree"),
            )
        });
        let _subscription = intercept_debug_sessions(cx, |_| {});
        let session = store.update(cx, |store, cx| {
            store.new_session(
                Some("example".into()),
                "fake-adapter".into(),
                Default::default(),
                None,
                Default::default(),
                cx,
            )
        });
        let session_id = session.read_with(cx, |session, _| session.session_id().0);
        let run = |operation: &str, reference: u64, cx: &mut TestAppContext| {
            let request: DebuggerRequest = serde_json::from_value(json!({
                "operation":operation, "session_id":session_id, "thread_id":7, "frame_id":3,
                "variables_reference":reference
            }))
            .expect("valid request");
            cx.update(|cx| request.run(project.clone(), cx))
        };
        assert!(
            run("sessions", 0, cx)
                .await
                .expect("sessions")
                .contains("example")
        );
        assert!(run("threads", 0, cx).await.is_err());
        let binary = DebugAdapterBinary {
            command: Some("mock".into()),
            arguments: vec![],
            envs: Default::default(),
            cwd: None,
            connection: None,
            request_args: dap::StartDebuggingRequestArguments {
                request: dap::StartDebuggingRequestArgumentsRequest::Launch,
                configuration: json!({"request":"launch"}),
            },
        };
        session
            .update(cx, |session, cx| {
                session.boot(binary, worktree, store.downgrade(), cx)
            })
            .await
            .expect("boot fake adapter");
        let client = session.read_with(cx, |session, _| {
            session.adapter_client().expect("debug adapter")
        });
        client.on_request::<Threads, _>(|_, _| {
            Ok(dap::ThreadsResponse {
                threads: vec![dap::Thread {
                    id: 7,
                    name: "Worker".into(),
                }],
            })
        });
        client.on_request::<StackTrace, _>(|_, request| {
            assert_eq!(request.thread_id, 7);
            Ok(serde_json::from_value(json!({"stackFrames":[
                {"id":3, "name":"main","line":2,"column":1,"source":{"path":"main.rs"}}
            ]}))
            .expect("stack"))
        });
        client.on_request::<Scopes, _>(|_, request| {
            assert_eq!(request.frame_id, 3);
            Ok(serde_json::from_value(json!({"scopes":[
                {"name":"Locals","variablesReference":12,"expensive":false},
                {"name":"Globals","variablesReference":13,"expensive":true}
            ]}))
            .expect("scopes"))
        });
        client.on_request::<Variables, _>(|_, request| {
            assert_eq!(request.variables_reference, 12);
            Ok(serde_json::from_value(json!({"variables":[
                {"name":"answer","value":"42","variablesReference":0},
                {"name":"pending","value":"hidden","presentationHint":{"lazy":true},"variablesReference":55}
            ]})).expect("variables"))
        });
        let stepped = Arc::new(AtomicBool::new(false));
        client.on_request::<dap::requests::Next, _>({
            let stepped = stepped.clone();
            move |_, request| {
                assert_eq!(request.thread_id, 7);
                stepped.store(true, Ordering::SeqCst);
                Ok(())
            }
        });
        assert!(
            run("threads", 0, cx)
                .await
                .expect("threads")
                .contains("Worker")
        );
        assert!(run("step_over", 0, cx).await.is_err());
        client
            .fake_event(Events::Stopped(
                serde_json::from_value(json!({
                    "reason":"breakpoint", "threadId":7
                }))
                .expect("event"),
            ))
            .await;
        cx.run_until_parked();
        let request: DebuggerRequest = serde_json::from_value(json!({
            "operation":"step_over", "session_id":session_id, "thread_id":7
        }))
        .expect("step request");
        let guard = cx.update(|cx| request.approval_guard(&project, cx));
        client
            .fake_event(Events::Stopped(
                serde_json::from_value(json!({"reason":"step", "threadId":7}))
                    .expect("second stop"),
            ))
            .await;
        cx.run_until_parked();
        assert!(
            guard().is_err(),
            "a new stop must invalidate pending approval"
        );
        assert!(cx.update(|cx| request.approval_guard(&project, cx))().is_ok());
        assert!(
            run("stack", 0, cx)
                .await
                .expect("stack")
                .contains("main.rs")
        );
        assert!(
            run("scopes", 0, cx)
                .await
                .expect("scopes")
                .contains("Locals")
        );
        assert!(run("variables", 13, cx).await.is_err());
        assert!(run("variables", 55, cx).await.is_err());
        let values = run("variables", 12, cx).await.expect("locals");
        assert!(values.contains("42") && !values.contains("hidden"));
        assert!(
            run("step_over", 0, cx)
                .await
                .expect("step")
                .contains("Requested")
        );
        cx.run_until_parked();
        assert!(stepped.load(Ordering::SeqCst));
        assert!(run("variables", 12, cx).await.is_err());
    }
}
