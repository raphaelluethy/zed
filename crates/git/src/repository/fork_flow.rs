use super::*;
use anyhow::ensure;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowKind {
    Feature,
    Release,
    Hotfix,
}

#[derive(Clone)]
pub enum FlowOperation {
    Start(FlowKind, String),
    Finish(FlowKind),
}

#[derive(Clone, Debug)]
pub struct FlowUndo {
    original: UndoHead,
    // Standalone deletes restore the branch without touching HEAD or the working tree.
    current: Option<UndoHead>,
    // An absent old OID means the flow created this branch or annotated tag.
    changes: Vec<(UndoHead, Option<Oid>)>,
    deleted: bool,
    removed_config: Vec<(String, String)>,
    // Undo runs on a clone. Keep the exact prefix left by a failed rollback for the next try.
    restored_config: Arc<AtomicUsize>,
}

impl FlowUndo {
    pub(super) async fn delete_branch(
        repository: &RealGitRepository,
        tip: UndoHead,
    ) -> Result<Self> {
        let git = repository.git_binary_in_worktree()?;
        let (branch, remote) = if let Some(branch) = tip.reference.strip_prefix("refs/heads/") {
            (branch, false)
        } else {
            let branch = tip
                .reference
                .strip_prefix("refs/remotes/")
                .context("Expected a branch ref")?;
            ensure!(!branch.ends_with("/HEAD"), "Cannot delete a remote HEAD");
            (branch, true)
        };
        git.check_flow_branch(branch).await?;
        ensure!(
            git.flow_tip(tip.reference.clone()).await? == tip,
            "Branch {branch} moved"
        );
        let removed_config = if remote {
            Vec::new()
        } else {
            // Like branch -d, prefer a live upstream to HEAD for the merge check.
            let upstream = git
                .run_cancellable(&[
                    "for-each-ref",
                    "--count=1",
                    "--format=%(upstream)",
                    &tip.reference,
                ])
                .await?;
            let upstream = upstream.trim_end_matches(['\r', '\n']);
            let target = if upstream.is_empty() {
                None
            } else {
                repository
                    .revparse_batch(vec![upstream.into()])
                    .await?
                    .pop()
                    .flatten()
            };
            git.run_cancellable(&[
                "merge-base",
                "--is-ancestor",
                "--",
                &tip.oid.to_string(),
                target.as_deref().unwrap_or("HEAD"),
            ])
            .await
            .with_context(|| format!("Cannot delete {branch}: not fully merged"))?;
            let config = git.flow_branch_config(branch).await?;
            // Zed's worktree list can omit the main checkout with --separate-git-dir.
            let worktree = git
                .run_cancellable(&[
                    "for-each-ref",
                    "--format=%(worktreepath)",
                    "--",
                    &tip.reference,
                ])
                .await?;
            ensure!(
                worktree.trim_end_matches(['\r', '\n']).is_empty(),
                "Cannot delete {branch}: checked out in a worktree"
            );
            config
        };
        git.delete_flow_branch(&tip).await?;
        if !removed_config.is_empty()
            && let Err(error) = git.remove_flow_branch_config(branch, &removed_config).await
        {
            repository
                .create_ref(tip.reference.clone(), tip.oid.to_string())
                .await
                .with_context(|| format!("{error:#}. Could not restore {branch} at {}", tip.oid))?;
            return Err(error);
        }
        Ok(Self {
            original: tip,
            current: None,
            changes: Vec::new(),
            deleted: true,
            removed_config,
            restored_config: Default::default(),
        })
    }

