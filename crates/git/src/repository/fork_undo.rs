use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoHead {
    /// The full branch ref, or `HEAD` for a detached checkout.
    pub reference: String,
    pub oid: Oid,
}

pub trait ForkUndo {
    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>>;

    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: Oid,
        expected: Oid,
    ) -> BoxFuture<'_, Result<()>>;
}

impl ForkUndo for RealGitRepository {
    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                // `branches` loads metadata for every local and remote branch.
                let output = git?
                    .run(&["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])
                    .await?;
                let (sha, reference) = output.split_once('\n').context("Cannot identify HEAD")?;
                anyhow::ensure!(
                    reference == "HEAD" || reference.starts_with("refs/heads/"),
                    "Unexpected HEAD: {reference}"
                );
                Ok(UndoHead {
                    reference: reference.into(),
                    oid: sha.parse()?,
                })
            })
            .boxed()
    }

    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: Oid,
        expected: Oid,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        let reference = reference.to_owned();
        self.executor
            .spawn(async move {
                anyhow::ensure!(
                    reference == "HEAD" || reference.starts_with("refs/heads/"),
                    "Expected a branch ref or detached HEAD"
                );
                anyhow::ensure!(
                    !target.is_zero() && !expected.is_zero(),
                    "Expected existing commits"
                );
                let target = target.to_string();
                let expected = expected.to_string();
                ensure_revision_is_not_an_option(&target)?;
                ensure_revision_is_not_an_option(&expected)?;
                git?.run(&[
                    "update-ref",
                    "--no-deref",
                    "-m",
                    "Zed: undo Git operation",
                    &reference,
                    &target,
                    &expected,
                ])
                .await
                .with_context(|| format!("Cannot restore {reference}: expected {expected}"))?;
                Ok(())
            })
            .boxed()
    }
}
