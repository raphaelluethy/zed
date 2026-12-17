use super::*;

const MAX_RANGE_DIFF_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const MAX_DIAGNOSTIC_BYTES: u64 = 64 * 1024;
pub(super) const MAX_OID_BYTES: u64 = SHA256_HEX_LENGTH as u64 + 2;
const MAX_SUMMARY_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Error)]
#[error("Git output is too large ({limit} byte limit)")]
pub(super) struct OutputTooLarge {
    pub(super) limit: u64,
}

pub(super) fn read_file_bounded(path: &Path, limit: u64) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read as _};
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(ErrorKind::InvalidData, OutputTooLarge { limit }));
    }
    String::from_utf8(bytes).map_err(|error| Error::new(ErrorKind::InvalidData, error))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    Ours,
    Theirs,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictStages {
    pub base: Option<Vec<u8>>,
    /// Index stage 2 (the onto side during a rebase).
    pub ours: Option<Vec<u8>>,
    /// Index stage 3 (the replayed commit during a rebase).
    pub theirs: Option<Vec<u8>>,
    pub is_binary: bool,
    pub uses_binary_merge: bool,
}

impl ConflictStages {
    pub const MAX_BYTES: u64 = 32 * 1024 * 1024;

    pub fn is_binary_stage(bytes: &[u8]) -> bool {
        let (bom, content) = decode_byte_header(bytes);
        content == ByteContent::Binary
            || (bom.is_none() && content == ByteContent::Unknown && is_binary_content(bytes))
    }
}

#[derive(Debug, Error)]
#[error("Conflict stages for {path:?} exceed the {limit_bytes} byte limit")]
pub struct ConflictStagesTooLarge {
    pub path: RepoPath,
    pub limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitOperation {
    Rebase,
    Merge,
    CherryPick,
    Revert,
}

impl GitOperation {
    fn command(self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationOutcome {
    Completed,
    Stopped,
}

pub(super) fn operation_in_progress(git_dir: &Path) -> Result<Option<GitOperation>> {
    // A stopped rebase can also leave the marker for an individual pick.
    for (entry, operation) in [
        (crate::REBASE_MERGE_DIR, GitOperation::Rebase),
        (crate::REBASE_APPLY_DIR, GitOperation::Rebase),
        ("MERGE_HEAD", GitOperation::Merge),
        ("CHERRY_PICK_HEAD", GitOperation::CherryPick),
        ("REVERT_HEAD", GitOperation::Revert),
    ] {
        let path = git_dir.join(entry);
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("checking {entry}")),
        };
        if operation == GitOperation::Rebase {
            // `git am` also uses rebase-apply, including briefly without a marker.
            if metadata.is_dir()
                && (entry != crate::REBASE_APPLY_DIR || path.join("rebasing").try_exists()?)
            {
                return Ok(Some(operation));
            }
        } else if metadata.is_file() {
            return Ok(Some(operation));
        }
    }
    // A manual commit or a failed checkout between picks can leave only the sequencer.
    use std::io::Read as _;
    let todo = match std::fs::File::open(git_dir.join("sequencer/todo")) {
        Ok(todo) => todo,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("opening sequencer/todo"),
    };
    let mut prefix = Vec::new();
    todo.take(7)
        .read_to_end(&mut prefix)
        .context("reading sequencer/todo")?;
    Ok(if prefix.starts_with(b"pick ") {
        Some(GitOperation::CherryPick)
    } else if prefix.starts_with(b"revert ") {
        Some(GitOperation::Revert)
    } else {
        None
    })
}

#[derive(Debug, Error)]
#[error("Range too large to compare: at least {total_bytes} bytes (limit: {limit_bytes} bytes)")]
pub struct RangeDiffTooLarge {
    /// The running total through the first blob that would exceed the limit.
    pub total_bytes: u64,
    pub limit_bytes: u64,
}

struct BlobBudget {
    total_bytes: u64,
    limit_bytes: u64,
}

impl BlobBudget {
    fn charge(&mut self, bytes: usize) -> bool {
        self.total_bytes = self.total_bytes.saturating_add(bytes as u64);
        self.total_bytes <= self.limit_bytes
    }
}

pub trait ForkGitOperations: ForkRebase + ForkUndo {
    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>>;

