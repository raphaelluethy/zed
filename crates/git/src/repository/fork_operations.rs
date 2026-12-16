use super::*;

const MAX_RANGE_DIFF_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Error)]
#[error("Range too large to compare: at least {total_bytes} bytes (limit: {limit_bytes} bytes)")]
pub struct RangeDiffTooLarge {
    /// The running total through the first blob that would exceed the limit.
    pub total_bytes: u64,
    pub limit_bytes: u64,
}

pub(super) struct RangeDiffBudget {
    total_bytes: u64,
    limit_bytes: u64,
}

impl RangeDiffBudget {
    pub(super) fn charge(&mut self, bytes: usize) -> Result<()> {
        self.total_bytes = self.total_bytes.saturating_add(bytes as u64);
        if self.total_bytes > self.limit_bytes {
            return Err(RangeDiffTooLarge {
                total_bytes: self.total_bytes,
                limit_bytes: self.limit_bytes,
            }
            .into());
        }
        Ok(())
    }
}

pub trait ForkGitOperations {
    /// Moves HEAD and resets the index and tracked worktree files to `commit`.
    fn hard_reset(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    /// Checks out `commit` without moving or attaching to a branch.
    fn checkout_detached(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    /// Compares the two trees directly, without resolving a merge base.
    fn load_range_diff(&self, base: String, head: String) -> BoxFuture<'_, Result<CommitDiff>>;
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

    fn checkout_detached(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                ensure_revision_is_not_an_option(&commit)?;
                let output = git?
                    .build_command(&["checkout", "--detach", &commit, "--"])
                    .envs(environment.iter())
                    .output()
                    .await?;
                anyhow::ensure!(
                    output.status.success(),
                    "Failed to check out commit:\n{}",
                    String::from_utf8_lossy(&output.stderr),
                );
                Ok(())
            })
            .boxed()
    }

    fn load_range_diff(&self, base: String, head: String) -> BoxFuture<'_, Result<CommitDiff>> {
        self.load_range_diff_with_limit(base, head, MAX_RANGE_DIFF_BYTES)
            .boxed()
    }
}

impl RealGitRepository {
    pub(super) fn load_range_diff_with_limit(
        &self,
        base: String,
        head: String,
        limit_bytes: u64,
    ) -> Task<Result<CommitDiff>> {
        let git = self.git_binary();
        self.executor.spawn(async move {
            ensure_revision_is_not_an_option(&base)?;
            ensure_revision_is_not_an_option(&head)?;
            let output = git
                .build_command(&[
                    "diff-tree",
                    "-r",
                    "--raw",
                    "-z",
                    "--no-renames",
                    "--no-abbrev",
                    &base,
                    &head,
                    "--",
                ])
                .kill_on_drop(true)
                .output()
                .await
                .context("starting git diff-tree process")?;
            anyhow::ensure!(
                output.status.success(),
                "git diff-tree failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let budget = RangeDiffBudget {
                total_bytes: 0,
                limit_bytes,
            };
            load_raw_diff(&git, &output.stdout, Some(budget)).await
        })
    }
}
