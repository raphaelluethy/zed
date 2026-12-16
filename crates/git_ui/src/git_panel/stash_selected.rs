use super::*;
use workspace::workspace_error::{ErrorAction, ErrorSeverity, WorkspaceError};

const CONFLICT_MESSAGE: &str = "Resolve and stage all merge conflicts before stashing files.";

actions!(
    git_panel,
    [
        /// Stashes all changes to the marked files, including untracked files.
        StashSelected,
    ]
);

pub(super) struct Selection {
    repository_id: RepositoryId,
    paths: Vec<RepoPath>,
}

impl Selection {
    pub(super) fn stash(
        mut self,
        repository: &mut Repository,
        message: Option<String>,
        cx: &mut Context<Repository>,
    ) -> Task<anyhow::Result<()>> {
        if repository.id != self.repository_id {
            return Task::ready(Err(anyhow::anyhow!(
                "The active repository changed. Select the files again."
            )));
        }
        if repository.status_summary().conflict > 0 {
            return Task::ready(Err(anyhow::anyhow!(CONFLICT_MESSAGE)));
        }

        // FileStatus::has_changes misses type changes, such as a file becoming a symlink.
        const UNCHANGED: FileStatus = FileStatus::worktree(git::status::StatusCode::Unmodified);
        self.paths.retain(|path| {
            repository
                .status_for_path(path)
                .is_some_and(|entry| !matches!(entry.status, FileStatus::Ignored | UNCHANGED))
        });
        // Git treats an empty pathspec as a request to stash everything.
        if self.paths.is_empty() {
            return Task::ready(Err(anyhow::anyhow!(
                "The selected files have no changes to stash."
            )));
        }
        repository.stash_entries(self.paths, message, cx)
    }
}

struct StashWarning(SharedString);

impl WorkspaceError for StashWarning {
    fn primary_message(&self) -> SharedString {
        self.0.clone()
    }

    fn primary_action(&self) -> ErrorAction {
        ErrorAction::dismiss()
    }

    fn severity(&self) -> ErrorSeverity {
        ErrorSeverity::Warning
    }
}

impl GitPanel {
    pub(super) fn can_stash_selected(&self, cx: &App) -> bool {
        self.has_marks()
            && !self.use_selected_entry()
            && self.active_tab == GitPanelTab::Changes
            && !self.is_branch_mode()
            && self.has_write_access(cx)
    }

    fn show_stash_selection_error(&self, message: impl Into<SharedString>, cx: &mut App) {
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.show_error(StashWarning(message.into()), cx);
            });
        }
    }

    pub(super) fn stash_selected(
        &mut self,
        _: &StashSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_stash_selected(cx) {
            return;
        }
        let Some(repository) = &self.active_repository else {
            return;
        };
        let repository = repository.read(cx);
        if repository.status_summary().conflict > 0 {
            self.show_stash_selection_error(CONFLICT_MESSAGE, cx);
            return;
        }

        // Snapshot the marks before prompting: a refresh can change a directory's contents.
        let entries = self.marked_file_entries();
        if entries.is_empty() {
            return;
        }
        let mut paths = Vec::with_capacity(entries.len());
        for entry in entries {
            let path = entry.repo_path.as_unix_str();
            if path.starts_with(':') || path.contains(['*', '?', '[', '\\']) {
                self.show_stash_selection_error(
                    format!("Cannot stash selection: Git could interpret \"{path}\" as a pattern that matches other files."),
                    cx,
                );
                return;
            }
            paths.push(entry.repo_path);
        }
        self.pending_stash_selection = Some(Selection {
            repository_id: repository.id,
            paths,
        });
        self.prompt_for_stash_message(StashKind::Selected, window, cx);
    }
}
