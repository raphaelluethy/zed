use super::fork_operations::{decode_git_output, operation_in_progress, read_diagnostic};
use super::*;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;

const MAX_REBASE_PLAN_COMMITS: usize = 10_000;
const MAX_REBASE_PLAN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REWORD_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_REWORD_BYTES: usize = 8 * 1024 * 1024;
const STALE_REBASE_PLAN: &str = "Rebase plan is stale; reload it before rebasing";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RebasePlanTooLarge {
    #[error("Rebase plan exceeds {limit} commits. Choose a smaller range.")]
    CommitCount { limit: usize },
    #[error("Rebase plan exceeds {limit} bytes. Choose a smaller range.")]
    Bytes { limit: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebasePlan {
    pub upstream: String,
    pub upstream_oid: Oid,
    pub head: Oid,
    /// The full branch ref, or `HEAD` when detached.
    pub head_ref: String,
    /// A graph preview may replay a different branch without checking it out first.
    pub checkout: Option<UndoHead>,
    /// Oldest first, including merges so callers can warn before editing.
    pub commits: Arc<[RebaseCommit]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebaseCommit {
    pub sha: Oid,
    pub subject: SharedString,
    pub is_merge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword(String),
    RewordSubject(String),
    Edit,
    Squash,
    Fixup,
    Drop,
}

fn reword_too_large(sha: Oid) -> anyhow::Error {
    anyhow::anyhow!("Reword message for {sha} exceeds {MAX_REWORD_MESSAGE_BYTES} bytes")
}

fn validate_reword_size(sha: Oid, bytes: usize, total: &mut usize) -> Result<()> {
    anyhow::ensure!(bytes <= MAX_REWORD_MESSAGE_BYTES, reword_too_large(sha));
    *total += bytes;
    anyhow::ensure!(
        *total <= MAX_TOTAL_REWORD_BYTES,
        "Combined reword messages exceed {MAX_TOTAL_REWORD_BYTES} bytes at {sha}"
    );
    Ok(())
}

impl RebasePlan {
    pub fn validate_actions(&self, actions: &[(Oid, RebaseAction)]) -> Result<()> {
        anyhow::ensure!(!actions.is_empty(), "Empty rebase plan");
        anyhow::ensure!(
            !self.commits.iter().any(|commit| commit.is_merge),
            "Interactive rebase would flatten merge commits"
        );
        let mut remaining: HashSet<_> = self.commits.iter().map(|commit| commit.sha).collect();
        let mut has_previous = false;
        let mut total_bytes = 0;
        for (sha, action) in actions {
            anyhow::ensure!(
                remaining.remove(sha),
                "Unknown or repeated rebase commit {sha}"
            );
            match action {
                RebaseAction::Drop => continue,
                RebaseAction::Squash | RebaseAction::Fixup => {
                    anyhow::ensure!(
                        has_previous,
                        "Cannot squash or fix up without a previous commit"
                    );
                }
                RebaseAction::Reword(message) | RebaseAction::RewordSubject(message) => {
                    validate_reword_size(*sha, message.len(), &mut total_bytes)?;
                    anyhow::ensure!(
                        !message.trim().is_empty() && !message.contains('\0'),
                        "Invalid reword message for {sha}"
                    );
                }
                RebaseAction::Pick | RebaseAction::Edit => {}
            }
            has_previous = true;
        }
        anyhow::ensure!(
            remaining.is_empty(),
            "Missing rebase commits; use Drop to remove them"
        );
        Ok(())
    }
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

    fn graph_rebase_plan(
        &self,
        target: Oid,
        dragged: Oid,
        branch: Option<String>,
    ) -> BoxFuture<'_, Result<RebasePlan>>;

    fn rebase_previewed(
        &self,
        plan: RebasePlan,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    /// `actions` lists every commit from `plan` once, in the desired replay order.
    fn rebase_interactive(
        &self,
        plan: RebasePlan,
        actions: Vec<(Oid, RebaseAction)>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;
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
            .spawn(async move {
                git?.rebase_plan_with_limits(
                    upstream,
                    None,
                    MAX_REBASE_PLAN_COMMITS,
                    MAX_REBASE_PLAN_BYTES,
                )
                .await
            })
            .boxed()
    }

    fn graph_rebase_plan(
        &self,
        target: Oid,
        dragged: Oid,
        branch: Option<String>,
    ) -> BoxFuture<'_, Result<RebasePlan>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?;
                let checkout = git.undo_head().await?;
                anyhow::ensure!(
                    branch.is_none() || checkout.reference != "HEAD",
                    "Check out a branch before rebasing another branch"
                );
                let source = branch.as_deref().unwrap_or(&checkout.reference);
                let mut plan = git
                    .rebase_plan_with_limits(
                        target.to_string(),
                        Some(source),
                        MAX_REBASE_PLAN_COMMITS,
                        MAX_REBASE_PLAN_BYTES,
                    )
                    .await?;
                if branch.is_some() {
                    anyhow::ensure!(dragged == plan.head, STALE_REBASE_PLAN);
                } else {
                    anyhow::ensure!(
                        git.is_ancestor(dragged, plan.head).await?,
                        "Drag a commit on the current branch"
                    );
                }
                anyhow::ensure!(
                    !git.is_ancestor(target, plan.head).await?,
                    "The branch already contains this commit"
                );
                plan.checkout = Some(checkout);
                Ok(plan)
            })
            .boxed()
    }

    fn rebase_previewed(
        &self,
        plan: RebasePlan,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        let checked = self.executor.spawn(async move {
            git?.check_rebase_plan(&plan).await?;
            Ok::<_, anyhow::Error>(plan)
        });
        async move {
            let plan = checked.await?;
            let source = plan
                .head_ref
                .strip_prefix("refs/heads/")
                .context("Expected a local branch")?;
            anyhow::ensure!(source != "HEAD", "Cannot rebase a branch named HEAD");
            self.rebase_branch(
                plan.upstream_oid.to_string(),
                source.to_owned(),
                environment,
            )
            .await
        }
        .boxed()
    }

    fn rebase_interactive(
        &self,
        plan: RebasePlan,
        mut actions: Vec<(Oid, RebaseAction)>,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?.envs(Arc::unwrap_or_clone(environment));
                plan.validate_actions(&actions)?;
                let mut total_bytes = 0;
                for (sha, action) in &mut actions {
                    if let RebaseAction::RewordSubject(subject) = action {
                        let revision = sha.to_string();
                        ensure_revision_is_not_an_option(&revision)?;
                        let output = git
                            .read_rev_list(
                                &[
                                    "--max-count=1",
                                    "--format=%b%x00",
                                    "--encoding=UTF-8",
                                    &revision,
                                    "--",
                                ],
                                MAX_REWORD_MESSAGE_BYTES as u64,
                            )
                            .await
                            .map_err(|error| match error.downcast_ref::<RebasePlanTooLarge>() {
                                Some(RebasePlanTooLarge::Bytes { .. }) => reword_too_large(*sha),
                                _ => error
                                    .context(format!("Cannot read the body of {sha} for reword")),
                            })?;
                        let body = output
                            .strip_suffix(b"\0\n")
                            .context("Missing commit body")?;
                        subject.push('\n');
                        if !body.is_empty() {
                            subject.push('\n');
                            subject.push_str(std::str::from_utf8(body).with_context(|| {
                                format!("Commit body of {sha} is not valid UTF-8")
                            })?);
                        }
                        *action = RebaseAction::Reword(std::mem::take(subject));
                    }
                    if let RebaseAction::Reword(message) = action {
                        validate_reword_size(*sha, message.len(), &mut total_bytes)?;
                    }
                }
                let merge_state = git.git_directory.join(crate::REBASE_MERGE_DIR);
                let apply_state = git.git_directory.join(crate::REBASE_APPLY_DIR);
                anyhow::ensure!(
                    !merge_state.try_exists()?
                        && !apply_state.try_exists()?
                        && operation_in_progress(&git.git_directory)?.is_none(),
                    "Another Git operation is in progress"
                );
                git.check_rebase_plan(&plan).await?;
                let upstream = plan.upstream_oid.to_string();
                ensure_revision_is_not_an_option(&upstream)?;

                git.clear_rebase_files()?;
                let directory = git.git_directory.join("zed-rebase");
                let builder = &mut fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
                if let Err(error) = builder.create(&directory)
                    && (error.kind() != ErrorKind::AlreadyExists
                        || !fs::symlink_metadata(&directory)?.is_dir())
                {
                    return Err(error.into());
                }
                let _cleanup = util::defer(|| git.cleanup_finished_rebase());
                let run = Uuid::new_v4();
                let directory = directory.join(run.to_string());
                builder.create(&directory)?;
                let todo = write_todo(&directory, run, actions)?;
                // Keep Git's original todo in sync with rev-list regardless of user settings.
                let mut command = git.build_command_with_config(
                    &[
                        ("rebase.missingCommitsCheck", "error"),
                        ("rebase.autoSquash", "false"),
                        ("rebase.updateRefs", "false"),
                        ("rebase.rebaseMerges", "false"),
                        // Otherwise Continue silently drops a failed amend.
                        ("rebase.rescheduleFailedExec", "true"),
                    ],
                    &[
                        "rebase",
                        "--interactive",
                        "--no-fork-point",
                        "--reapply-cherry-picks",
                        "--empty=drop",
                        &upstream,
                    ],
                );
                if plan.checkout.is_some() {
                    let source = plan
                        .head_ref
                        .strip_prefix("refs/heads/")
                        .context("Expected a local branch")?;
                    ensure_revision_is_not_an_option(source)?;
                    command.arg(source);
                }
                command.env("ZED_REBASE_TODO", &todo).env(
                    "GIT_SEQUENCE_EDITOR",
                    r#": > "$ZED_REBASE_TODO.started" && cp -- "$ZED_REBASE_TODO""#,
                );
                let result = git.run_operation(command, None).await;
                // Continue and Skip can accept a rejected todo without missingCommitsCheck.
                // Only roll back if our editor ran and Git hasn't replayed a step.
                if result.is_err()
                    && todo.with_added_extension("started").try_exists()?
                    && merge_state.try_exists()?
                    && !merge_state.join("done").try_exists()?
                    && fs::read_to_string(merge_state.join("onto"))
                        .log_err()
                        .is_some_and(|onto| onto.trim_end() == upstream)
                {
                    if let Err(error) = git.abort_operation(GitOperation::Rebase).await {
                        return result.context(format!("Abort failed: {error:#}")).context(
                            "Git rejected the rebase plan and Zed could not abort it. \
                             Abort the rebase before doing anything else. \
                             Using Continue or Skip in Git could drop commits.",
                        );
                    }
                    return result.context(STALE_REBASE_PLAN);
                }
                result
            })
            .boxed()
    }
}

