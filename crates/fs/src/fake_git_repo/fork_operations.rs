use super::*;
use git::repository::{CommitDiff, CommitFile, ForkGitOperations, is_binary_content};
use std::collections::BTreeSet;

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

    fn load_range_diff(&self, base: String, head: String) -> BoxFuture<'_, Result<CommitDiff>> {
        self.executor
            .spawn(self.with_state_async(false, move |state| {
                let base = state.commit_contents(&base)?;
                let head = state.commit_contents(&head)?;
                let paths = base.keys().chain(head.keys()).collect::<BTreeSet<_>>();
                let mut files = Vec::new();
                for path in paths {
                    let old = base.get(path);
                    let new = head.get(path);
                    if old != new {
                        files.push(CommitFile {
                            path: path.clone(),
                            old_content: old.cloned(),
                            new_content: new.cloned(),
                            is_binary: old
                                .into_iter()
                                .chain(new)
                                .any(|bytes| is_binary_content(bytes)),
                        });
                    }
                }
                Ok(CommitDiff {
                    files,
                    is_shallow_boundary: false,
                })
            }))
            .boxed()
    }
}

impl FakeGitRepositoryState {
    fn commit_contents(&self, revision: &str) -> Result<&HashMap<RepoPath, Vec<u8>>> {
        let sha = self.refs.get(revision).map_or(revision, String::as_str);
        if self.refs.get("HEAD").map(String::as_str) == Some(sha) {
            return Ok(&self.head_contents);
        }
        self.commit_history
            .iter()
            .find(|entry| entry.sha == sha)
            .map(|entry| &entry.head_contents)
            .with_context(|| format!("Unknown commit: {revision}"))
    }
}

impl FakeGitRepository {
    async fn restore_commit(&self, commit: String, detach: bool) -> Result<()> {
        let worktree = self.dot_git_path.parent().context("missing worktree")?;
        let reset = self.with_state_async(true, move |state| {
            let sha = state.refs.get(&commit).cloned().unwrap_or(commit);
            if state.refs.get("HEAD") != Some(&sha) {
                state.head_contents = state.commit_contents(&sha)?.clone();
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
