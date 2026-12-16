use super::*;
use git::repository::ForkGitOperations;

impl ForkGitOperations for FakeGitRepository {
    fn hard_reset(
        &self,
        commit: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.restore_commit(commit, false).boxed()
    }

    fn checkout_detached(&self, commit: String) -> BoxFuture<'_, Result<()>> {
        async move {
            let status = self.status(&[RepoPath::new("")?]).await?;
            anyhow::ensure!(
                status.entries.is_empty(),
                "Fake checkout requires a clean worktree"
            );
            self.restore_commit(commit, true).await
        }
        .boxed()
    }
}

impl FakeGitRepository {
    async fn restore_commit(&self, commit: String, detach: bool) -> Result<()> {
        let worktree = self.dot_git_path.parent().context("missing worktree")?;
        let reset = self.with_state_async(true, move |state| {
            let sha = state.refs.get(&commit).cloned().unwrap_or(commit);
            if state.refs.get("HEAD") != Some(&sha) {
                let snapshot = state
                    .commit_history
                    .iter()
                    .find(|entry| entry.sha == sha)
                    .with_context(|| format!("Unknown commit: {sha}"))?;
                state.head_contents = snapshot.head_contents.clone();
            }
            if detach {
                state.current_branch_name = None;
            } else if let Some(branch) = &state.current_branch_name {
                state
                    .refs
                    .insert(format!("refs/heads/{branch}"), sha.clone());
            }
            state.refs.insert("HEAD".into(), sha);
            state.unmerged_paths.clear();
            let removed = state
                .index_contents
                .keys()
                .filter(|path| !state.head_contents.contains_key(*path))
                .cloned()
                .collect::<Vec<_>>();
            state.index_contents = state.head_contents.clone();
            Ok((removed, state.head_contents.clone()))
        });
        let (removed, restored) = reset.await?;
        for path in removed {
            self.fs
                .remove_file(
                    &worktree.join(path.as_std_path()),
                    RemoveOptions {
                        ignore_if_not_exists: true,
                        ..Default::default()
                    },
                )
                .await?;
        }
        for (path, content) in restored {
            self.fs
                .write_file_internal(worktree.join(path.as_std_path()), content, false)?;
        }
        Ok(())
    }
}
