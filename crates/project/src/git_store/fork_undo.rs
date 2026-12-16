use super::*;
use git::repository::{GitOperation, OperationOutcome, RestoreMode, UndoHead};

const MAX_ENTRIES: usize = 50;

pub enum RecordedOperation {
    Reset { commit: String, mode: RestoreMode },
    CheckoutDetached(String),
    Merge(String),
    CherryPick(Vec<String>),
    Revert(Vec<String>),
}

impl RecordedOperation {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Reset { .. } => "Reset",
            Self::CheckoutDetached(_) => "Detached checkout",
            Self::Merge(_) => "Merge",
            Self::CherryPick(_) => "Cherry-pick",
            Self::Revert(_) => "Revert",
        }
    }

    async fn run(self, local: LocalRepositoryState) -> Result<OperationOutcome> {
        let LocalRepositoryState {
            backend,
            environment,
            ..
        } = local;
        match self {
            Self::Reset { commit, mode } => match mode {
                RestoreMode::Hard => backend.hard_reset(commit, environment).await?,
                RestoreMode::Mixed => backend.reset(commit, ResetMode::Mixed, environment).await?,
                RestoreMode::Soft => backend.reset(commit, ResetMode::Soft, environment).await?,
            },
            Self::CheckoutDetached(commit) => {
                backend.checkout_detached(commit, environment).await?
            }
            Self::Merge(branch) => return backend.merge(branch, environment).await,
            Self::CherryPick(commits) => return backend.cherry_pick(commits, environment).await,
            Self::Revert(commits) => return backend.revert(commits, environment).await,
        }
        Ok(OperationOutcome::Completed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoId(JobId);

#[derive(Debug)]
pub struct RecordedOutcome {
    pub outcome: OperationOutcome,
    /// Resolves only when there is a change to undo, possibly after Continue.
    pub undo: oneshot::Receiver<UndoId>,
}

pub(super) type UndoLog = Rc<RefCell<VecDeque<UndoEntry>>>;

pub(super) struct UndoEntry {
    id: UndoId,
    tip: RestoreTip,
    pending: Option<(Stop, oneshot::Sender<UndoId>)>,
}

#[derive(Clone, PartialEq, Eq)]
struct Stop {
    operation: GitOperation,
    marker: Option<String>,
}

impl Stop {
    async fn read(backend: &dyn GitRepository) -> Result<Option<Self>> {
        let Some(operation) = backend.operation_in_progress().await? else {
            return Ok(None);
        };
        let reference = match operation {
            GitOperation::Merge => "MERGE_HEAD",
            GitOperation::CherryPick => "CHERRY_PICK_HEAD",
            GitOperation::Revert => "REVERT_HEAD",
            GitOperation::Rebase => "REBASE_HEAD",
        };
        let marker = backend
            .revparse_batch(vec![reference.into()])
            .await?
            .pop()
            .flatten();
        Ok(Some(Self { operation, marker }))
    }
}

#[derive(Clone)]
struct RestoreTip {
    before: UndoHead,
    after: UndoHead,
    mode: RestoreMode,
}

impl RestoreTip {
    async fn restore(self, local: LocalRepositoryState) -> Result<()> {
        let backend = &local.backend;
        let reattach = self
            .before
            .reference
            .strip_prefix("refs/heads/")
            .filter(|_| self.after.reference == "HEAD");
        let check_branch = async |branch: &str| {
            anyhow::ensure!(!branch.starts_with('-'), "Invalid branch name");
            let tip = backend
                .revparse_batch(vec![self.before.reference.clone()])
                .await?
                .pop()
                .flatten();
            anyhow::ensure!(
                tip == Some(self.before.oid.to_string()),
                "Cannot undo: branch {branch} moved or was deleted"
            );
            Ok(())
        };
        if let Some(branch) = reattach {
            check_branch(branch).await?;
        }
        self.move_tip(&local, self.after.oid, self.before.oid)
            .await?;
        if let Some(branch) = reattach {
            let result = async {
                check_branch(branch).await?;
                backend.change_branch(branch.to_owned()).await
            }
            .await;
            if let Err(error) = result {
                // Another worktree may have checked out this branch while we were detached.
                self.move_tip(&local, self.before.oid, self.after.oid)
                    .await
                    .with_context(|| format!("{error:#}. Failed to restore detached HEAD"))?;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn move_tip(
        &self,
        local: &LocalRepositoryState,
        expected: Oid,
        target: Oid,
    ) -> Result<()> {
        let backend = &local.backend;
        let reference = &self.after.reference;
        // Moving HEAD alone can make a clean index look dirty. Report the move first.
        let tree = backend.check_undo_tree(expected, self.mode).await;
        let head = backend.undo_head().await?;
        anyhow::ensure!(
            head.oid == expected && head.reference == *reference,
            "Cannot undo: HEAD moved or the checked-out branch changed"
        );
        tree?;
        backend
            .compare_and_swap_ref(reference, target, expected)
            .await?;
        let restore = async {
            let head = backend.undo_head().await?;
            anyhow::ensure!(
                head.oid == target && head.reference == *reference,
                "Cannot undo: HEAD changed while restoring the ref"
            );
            backend
                .sync_after_undo(expected, target, self.mode, local.environment.clone())
                .await
                .context("Cannot undo: could not restore the index or working tree")
        }
        .await;
        if let Err(error) = restore {
            backend
                .compare_and_swap_ref(reference, expected, target)
                .await
                .with_context(|| format!("{error}. Failed to roll back {reference}"))?;
            return Err(error);
        }
        Ok(())
    }
}

impl UndoEntry {
    async fn record(
        log: &UndoLog,
        id: UndoId,
        tip: RestoreTip,
        backend: &dyn GitRepository,
        outcome: OperationOutcome,
        ready: oneshot::Sender<UndoId>,
    ) -> Result<()> {
        let pending = match outcome {
            OperationOutcome::Stopped => Some((
                Stop::read(backend)
                    .await?
                    .context("Git operation is no longer stopped")?,
                ready,
            )),
            OperationOutcome::Completed if tip.before == tip.after => return Ok(()),
            OperationOutcome::Completed => {
                if ready.send(id).is_err() {
                    log::debug!("The caller is no longer waiting for undo {id:?}");
                }
                None
            }
        };
        let mut log = log.borrow_mut();
        if log.len() == MAX_ENTRIES {
            log.pop_front();
        }
        log.push_back(Self { id, tip, pending });
        Ok(())
    }
}

impl Repository {
    pub fn run_recorded(
        &mut self,
        operation: RecordedOperation,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<RecordedOutcome>> {
        let log = self.undo_log.get_or_insert_default().clone();
        let id = UndoId(self.job_id);
        self.local_mutation(
            "run_recorded",
            operation.label().into(),
            cx,
            async move |local| {
                let backend = local.backend.clone();
                anyhow::ensure!(
                    backend.operation_in_progress().await?.is_none(),
                    "Continue or abort the current Git operation first"
                );
                // An external continue or abort has no trustworthy post-operation SHA.
                log.borrow_mut()
                    .pop_back_if(|entry| entry.pending.is_some());
                let before = backend
                    .undo_head()
                    .await
                    .context("Cannot record undo without an existing HEAD")?;
                let mode = match operation {
                    RecordedOperation::Reset { mode, .. } => mode,
                    _ => RestoreMode::Hard,
                };
                let detach = matches!(operation, RecordedOperation::CheckoutDetached(_));
                let outcome = operation.run(local).await?;
                let after = backend
                    .undo_head()
                    .await
                    .context("Operation ran but Git could not read the resulting HEAD for undo")?;
                let expected_ref = if detach { "HEAD" } else { &before.reference };
                anyhow::ensure!(
                    after.reference == expected_ref,
                    "Cannot record undo: the checked-out branch changed during the operation"
                );
                let (ready, undo) = oneshot::channel();
                let tip = RestoreTip {
                    before,
                    after,
                    mode,
                };
                UndoEntry::record(&log, id, tip, &*backend, outcome, ready).await?;
                Ok(RecordedOutcome { outcome, undo })
            },
        )
    }

    pub(super) fn resume_recorded(
        &mut self,
        description: &'static str,
        status: SharedString,
        abort: bool,
        cx: &mut Context<Self>,
        job: impl AsyncFnOnce(LocalRepositoryState) -> Result<OperationOutcome> + 'static,
    ) -> oneshot::Receiver<Result<OperationOutcome>> {
        let log = self.undo_log.clone();
        self.local_mutation(description, status, cx, async move |local| {
            let Some(log) = log else {
                return job(local).await;
            };
            let pending = log.borrow().back().and_then(|entry| {
                let (stop, _) = entry.pending.as_ref()?;
                Some((stop.clone(), entry.tip.after.clone()))
            });
            let Some((stop, head)) = pending else {
                return job(local).await;
            };
            let backend = local.backend.clone();
            if Stop::read(&*backend).await? != Some(stop) || backend.undo_head().await? != head {
                log.borrow_mut().pop_back();
                return job(local).await;
            }
            let outcome = job(local).await?;
            let entry = log
                .borrow_mut()
                .pop_back()
                .context("Missing pending undo")?;
            if !abort && let Some((_, ready)) = entry.pending {
                let after = backend.undo_head().await?;
                anyhow::ensure!(
                    after.reference == head.reference,
                    "Cannot record undo: the checked-out branch changed during the operation"
                );
                let tip = RestoreTip { after, ..entry.tip };
                UndoEntry::record(&log, entry.id, tip, &*backend, outcome, ready).await?;
            }
            Ok(outcome)
        })
    }

    /// A toast targets its own operation. The command palette targets the newest entry.
    pub fn undo(
        &mut self,
        expected: Option<UndoId>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        let log = self.undo_log.clone();
        self.local_mutation(
            "undo",
            "Undo Git operation".into(),
            cx,
            async move |local| {
                let log = log.context("Nothing to undo in this repository")?;
                let operation = local.backend.operation_in_progress().await?;
                if operation.is_none()
                    && log
                        .borrow_mut()
                        .pop_back_if(|entry| entry.pending.is_some())
                        .is_some()
                {
                    bail!("Cannot undo: the operation finished outside Zed");
                }
                anyhow::ensure!(
                    operation.is_none(),
                    "Continue or abort the current Git operation before undoing"
                );
                let tip = {
                    let log = log.borrow();
                    let entry = log.back().context("Nothing to undo in this repository")?;
                    anyhow::ensure!(
                        expected.is_none_or(|id| id == entry.id),
                        "This is no longer the latest Git operation"
                    );
                    entry.tip.clone()
                };
                tip.restore(local).await?;
                log.borrow_mut().pop_back();
                Ok(())
            },
        )
    }
}
