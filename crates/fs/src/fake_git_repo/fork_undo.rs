use super::*;
use git::repository::{
    DiscardBackup, DiscardPaths, ForkGitOperations, ForkUndo, RestoreMode, UndoHead,
};

impl ForkUndo for FakeGitRepository {
    fn start_discard_session(&self) -> BoxFuture<'_, Result<Option<std::fs::File>>> {
        async { bail!("Discard backups require a real Git repository") }.boxed()
    }

    fn backup_discard(&self, _: DiscardPaths) -> BoxFuture<'_, Result<DiscardBackup>> {
        async { bail!("Discard backups require a real Git repository") }.boxed()
    }

    fn restore_discard(&self, _: Arc<DiscardBackup>) -> BoxFuture<'_, Result<()>> {
        async { bail!("Discard backups require a real Git repository") }.boxed()
    }

    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>> {
        self.with_state_async(false, |state| {
            Ok(UndoHead {
                reference: match &state.current_branch_name {
                    Some(branch) => format!("refs/heads/{branch}"),
                    None => "HEAD".into(),
                },
                oid: state.refs.get("HEAD").context("Missing HEAD")?.parse()?,
            })
        })
    }

    fn check_undo_tree(
        &self,
        _after: Oid,
        before: Oid,
        mode: RestoreMode,
    ) -> BoxFuture<'_, Result<()>> {
        async move {
            match mode {
                RestoreMode::Soft => Ok(()),
                RestoreMode::Mixed => {
                    self.with_state_async(false, |state| {
                        anyhow::ensure!(
                            state.head_contents == state.index_contents,
                            "Cannot undo: the index has staged changes"
                        );
                        Ok(())
                    })
                    .await
                }
                RestoreMode::Hard => {
                    let status = self.status(&[RepoPath::new("")?]).await?;
                    anyhow::ensure!(
                        status
                            .entries
                            .iter()
                            .all(|(_, status)| status.is_untracked()),
                        "Cannot undo: commit or stash your changes first"
                    );
                    self.check_undo_additions(before).await
                }
            }
        }
        .boxed()
    }

    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: Oid,
        expected: Oid,
    ) -> BoxFuture<'_, Result<()>> {
        let reference = reference.to_owned();
        let target = target.to_string();
        let expected = expected.to_string();
        self.with_state_async(true, move |state| {
            anyhow::ensure!(
                state.refs.get(&reference) == Some(&expected),
                "Cannot restore {reference}: expected {expected}"
            );
            if reference == "HEAD" {
                state.move_head(target, true)?;
            } else if let Some(branch) = reference.strip_prefix("refs/heads/") {
                if state.current_branch_name.as_deref() == Some(branch) {
                    state.move_head(target, false)?;
                } else {
                    state.refs.insert(reference, target);
                }
            } else {
                bail!("Expected a branch ref or detached HEAD");
            }
            Ok(())
        })
    }

    fn sync_after_undo(
        &self,
        _after: Oid,
        before: Oid,
        mode: RestoreMode,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        match mode {
            RestoreMode::Soft => future::ready(Ok(())).boxed(),
            RestoreMode::Mixed => self.with_state_async(true, |state| {
                state.index_contents = state.head_contents.clone();
                Ok(())
            }),
            RestoreMode::Hard => async move {
                self.check_undo_additions(before).await?;
                self.hard_reset(before.to_string(), environment).await
            }
            .boxed(),
        }
    }
}

impl FakeGitRepository {
    async fn check_undo_additions(&self, before: Oid) -> Result<()> {
        let added = self
            .with_state_async(false, move |state| {
                Ok(state
                    .commit_contents(&before.to_string())?
                    .keys()
                    .filter(|path| !state.index_contents.contains_key(*path))
                    .cloned()
                    .collect::<Vec<_>>())
            })
            .await?;
        let root = self.dot_git_path.parent().context("Missing worktree")?;
        for path in added {
            anyhow::ensure!(
                !self.fs.is_file(&root.join(path.as_std_path())).await,
                "Undo would overwrite {path:?}"
            );
        }
        Ok(())
    }
}
