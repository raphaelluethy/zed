use super::*;
use anyhow::ensure;
use std::fs;

#[derive(Default)]
pub struct DiscardPaths {
    pub all: Vec<RepoPath>,
    pub unstaged: Vec<RepoPath>,
    pub added: Vec<RepoPath>,
    pub untracked: Vec<RepoPath>,
}

impl DiscardPaths {
    pub fn iter(&self) -> impl Iterator<Item = &RepoPath> {
        self.all.iter().chain(&self.unstaged).chain(self.trash())
    }

    pub fn trash(&self) -> impl Iterator<Item = &RepoPath> {
        self.added.iter().chain(&self.untracked)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Blob {
    mode: u32,
    oid: Oid,
}

type Files = HashMap<RepoPath, Blob>;

pub struct DiscardBackup {
    git: Arc<GitBinary>,
    reference: String,
    commit: Oid,
    paths: DiscardPaths,
    head: Option<UndoHead>,
    index: Files,
    before: Files,
    after: Option<Files>,
}

impl DiscardBackup {
    pub fn paths(&self) -> &DiscardPaths {
        &self.paths
    }

    pub fn reference(&self) -> &str {
        &self.reference
    }

    pub fn existed(&self, path: &RepoPath) -> bool {
        self.before.contains_key(path)
    }

    pub(super) async fn create(mut git: GitBinary, paths: DiscardPaths) -> Result<Self> {
        git.envs = checkpoint_author_envs();
        git.envs.insert("GIT_LITERAL_PATHSPECS".into(), "1".into());
        let selected: HashSet<_> = paths.iter().collect();
        ensure!(
            !selected.is_empty() && selected.len() == paths.iter().count(),
            "Expected distinct files to discard"
        );
        let before = git.working_files(&paths, true).await?;
        let mut index = git.discard_entries(&paths, None).await?;
        for path in &paths.untracked {
            ensure!(
                !index.contains_key(path) && before.contains_key(path),
                "Untracked file changed: {path:?}"
            );
        }
        for path in paths.unstaged.iter().chain(&paths.added) {
            ensure!(index.contains_key(path), "Missing staged file: {path:?}");
        }

        let mut head = None;
        let mut parent = None;
        if selected.len() != paths.untracked.len() {
            // stash create can run the repository's clean filters.
            ensure!(
                git.is_trusted,
                "Trust this project before backing up tracked changes"
            );
            let tip = git
                .undo_head()
                .await
                .context("Cannot back up tracked changes without an existing HEAD")?;
            let original = git.discard_entries(&paths, Some("HEAD")).await?;
            for path in &paths.all {
                index.insert(
                    path.clone(),
                    *original
                        .get(path)
                        .with_context(|| format!("Missing file in HEAD: {path:?}"))?,
                );
            }
            for path in &paths.added {
                ensure!(
                    !original.contains_key(path),
                    "File is no longer new: {path:?}"
                );
                index.remove(path);
            }
            let stash = git.run(&["stash", "create"]).await?;
            ensure!(!stash.is_empty(), "No tracked changes to back up");
            ensure_revision_is_not_an_option(&stash)?;
            parent = Some(stash);
            head = Some(tip);
        }

        // stash omits untracked files and runs clean filters. Keep the exact
        // bytes of the selection in a separate tree, even for tracked files.
        let tree = git
            .with_temp_index(async |git| {
                git.run(&["read-tree", "--empty"]).await?;
                let mut input = String::new();
                for (path, blob) in &before {
                    input.push_str(&format!(
                        "{:o} {}\t{}\0",
                        blob.mode,
                        blob.oid,
                        path.as_unix_str()
                    ));
                }
                git.discard_input(&["update-index", "-z", "--index-info"], input.as_bytes())
                    .await?;
                git.run(&["write-tree"]).await
            })
            .await?;
        ensure_revision_is_not_an_option(&tree)?;
        let mut args = vec!["commit-tree", &tree, "-m", "Zed discard backup"];
        if let Some(parent) = &parent {
            args.extend(["-p", parent]);
        }
        let commit = git.run(&args).await?;
        let oid = commit.parse()?;
        let reference = format!("refs/zed/discard/{}", Uuid::new_v4());
        ensure_revision_is_not_an_option(&commit)?;
        git.run(&["update-ref", "--no-deref", &reference, &commit, ""])
            .await?;
        Ok(Self {
            git: Arc::new(git),
            reference,
            commit: oid,
            paths,
            head,
            index,
            before,
            after: None,
        })
    }

    async fn check_index(&self, git: &GitBinary) -> Result<()> {
        if let Some(head) = &self.head {
            ensure!(
                git.undo_head().await? == *head,
                "Cannot undo discard: HEAD or the checked-out branch changed"
            );
        }
        ensure!(
            git.discard_entries(&self.paths, None).await? == self.index,
            "Cannot undo discard: the index changed for a discarded file"
        );
        Ok(())
    }

    /// Only a completed discard may release its ref on eviction. On a partial
    /// failure the caller reports the ref for manual recovery instead.
    pub async fn finish(mut self) -> Result<Self> {
        self.git
            .executor
            .clone()
            .spawn(async move {
                let after = self.git.working_files(&self.paths, false).await?;
                self.check_index(&self.git).await?;
                ensure!(
                    after.keys().all(|path| self.index.contains_key(path))
                        && after.len() == self.index.len(),
                    "Files changed while discarding"
                );
                if !self.index.is_empty() {
                    let mut args = vec!["diff-files", "--quiet", "--"];
                    args.extend(self.index.keys().map(|path| path.as_unix_str()));
                    self.git
                        .run(&args)
                        .await
                        .context("Files changed while discarding")?;
                }
                self.after = Some(after);
                Ok(self)
            })
            .await
    }
}

impl Drop for DiscardBackup {
    fn drop(&mut self) {
        if self.after.is_none() {
            return;
        }
        let git = self.git.clone();
        let reference = std::mem::take(&mut self.reference);
        let commit = self.commit;
        self.git
            .executor
            .spawn(async move {
                if git.git_directory.exists() {
                    git.run(&[
                        "update-ref",
                        "--no-deref",
                        "-d",
                        &reference,
                        &commit.to_string(),
                    ])
                    .await
                    .log_err();
                }
            })
            .detach();
    }
}

impl GitBinary {
    async fn discard_input(&self, args: &[&str], input: &[u8]) -> Result<String> {
        let mut child = self
            .build_command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().context("Missing Git stdin")?;
        let (write, output) =
            futures::join!(async move { stdin.write_all(input).await }, child.output());
        let output = output?;
        ensure!(
            output.status.success(),
            "Git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        write?;
        Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
    }

    async fn discard_entries(&self, paths: &DiscardPaths, tree: Option<&str>) -> Result<Files> {
        let mut args = if let Some(tree) = tree {
            ensure_revision_is_not_an_option(tree)?;
            vec!["ls-tree", "-rz", tree, "--"]
        } else {
            vec!["ls-files", "--stage", "-z", "--"]
        };
        args.extend(paths.iter().map(|path| path.as_unix_str()));
        let selected: HashSet<_> = paths.iter().collect();
        let mut files = Files::default();
        for record in self.run(&args).await?.split_terminator('\0') {
            let (header, name) = record.split_once('\t').context("Invalid Git file entry")?;
            let path = RepoPath::new(name)?;
            let mut fields = header.split(' ');
            let mode = u32::from_str_radix(fields.next().context("Missing mode")?, 8)?;
            let oid = match (fields.next(), fields.next()) {
                (Some("blob"), Some(oid)) | (Some(oid), Some("0")) => oid.parse()?,
                _ => bail!("Cannot back up conflicted file or submodule {path:?}"),
            };
            ensure!(
                selected.contains(&path) && mode != 0o160000,
                "Expected an individual file: {path:?}"
            );
            files.insert(path, Blob { mode, oid });
        }
        Ok(files)
    }

    async fn working_files(&self, paths: &DiscardPaths, write: bool) -> Result<Files> {
        let mut files = Files::default();
        let mut regular = Vec::new();
        let mut hash = vec!["hash-object", "--no-filters"];
        if write {
            hash.push("-w");
        }
        for path in paths.iter() {
            let full_path = self.checked_file(path)?;
            let metadata = match fs::symlink_metadata(&full_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata.is_symlink() {
                let target = fs::read_link(full_path)?;
                hash.push("--stdin");
                let oid = self
                    .discard_input(&hash, target.as_os_str().as_encoded_bytes())
                    .await?
                    .parse()?;
                hash.pop();
                files.insert(
                    path.clone(),
                    Blob {
                        mode: 0o120000,
                        oid,
                    },
                );
            } else {
                ensure!(metadata.is_file(), "Expected a regular file: {path:?}");
                #[cfg(unix)]
                let mode = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777
                    | 0o100000;
                #[cfg(not(unix))]
                let mode = 0o100644;
                regular.push((path, mode));
            }
        }
        hash.push("--");
        for chunk in regular.chunks(128) {
            let mut args = hash.clone();
            args.extend(chunk.iter().map(|(path, _)| path.as_unix_str()));
            let output = self.run(&args).await?;
            ensure!(
                output.lines().count() == chunk.len(),
                "Incomplete file hashes"
            );
            for (&(path, mode), oid) in chunk.iter().zip(output.lines()) {
                files.insert(
                    path.clone(),
                    Blob {
                        mode,
                        oid: oid.parse()?,
                    },
                );
            }
        }
        Ok(files)
    }

    fn checked_file(&self, path: &RepoPath) -> Result<PathBuf> {
        ensure!(
            !path.is_empty()
                && !path
                    .components()
                    .any(|part| part.eq_ignore_ascii_case(".git")),
            "Invalid discard path: {path:?}"
        );
        let mut full_path = self.working_directory.clone();
        let mut components = path.as_std_path().components().peekable();
        while let Some(component) = components.next() {
            ensure!(
                matches!(component, std::path::Component::Normal(_)),
                "Invalid discard path: {path:?}"
            );
            full_path.push(component);
            if components.peek().is_some() {
                match fs::symlink_metadata(&full_path) {
                    Ok(metadata) => ensure!(
                        metadata.is_dir(),
                        "Cannot follow a symlink or file in {path:?}"
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(full_path)
    }
}