    fn delete_branch_recorded(
        self: Arc<Self>,
        _tip: UndoHead,
    ) -> BoxFuture<'static, Result<FlowUndo>> {
        async { bail!("Branch deletion requires a local Git repository") }.boxed()
    }

    /// A failed step can still leave earlier steps to undo.
    fn run_flow(
        self: Arc<Self>,
        _operation: FlowOperation,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'static, (Result<()>, Option<FlowUndo>)> {
        async {
            (
                Err(anyhow!("Git Flow requires a local Git repository")),
                None,
            )
        }
        .boxed()
    }

    fn undo_flow(
        self: Arc<Self>,
        _undo: FlowUndo,
        _environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'static, Result<()>> {
        async { bail!("Git Flow requires a local Git repository") }.boxed()
    }

    fn merge(
        &self,
        branch: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn cherry_pick(
        &self,
        commits: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn revert(
        &self,
        commits: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn continue_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn skip_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn abort_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    /// Returns checkout-filtered stages in trusted repositories. Untrusted repositories
    /// return raw blobs without line ending conversion, encoding conversion or LFS smudging.
    fn load_conflict_stages(&self, path: RepoPath) -> BoxFuture<'_, Result<ConflictStages>>;

    /// Stages a whole-file resolution. Taking a missing side stages a deletion.
    fn resolve_conflict(
        &self,
        path: RepoPath,
        resolution: ConflictResolution,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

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
    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>> {
        let git_dir = self.path();
        self.executor
            .spawn(async move { operation_in_progress(&git_dir) })
            .boxed()
    }

    fn delete_branch_recorded(
        self: Arc<Self>,
        tip: UndoHead,
    ) -> BoxFuture<'static, Result<FlowUndo>> {
        self.executor
            .clone()
            .spawn(async move { FlowUndo::delete_branch(&self, tip).await })
            .boxed()
    }

    fn run_flow(
        self: Arc<Self>,
        operation: FlowOperation,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'static, (Result<()>, Option<FlowUndo>)> {
        self.executor
            .clone()
            .spawn(async move {
                let mut undo = None;
                let result = self.execute_flow(operation, environment, &mut undo).await;
                (result, undo)
            })
            .boxed()
    }

    fn undo_flow(
        self: Arc<Self>,
        undo: FlowUndo,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'static, Result<()>> {
        self.executor
            .clone()
            .spawn(async move { undo.restore(&self, environment).await })
            .boxed()
    }

    fn merge(
        &self,
        branch: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Merge, vec![branch], environment)
    }

    fn cherry_pick(
        &self,
        commits: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::CherryPick, commits, environment)
    }

    fn revert(
        &self,
        commits: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.start_operation(GitOperation::Revert, commits, environment)
    }

    fn continue_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.resume_operation("--continue", environment)
    }

