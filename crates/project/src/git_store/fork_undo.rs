mod discard;

use super::*;
pub use discard::DiscardRefusal;
use git::repository::{
    DiscardBackup, DiscardPaths, FlowOperation, FlowUndo, GitOperation, OperationOutcome,
    RebaseAction, RebasePlan, RestoreMode, UndoHead,
};

const MAX_ENTRIES: usize = 50;

#[derive(Clone)]
pub enum RecordedOperation {
    Reset { commit: String, mode: RestoreMode },
    CheckoutDetached(String),
    DeleteBranch(UndoHead),
    Merge(String),
    Rebase(String),
    RebasePreview(RebasePlan),
    InteractiveRebase(RebasePlan, Vec<(Oid, RebaseAction)>),
    DropCommit(Oid),
    CherryPick(Vec<String>),
    Revert(Vec<String>),
    Flow(FlowOperation),
    Discard(DiscardPaths),
}

impl RecordedOperation {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Reset { .. } => "Reset",
            Self::CheckoutDetached(_) => "Detached checkout",
            Self::DeleteBranch(_) => "Delete branch",
            Self::Merge(_) => "Merge",
            Self::Rebase(_) | Self::RebasePreview(_) => "Rebase",
            Self::InteractiveRebase(..) => "Interactive rebase",
            Self::DropCommit(_) => "Drop commit",
            Self::CherryPick(_) => "Cherry-pick",
            Self::Revert(_) => "Revert",
            Self::Flow(FlowOperation::Start(..)) => "Git Flow start",
            Self::Flow(FlowOperation::Finish(_)) => "Git Flow finish",
            Self::Discard(_) => "Discard",
        }
    }

    async fn run_single_tip(
        self,
        local: LocalRepositoryState,
        before: &UndoHead,
    ) -> Result<OperationOutcome> {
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
            Self::Rebase(target) => return backend.rebase(target, environment).await,
            Self::RebasePreview(plan) => return backend.rebase_previewed(plan, environment).await,
            Self::InteractiveRebase(plan, actions) => {
                return backend.rebase_interactive(plan, actions, environment).await;
            }
            Self::DropCommit(sha) => {
                let plan = backend
                    .rebase_plan(format!("{sha}^"))
                    .await
                    .context("Cannot plan the drop. A root commit has no parent to rebase onto")?;
                anyhow::ensure!(
                    plan.head == before.oid && plan.head_ref == before.reference,
                    "HEAD changed while planning the drop"
                );
                // The parent can be in HEAD's history even when the selected commit isn't.
                anyhow::ensure!(
                    plan.commits.first().is_some_and(|commit| commit.sha == sha),
                    "Can only drop a commit in the linear history of HEAD"
                );
                let actions = plan
                    .commits
                    .iter()
                    .map(|commit| {
                        let action = if commit.sha == sha {
                            RebaseAction::Drop
                        } else {
                            RebaseAction::Pick
                        };
                        (commit.sha, action)
                    })
                    .collect();
                return backend.rebase_interactive(plan, actions, environment).await;
            }
            Self::CherryPick(commits) => return backend.cherry_pick(commits, environment).await,
            Self::Revert(commits) => return backend.revert(commits, environment).await,
            Self::Flow(_) | Self::DeleteBranch(_) => bail!("Operation requires branch undo"),
            Self::Discard(_) => bail!("Discard requires a file backup"),
        }
        Ok(OperationOutcome::Completed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoId(JobId);

#[derive(Debug)]
pub struct PartialFlowError {
    pub id: UndoId,
    error: anyhow::Error,
}

impl std::fmt::Display for PartialFlowError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.error)
    }
}

impl std::error::Error for PartialFlowError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

#[derive(Debug)]
pub struct RecordedOutcome {
    pub outcome: OperationOutcome,
    /// Resolves only when there is a change to undo, possibly after Continue.
    pub undo: oneshot::Receiver<UndoId>,
}

type Entries = Rc<RefCell<VecDeque<UndoEntry>>>;

#[derive(Default)]
pub(super) struct UndoLog {
    entries: Entries,
    quit: Option<Subscription>,
}

#[derive(Clone)]
enum Restore {
    Tip(RestoreTip),
    Flow(Box<FlowUndo>),
    Discard(Arc<DiscardBackup>),
}

