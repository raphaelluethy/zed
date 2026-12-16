use super::*;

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
        self,
        repository: &mut Repository,
        message: Option<String>,
        cx: &mut Context<Repository>,
    ) -> Task<anyhow::Result<()>> {
        if repository.id != self.repository_id {
            return Task::ready(Err(anyhow::anyhow!(
                "The active repository changed. Select the files again."
            )));
        }
        repository.stash_entries(self.paths, message, cx)
    }
}

impl GitPanel {
    fn show_stash_selection_error(
        &self,
        message: impl Into<std::borrow::Cow<'static, str>>,
        cx: &mut App,
    ) {
        if let Some(workspace) = self.workspace.upgrade() {
            let toast = workspace::Toast::new(NotificationId::unique::<StashSelected>(), message);
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(toast.autohide(), cx)
            });
        }
    }

    pub(super) fn stash_selected(
        &mut self,
        _: &StashSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = &self.active_repository else {
            return;
        };
        let repository = repository.read(cx);
        if repository.status_summary().conflict > 0 {
            self.show_stash_selection_error(
                "Resolve all merge conflicts before stashing files.",
                cx,
            );
            return;
        }

        // Snapshot the marks before prompting: a refresh can change a directory's contents.
        let entries = self.marked_file_entries();
        // Git treats an empty pathspec as a request to stash everything.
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
        let selection = Selection {
            repository_id: repository.id,
            paths,
        };
        self.prompt_for_stash_message(StashKind::Selected(selection), window, cx);
    }
}