    pub(super) async fn restore(
        self,
        repository: &RealGitRepository,
        environment: Arc<HashMap<String, String>>,
    ) -> Result<()> {
        let git = repository
            .git_binary_in_worktree()?
            .envs(Arc::unwrap_or_clone(environment));
        ensure!(
            repository.operation_in_progress().await?.is_none(),
            "Continue or abort the current Git operation before undoing"
        );
        if self.original.reference.starts_with("refs/remotes/") {
            return repository
                .create_ref(self.original.reference, self.original.oid.to_string())
                .await;
        }
        if let Some(current) = &self.current {
            ensure!(
                repository.undo_head().await? == *current,
                "Cannot undo Git Flow: HEAD changed"
            );
            repository
                .check_undo_tree(current.oid, self.original.oid, RestoreMode::Hard)
                .await?;
        }
        let worktrees = repository.worktrees().await?;
        for (expected, _) in &self.changes {
            ensure!(
                git.flow_tip(expected.reference.clone()).await? == *expected,
                "Cannot undo Git Flow: {} moved",
                expected.reference
            );
            let count = worktrees
                .iter()
                .filter(|tree| tree.ref_name.as_deref() == Some(&expected.reference))
                .count();
            ensure!(
                count <= usize::from(Some(expected) == self.current.as_ref()),
                "Cannot undo Git Flow: {} is checked out elsewhere",
                expected.reference
            );
        }
        let reference = &self.original.reference;
        let branch = reference
            .strip_prefix("refs/heads/")
            .context("Expected a local branch")?;
        ensure!(
            !worktrees
                .iter()
                .any(|tree| tree.ref_name.as_deref() == Some(reference)),
            "Cannot undo: {reference} is checked out elsewhere"
        );
        let mut restored = self.restored_config.load(Ordering::Relaxed);
        if restored > 0 {
            ensure!(
                git.flow_tip(reference.clone()).await? == self.original,
                "Cannot retry undo: {reference} moved"
            );
            let config = git.flow_branch_config(branch).await?;
            if config.is_empty() {
                restored = 0;
            } else {
                ensure!(
                    config == self.removed_config[..restored],
                    "Cannot retry undo: {branch} has new configuration"
                );
            }
        } else if self.deleted {
            git.require_available(reference).await?;
            ensure!(
                self.removed_config.is_empty() || git.flow_branch_config(branch).await?.is_empty(),
                "Cannot undo: {branch} has new configuration"
            );
            let create = RefEdit::Create {
                ref_name: reference.clone(),
                commit: self.original.oid.to_string(),
            };
            git.run(&create.into_args())
                .await
                .with_context(|| format!("Cannot recreate {reference}"))?;
        } else {
            ensure!(
                git.flow_tip(reference.clone()).await? == self.original,
                "Cannot undo Git Flow: {reference} moved"
            );
        }

        // Move off the targets first so the transaction never rewrites a checked-out tree.
        let result = async {
            if self.current.is_some() {
                git.switch_flow_branch(&self.original).await?;
                ensure!(
                    repository.undo_head().await? == self.original,
                    "Cannot undo Git Flow: {reference} changed"
                );
            }
            if !self.removed_config.is_empty() {
                // A post-checkout hook may have written settings since preflight.
                ensure!(
                    git.flow_branch_config(branch).await? == self.removed_config[..restored],
                    "Cannot undo: {branch} has new configuration"
                );
                for (key, value) in &self.removed_config[restored..] {
                    git.run(&["config", "--local", "--add", key, value])
                        .await
                        .with_context(|| format!("Cannot restore {key}"))?;
                    restored += 1;
                }
            }
            if self.current.is_some() {
                self.restore_refs(&git).await?;
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = result {
            let rollback = async {
                if let Some(current) = &self.current {
                    let checkout = if repository.undo_head().await? == self.original {
                        git.switch_flow_branch(current).await
                    } else {
                        Ok(())
                    };
                    if repository.undo_head().await? != *current {
                        checkout?;
                        bail!("HEAD changed during undo");
                    }
                    // A post-checkout hook can fail on both switches. Once HEAD is back,
                    // leaving the recreated branch behind would prevent a retry.
                    checkout.log_err();
                }
                if restored > 0 {
                    git.remove_flow_branch_config(branch, &self.removed_config[..restored])
                        .await
                        .with_context(|| {
                            self.restored_config.store(restored, Ordering::Relaxed);
                            let section = format!("branch.{branch}");
                            let section = util::shell::ShellKind::system()
                                .try_quote(&section)
                                .unwrap_or_else(|| "branch.<topic>".into());
                            format!(
                                "Retry Undo after Git releases the config lock. For manual cleanup, verify the restored settings before running `git config --local --remove-section {section}`"
                            )
                        })?;
                }
                self.restored_config.store(0, Ordering::Relaxed);
                if self.deleted {
                    git.delete_flow_branch(&self.original)
                        .await
                        .with_context(|| {
                            let topic = util::shell::ShellKind::system()
                                .try_quote(branch)
                                .unwrap_or_else(|| "<topic>".into());
                            format!(
                                "Verify {branch} still points to {} before running `git branch -D {topic}`",
                                self.original.oid
                            )
                        })?;
                }
                anyhow::Ok(())
            }
            .await;
            rollback.with_context(|| format!("{error:#}. Failed to roll back undo"))?;
            return Err(error);
        }
        Ok(())
    }

    async fn restore_refs(&self, git: &GitBinary) -> Result<()> {
        use std::fmt::Write as _;

        let mut transaction = format!("verify {} {}\n", self.original.reference, self.original.oid);
        for (after, before) in &self.changes {
            match before {
                Some(before) => writeln!(
                    transaction,
                    "update {} {before} {}",
                    after.reference, after.oid
                )?,
                None => writeln!(transaction, "delete {} {}", after.reference, after.oid)?,
            }
        }
        let mut child = git
            .build_command(&[
                "update-ref",
                "--no-deref",
                "--stdin",
                "-m",
                "Zed: undo Git Flow",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("git update-ref has no stdin")?
            .write_all(transaction.as_bytes())
            .await?;
        let output = child.output().await?;
        ensure!(
            output.status.success(),
            "Cannot restore Git Flow refs: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}

impl RealGitRepository {
    pub(super) async fn execute_flow(
        &self,
        operation: FlowOperation,
        environment: Arc<HashMap<String, String>>,
        undo: &mut Option<FlowUndo>,
    ) -> Result<()> {
        let git = self
            .git_binary_in_worktree()?
            .envs(Arc::unwrap_or_clone(environment));
        let config = git.flow_config().await?;
        let master = config
            .get("gitflow.branch.master")
            .context("Git Flow is not initialized: missing gitflow.branch.master")?;
        let develop = config
            .get("gitflow.branch.develop")
            .context("Git Flow is not initialized: missing gitflow.branch.develop")?;
        ensure!(
            master != develop,
            "Git Flow needs distinct production and development branches"
        );
        let kind = match operation {
            FlowOperation::Start(kind, _) | FlowOperation::Finish(kind) => kind,
        };
        let (key, default) = match kind {
            FlowKind::Feature => ("gitflow.prefix.feature", "feature/"),
            FlowKind::Release => ("gitflow.prefix.release", "release/"),
            FlowKind::Hotfix => ("gitflow.prefix.hotfix", "hotfix/"),
        };
        let prefix = config.get(key).map_or(default, String::as_str);
        ensure!(!prefix.is_empty(), "Configure a nonempty {key} first");
        ensure!(
            self.operation_in_progress().await?.is_none(),
            "Continue or abort the current Git operation first"
        );
        let original = self
            .undo_head()
            .await
            .context("Git Flow requires an existing HEAD")?;
        let source = original
            .reference
            .strip_prefix("refs/heads/")
            .context("Switch to a local branch before running Git Flow")?;
        git.check_flow_branch(source).await?;
        let (branch, name) = match &operation {
            FlowOperation::Start(_, name) => (format!("{prefix}{name}"), name.as_str()),
            FlowOperation::Finish(_) => (
                source.to_owned(),
                source
                    .strip_prefix(prefix)
                    .with_context(|| format!("Switch to a {prefix} branch first"))?,
            ),
        };
        ensure!(!name.is_empty(), "Enter a Git Flow name");
        ensure_revision_is_not_an_option(name)?;
        ensure!(
            branch != *master && branch != *develop,
            "Cannot use a Git Flow base branch as a topic branch"
        );
        git.check_flow_branch(master).await?;
        git.check_flow_branch(develop).await?;
        let master = git.flow_tip(format!("refs/heads/{master}")).await?;
        let develop = git.flow_tip(format!("refs/heads/{develop}")).await?;
        let mut tag = None;
        if kind != FlowKind::Feature {
            let version = config
                .get("gitflow.prefix.versiontag")
                .map_or("", String::as_str);
            let tag_name = format!("{version}{name}");
            ensure_revision_is_not_an_option(&tag_name)?;
            let reference = format!("refs/tags/{tag_name}");
            git.run(&["check-ref-format", &reference])
                .await
                .with_context(|| format!("Invalid tag name: {tag_name}"))?;
            git.require_available(&reference).await?;
            tag = Some(tag_name);
        }
        git.check_clean_tree("running Git Flow").await?;
        if matches!(operation, FlowOperation::Start(..)) {
            git.check_flow_branch(&branch).await?;
            let reference = format!("refs/heads/{branch}");
            git.require_available(&reference).await?;
            let base = if kind == FlowKind::Hotfix {
                master
            } else {
                develop
            };
            // create_branch and change_branch allow Git to overwrite ignored files.
            let result = git
                .run(&[
                    "switch",
                    "--no-overwrite-ignore",
                    "-c",
                    &branch,
                    &base.oid.to_string(),
                ])
                .await
                .with_context(|| format!("Could not start {branch}"));
            let current = UndoHead {
                reference,
                oid: base.oid,
            };
            // A post-checkout hook can fail after Git has switched branches.
            if result.is_err() && self.undo_head().await? != current {
                return result.map(|_| ());
            }
            *undo = Some(FlowUndo {
                original,
                changes: vec![(current.clone(), None)],
                current: Some(current),
                deleted: false,
                removed_config: Vec::new(),
                restored_config: Default::default(),
            });
            return result.map(|_| ());
        }

        let targets = if kind == FlowKind::Feature {
            vec![develop]
        } else {
            vec![master, develop]
        };
        self.finish_flow(&git, original, targets, tag, undo).await
    }

    async fn finish_flow(
        &self,
        git: &GitBinary,
        original: UndoHead,
        targets: Vec<UndoHead>,
        mut tag: Option<String>,
        undo: &mut Option<FlowUndo>,
    ) -> Result<()> {
        let source = original
            .reference
            .strip_prefix("refs/heads/")
            .context("Expected a local branch")?;
        git.run(&["var", "GIT_COMMITTER_IDENT"])
            .await
            .context("Configure a Git committer before finishing a branch")?;
        git.run(&["var", "GIT_AUTHOR_IDENT"])
            .await
            .context("Configure a Git author before finishing a branch")?;
        let branch_config = git.flow_branch_config(source).await?;
        let worktrees = self.worktrees().await?;
        ensure!(
            worktrees
                .iter()
                .filter(|tree| tree.ref_name.as_deref() == Some(&original.reference))
                .count()
                == 1,
            "Cannot delete {source}: checked out elsewhere"
        );
        for target in &targets {
            ensure!(
                !worktrees
                    .iter()
                    .any(|tree| tree.ref_name.as_deref() == Some(&target.reference)),
                "{} is checked out in another worktree",
                target.reference
            );
            git.check_flow_merge(target, &original).await?;
        }
        ensure!(
            self.undo_head().await? == original,
            "HEAD changed during Git Flow checks"
        );
        for target in targets {
            let destination = target
                .reference
                .strip_prefix("refs/heads/")
                .context("Expected a local branch")?;
            let checkout = git.switch_flow_branch(&target).await;
            if self.undo_head().await? != target {
                checkout?;
                bail!("{destination} changed during Git Flow");
            }
            let record = undo.get_or_insert_with(|| FlowUndo {
                original: original.clone(),
                current: Some(target.clone()),
                changes: Vec::new(),
                deleted: false,
                removed_config: Vec::new(),
                restored_config: Default::default(),
            });
            record.current = Some(target.clone());
            checkout?;
            let command = git.build_command(&[
                "merge",
                "--no-edit",
                "--no-ff",
                "--commit",
                "--no-overwrite-ignore",
                "-m",
                &format!("Merge branch '{source}' into {destination}"),
                "--",
                &original.oid.to_string(),
            ]);
            let outcome = git
                .run_operation(command, None)
                .await
                .with_context(|| format!("Could not merge {source} into {destination}"))?;
            ensure!(
                outcome == OperationOutcome::Completed,
                "Merge into {destination} stopped. Abort the merge, then undo the finish"
            );
            let merged = self.undo_head().await?;
            ensure!(
                merged.reference == target.reference,
                "Checked-out branch changed during merge"
            );
            // Never record someone else's intervening commit as ours to undo.
            if merged.oid != target.oid {
                let parents = git
                    .run(&["show", "-s", "--format=%P", &merged.oid.to_string(), "--"])
                    .await?;
                ensure!(
                    parents == format!("{} {}", target.oid, original.oid),
                    "{destination} moved during merge"
                );
            }
            record.current = Some(merged.clone());
            record.changes.push((merged.clone(), Some(target.oid)));
            if let Some(tag) = tag.take() {
                git.run(&[
                    "tag",
                    "-a",
                    "-m",
                    &format!("Release {tag}"),
                    "--",
                    &tag,
                    &merged.oid.to_string(),
                ])
                .await
                .with_context(|| format!("Could not create tag {tag}"))?;
                let reference = format!("refs/tags/{tag}");
                match git.flow_tip(reference.clone()).await {
                    Ok(tagged) => record.changes.push((tagged, None)),
                    Err(error) => {
                        // `git tag -a` doesn't print the new object ID. Try an exact
                        // lookup for undo, but still stop at the failed read.
                        let oid = git
                            .run(&["rev-parse", "--verify", &format!("{reference}^{{tag}}")])
                            .await
                            .with_context(|| {
                                format!("Tag {tag} created but unavailable for undo: {error:#}")
                            })?
                            .parse()?;
                        record.changes.push((UndoHead { reference, oid }, None));
                        return Err(error).with_context(|| format!("Could not read tag {tag}"));
                    }
                }
            }
        }
        // `branch -d` checks the upstream instead of the merges we just made.
        // `update-ref` checks the tip atomically, but doesn't check worktrees.
        ensure!(
            !self
                .worktrees()
                .await?
                .iter()
                .any(|tree| tree.ref_name.as_deref() == Some(&original.reference)),
            "Cannot delete {source}: checked out elsewhere"
        );
        git.delete_flow_branch(&original)
            .await
            .with_context(|| format!("Could not delete branch {source}"))?;
        let record = undo.as_mut().context("Missing Git Flow targets")?;
        record.deleted = true;
        git.remove_flow_branch_config(source, &branch_config)
            .await?;
        record.removed_config = branch_config;
        Ok(())
    }
}

impl GitBinary {
    async fn flow_branch_config(&self, branch: &str) -> Result<Vec<(String, String)>> {
        // Git uses POSIX ERE, where escaping ordinary characters like '-' is undefined.
        let mut pattern = String::from(r"^branch\.");
        for character in branch.chars() {
            if r"\.^$|?*+()[{".contains(character) {
                pattern.push('\\');
            }
            pattern.push(character);
        }
        pattern.push_str(r"\.[^.]+$");
        let config = self
            .read_flow_config(
                &["config", "--local", "--null", "--get-regexp", &pattern],
                branch,
            )
            .await?;
        Ok(config
            .split_terminator('\0')
            .map(|entry| {
                // A valueless boolean has no separator, unlike an empty string.
                let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
                (key.to_owned(), value.to_owned())
            })
            .collect())
    }

    async fn read_flow_config(&self, arguments: &[&str], name: &str) -> Result<String> {
        const MAX_BYTES: u64 = 64 * 1024;
        let mut child = self
            .build_command(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("git config has no stdout")?;
        let stderr = child.stderr.take().context("git config has no stderr")?;
        let read_config = async {
            let mut bytes = Vec::new();
            stdout.take(MAX_BYTES + 1).read_to_end(&mut bytes).await?;
            ensure!(
                bytes.len() as u64 <= MAX_BYTES,
                "Configuration for {name} is too large (64 KiB limit)"
            );
            anyhow::Ok(bytes)
        };
        let (bytes, diagnostic, status) = futures::try_join!(
            read_config,
            fork_operations::read_diagnostic(stderr),
            async { child.status().await.context("waiting for git config") }
        )?;
        ensure!(
            status.success() || status.code() == Some(1),
            "Cannot read configuration for {name}: {}",
            String::from_utf8_lossy(&diagnostic)
        );
        String::from_utf8(bytes).with_context(|| format!("Configuration for {name} is not UTF-8"))
    }

    async fn remove_flow_branch_config(
        &self,
        branch: &str,
        expected: &[(String, String)],
    ) -> Result<()> {
        ensure!(
            self.flow_branch_config(branch).await? == expected,
            "Cannot remove configuration for {branch}: it changed during Git Flow"
        );
        let section = format!("branch.{branch}");
        let output = self
            .build_command(&["config", "--local", "--remove-section", &section])
            .env("LC_ALL", "C")
            .output()
            .await?;
        let error = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.success()
                || (output.status.code() == Some(128)
                    && error.lines().next_back()
                        == Some(format!("fatal: no such section: {section}").as_str())),
            "Could not remove configuration for {branch}: {error}"
        );
        Ok(())
    }

    async fn delete_flow_branch(&self, expected: &UndoHead) -> Result<()> {
        self.run(&[
            "update-ref",
            "--no-deref",
            "-d",
            &expected.reference,
            &expected.oid.to_string(),
        ])
        .await?;
        Ok(())
    }

    async fn flow_config(&self) -> Result<HashMap<String, String>> {
        let config = self
            .read_flow_config(
                &["config", "--null", "--get-regexp", r"^gitflow\."],
                "Git Flow",
            )
            .await?;
        ensure!(
            !config.is_empty(),
            "Git Flow is not initialized. Run git flow init first"
        );
        Ok(config
            .split_terminator('\0')
            .filter_map(|entry| entry.split_once('\n'))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect())
    }

    async fn check_flow_branch(&self, branch: &str) -> Result<()> {
        ensure_revision_is_not_an_option(branch)?;
        // --branch expands checkout shorthand such as @{-1}.
        let checked = self
            .run(&["check-ref-format", "--branch", branch])
            .await
            .with_context(|| format!("Invalid branch name: {branch}"))?;
        ensure!(
            checked == branch && branch != "@",
            "Invalid branch name: {branch}"
        );
        Ok(())
    }

    async fn flow_tip(&self, reference: String) -> Result<UndoHead> {
        let output = self
            .run(&[
                "for-each-ref",
                "--count=1",
                "--format=%(refname) %(objectname) %(symref)",
                &reference,
            ])
            .await?;
        let (name, rest) = output
            .split_once(' ')
            .with_context(|| format!("Cannot find {reference}"))?;
        ensure!(name == reference, "Cannot find {reference}");
        let oid = rest
            .strip_suffix(' ')
            .with_context(|| format!("Cannot use symbolic ref {reference}"))?
            .parse()?;
        Ok(UndoHead { reference, oid })
    }

    async fn require_available(&self, reference: &str) -> Result<()> {
        // for-each-ref includes descendants but misses a tag like `v1` blocking `v1/rc`.
        for (index, _) in reference.match_indices('/').skip(2) {
            let parent = &reference[..index];
            let status = self
                .build_command(&["show-ref", "--verify", "--quiet", parent])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await?;
            ensure!(
                status.code() == Some(1),
                "Cannot create {reference}: check {parent}"
            );
        }
        let existing = self
            .run_cancellable(&[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                reference,
            ])
            .await?;
        let existing = existing.trim_end();
        ensure!(
            existing.is_empty(),
            "{reference} conflicts with existing {existing}"
        );
        Ok(())
    }

    async fn switch_flow_branch(&self, target: &UndoHead) -> Result<()> {
        let branch = target
            .reference
            .strip_prefix("refs/heads/")
            .context("Expected a local branch")?;
        self.run(&[
            "switch",
            "--no-guess",
            "--no-overwrite-ignore",
            "--",
            branch,
        ])
        .await
        .with_context(|| format!("Could not switch to {branch}"))?;
        Ok(())
    }

    pub(super) async fn check_clean_tree(&self, operation: &str) -> Result<()> {
        let mut child = self
            .build_command(&[
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--ignore-submodules=none",
            ])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = child.stdout.take().context("git status has no stdout")?;
        ensure!(
            stdout.read(&mut [0]).await? == 0,
            "Commit or stash your changes before {operation}"
        );
        ensure!(child.status().await?.success(), "Cannot check Git status");
        Ok(())
    }

    async fn check_flow_merge(&self, target: &UndoHead, source: &UndoHead) -> Result<()> {
        let output = self
            .build_command(&[
                "merge-tree",
                "--write-tree",
                &target.oid.to_string(),
                &source.oid.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .output()
            .await?;
        let error = String::from_utf8_lossy(&output.stderr);
        // Git before 2.38 cannot preview a two-way merge.
        if (output.status.code() == Some(129)
            && error.contains("unknown option")
            && error.contains("write-tree"))
            || (output.status.code() == Some(128) && error.contains("unknown rev --write-tree"))
        {
            return Ok(());
        }
        ensure!(
            output.status.code() != Some(1),
            "Merge into {} would conflict",
            target.reference
        );
        ensure!(
            output.status.success(),
            "Cannot preview merge into {}: {error}",
            target.reference
        );
        Ok(())
    }
}
