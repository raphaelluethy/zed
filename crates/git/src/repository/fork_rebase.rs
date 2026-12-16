use super::*;

pub trait ForkRebase {
    fn rebase(
        &self,
        target: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    /// Switches to `source` and rebases it onto `target` in one Git command.
    fn rebase_branch(
        &self,
        target: String,
        source: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;
}

impl ForkRebase for RealGitRepository {
    fn rebase(
        &self,
        target: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Rebase, vec![target], environment)
    }

    fn rebase_branch(
        &self,
        target: String,
        source: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Rebase, vec![target, source], environment)
    }
}
