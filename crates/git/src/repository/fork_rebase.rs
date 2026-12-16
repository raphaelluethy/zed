use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebasePlan {
    pub upstream: String,
    pub upstream_oid: Oid,
    pub head: Oid,
    /// The full branch ref, or `HEAD` when detached.
    pub head_ref: String,
    /// Oldest first, including merges so callers can warn before editing.
    pub commits: Arc<[RebaseCommit]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseCommit {
    pub sha: Oid,
    pub subject: SharedString,
    pub is_merge: bool,
}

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

    fn rebase_plan(&self, upstream: String) -> BoxFuture<'_, Result<RebasePlan>>;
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

    fn rebase_plan(&self, upstream: String) -> BoxFuture<'_, Result<RebasePlan>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move { git?.rebase_plan(upstream).await })
            .boxed()
    }
}

impl GitBinary {
    async fn rebase_plan(&self, upstream: String) -> Result<RebasePlan> {
        ensure_revision_is_not_an_option(&upstream)?;
        // A branch switch or an upstream advance can leave the commit list unchanged.
        let tips = self
            .rebase_output(&[
                "rev-parse",
                "--revs-only",
                "HEAD",
                &format!("{upstream}^{{commit}}"),
                "--symbolic-full-name",
                "HEAD",
                "--",
            ])
            .await?;
        let mut tips = tips.lines();
        let (Some(head), Some(target), Some(head_ref), None) =
            (tips.next(), tips.next(), tips.next(), tips.next())
        else {
            bail!("Cannot resolve HEAD and upstream {upstream:?} for rebase");
        };
        let head: Oid = head.parse()?;
        let upstream_oid: Oid = target.parse()?;
        let range = format!("{upstream_oid}..{head}");
        ensure_revision_is_not_an_option(&range)?;
        let output = self
            .rebase_output(&[
                "rev-list",
                "--reverse",
                "--topo-order",
                "--no-commit-header",
                "--format=%H%x00%P%x00%s",
                &range,
                "--",
            ])
            .await?;
        let mut commits = Vec::new();
        for line in output.lines() {
            let (sha, rest) = line.split_once('\0').context("Missing commit ID")?;
            let (parents, subject) = rest.split_once('\0').context("Missing commit subject")?;
            commits.push(RebaseCommit {
                sha: sha.parse()?,
                subject: subject.into(),
                is_merge: parents.contains(' '),
            });
        }
        Ok(RebasePlan {
            upstream,
            upstream_oid,
            head,
            head_ref: head_ref.into(),
            commits: commits.into(),
        })
    }

    async fn rebase_output(&self, arguments: &[&str]) -> Result<String> {
        let output = self
            .build_command(arguments)
            .kill_on_drop(true)
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "Failed to plan rebase: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
}
