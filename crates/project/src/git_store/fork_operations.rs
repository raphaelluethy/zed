use super::*;
use git::repository::{ConflictResolution, ConflictStages, GitOperation, OperationOutcome};

const REMOTE_UNSUPPORTED: &str = "Not supported in remote projects";

impl MergeDetails {
    pub(super) async fn update_operation(
        &mut self,
        backend: &Arc<dyn GitRepository>,
        heads: &[Option<SharedString>],
    ) -> bool {
        let Some(operation) = backend.operation_in_progress().await.log_err() else {
            return false;
        };
        // Reuse MergeDetails::update's revparse_batch order. Two consecutive
        // rebase edits can have identical (empty) sets of conflicted paths.
        let head = operation.and_then(|operation| {
            let index = match operation {
                GitOperation::Merge => 0,
                GitOperation::CherryPick => 1,
                GitOperation::Rebase => 2,
                GitOperation::Revert => 3,
            };
            heads.get(index).cloned().flatten()
        });
        let changed = self.operation != operation || self.operation_head != head;
        self.operation = operation;
        self.operation_head = head;
        changed
    }
}

impl RepositoryState {
    pub(super) fn into_local(self) -> Result<LocalRepositoryState> {
        match self {
            Self::Local(state) => Ok(state),
            Self::Remote(_) => bail!(REMOTE_UNSUPPORTED),
        }
    }
}

impl Repository {
    pub(super) fn reject_remote_mutation<T>(&self) -> Option<oneshot::Receiver<Result<T>>> {
        let Some(Ok(RepositoryState::Remote(_))) = self.repository_state.clone().now_or_never()
        else {
            return None;
        };
        let (sender, receiver) = oneshot::channel();
        if let Err(result) = sender.send(Err(anyhow!(REMOTE_UNSUPPORTED))) {
            result.log_err();
        }
        Some(receiver)
    }

    pub(super) fn local_mutation<T: Send + 'static>(
        &mut self,
        description: &'static str,
        status: SharedString,
        cx: &mut Context<Self>,
        job: impl AsyncFnOnce(LocalRepositoryState) -> Result<T> + 'static,
    ) -> oneshot::Receiver<Result<T>> {
        if let Some(rejection) = self.reject_remote_mutation() {
            return rejection;
        }
        let receiver = self.send_job(description, Some(status), move |state, _| async move {
            job(state.into_local()?).await
        });
        self.schedule_local_scan(cx);
        receiver
    }

    pub fn merge(
        &mut self,
        branch: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation(
            "merge",
            format!("git merge {branch}").into(),
            cx,
            async move |local| local.backend.merge(branch, local.environment).await,
        )
    }

    pub fn cherry_pick(
        &mut self,
        commits: Vec<String>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation(
            "cherry_pick",
            "git cherry-pick".into(),
            cx,
            async move |local| local.backend.cherry_pick(commits, local.environment).await,
        )
    }

    pub fn revert(
        &mut self,
        commits: Vec<String>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation("revert", "git revert".into(), cx, async move |local| {
            local.backend.revert(commits, local.environment).await
        })
    }

    /// The original `run_recorded` receiver handles the Undo toast on completion.
    /// A view that continues the operation should not show a second toast.
    pub fn continue_operation(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.resume_recorded(
            "continue_operation",
            "Continue Git operation".into(),
            false,
            cx,
            async move |local| local.backend.continue_operation(local.environment).await,
        )
    }

    pub fn skip_operation(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.resume_recorded(
            "skip_operation",
            "Skip Git operation step".into(),
            false,
            cx,
            async move |local| local.backend.skip_operation(local.environment).await,
        )
    }

    pub fn abort_operation(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.resume_recorded(
            "abort_operation",
            "Abort Git operation".into(),
            true,
            cx,
            async move |local| local.backend.abort_operation(local.environment).await,
        )
    }

    pub fn resolve_conflict(
        &mut self,
        path: RepoPath,
        resolution: ConflictResolution,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        self.local_mutation(
            "resolve_conflict",
            "Resolve Git conflict".into(),
            cx,
            async move |local| {
                local
                    .backend
                    .resolve_conflict(path, resolution, local.environment)
                    .await
            },
        )
    }

    pub fn hard_reset(
        &mut self,
        commit: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        self.local_mutation(
            "hard_reset",
            format!("git reset --hard {commit}").into(),
            cx,
            async move |local| local.backend.hard_reset(commit, local.environment).await,
        )
    }

    pub fn checkout_detached(
        &mut self,
        commit: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        self.local_mutation(
            "checkout_detached",
            format!("git checkout --detach {commit}").into(),
            cx,
            async move |local| {
                local
                    .backend
                    .checkout_detached(commit, local.environment)
                    .await
            },
        )
    }

    pub fn load_conflict_stages(&self, path: RepoPath, cx: &App) -> Task<Result<ConflictStages>> {
        let repository_state = self.repository_state.clone();
        let object_read_limiter = self.object_read_limiter.clone();
        cx.background_spawn(async move {
            let local = repository_state
                .await
                .map_err(|error| anyhow!(error))?
                .into_local()?;
            let _permit = object_read_limiter.acquire_arc().await;
            local.backend.load_conflict_stages(path).await
        })
    }

    pub fn load_range_diff(
        &self,
        base: String,
        head: String,
        cx: &App,
    ) -> Task<Result<CommitDiff>> {
        let repository_state = self.repository_state.clone();
        let object_read_limiter = self.object_read_limiter.clone();
        cx.background_spawn(async move {
            let local = repository_state
                .await
                .map_err(|error| anyhow!(error))?
                .into_local()?;
            let _permit = object_read_limiter.acquire_arc().await;
            local
                .backend
                .load_range_diff(base, head)
                .await
                .map(decode_commit_diff)
        })
    }

    fn schedule_local_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = self.git_store()
            && let GitStoreState::Local { downstream, .. } = &store.read(cx).state
        {
            let updates = downstream
                .as_ref()
                .map(|downstream| downstream.updates_tx.clone());
            self.schedule_scan(updates, cx);
        }
    }
}
