use super::*;
use git::repository::DiscardPaths;
use project::git_store::fork_undo::RecordedOperation;

pub(super) struct PendingDiscard {
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    paths: DiscardPaths,
}

impl GitPanel {
    pub(super) fn prepare_bulk_discard(
        &self,
        entries: &[GitStatusEntry],
        cx: &mut App,
    ) -> Result<Option<PendingDiscard>, ()> {
        self.prepare_discard(
            entries
                .iter()
                .cloned()
                .map(|entry| DiscardTarget::new(entry, DiscardScope::All)),
            cx,
        )
    }

    pub(super) fn prepare_discard(
        &self,
        targets: impl Iterator<Item = DiscardTarget>,
        cx: &mut App,
    ) -> Result<Option<PendingDiscard>, ()> {
        if !GitPanelSettings::get_global(cx).stash_before_discard {
            return Ok(None);
        }
        let repository = self.active_repository.as_ref().ok_or(())?;
        let refuse = |error, cx: &mut App| {
            self.show_error_toast("discard", error, cx);
            Err(())
        };
        if !self.project.read(cx).is_local() {
            return refuse(
                anyhow::anyhow!("Discard backups require a local repository"),
                cx,
            );
        }
        let mut paths = DiscardPaths::default();
        for target in targets {
            if target.entry.status.is_conflicted() {
                return refuse(
                    anyhow::anyhow!(
                        "Resolve the conflict in {:?} before discarding",
                        target.entry.repo_path
                    ),
                    cx,
                );
            }
            let group = if target.entry.status.is_untracked() {
                &mut paths.untracked
            } else if target.is_trashed() {
                &mut paths.added
            } else if target.scope == DiscardScope::Unstaged {
                &mut paths.unstaged
            } else {
                &mut paths.all
            };
            group.push(target.entry.repo_path);
        }
        if paths.needs_checkout() && !repository.read(cx).is_trusted() {
            return refuse(
                anyhow::anyhow!("Trust this project before checking out files"),
                cx,
            );
        }
        if !paths.all.is_empty() && repository.read(cx).head_commit.is_none() {
            return refuse(
                anyhow::anyhow!("Cannot check out files before the first commit"),
                cx,
            );
        }
        if let Err(error) = repository.read(cx).check_discard_buffers(paths.iter(), cx) {
            return refuse(error, cx);
        }
        Ok(Some(PendingDiscard {
            repository: repository.clone(),
            workspace: self.workspace.clone(),
            paths,
        }))
    }
}

impl PendingDiscard {
    pub(super) fn run(self, cx: &mut AsyncWindowContext) -> anyhow::Result<()> {
        cx.update(|window, cx| {
            crate::undo::run_recorded(
                self.workspace,
                &self.repository,
                RecordedOperation::Discard(self.paths),
                cx,
            )
            .detach_and_prompt_err(
                "Failed to discard changes",
                window,
                cx,
                |_, _, _| None,
            );
        })
    }
}