    fn skip_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.resume_operation("--skip", environment)
    }

    fn abort_operation(
        &self,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.resume_operation("--abort", environment)
    }

    fn load_conflict_stages(&self, path: RepoPath) -> BoxFuture<'_, Result<ConflictStages>> {
        self.load_conflict_stages_with_limit(path, ConflictStages::MAX_BYTES)
            .boxed()
    }

    fn resolve_conflict(
        &self,
        path: RepoPath,
        resolution: ConflictResolution,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?.envs(Arc::unwrap_or_clone(environment));
                let objects = git.unmerged_objects(&path).await?;
                anyhow::ensure!(!objects.is_empty(), "No unresolved conflict at {path:?}");
                anyhow::ensure!(
                    objects.iter().all(|(_, object)| object.is_some()),
                    "Cannot resolve submodule conflict at {path:?} as a file"
                );
                let path = path.as_unix_str();
                let side = match resolution {
                    ConflictResolution::Ours => Some((2, "--ours")),
                    ConflictResolution::Theirs => Some((3, "--theirs")),
                    ConflictResolution::Delete => None,
                };
                if let Some((stage, flag)) = side
                    && objects.iter().any(|(number, _)| *number == stage)
                {
                    git.run_mutation_bounded(&[
                        "--literal-pathspecs",
                        "checkout",
                        flag,
                        "--",
                        path,
                    ])
                    .await?;
                    git.run_mutation_bounded(&["--literal-pathspecs", "add", "--", path])
                        .await?;
                } else {
                    git.run_mutation_bounded(&["--literal-pathspecs", "rm", "--", path])
                        .await?;
                }
                Ok(())
            })
            .boxed()
    }

    fn hard_reset(
        &self,
        commit: String,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                ensure_revision_is_not_an_option(&commit)?;
                let output = GitBinary::output_bounded(
                    git?.build_command(&["reset", "--hard", &commit, "--"])
                        .envs(environment.iter())
                        .kill_on_drop(false),
                    MAX_SUMMARY_BYTES,
                    MAX_DIAGNOSTIC_BYTES,
                )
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
                let output = GitBinary::output_bounded(
                    git?.build_command(&["checkout", "--detach", &commit, "--"])
                        .envs(environment.iter())
                        .kill_on_drop(false),
                    MAX_SUMMARY_BYTES,
                    MAX_DIAGNOSTIC_BYTES,
                )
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
    fn resume_operation(
        &self,
        flag: &'static str,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?.envs(Arc::unwrap_or_clone(environment));
                let operation = operation_in_progress(&git.git_directory)?
                    .context("No Git operation in progress")?;
                let _cleanup = (operation == GitOperation::Rebase)
                    .then(|| util::defer(|| git.cleanup_finished_rebase()));
                anyhow::ensure!(
                    flag != "--skip" || operation != GitOperation::Merge,
                    "Cannot skip a merge"
                );
                // A failed abort leaves the original conflict in place. It is
                // never a new stop, so propagate the command failure directly.
                if flag == "--abort" {
                    git.run_mutation_bounded(&[operation.command(), flag])
                        .await?;
                    return Ok(OperationOutcome::Completed);
                }
                let mut previous_pick = None;
                if flag == "--continue" {
                    anyhow::ensure!(
                        !git.cached_diff_has_changes(&["--diff-filter=U"]).await?,
                        "Cannot continue with unresolved conflicts"
                    );
                    match operation {
                        GitOperation::CherryPick => {
                            previous_pick = git.operation_oid("CHERRY_PICK_HEAD")?;
                            if previous_pick.is_none() {
                                git.check_sequencer_continue().await?;
                            }
                        }
                        GitOperation::Revert if git.operation_oid("REVERT_HEAD")?.is_none() => {
                            git.check_sequencer_continue().await?;
                        }
                        _ => {}
                    }
                }
                let arguments = [operation.command(), flag];
                let command = if operation == GitOperation::Rebase {
                    // After a failed or cancelled abort, both Continue and Skip can
                    // accept a rejected todo under Git's default missingCommitsCheck.
                    git.build_command_with_config(
                        &[
                            ("rebase.missingCommitsCheck", "error"),
                            ("rebase.updateRefs", "false"),
                        ],
                        &arguments,
                    )
                } else {
                    git.build_command(&arguments)
                };
                git.run_operation(command, previous_pick).await
            })
            .boxed()
    }

    pub(super) fn start_operation(
        &self,
        operation: GitOperation,
        revisions: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?.envs(Arc::unwrap_or_clone(environment));
                anyhow::ensure!(
                    !revisions.is_empty(),
                    "git {} requires a revision",
                    operation.command()
                );
                for revision in &revisions {
                    ensure_revision_is_not_an_option(revision)?;
                }
                anyhow::ensure!(
                    operation_in_progress(&git.git_directory)?.is_none(),
                    "Another Git operation is in progress"
                );
                let mut command = if operation == GitOperation::Rebase {
                    git.clear_rebase_files()?;
                    // Undo restores only the current branch.
                    git.build_command_with_config(
                        &[("rebase.updateRefs", "false")],
                        &[operation.command()],
                    )
                } else {
                    git.build_command(&[operation.command(), "--no-edit"])
                };
                command.args(revisions);
                git.run_operation(command, None).await
            })
            .boxed()
    }

    pub(super) fn load_conflict_stages_with_limit(
        &self,
        path: RepoPath,
        limit_bytes: u64,
    ) -> Task<Result<ConflictStages>> {
        let git = self.git_binary_in_worktree();
        self.executor.spawn(async move {
            let git = git?;
            let mut stages = ConflictStages::default();
            let mut remaining = limit_bytes;
            let path_argument = format!("--path={}", path.as_unix_str());
            let check_merge = ["check-attr", "-z", "merge", "--", path.as_unix_str()];
            let (objects, attributes) =
                futures::join!(git.unmerged_objects(&path), git.run_bounded(&check_merge));
            stages.uses_binary_merge = attributes
                .with_context(|| format!("git check-attr merge failed for {path:?}"))
                .log_err()
                .is_some_and(|output| {
                    matches!(output.split('\0').nth(2), Some("unset" | "binary"))
                });
            for (stage, object) in objects? {
                let Some(object) = object else { continue };
                let slot = match stage {
                    1 => &mut stages.base,
                    2 => &mut stages.ours,
                    3 => &mut stages.theirs,
                    _ => bail!("Unexpected index stage {stage}"),
                };
                let oid = object.to_string();
                ensure_revision_is_not_an_option(&oid)?;
                // Git may materialize the entire input before running a smudge
                // filter, and the filter can expand it beyond the stored size.
                let output = GitBinary::output_bounded(
                    git.build_command(&["cat-file", "-s", &oid])
                        .kill_on_drop(true),
                    22,
                    MAX_DIAGNOSTIC_BYTES,
                )
                .await?;
                anyhow::ensure!(
                    output.status.success(),
                    "git cat-file -s failed for {path:?} ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                let size = std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()?;
                anyhow::ensure!(
                    size <= remaining,
                    ConflictStagesTooLarge { path, limit_bytes }
                );
                let mut command = if git.is_trusted {
                    git.build_command(&["cat-file", "--filters", &path_argument, &oid])
                } else {
                    git.build_command(&["cat-file", "blob", &oid])
                };
                let output = GitBinary::output_bounded(
                    command.kill_on_drop(true),
                    remaining,
                    MAX_DIAGNOSTIC_BYTES,
                )
                .await
                .map_err(|error| {
                    if error.is::<OutputTooLarge>() {
                        ConflictStagesTooLarge {
                            path: path.clone(),
                            limit_bytes,
                        }
                        .into()
                    } else {
                        error
                    }
                })?;
                anyhow::ensure!(
                    output.status.success(),
                    "git cat-file failed for {path:?} ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                let bytes = output.stdout;
                remaining -= bytes.len() as u64;
                stages.is_binary |= ConflictStages::is_binary_stage(&bytes);
                *slot = Some(bytes);
            }
            Ok(stages)
        })
    }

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
            let output = GitBinary::output_bounded(
                git.build_command(&[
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
                .kill_on_drop(true),
                MAX_RANGE_DIFF_BYTES,
                MAX_DIAGNOSTIC_BYTES,
            )
            .await
            .context("reading git diff-tree output")?;
            anyhow::ensure!(
                output.status.success(),
                "git diff-tree failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let budget = BlobBudget {
                total_bytes: 0,
                limit_bytes,
            };
            load_range_files(&git, &output.stdout, budget).await
        })
    }
}

