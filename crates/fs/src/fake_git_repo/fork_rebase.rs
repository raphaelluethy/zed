use super::*;
use git::repository::{ForkRebase, GitOperation, OperationOutcome, RebasePlan};

impl ForkRebase for FakeGitRepository {
    fn rebase(
        &self,
        target: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Rebase, vec![target])
    }

    fn rebase_branch(
        &self,
        target: String,
        source: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Rebase, vec![target, source])
    }

    fn rebase_plan(&self, upstream: String) -> BoxFuture<'_, Result<RebasePlan>> {
        self.with_state_async(false, move |state| {
            state
                .fork_operations
                .rebase_plan
                .as_ref()
                .filter(|plan| plan.upstream == upstream)
                .cloned()
                .with_context(|| format!("Missing rebase plan for {upstream}"))
        })
    }
}
