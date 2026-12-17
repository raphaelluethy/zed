use super::*;
use crate::commit::GITLINK_MODE;
use util::paths::PathExt as _;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoHead {
    /// The full branch ref, or `HEAD` for a detached checkout.
    pub reference: String,
    pub oid: Oid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreMode {
    Soft,
    Mixed,
    Hard,
}

pub trait ForkUndo {
    fn start_discard_session(&self) -> BoxFuture<'_, Result<Option<std::fs::File>>>;

    fn backup_discard(&self, paths: DiscardPaths) -> BoxFuture<'_, Result<DiscardBackup>>;

    fn restore_discard(&self, backup: Arc<DiscardBackup>) -> BoxFuture<'_, Result<()>>;

    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>>;

    fn check_undo_tree(
        &self,
        after: Oid,
        before: Oid,
        mode: RestoreMode,
    ) -> BoxFuture<'_, Result<()>>;

    fn compare_and_swap_ref(
        &self,
        reference: &str,
        target: Oid,
        expected: Oid,
    ) -> BoxFuture<'_, Result<()>>;

    fn sync_after_undo(
        &self,
        after: Oid,
        before: Oid,
        mode: RestoreMode,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;
}

impl ForkUndo for RealGitRepository {
    fn start_discard_session(&self) -> BoxFuture<'_, Result<Option<std::fs::File>>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move { git?.start_discard_session().await })
            .boxed()
    }

    fn backup_discard(&self, paths: DiscardPaths) -> BoxFuture<'_, Result<DiscardBackup>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move { DiscardBackup::create(git?, paths).await })
            .boxed()
    }

    fn restore_discard(&self, backup: Arc<DiscardBackup>) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move { backup.restore(git?).await })
            .boxed()
    }

    fn undo_head(&self) -> BoxFuture<'_, Result<UndoHead>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move { git?.undo_head().await })
            .boxed()
    }

    fn check_undo_tree(
        &self,
        after: Oid,
        before: Oid,
        mode: RestoreMode,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let git = git?;
                match mode {
                    RestoreMode::Soft => (),
                    RestoreMode::Mixed => {
                        let after = after.to_string();
                        ensure_revision_is_not_an_option(&after)?;
                        anyhow::ensure!(
                            !git.cached_diff_has_changes(&["--ignore-submodules=none", &after])
                                .await?,
                            "Cannot undo: the index has staged changes"
                        );
                    }
                    RestoreMode::Hard => {
                        // Avoid collecting the entire status.
                        let mut child = git
                            .build_command(&[
                                "status",
                                "--porcelain",
                                "-uno",
                                "--ignore-submodules=none",
                            ])
                            .stdout(Stdio::piped())
                            .stderr(Stdio::null())
                            .kill_on_drop(true)
                            .spawn()?;
                        let mut stdout = child.stdout.take().context("git status has no stdout")?;
                        anyhow::ensure!(
                            stdout.read(&mut [0]).await? == 0,
                            "Cannot undo: commit or stash your changes first"
                        );
                        anyhow::ensure!(
                            child.status().await?.success(),
                            "Cannot undo: git status failed"
                        );
                        git.check_undo_additions(&after.to_string(), &before.to_string())
                            .await?;
                    }
                }
                Ok(())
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
                git?.run_mutation_bounded(&[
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

    fn sync_after_undo(
        &self,
        after: Oid,
        before: Oid,
        mode: RestoreMode,
        environment: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git = self.git_binary_in_worktree();
        self.executor
            .spawn(async move {
                let flag = match mode {
                    RestoreMode::Soft => return Ok(()),
                    RestoreMode::Mixed => "-i",
                    RestoreMode::Hard => "-u",
                };
                // A second `reset` would move the ref unconditionally and could
                // overwrite edits made between the clean check and update-ref.
                let after = after.to_string();
                let before = before.to_string();
                ensure_revision_is_not_an_option(&after)?;
                ensure_revision_is_not_an_option(&before)?;
                let git = git?.envs(Arc::unwrap_or_clone(environment));
                if mode == RestoreMode::Hard {
                    // A ref transaction hook can create a collision after the preflight.
                    git.check_undo_additions(&after, &before).await?;
                }
                git.run_mutation_bounded(&["read-tree", "-m", flag, &after, &before])
                    .await?;
                Ok(())
            })
            .boxed()
    }
}

impl GitBinary {
    pub(super) async fn undo_head(&self) -> Result<UndoHead> {
        // `branches` loads metadata for every local and remote branch.
        let output = self
            .run_bounded(&["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])
            .await?;
        let (sha, reference) = output
            .trim_end_matches(['\r', '\n'])
            .split_once('\n')
            .context("Cannot identify HEAD")?;
        anyhow::ensure!(
            reference == "HEAD" || reference.starts_with("refs/heads/"),
            "Unexpected HEAD: {reference}"
        );
        Ok(UndoHead {
            reference: reference.into(),
            oid: sha.parse()?,
        })
    }

    async fn check_undo_additions(&self, after: &str, before: &str) -> Result<()> {
        // read-tree protects ordinary untracked files but silently replaces ignored files.
        let mut child = self
            .build_command(&[
                "diff-tree",
                "-r",
                "--name-only",
                "-z",
                "--no-renames",
                "--ignore-submodules=none",
                "--diff-filter=AT",
                after,
                before,
                "--",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("git diff has no stdout")?);
        let mut bytes = Vec::new();
        while stdout.read_until(0, &mut bytes).await? != 0 {
            let path = <&Path>::try_from_bytes(
                bytes
                    .strip_suffix(&[0])
                    .context("Incomplete git diff path")?,
            )?;
            self.check_undo_path(path, after, before).await?;
            bytes.clear();
        }
        anyhow::ensure!(
            child.status().await?.success(),
            "Cannot list paths to restore"
        );
        Ok(())
    }

    async fn check_undo_path(&self, path: &Path, after: &str, before: &str) -> Result<()> {
        let mut relative = PathBuf::new();
        for component in path {
            relative.push(component);
            let absolute = self.working_directory.join(&relative);
            let metadata = match std::fs::symlink_metadata(&absolute) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    return Err(error).with_context(|| format!("Checking {}", relative.display()));
                }
            };
            if metadata.is_dir() && relative != path {
                if absolute.join(".git").try_exists()? {
                    anyhow::ensure!(
                        self.undo_path_mode(after, &relative).await? != GITLINK_MODE,
                        "Undo would overwrite {}",
                        relative.display()
                    );
                }
                continue;
            }

            // A tracked file may become a directory or change type. Never follow
            // an untracked symlink to inspect the rest of the path.
            let mode = self.undo_path_mode(after, &relative).await?;
            let safe = match mode.as_str() {
                "100644" | "100755" => metadata.is_file(),
                "120000" => metadata.is_symlink(),
                "040000" if metadata.is_dir() => {
                    // ls-files skips gitlinks, but read-tree can remove their entire contents.
                    !self.has_nested_gitlinks(after, &relative).await?
                        && !self.has_ignored_files(&relative).await?
                }
                "" if metadata.is_dir() => {
                    self.undo_path_mode(before, &relative).await? == GITLINK_MODE
                        && std::fs::read_dir(absolute)?.next().transpose()?.is_none()
                }
                _ => false,
            };
            anyhow::ensure!(safe, "Undo would overwrite {}", relative.display());
            break;
        }
        Ok(())
    }

    async fn undo_path_mode(&self, revision: &str, path: &Path) -> Result<String> {
        let output = Self::output_bounded(
            self.build_command(&["--literal-pathspecs", "ls-tree", "-z", revision, "--"])
                .arg(path)
                .kill_on_drop(true),
            path.as_os_str().len() as u64 + 96,
            fork_operations::MAX_DIAGNOSTIC_BYTES,
        )
        .await?;
        anyhow::ensure!(output.status.success(), "Cannot inspect {}", path.display());
        Ok(String::from_utf8_lossy(&output.stdout)
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned())
    }

    async fn has_nested_gitlinks(&self, revision: &str, path: &Path) -> Result<bool> {
        let mut child = self
            .build_command(&["--literal-pathspecs", "ls-tree", "-r", "-z", revision, "--"])
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("git ls-tree has no stdout")?);
        let mut entry = Vec::new();
        while stdout.read_until(0, &mut entry).await? != 0 {
            if entry.split(|byte| *byte == b' ').next() == Some(GITLINK_MODE.as_bytes()) {
                return Ok(true);
            }
            entry.clear();
        }
        anyhow::ensure!(
            child.status().await?.success(),
            "Cannot check submodules in {}",
            path.display()
        );
        Ok(false)
    }

    async fn has_ignored_files(&self, path: &Path) -> Result<bool> {
        let mut child = self
            .build_command(&[
                "--literal-pathspecs",
                "ls-files",
                "-z",
                "-o",
                "-i",
                "--exclude-standard",
                "--",
            ])
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = child.stdout.take().context("git ls-files has no stdout")?;
        if stdout.read(&mut [0]).await? != 0 {
            return Ok(true);
        }
        anyhow::ensure!(
            child.status().await?.success(),
            "Cannot check ignored files in {}",
            path.display()
        );
        Ok(false)
    }
}
