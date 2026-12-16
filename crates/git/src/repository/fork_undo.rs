use super::*;

pub trait ForkUndo {
    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: &str,
        expected: &str,
    ) -> BoxFuture<'_, Result<()>>;
}

impl ForkUndo for RealGitRepository {
    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: &str,
        expected: &str,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        let reference = reference.to_owned();
        let target = target.to_owned();
        let expected = expected.to_owned();
        self.executor
            .spawn(async move {
                anyhow::ensure!(
                    reference == "HEAD" || reference.starts_with("refs/heads/"),
                    "Expected a branch ref or detached HEAD"
                );
                for revision in [&target, &expected] {
                    ensure_revision_is_not_an_option(revision)?;
                    let oid = revision.parse::<Oid>()?;
                    anyhow::ensure!(
                        !oid.is_zero() && oid.to_string() == *revision,
                        "Expected a full commit ID"
                    );
                }
                git?.run(&["update-ref", "--no-deref", &reference, &target, &expected])
                    .await
                    .with_context(|| format!("Cannot restore {reference}: expected {expected}"))?;
                Ok(())
            })
            .boxed()
    }
}