fn write_todo(directory: &Path, run: Uuid, actions: Vec<(Oid, RebaseAction)>) -> Result<PathBuf> {
    let mut todo = String::new();
    for (sha, action) in actions {
        let command = match action {
            RebaseAction::Pick => "pick",
            RebaseAction::Edit => "edit",
            RebaseAction::Squash => "squash",
            RebaseAction::Fixup => "fixup",
            RebaseAction::Drop => "drop",
            RebaseAction::RewordSubject(_) => bail!("Missing reword message for {sha}"),
            RebaseAction::Reword(message) => {
                fs::write(directory.join(sha.to_string()), message)?;
                // Skip and empty picks still run the next exec. Never amend their predecessor.
                writeln!(
                    todo,
                    "exec dir=$(git rev-parse --git-path 'zed-rebase/{run}') && \
                     git rev-parse HEAD > \"$dir/before\""
                )?;
                writeln!(todo, "pick {sha}")?;
                writeln!(
                    todo,
                    "exec dir=$(git rev-parse --git-path 'zed-rebase/{run}') && \
                     read -r before < \"$dir/before\" && head=$(git rev-parse HEAD) && \
                     {{ test \"$before\" = \"$head\" || \
                     git commit --amend --allow-empty --cleanup=verbatim -F \"$dir/{sha}\"; }}"
                )?;
                continue;
            }
        };
        writeln!(todo, "{command} {sha}")?;
    }
    let path = directory.join("todo");
    fs::write(&path, todo)?;
    Ok(path)
}

