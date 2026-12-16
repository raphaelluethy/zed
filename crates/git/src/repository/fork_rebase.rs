use super::*;

pub trait ForkRebase {
    fn rebase(
        &self,
        target: String,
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
}
