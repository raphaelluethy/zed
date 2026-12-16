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
}