pub(super) struct UndoEntry {
    id: UndoId,
    restore: Restore,
    // A failed sequence can leave both completed commits and a resumable stop.
    stop: Option<Stop>,
    pending: Option<oneshot::Sender<UndoId>>,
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
        let tree = backend.check_undo_tree(expected, target, self.mode).await;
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
    fn discard_external_stop(log: &Entries) -> Result<()> {
        // An external continue or abort has no trustworthy post-operation SHA.
        let mut log = log.borrow_mut();
        if log.pop_back_if(|entry| entry.pending.is_some()).is_some() {
            bail!("Cannot undo: the operation finished outside Zed");
        }
        log.pop_back_if(
            |entry| matches!(&entry.restore, Restore::Tip(tip) if tip.before == tip.after),
        );
        if let Some(entry) = log.back_mut() {
            entry.stop = None;
        }
        Ok(())
    }

    async fn record(
        log: &Entries,
        id: UndoId,
        restore: Restore,
        backend: &dyn GitRepository,
        mut outcome: Result<OperationOutcome>,
        ready: Option<oneshot::Sender<UndoId>>,
        rebase_error_is_stop: bool,
    ) -> Result<OperationOutcome> {
        let unchanged = matches!(&restore, Restore::Tip(tip) if tip.before == tip.after);
        let (stop, pending) = match &outcome {
            Ok(OperationOutcome::Stopped) => {
                let stop = Stop::read(backend)
                    .await?
                    .context("Git operation is no longer stopped")?;
                (Some(stop), ready)
            }
            Err(_) if matches!(restore, Restore::Flow(_)) => (None, None),
            Err(error) => match Stop::read(backend).await.log_err().flatten() {
                // Git can reschedule a pick without leaving unmerged index entries.
                Some(stop) if stop.operation == GitOperation::Rebase => {
                    log::warn!("Rebase stopped: {error:#}");
                    if rebase_error_is_stop {
                        outcome = Ok(OperationOutcome::Stopped);
                    }
                    (Some(stop), ready)
                }
                None if unchanged => return outcome,
                stop => (stop, None),
            },
            Ok(OperationOutcome::Completed) if unchanged => return outcome,
            Ok(OperationOutcome::Completed) => {
                if let Some(ready) = ready
                    && ready.send(id).is_err()
                {
                    log::debug!("The caller is no longer waiting for undo {id:?}");
                }
                (None, None)
            }
        };
        let mut log = log.borrow_mut();
        if log.len() == MAX_ENTRIES {
            log.pop_front();
        }
        // Continue and Abort look for the stopped operation at the back.
        let below_stop = matches!(restore, Restore::Discard(_))
            && log.back().is_some_and(|entry| entry.stop.is_some());
        let position = log.len() - usize::from(below_stop);
        log.insert(
            position,
            Self {
                id,
                restore,
                stop,
                pending,
            },
        );
        outcome
    }
}

