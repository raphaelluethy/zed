use super::*;
use git::repository::ForkUndo;

impl ForkUndo for FakeGitRepository {
    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: &str,
        expected: &str,
    ) -> BoxFuture<'_, Result<()>> {
        let reference = reference.to_owned();
        let target = target.to_owned();
        let expected = expected.to_owned();
        self.with_state_async(true, move |state| {
            anyhow::ensure!(
                state.refs.get(&reference) == Some(&expected),
                "Cannot restore {reference}: expected {expected}"
            );
            if reference == "HEAD" {
                state.move_head(target, true)?;
            } else if let Some(branch) = reference.strip_prefix("refs/heads/") {
                if state.current_branch_name.as_deref() == Some(branch) {
                    state.move_head(target, false)?;
                } else {
                    state.refs.insert(reference, target);
                }
            } else {
                bail!("Expected a branch ref or detached HEAD");
            }
            Ok(())
        })
    }
}
