use super::*;
use git::repository::{ForkRebase, GitOperation, OperationOutcome, RebaseAction, RebasePlan};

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

    fn graph_rebase_plan(
        &self,
        target: Oid,
        _dragged: Oid,
        _branch: Option<String>,
    ) -> BoxFuture<'_, Result<RebasePlan>> {
        self.rebase_plan(target.to_string())
    }

    fn rebase_previewed(
        &self,
        plan: RebasePlan,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.rebase_branch(
            plan.upstream,
            plan.head_ref.trim_start_matches("refs/heads/").to_string(),
            environment,
        )
    }

    fn rebase_interactive(
        &self,
        plan: RebasePlan,
        actions: Vec<(Oid, RebaseAction)>,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, move |state| {
            let operations = &mut state.fork_operations;
            anyhow::ensure!(
                operations.operation_in_progress.is_none(),
                "Another Git operation is in progress"
            );
            anyhow::ensure!(
                operations.rebase_plan.as_ref() == Some(&plan),
                "Rebase plan is stale"
            );
            plan.validate_actions(&actions)?;
            operations
                .started
                .push((GitOperation::Rebase, vec![plan.upstream]));
            operations.rebase_actions = actions;
            if !state.unmerged_paths.is_empty()
                || operations
                    .rebase_actions
                    .iter()
                    .any(|(_, action)| *action == RebaseAction::Edit)
            {
                operations.operation_in_progress = Some(GitOperation::Rebase);
                Ok(OperationOutcome::Stopped)
            } else {
                Ok(OperationOutcome::Completed)
            }
        })
    }
}