impl Repository {
    pub fn run_recorded(
        &mut self,
        operation: RecordedOperation,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<RecordedOutcome>> {
        self.run_recorded_on(operation, None, None, cx)
    }

    /// A queued checkout or commit can change HEAD after the user confirms a menu action.
    pub fn run_recorded_on(
        &mut self,
        operation: RecordedOperation,
        expected_ref: Option<SharedString>,
        expected_tip: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<RecordedOutcome>> {
        if let Some(rejection) = self.reject_remote_mutation() {
            return rejection;
        }
        let log = self.undo_log.get_or_insert_default().entries.clone();
        let id = UndoId(self.job_id);
        let repository = cx.weak_entity();
        let mut async_cx = cx.to_async();
        self.local_mutation(
            "run_recorded",
            operation.label().into(),
            cx,
            async move |local| {
                let backend = local.backend.clone();
                if backend.operation_in_progress().await?.is_some() {
                    anyhow::ensure!(
                        matches!(operation, RecordedOperation::Discard(_)),
                        "Continue or abort the current Git operation first"
                    );
                } else {
                    UndoEntry::discard_external_stop(&log)?;
                }
                let (ready, undo) = oneshot::channel();
                if let RecordedOperation::Discard(paths) = operation {
                    let backup = discard::run(local, paths, repository, &mut async_cx).await?;
                    let outcome = UndoEntry::record(
                        &log,
                        id,
                        Restore::Discard(Arc::new(backup)),
                        &*backend,
                        Ok(OperationOutcome::Completed),
                        Some(ready),
                        false,
                    )
                    .await?;
                    return Ok(RecordedOutcome { outcome, undo });
                }
                if let RecordedOperation::Flow(operation) = operation {
                    let (result, flow) = local.backend.run_flow(operation, local.environment).await;
                    let outcome = result.map(|()| OperationOutcome::Completed);
                    let outcome = if let Some(flow) = flow {
                        UndoEntry::record(
                            &log,
                            id,
                            Restore::Flow(Box::new(flow)),
                            &*backend,
                            outcome,
                            Some(ready),
                            false,
                        )
                        .await
                        .map_err(|error| PartialFlowError { id, error })?
                    } else {
                        outcome?
                    };
                    return Ok(RecordedOutcome { outcome, undo });
                }
                if let RecordedOperation::DeleteBranch(tip) = operation {
                    let deleted = local.backend.delete_branch_recorded(tip).await?;
                    let restore = Restore::Flow(Box::new(deleted));
                    let outcome = UndoEntry::record(
                        &log,
                        id,
                        restore,
                        &*backend,
                        Ok(OperationOutcome::Completed),
                        Some(ready),
                        false,
                    )
                    .await?;
                    return Ok(RecordedOutcome { outcome, undo });
                }
                let before = backend
                    .undo_head()
                    .await
                    .context("Cannot record undo without an existing HEAD")?;
                anyhow::ensure!(
                    expected_ref
                        .as_deref()
                        .is_none_or(|expected| expected == before.reference)
                        && expected_tip
                            .as_deref()
                            .is_none_or(|tip| tip == before.oid.to_string()),
                    "The current branch changed. Reopen the menu."
                );
                let mode = match operation {
                    RecordedOperation::Reset { mode, .. } => mode,
                    _ => RestoreMode::Hard,
                };
                let detach = matches!(operation, RecordedOperation::CheckoutDetached(_));
                let rebase = matches!(
                    operation,
                    RecordedOperation::Rebase(_)
                        | RecordedOperation::RebasePreview(_)
                        | RecordedOperation::InteractiveRebase(..)
                        | RecordedOperation::DropCommit(_)
                );
                let source = match &operation {
                    RecordedOperation::RebasePreview(plan)
                    | RecordedOperation::InteractiveRebase(plan, _)
                        if plan.checkout.is_some() =>
                    {
                        Some(UndoHead {
                            reference: plan.head_ref.clone(),
                            oid: plan.head,
                        })
                    }
                    _ => None,
                };
                let outcome = operation.run_single_tip(local, &before).await;
                let after = backend
                    .undo_head()
                    .await
                    .context("Operation ran but Git could not read the resulting HEAD for undo")?;
                if source.is_some()
                    && before == after
                    && let Err(error) = outcome
                {
                    return Err(error);
                }
                let before = source.unwrap_or(before);
                let expected_ref = if (detach && outcome.is_ok())
                    || (rebase
                        && !matches!(outcome, Ok(OperationOutcome::Completed))
                        && after.reference == "HEAD")
                {
                    "HEAD"
                } else {
                    &before.reference
                };
                anyhow::ensure!(
                    after.reference == expected_ref,
                    "Cannot record undo: the checked-out branch changed during the operation"
                );
                let tip = Restore::Tip(RestoreTip {
                    before,
                    after,
                    mode,
                });
                let outcome =
                    UndoEntry::record(&log, id, tip, &*backend, outcome, Some(ready), rebase)
                        .await?;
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
        let log = self.undo_log.as_ref().map(|log| log.entries.clone());
        self.local_mutation(description, status, cx, async move |local| {
            let Some(log) = log else {
                return job(local).await;
            };
            let stopped = log.borrow().back().and_then(|entry| match &entry.restore {
                Restore::Tip(tip) => Some((entry.stop.clone()?, tip.clone())),
                Restore::Flow(_) | Restore::Discard(_) => None,
            });
            let Some((stop, tip)) = stopped else {
                return job(local).await;
            };
            let recorded_head = tip.after;
            let backend = local.backend.clone();
            let current = Stop::read(&*backend).await?;
            let head = backend.undo_head().await?;
            // A reset or manual commit can clear the marker but leave the sequencer.
            let sequencer_resume = head.reference == recorded_head.reference
                && matches!(
                    stop.operation,
                    GitOperation::CherryPick | GitOperation::Revert
                )
                && current.as_ref().is_some_and(|current| {
                    current.operation == stop.operation && current.marker.is_none()
                });
            // Amending an edit changes detached HEAD while the same rebase step is paused.
            let amended = stop.operation == GitOperation::Rebase
                && stop.marker.is_some()
                && head.reference == "HEAD"
                && recorded_head.reference == "HEAD";
            if !sequencer_resume && (current != Some(stop) || (!amended && head != recorded_head)) {
                log.borrow_mut().pop_back();
                return job(local).await;
            }
            let manual_commit = sequencer_resume && head.oid != recorded_head.oid;
            let outcome = job(local).await;
            let after = backend.undo_head().await?;
            if outcome.is_err() && after == head {
                return outcome;
            }
            let entry = log
                .borrow_mut()
                .pop_back()
                .context("Missing undo for stopped operation")?;
            if !abort || outcome.is_err() {
                let expected = if matches!(outcome, Ok(OperationOutcome::Completed)) {
                    &tip.before.reference
                } else {
                    &head.reference
                };
                anyhow::ensure!(
                    after.reference == *expected,
                    "Cannot record undo: the checked-out branch changed during the operation"
                );
                let before = if manual_commit { head } else { tip.before };
                let tip = Restore::Tip(RestoreTip {
                    before,
                    after,
                    mode: tip.mode,
                });
                return UndoEntry::record(
                    &log,
                    entry.id,
                    tip,
                    &*backend,
                    outcome,
                    entry.pending,
                    false,
                )
                .await;
            }
            outcome
        })
    }

    /// A toast targets its own operation. The command palette targets the newest entry.
    pub fn undo(
        &mut self,
        expected: Option<UndoId>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<()>> {
        let log = self.undo_log.as_ref().map(|log| log.entries.clone());
        let repository = cx.weak_entity();
        let async_cx = cx.to_async();
        self.local_mutation(
            "undo",
            "Undo Git operation".into(),
            cx,
            async move |local| {
                let log = log.context("Nothing to undo in this repository")?;
                let operation = local.backend.operation_in_progress().await?;
                if operation.is_none() {
                    UndoEntry::discard_external_stop(&log)?;
                }
                let (position, id, restore) = {
                    let log = log.borrow();
                    // Continue needs the stop at the back. Only discards recorded
                    // after it can be undone while that operation is in progress.
                    let stopped = log.back().filter(|entry| entry.stop.is_some());
                    let latest = log
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, entry)| entry.stop.is_none());
                    anyhow::ensure!(
                        operation.is_none()
                            || latest.is_some_and(|(_, entry)| {
                                matches!(entry.restore, Restore::Discard(_))
                                    && stopped.is_none_or(|stop| entry.id.0 > stop.id.0)
                            }),
                        "Continue or abort the current Git operation before undoing"
                    );
                    let (position, entry) = latest.context("Nothing to undo in this repository")?;
                    anyhow::ensure!(
                        expected.is_none_or(|id| id == entry.id),
                        "This is no longer the latest Git operation"
                    );
                    (position, entry.id, entry.restore.clone())
                };
                match restore {
                    Restore::Tip(tip) => tip.restore(local).await?,
                    Restore::Flow(flow) => {
                        local.backend.undo_flow(*flow, local.environment).await?
                    }
                    Restore::Discard(backup) => {
                        let result = async {
                            repository.read_with(&async_cx, |repository, cx| {
                                repository.check_discard_buffers(backup.paths().iter(), cx)
                            })??;
                            local.backend.restore_discard(backup.clone()).await
                        }
                        .await;
                        if let Err(error) = result {
                            if backup.kept_for_recovery() {
                                log.borrow_mut().remove(position);
                                return Err(error);
                            }
                            return Err(DiscardRefusal {
                                id,
                                reference: backup.reference().to_owned(),
                                error,
                            }
                            .into());
                        }
                    }
                }
                let removed = log.borrow_mut().remove(position);
                if let Some(Restore::Discard(backup)) = removed.map(|entry| entry.restore) {
                    DiscardBackup::delete_refs([backup.as_ref()]).await;
                }
                Ok(())
            },
        )
    }
}
