use super::*;
use git::repository::GitOperation;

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
    fn into_local(self) -> Result<LocalRepositoryState> {
        match self {
            Self::Local(state) => Ok(state),
            Self::Remote(_) => bail!(REMOTE_UNSUPPORTED),
        }
    }
}

impl Repository {
    fn reject_remote_mutation(&self) -> Option<oneshot::Receiver<Result<()>>> {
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

    pub fn hard_reset(
        &mut self,
        commit: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        if let Some(rejection) = self.reject_remote_mutation() {
            return rejection;
        }
        let receiver = self.send_job(
            "hard_reset",
            Some(format!("git reset --hard {commit}").into()),
            move |state, _| async move {
                let local = state.into_local()?;
                local.backend.hard_reset(commit, local.environment).await
            },
        );
        self.schedule_local_scan(cx);
        receiver
    }

    pub fn checkout_detached(
        &mut self,
        commit: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        if let Some(rejection) = self.reject_remote_mutation() {
            return rejection;
        }
        let receiver = self.send_job(
            "checkout_detached",
            Some(format!("git checkout --detach {commit}").into()),
            move |state, _| async move {
                let local = state.into_local()?;
                local
                    .backend
                    .checkout_detached(commit, local.environment)
                    .await
            },
        );
        self.schedule_local_scan(cx);
        receiver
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
