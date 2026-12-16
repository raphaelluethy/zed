use super::*;

const MAX_RANGE_DIFF_BYTES: u64 = 256 * 1024 * 1024;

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

fn operation_in_progress(git_dir: &Path) -> Result<Option<GitOperation>> {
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
            // `git am` shares rebase-apply but sets its own marker.
            if metadata.is_dir()
                && !(entry == crate::REBASE_APPLY_DIR && path.join("applying").try_exists()?)
            {
                return Ok(Some(operation));
            }
        } else if metadata.is_file() {
            return Ok(Some(operation));
        }
    }
    Ok(None)
}

#[derive(Debug, Error)]
#[error("Range too large to compare: at least {total_bytes} bytes (limit: {limit_bytes} bytes)")]
pub struct RangeDiffTooLarge {
    /// The running total through the first blob that would exceed the limit.
    pub total_bytes: u64,
    pub limit_bytes: u64,
}

struct RangeDiffBudget {
    total_bytes: u64,
    limit_bytes: u64,
}

impl RangeDiffBudget {
    fn charge(&mut self, bytes: usize) -> Result<()> {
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
    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>>;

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
    fn resume_operation(
        &self,
        flag: &'static str,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?;
                let operation = operation_in_progress(&git.git_directory)?
                    .context("No Git operation in progress")?;
                anyhow::ensure!(
                    flag != "--skip" || operation != GitOperation::Merge,
                    "Cannot skip a merge"
                );
                // A failed abort leaves the original conflict in place. It is
                // never a new stop, so propagate the command failure directly.
                if flag == "--abort" {
                    git.envs(Arc::unwrap_or_clone(environment))
                        .run(&[operation.command(), flag])
                        .await?;
                    return Ok(OperationOutcome::Completed);
                }
                let command = git.build_command(&[operation.command(), flag]);
                git.run_operation(command, &environment).await
            })
            .boxed()
    }

    fn start_operation(
        &self,
        operation: GitOperation,
        revisions: Vec<String>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?;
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
                let mut command = git.build_command(&[operation.command(), "--no-edit"]);
                command.args(revisions);
                git.run_operation(command, &environment).await
            })
            .boxed()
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
            load_range_files(&git, &output.stdout, budget).await
        })
    }
}

impl GitBinary {
    async fn run_operation(
        &self,
        mut command: util::command::Command,
        environment: &HashMap<String, String>,
    ) -> Result<OperationOutcome> {
        let output = command
            .envs(environment.iter())
            .env("GIT_EDITOR", "true")
            .output()
            .await?;
        let active = operation_in_progress(&self.git_directory)?;
        if output.status.success() {
            return Ok(if active.is_some() {
                OperationOutcome::Stopped
            } else {
                OperationOutcome::Completed
            });
        }
        // A failed commit hook can leave the same markers as a conflict.
        if output.status.code() == Some(1) && active.is_some() {
            let unmerged = self
                .build_command(&["diff", "--cached", "--quiet", "--diff-filter=U", "--"])
                .envs(environment.iter())
                .status()
                .await?;
            if unmerged.code() == Some(1) {
                return Ok(OperationOutcome::Stopped);
            }
            // Git also pauses on an empty pick, with no unmerged index entries.
            if active == Some(GitOperation::CherryPick)
                && self
                    .build_command(&["diff", "--cached", "--quiet", "--"])
                    .envs(environment.iter())
                    .status()
                    .await?
                    .success()
            {
                return Ok(OperationOutcome::Stopped);
            }
        }
        Err(GitBinaryCommandError {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: output.status,
        }
        .into())
    }
}

async fn load_range_files(
    git: &GitBinary,
    output: &[u8],
    mut budget: RangeDiffBudget,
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
            budget.charge(len)?;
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
