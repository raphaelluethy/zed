use super::*;
use git::repository::{ForkRebase, GitOperation, OperationOutcome};

impl ForkRebase for FakeGitRepository {
    fn rebase(
        &self,
        target: String,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Rebase, vec![target])
    }
}