pub(super) async fn read_diagnostic(
    mut stderr: impl futures::io::AsyncRead + Unpin,
    limit: u64,
) -> Result<Vec<u8>> {
    let mut diagnostic = Vec::new();
    (&mut stderr)
        .take(limit)
        .read_to_end(&mut diagnostic)
        .await?;
    // A child can block on a full stderr pipe before it finishes writing stdout.
    futures::io::copy(stderr, &mut futures::io::sink()).await?;
    Ok(diagnostic)
}

pub(super) fn decode_git_output(stdout: Vec<u8>) -> String {
    String::from_utf8(stdout)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

impl GitBinary {
    pub(super) async fn output_bounded(
        command: &mut util::command::Command,
        max_stdout: u64,
        max_stderr: u64,
    ) -> Result<Output> {
        Self::output_with_input(command, None, max_stdout, max_stderr).await
    }

    pub(super) async fn output_with_input(
        command: &mut util::command::Command,
        input: Option<&[u8]>,
        max_stdout: u64,
        max_stderr: u64,
    ) -> Result<Output> {
        let mut child = command
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("Git has no stdout")?;
        let stderr = child.stderr.take().context("Git has no stderr")?;
        let write_input = async move {
            if let Some(input) = input {
                stdin.context("Git has no stdin")?.write_all(input).await?;
            }
            anyhow::Ok(())
        };
        let read_output = async {
            let mut bytes = Vec::new();
            stdout.take(max_stdout + 1).read_to_end(&mut bytes).await?;
            anyhow::ensure!(
                bytes.len() as u64 <= max_stdout,
                OutputTooLarge { limit: max_stdout }
            );
            anyhow::Ok(bytes)
        };
        let wait = async {
            let (status, written) = futures::join!(child.status(), write_input);
            let status = status.context("waiting for Git")?;
            // Git can close stdin early on failure. Preserve its diagnostic over a broken pipe.
            if status.success() {
                written?;
            }
            anyhow::Ok(status)
        };
        let (stdout, stderr, status) =
            futures::try_join!(read_output, read_diagnostic(stderr, max_stderr), wait)?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    pub(super) async fn run_bounded(&self, arguments: &[impl AsRef<OsStr>]) -> Result<String> {
        let mut stdout = Self::run_raw_bounded(
            self.build_command(arguments).kill_on_drop(true),
            MAX_SUMMARY_BYTES,
        )
        .await?;
        if stdout.ends_with('\n') {
            stdout.pop();
        }
        Ok(stdout)
    }

    pub(super) async fn run_mutation_bounded(&self, arguments: &[impl AsRef<OsStr>]) -> Result<()> {
        // SIGKILL bypasses Git's lockfile cleanup in the real repository.
        Self::run_raw_bounded(
            self.build_command(arguments).kill_on_drop(false),
            MAX_SUMMARY_BYTES,
        )
        .await?;
        Ok(())
    }

    pub(super) async fn run_raw_bounded(
        command: &mut util::command::Command,
        limit: u64,
    ) -> Result<String> {
        let output = Self::output_bounded(command, limit, MAX_DIAGNOSTIC_BYTES).await?;
        anyhow::ensure!(
            output.status.success(),
            GitBinaryCommandError {
                stdout: decode_git_output(output.stdout),
                stderr: decode_git_output(output.stderr),
                status: output.status,
            }
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    // A gitlink occupies a stage but has no blob to load.
    async fn unmerged_objects(&self, path: &RepoPath) -> Result<SmallVec<[(u8, Option<Oid>); 3]>> {
        anyhow::ensure!(!path.is_empty(), "Expected a file path");
        let output = Self::output_bounded(
            self.build_command(&[
                "--literal-pathspecs",
                "ls-files",
                "--unmerged",
                "-z",
                "--",
                path.as_unix_str(),
            ])
            .kill_on_drop(true),
            // A file/directory conflict also lists unmerged descendants of this path.
            MAX_SUMMARY_BYTES,
            MAX_DIAGNOSTIC_BYTES,
        )
        .await?;
        anyhow::ensure!(
            output.status.success(),
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut objects = SmallVec::new();
        for record in std::str::from_utf8(&output.stdout)?.split_terminator('\0') {
            let (header, name) = record.split_once('\t').context("missing unmerged path")?;
            if name != path.as_unix_str() {
                continue;
            }
            let mut fields = header.split_ascii_whitespace();
            let mode = fields.next().context("missing index mode")?;
            let oid = fields.next().context("missing object ID")?;
            let stage = fields
                .next()
                .context("missing index stage")?
                .parse::<u8>()?;
            let object = (mode != crate::commit::GITLINK_MODE)
                .then(|| Oid::from_str(oid))
                .transpose()?;
            objects.push((stage, object));
        }
        Ok(objects)
    }

    fn operation_oid(&self, path: &str) -> Result<Option<Oid>> {
        match read_file_bounded(&self.git_directory.join(path), MAX_OID_BYTES) {
            Ok(head) => Ok(Some(Oid::from_str(head.trim())?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading {path}")),
        }
    }

    async fn check_sequencer_continue(&self) -> Result<()> {
        // Without a marker Git assumes the user committed the current step manually.
        // If HEAD hasn't advanced, --continue would silently drop the failed step.
        let last_tip = self
            .operation_oid("sequencer/abort-safety")?
            .context("Cannot verify the last completed Git step")?;
        let head = self
            .run_bounded(&["rev-parse", "HEAD"])
            .await?
            .trim()
            .parse::<Oid>()?;
        anyhow::ensure!(
            head != last_tip,
            "Git could not apply the next commit. Abort, or Skip to drop it."
        );
        Ok(())
    }

    pub(super) async fn cached_diff_has_changes(&self, filters: &[&str]) -> Result<bool> {
        let status = self
            .build_command(&["diff", "--cached", "--quiet"])
            .args(filters)
            .arg("--")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        match status.code() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => bail!("git diff --cached --quiet failed: {status}"),
        }
    }

    pub(super) async fn run_operation(
        &self,
        mut command: util::command::Command,
        previous_pick: Option<Oid>,
    ) -> Result<OperationOutcome> {
        let Output {
            stdout,
            stderr,
            status,
        } = Self::output_bounded(
            command.env("GIT_EDITOR", "true").kill_on_drop(false),
            MAX_RANGE_DIFF_BYTES,
            MAX_DIAGNOSTIC_BYTES,
        )
        .await?;
        let active = operation_in_progress(&self.git_directory)?;
        if status.success() {
            return Ok(if active.is_some() {
                OperationOutcome::Stopped
            } else {
                OperationOutcome::Completed
            });
        }
        // A failed commit hook can leave the same markers as a conflict.
        if status.code() == Some(1)
            && active.is_some()
            // Retrying the same empty pick needs Git's guidance, not another stop.
            && (previous_pick.is_none() || previous_pick != self.operation_oid("CHERRY_PICK_HEAD")?)
        {
            if self.cached_diff_has_changes(&["--diff-filter=U"]).await? {
                return Ok(OperationOutcome::Stopped);
            }
            // Git also pauses on an empty pick, with no unmerged index entries.
            if active == Some(GitOperation::CherryPick)
                && !self.cached_diff_has_changes(&[]).await?
            {
                return Ok(OperationOutcome::Stopped);
            }
        }
        Err(GitBinaryCommandError {
            stdout: decode_git_output(stdout),
            stderr: decode_git_output(stderr),
            status,
        }
        .into())
    }
}

async fn load_range_files(
    git: &GitBinary,
    output: &[u8],
    mut budget: BlobBudget,
) -> Result<CommitDiff> {
    let mut files = Vec::new();
    let mut batch = None;
    let mut info_line = String::new();
    let raw_diff = String::from_utf8_lossy(output);
    for change in parse_git_diff_raw(&raw_diff) {
        let change = change?;
        let Some(path) = RelPath::from_unix_str(change.path).log_err() else {
            continue;
        };
        let file = files.push_mut(CommitFile {
            path: RepoPath(Arc::from(path)),
            old_content: None,
            new_content: None,
            is_binary: false,
        });
        let mut blobs = SmallVec::<[_; 2]>::new();
        for (object, content) in [
            (change.new_object, &mut file.new_content),
            (change.old_object, &mut file.old_content),
        ] {
            let Some(object) = object else { continue };
            match object.kind {
                CommitDiffObjectKind::Gitlink => {
                    *content = Some(format!("Subproject commit {}\n", object.oid).into_bytes());
                }
                CommitDiffObjectKind::Blob => blobs.push((object.oid, content)),
            }
        }

        if blobs.is_empty() {
            continue;
        }
        let (_, stdin, stdout) = match &mut batch {
            Some(batch) => batch,
            None => {
                let mut child = git
                    .build_command(&["cat-file", "--batch=%(objectsize)"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .context("starting git cat-file process")?;
                let stdin = child.stdin.take().context("git cat-file has no stdin")?;
                let stdout = child.stdout.take().context("git cat-file has no stdout")?;
                batch.insert((
                    child,
                    BufWriter::with_capacity(512, stdin),
                    BufReader::new(stdout),
                ))
            }
        };
        for (oid, _) in &blobs {
            stdin.write_all(oid.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
        }
        stdin.flush().await?;
        for (_, content) in blobs {
            info_line.clear();
            stdout.read_line(&mut info_line).await?;
            let len = info_line
                .trim_end()
                .parse()
                .with_context(|| format!("invalid object size output from cat-file {info_line}"))?;
            anyhow::ensure!(
                budget.charge(len),
                RangeDiffTooLarge {
                    total_bytes: budget.total_bytes,
                    limit_bytes: budget.limit_bytes,
                }
            );
            let mut bytes = vec![0; len];
            stdout.read_exact(&mut bytes).await?;
            stdout.read_exact(&mut [0]).await?;
            file.is_binary |=
                is_binary_content(&bytes) || decode_byte_header(&bytes).1 == ByteContent::Binary;
            *content = Some(bytes);
        }
    }
    if let Some((mut child, stdin, stdout)) = batch {
        drop(stdin);
        drop(stdout);
        let status = child.status().await?;
        anyhow::ensure!(status.success(), "git cat-file failed: {status}");
    }
    Ok(CommitDiff {
        files,
        is_shallow_boundary: false,
    })
}
