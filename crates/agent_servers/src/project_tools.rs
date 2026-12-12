mod debugger;
mod location;
mod lsp;

pub use debugger::DebuggerRequest;
pub use lsp::LspQuery;

use agent_client_protocol::v2::schema as acp;
use gpui::{App, Entity};
use project::{Project, trusted_worktrees::TrustedWorktrees};

pub const LSP_QUERY: &str = "lsp_query";
pub const DEBUGGER: &str = "debugger";
pub const ALLOW_ONCE: &str = "allow_once";

pub fn permission_options() -> Vec<acp::PermissionOption> {
    vec![
        acp::PermissionOption::new(
            ALLOW_ONCE,
            "Allow once",
            acp::PermissionOptionKind::AllowOnce,
        ),
        acp::PermissionOption::new(
            "reject_once",
            "Reject",
            acp::PermissionOptionKind::RejectOnce,
        ),
    ]
}

pub fn check_access(project: &Entity<Project>, debugger: bool, cx: &App) -> Result<(), String> {
    let project = project.read(cx);
    if TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx) {
        return Err("Project tools require a trusted workspace.".into());
    }
    if debugger && !project.is_local() {
        return Err("Debugger tools require a local project.".into());
    }
    Ok(())
}
