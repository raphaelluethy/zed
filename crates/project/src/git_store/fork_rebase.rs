use super::*;
use git::repository::{OperationOutcome, RebaseAction, RebasePlan};

impl Repository {
    pub fn rebase(
        &mut self,
        target: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation(
            "rebase",
            format!("git rebase {target}").into(),
            cx,
            async move |local| local.backend.rebase(target, local.environment).await,
        )
    }

    /// Switches to `source` and rebases it onto `target` in one Git command.
    pub fn rebase_branch(
        &mut self,
        target: String,
        source: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation(
            "rebase_branch",
            format!("git rebase {target} {source}").into(),
            cx,
            async move |local| {
                local
                    .backend
                    .rebase_branch(target, source, local.environment)
                    .await
            },
        )
    }

    pub fn rebase_plan(&self, upstream: String, cx: &App) -> Task<Result<RebasePlan>> {
        self.load_rebase_plan(cx, async move |backend| backend.rebase_plan(upstream).await)
    }

    pub fn graph_rebase_plan(
        &self,
        target: Oid,
        dragged: Oid,
        branch: Option<String>,
        cx: &App,
    ) -> Task<Result<RebasePlan>> {
        self.load_rebase_plan(cx, async move |backend| {
            backend.graph_rebase_plan(target, dragged, branch).await
        })
    }

    fn load_rebase_plan<F: Future<Output = Result<RebasePlan>> + Send>(
        &self,
        cx: &App,
        load: impl FnOnce(Arc<dyn GitRepository>) -> F + Send + 'static,
    ) -> Task<Result<RebasePlan>> {
        let repository_state = self.repository_state.clone();
        let object_read_limiter = self.object_read_limiter.clone();
        cx.background_spawn(async move {
            let local = repository_state
                .await
                .map_err(|error| anyhow!(error))?
                .into_local()?;
            let _permit = object_read_limiter.acquire_arc().await;
            load(local.backend).await
        })
    }

    pub fn rebase_interactive(
        &mut self,
        plan: RebasePlan,
        actions: Vec<(Oid, RebaseAction)>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        self.local_mutation(
            "rebase_interactive",
            format!("git rebase -i {}", plan.upstream).into(),
            cx,
            async move |local| {
                local
                    .backend
                    .rebase_interactive(plan, actions, local.environment)
                    .await
            },
        )
    }
}
