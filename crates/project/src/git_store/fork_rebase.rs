use super::*;
use git::repository::OperationOutcome;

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
}