impl GitBinary {
    pub(super) fn cleanup_finished_rebase(&self) {
        if matches!(
            operation_in_progress(&self.git_directory).log_err(),
            Some(None)
        ) {
            self.clear_rebase_files().log_err();
        }
    }

    pub(super) fn clear_rebase_files(&self) -> Result<()> {
        let directory = self.git_directory.join("zed-rebase");
        match fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(metadata) => {
                anyhow::ensure!(metadata.is_dir(), "Expected a directory at {directory:?}")
            }
        }
        // A rebase finished in a terminal can leave files behind. Only remove our own files.
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry.file_name().to_string_lossy().parse::<Uuid>().is_ok()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        if let Err(error) = fs::remove_dir(directory)
            && error.kind() != ErrorKind::DirectoryNotEmpty
        {
            return Err(error.into());
        }
        Ok(())
    }

    async fn is_ancestor(&self, ancestor: Oid, tip: Oid) -> Result<bool> {
        let ancestor = ancestor.to_string();
        let tip = tip.to_string();
        ensure_revision_is_not_an_option(&ancestor)?;
        ensure_revision_is_not_an_option(&tip)?;
        let status = self
            .build_command(&["merge-base", "--is-ancestor", &ancestor, &tip])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!("Cannot check commit ancestry: {status}"),
        }
    }

    async fn check_rebase_plan(&self, plan: &RebasePlan) -> Result<()> {
        let source = if let Some(checkout) = &plan.checkout {
            self.check_clean_tree("rebasing").await?;
            anyhow::ensure!(self.undo_head().await? == *checkout, STALE_REBASE_PLAN);
            Some(plan.head_ref.as_str())
        } else {
            None
        };
        let (head, upstream_oid, head_ref) = self.rebase_tips(&plan.upstream, source).await?;
        anyhow::ensure!(
            head == plan.head && upstream_oid == plan.upstream_oid && head_ref == plan.head_ref,
            STALE_REBASE_PLAN
        );
        Ok(())
    }

    async fn rebase_tips(
        &self,
        upstream: &str,
        source: Option<&str>,
    ) -> Result<(Oid, Oid, String)> {
        ensure_revision_is_not_an_option(upstream)?;
        if let Some(reference) = source {
            let name = reference
                .strip_prefix("refs/heads/")
                .context("Drag a local branch or check one out first")?;
            anyhow::ensure!(name != "HEAD", "Cannot rebase a branch named HEAD");
            ensure_revision_is_not_an_option(name)?;
            self.run_cancellable(&["check-ref-format", reference])
                .await?;
        }
        let revision = source.unwrap_or("HEAD");
        ensure_revision_is_not_an_option(revision)?;
        // A branch switch or an upstream advance can leave the commit list unchanged.
        let tips = self
            .run_cancellable(&[
                "rev-parse",
                "--revs-only",
                revision,
                &format!("{upstream}^{{commit}}"),
                "--symbolic-full-name",
                revision,
                "--",
            ])
            .await?;
        let mut tips = tips.lines();
        let (Some(head), Some(target), Some(head_ref), None) =
            (tips.next(), tips.next(), tips.next(), tips.next())
        else {
            bail!("Cannot resolve HEAD and upstream {upstream:?} for rebase");
        };
        anyhow::ensure!(
            source.is_none_or(|reference| reference == head_ref),
            STALE_REBASE_PLAN
        );
        Ok((head.parse()?, target.parse()?, head_ref.into()))
    }

    pub(super) async fn rebase_plan_with_limits(
        &self,
        upstream: String,
        source: Option<&str>,
        max_commits: usize,
        max_bytes: u64,
    ) -> Result<RebasePlan> {
        let (head, upstream_oid, head_ref) = self.rebase_tips(&upstream, source).await?;
        let range = format!("{upstream_oid}..{head}");
        ensure_revision_is_not_an_option(&range)?;
        let bytes = self
            .read_rev_list(
                &[
                    "--reverse",
                    "--topo-order",
                    &format!("--max-count={}", max_commits + 1),
                    "--format=%H%x00%P%x00%s%x00",
                    &range,
                    "--",
                ],
                max_bytes,
            )
            .await?;
        let output = decode_git_output(bytes);
        let mut commits = Vec::new();
        for record in output.split_terminator("\0\n") {
            anyhow::ensure!(
                commits.len() < max_commits,
                RebasePlanTooLarge::CommitCount { limit: max_commits }
            );
            let (sha, rest) = record.split_once('\0').context("Missing commit ID")?;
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
            head_ref,
            checkout: None,
            commits: commits.into(),
        })
    }

    async fn read_rev_list(&self, arguments: &[&str], max_bytes: u64) -> Result<Vec<u8>> {
        let mut child = self
            .build_command(&["rev-list", "--no-commit-header"])
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("git rev-list has no stdout")?;
        let stderr = child.stderr.take().context("git rev-list has no stderr")?;
        let read_output = async {
            let mut bytes = Vec::new();
            stdout.take(max_bytes + 1).read_to_end(&mut bytes).await?;
            anyhow::ensure!(
                bytes.len() as u64 <= max_bytes,
                RebasePlanTooLarge::Bytes { limit: max_bytes }
            );
            anyhow::Ok(bytes)
        };
        let (bytes, diagnostic, status) =
            futures::try_join!(read_output, read_diagnostic(stderr), async {
                child.status().await.context("waiting for git rev-list")
            })?;
        anyhow::ensure!(
            status.success(),
            "git rev-list failed ({status}): {}",
            String::from_utf8_lossy(&diagnostic)
        );
        Ok(bytes)
    }
}
