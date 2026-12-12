mod debugger;
mod location;
mod lsp;

pub use debugger::DebuggerRequest;
pub use lsp::LspQuery;

use gpui::{App, Entity};
use project::{Project, trusted_worktrees::TrustedWorktrees};

pub const LSP_QUERY: &str = "lsp_query";
pub const DEBUGGER: &str = "debugger";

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
