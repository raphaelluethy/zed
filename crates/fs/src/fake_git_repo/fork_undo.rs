use super::*;
use git::repository::{ForkGitOperations, ForkUndo, RestoreMode, UndoHead};

impl ForkUndo for FakeGitRepository {
    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>> {
        self.with_state_async(false, |state| {
            Ok(UndoHead {
                reference: match &state.current_branch_name {
                    Some(branch) => format!("refs/heads/{branch}"),
                    None => "HEAD".into(),
                },
                oid: state.refs.get("HEAD").context("Missing HEAD")?.parse()?,
            })
        })
    }

    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: Oid,
        expected: Oid,
    ) -> BoxFuture<'_, Result<()>> {
        let reference = reference.to_owned();
        let target = target.to_string();
        let expected = expected.to_string();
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

    fn sync_after_undo(
        &self,
        _after: Oid,
        before: Oid,
        mode: RestoreMode,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        match mode {
            RestoreMode::Soft => future::ready(Ok(())).boxed(),
            RestoreMode::Mixed => self.with_state_async(true, |state| {
                state.index_contents = state.head_contents.clone();
                Ok(())
            }),
            RestoreMode::Hard => self.hard_reset(before.to_string(), environment),
        }
    }
}
