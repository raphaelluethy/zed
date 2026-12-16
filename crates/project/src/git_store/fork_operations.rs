use super::*;

impl RepositoryState {
    fn into_local(self) -> Result<LocalRepositoryState> {
        match self {
            Self::Local(state) => Ok(state),
            Self::Remote(_) => bail!("Not supported in remote projects"),
        }
    }
}

impl Repository {
    pub fn hard_reset(
        &mut self,
        commit: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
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
        let receiver =
            self.send_job(
                "checkout_detached",
                Some(format!("git checkout --detach {commit}").into()),
                move |state, _| async move {
                    state.into_local()?.backend.checkout_detached(commit).await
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
        cx.spawn(async move |cx| {
            let local = repository_state
                .await
                .map_err(|error| anyhow!(error))?
                .into_local()?;
            let _permit = object_read_limiter.acquire_arc().await;
            let diff = local.backend.load_range_diff(base, head).await?;
            Ok(cx
                .background_spawn(async move { decode_commit_diff(diff) })
                .await)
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
