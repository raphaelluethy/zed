use super::*;
use git::repository::{
    CommitDiff, CommitFile, ConflictResolution, ConflictStages, ForkGitOperations, GitOperation,
    OperationOutcome, is_binary_content,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default)]
pub struct FakeGitOperationsState {
    pub operation_in_progress: Option<GitOperation>,
    pub conflict_stages: HashMap<RepoPath, ConflictStages>,
    pub started: Vec<(GitOperation, Vec<String>)>,
    pub rebase_plan: Option<git::repository::RebasePlan>,
    pub rebase_actions: Vec<(Oid, git::repository::RebaseAction)>,
}

impl ForkGitOperations for FakeGitRepository {
    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>> {
        self.with_state_async(false, |state| {
            Ok(state.fork_operations.operation_in_progress)
        })
    }

    fn merge(
        &self,
        branch: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Merge, vec![branch])
    }

    fn cherry_pick(
        &self,
        commits: Vec<String>,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::CherryPick, commits)
    }

    fn revert(
        &self,
        commits: Vec<String>,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Revert, commits)
    }

    fn continue_operation(
        &self,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, |state| {
            state
                .fork_operations
                .operation_in_progress
                .context("No Git operation in progress")?;
            anyhow::ensure!(
                state.unmerged_paths.is_empty(),
                "Cannot continue with unresolved conflicts"
            );
            state.fork_operations.operation_in_progress = None;
            Ok(OperationOutcome::Completed)
        })
    }

    fn skip_operation(
        &self,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, |state| {
            let operation = state
                .fork_operations
                .operation_in_progress
                .context("No Git operation in progress")?;
            anyhow::ensure!(operation != GitOperation::Merge, "Cannot skip a merge");
            state.fork_operations.operation_in_progress = None;
            state.fork_operations.conflict_stages.clear();
            state.unmerged_paths.clear();
            Ok(OperationOutcome::Completed)
        })
    }

    fn abort_operation(
        &self,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, |state| {
            state
                .fork_operations
                .operation_in_progress
                .take()
                .context("No Git operation in progress")?;
            state.fork_operations.conflict_stages.clear();
            state.unmerged_paths.clear();
            Ok(OperationOutcome::Completed)
        })
    }

    fn load_conflict_stages(&self, path: RepoPath) -> BoxFuture<'_, Result<ConflictStages>> {
        self.with_state_async(false, move |state| {
            Ok(state
                .fork_operations
                .conflict_stages
                .get(&path)
                .cloned()
                .unwrap_or_default())
        })
    }

    fn resolve_conflict(
        &self,
        path: RepoPath,
        resolution: ConflictResolution,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        async move {
            let absolute = self
                .dot_git_path
                .parent()
                .context("missing worktree")?
                .join(path.as_std_path());
            let content = self
                .with_state_async(false, {
                    let path = path.clone();
                    move |state| {
                        let stages = state
                            .fork_operations
                            .conflict_stages
                            .get(&path)
                            .context("No unresolved conflict")?;
                        Ok(match resolution {
                            ConflictResolution::Ours => stages.ours.clone(),
                            ConflictResolution::Theirs => stages.theirs.clone(),
                            ConflictResolution::Delete => None,
                        })
                    }
                })
                .await?;
            if let Some(content) = content {
                self.fs.write_file_internal(absolute, content, false)?;
            } else {
                self.fs
                    .remove_file(
                        &absolute,
                        RemoveOptions {
                            ignore_if_not_exists: true,
                            ..Default::default()
                        },
                    )
                    .await?;
            }
            self.stage_paths(vec![path.clone()], environment).await?;
            self.with_state_async(true, move |state| {
                state.unmerged_paths.remove(&path);
                state.fork_operations.conflict_stages.remove(&path);
                Ok(())
            })
            .await
        }
        .boxed()
    }

    fn hard_reset(
        &self,
        commit: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.restore_commit(commit, false).boxed()
    }

    fn checkout_detached(
        &self,
        commit: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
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
                let base = state.commit_contents(state.resolve_revision(&base))?;
                let head = state.commit_contents(state.resolve_revision(&head))?;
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
    fn resolve_revision<'a>(&'a self, revision: &'a str) -> &'a str {
        self.refs
            .get(revision)
            .or_else(|| self.refs.get(&format!("refs/heads/{revision}")))
            .map_or(revision, String::as_str)
    }

    pub(super) fn commit_contents(&self, sha: &str) -> Result<&HashMap<RepoPath, Vec<u8>>> {
        if self.refs.get("HEAD").map(String::as_str) == Some(sha) {
            return Ok(&self.head_contents);
        }
        self.commit_history
            .iter()
            .find(|entry| entry.sha == sha)
            .map(|entry| &entry.head_contents)
            .with_context(|| format!("Unknown commit: {sha}"))
    }

    pub(super) fn move_head(&mut self, sha: String, detach: bool) -> Result<()> {
        if self.refs.get("HEAD") != Some(&sha) {
            let target = self.commit_contents(&sha)?.clone();
            let head_contents = std::mem::replace(&mut self.head_contents, target);
            if let Some(previous) = self.refs.get("HEAD")
                && !self
                    .commit_history
                    .iter()
                    .any(|entry| entry.sha == *previous)
            {
                self.commit_history.push(FakeCommitSnapshot {
                    sha: previous.clone(),
                    head_contents,
                    index_contents: self.index_contents.clone(),
                });
            }
        }
        if detach {
            self.current_branch_name = None;
        } else if let Some(branch) = &self.current_branch_name {
            self.refs
                .insert(format!("refs/heads/{branch}"), sha.clone());
        }
        self.refs.insert("HEAD".into(), sha);
        Ok(())
    }
}

impl FakeGitRepository {
    pub(super) fn start_operation(
        &self,
        operation: GitOperation,
        revisions: Vec<String>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, move |state| {
            anyhow::ensure!(
                state.fork_operations.operation_in_progress.is_none(),
                "Another Git operation is in progress"
            );
            anyhow::ensure!(!revisions.is_empty(), "Missing revision");
            state.fork_operations.started.push((operation, revisions));
            if state.unmerged_paths.is_empty() {
                Ok(OperationOutcome::Completed)
            } else {
                state.fork_operations.operation_in_progress = Some(operation);
                Ok(OperationOutcome::Stopped)
            }
        })
    }

    async fn restore_commit(&self, commit: String, detach: bool) -> Result<()> {
        let worktree = self.dot_git_path.parent().context("missing worktree")?;
        let reset = self.with_state_async(true, move |state| {
            let sha = state.resolve_revision(&commit).to_owned();
            state.move_head(sha, detach)?;
            state.fork_operations.operation_in_progress = None;
            state.fork_operations.conflict_stages.clear();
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
            let path = worktree.join(path.as_std_path());
            if let Some(parent) = path.parent()
                && parent != worktree
            {
                self.fs.create_dir(parent).await?;
            }
            self.fs.write_file_internal(path, content, false)?;
        }
        Ok(())
    }
}
