use super::*;

pub trait ForkGitOperations {
    /// Moves HEAD and resets the index and tracked worktree files to `commit`.
    fn hard_reset(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    /// Checks out `commit` without moving or attaching to a branch.
    fn checkout_detached(&self, commit: String) -> BoxFuture<'_, Result<()>>;
}

impl ForkGitOperations for RealGitRepository {
    fn hard_reset(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                ensure_revision_is_not_an_option(&commit)?;
                let output = git?
                    .build_command(&["reset", "--hard", &commit, "--"])
                    .envs(environment.iter())
                    .output()
                    .await?;
                anyhow::ensure!(
                    output.status.success(),
                    "Failed to reset:\n{}",
                    String::from_utf8_lossy(&output.stderr),
                );
                Ok(())
            })
            .boxed()
    }

    fn checkout_detached(&self, commit: String) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                ensure_revision_is_not_an_option(&commit)?;
                git?.run(&["checkout", "--detach", &commit, "--"]).await?;
                Ok(())
            })
            .boxed()
    }
}
