use super::fork_operations::{MAX_DIAGNOSTIC_BYTES, MAX_OID_BYTES};
use super::*;
use anyhow::ensure;
use std::fs;
use std::sync::atomic::Ordering;
use tempfile::{NamedTempFile, TempPath};
use util::paths::PathExt as _;

#[derive(Clone, Default)]
pub struct DiscardPaths {
    pub all: Vec<RepoPath>,
    pub unstaged: Vec<RepoPath>,
    pub added: Vec<RepoPath>,
    pub untracked: Vec<RepoPath>,
}

impl DiscardPaths {
    pub fn needs_checkout(&self) -> bool {
        !self.all.is_empty() || !self.unstaged.is_empty()
    }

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

fn metadata_matches(path: &Path, expected: Option<&fs::Metadata>) -> Result<bool> {
    let current = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(expected.is_none()),
        Err(error) => return Err(error.into()),
    };
    let Some(expected) = expected else {
        return Ok(false);
    };
    let unchanged = current.file_type() == expected.file_type()
        && current.len() == expected.len()
        && current.modified()? == expected.modified()?;
    #[cfg(unix)]
    let unchanged = {
        use std::os::unix::fs::MetadataExt as _;
        unchanged
            && current.dev() == expected.dev()
            && current.ino() == expected.ino()
            && current.mode() == expected.mode()
    };
    Ok(unchanged)
}

pub struct DiscardBackup {
    git: Arc<GitBinary>,
    reference: String,
    commit: Oid,
    paths: DiscardPaths,
    head: Option<UndoHead>,
    index: Files,
    before: Files,
    metadata: HashMap<RepoPath, fs::Metadata>,
    after: Option<Files>,
    keep: AtomicBool,
}

impl DiscardBackup {
    pub fn paths(&self) -> &DiscardPaths {
        &self.paths
    }

    pub fn reference(&self) -> &str {
        &self.reference
    }

    pub async fn keep_for_recovery(&self) -> Result<()> {
        self.keep.store(true, Ordering::Release);
        let git = self.git.clone();
        let reference = self.reference.clone();
        let original = self.commit.to_string();
        let result = self
            .git
            .executor
            .spawn(async move {
                let commit = GitBinary::run_raw_bounded(
                    git.build_command(&["--no-replace-objects", "cat-file", "commit", &original])
                        .kill_on_drop(true),
                    1024 * 1024,
                )
                .await?;
                let (headers, message) = commit
                    .split_once("\n\n")
                    .context("Missing backup message")?;
                let mut headers = headers.lines();
                let tree = headers
                    .next()
                    .and_then(|line| line.strip_prefix("tree "))
                    .context("Missing backup tree")?;
                let parents = headers.filter_map(|line| line.strip_prefix("parent "));
                let refreshed = git.discard_commit(tree, parents, message).await?;
                git.run_mutation_bounded(&[
                    "update-ref",
                    "--no-deref",
                    &reference,
                    &refreshed,
                    &original,
                ])
                .await?;
                anyhow::Ok(())
            })
            .await;
        if let Err(error) = result {
            log::error!("Failed to refresh {}: {error:#}", self.reference);
            bail!(
                "Could not refresh the recovery date for {}. The seven days count from the original discard",
                self.reference
            );
        }
        Ok(())
    }

    pub fn kept_for_recovery(&self) -> bool {
        self.keep.load(Ordering::Acquire)
    }

    pub fn existed(&self, path: &RepoPath) -> bool {
        self.before.contains_key(path)
    }

    pub fn check_files(&self, paths: &[RepoPath]) -> Result<()> {
        for path in paths {
            ensure!(
                metadata_matches(&self.git.checked_file(path)?, self.metadata.get(path))?,
                "Cannot discard: {path:?} changed after backup"
            );
        }
        Ok(())
    }

    pub(super) async fn create(mut git: GitBinary, paths: DiscardPaths) -> Result<Self> {
        git.envs = checkpoint_author_envs();
        git.envs.insert("GIT_LITERAL_PATHSPECS".into(), "1".into());
        let selected: HashSet<_> = paths.iter().collect();
        ensure!(
            !selected.is_empty() && selected.len() == paths.iter().count(),
            "Expected distinct files to discard"
        );
        // Checkout can run the repository's smudge filters.
        ensure!(
            !paths.needs_checkout() || git.is_trusted,
            "Trust this project before checking out files"
        );
        let before = git.working_files(&paths, true).await?;
        let initial_index = git.discard_entries(&paths, None).await?;
        let mut index = initial_index.clone();
        for path in &paths.untracked {
            ensure!(
                !index.contains_key(path) && before.contains_key(path),
                "Untracked file changed: {path:?}"
            );
        }
        for path in paths.unstaged.iter().chain(&paths.added) {
            ensure!(index.contains_key(path), "Missing staged file: {path:?}");
        }

        let head = if !paths.all.is_empty() {
            Some(
                git.undo_head()
                    .await
                    .context("Cannot check out files without an existing HEAD")?,
            )
        } else if !paths.added.is_empty()
            && GitBinary::discard_input(
                git.build_command(&["cat-file", "--batch-check=%(objectname)"])
                    .kill_on_drop(true),
                b"HEAD\n",
            )
            .await?
                != "HEAD missing"
        {
            Some(git.undo_head().await?)
        } else {
            None
        };
        if head.is_some() {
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
            }
        }
        for path in &paths.added {
            index.remove(path);
        }

        // Writing the real index fails if an unrelated file has conflicts.
        // Stash creation also runs filters on unrelated working files.
        let temporary = tempfile::tempdir()?;
        git.index_file_path = Some(temporary.path().join("index"));
        let staged = git.discard_tree(&initial_index).await?;
        let parent = git
            .discard_commit(&staged, [], "Zed discard index\n")
            .await?;
        let tree = git.discard_tree(&before).await?;
        git.index_file_path = None;
        let commit = git
            .discard_commit(&tree, [parent.as_str()], "Zed discard backup\n")
            .await?;
        let oid = commit.parse()?;
        let mut metadata = HashMap::default();
        for path in before.keys() {
            metadata.insert(path.clone(), fs::symlink_metadata(git.checked_file(path)?)?);
        }
        ensure!(
            git.discard_entries(&paths, None).await? == initial_index
                && git.working_files(&paths, false).await? == before,
            "Files or staging changed during backup. Try discarding again."
        );
        if let Some(tip) = &head {
            ensure!(git.undo_head().await? == *tip, "HEAD changed during backup");
        }
        let reference = format!("{}/{}", git.discard_prefix()?, Uuid::new_v4());
        git.run_mutation_bounded(&["update-ref", "--no-deref", &reference, &commit, ""])
            .await?;
        Ok(Self {
            git: Arc::new(git),
            reference,
            commit: oid,
            paths,
            head,
            index,
            before,
            metadata,
            after: None,
            keep: AtomicBool::new(false),
        })
    }

    pub fn delete_refs<'a>(backups: impl IntoIterator<Item = &'a Self>) -> Task<()> {
        let mut git = None;
        let mut input = String::new();
        for backup in backups {
            if !backup.keep.swap(true, Ordering::AcqRel) {
                git = Some(backup.git.clone());
                input.push_str(&format!("delete {} {}\n", backup.reference, backup.commit));
            }
        }
        let Some(git) = git else {
            return Task::ready(());
        };
        git.executor.clone().spawn(async move {
            if git.git_directory.exists() {
                git.delete_discard_refs(&input).await.log_err();
            }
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

    async fn unchanged(&self) -> Result<bool> {
        let staged = self
            .git
            .discard_entries(&self.paths, Some(&format!("{}^", self.commit)))
            .await?;
        Ok(self.git.discard_entries(&self.paths, None).await? == staged
            && self.git.working_files(&self.paths, false).await? == self.before)
    }

    /// A failing checkout or trash can still have changed some files. Keep
    /// the ref unless the index and working files both match the backup.
    pub async fn finish(mut self, outcome: Result<()>) -> Result<Self> {
        self.git
            .executor
            .clone()
            .spawn(async move {
                self.metadata = HashMap::default();
                let result: Result<()> = async {
                    outcome?;
                    let after = self.git.working_files(&self.paths, false).await?;
                    self.check_index(&self.git).await?;
                    ensure!(
                        after.len() == self.index.len(),
                        "Files changed while discarding"
                    );
                    let mut paths = Vec::new();
                    for (path, file) in &after {
                        let expected = self
                            .index
                            .get(path)
                            .context("Files changed while discarding")?;
                        // A clean filter can flag even byte-identical checkouts of
                        // unnormalized blobs. Git tracks only type and owner execute.
                        const GIT_MODE: u32 = 0o170100;
                        if file.oid != expected.oid
                            || file.mode & GIT_MODE != expected.mode & GIT_MODE
                        {
                            paths.push(path.as_unix_str());
                        }
                    }
                    for chunk in paths.chunks(128) {
                        let mut args = vec!["diff-files", "--quiet", "--"];
                        args.extend_from_slice(chunk);
                        self.git
                            .run_bounded(&args)
                            .await
                            .context("Files changed while discarding")?;
                    }
                    self.after = Some(after);
                    Ok(())
                }
                .await;
                if let Err(error) = result {
                    if self.unchanged().await.log_err() == Some(true) {
                        Self::delete_refs([&self]).await;
                        return Err(error);
                    }
                    bail!(
                        "Discard failed: {error:#}. Backup kept at {}",
                        self.reference
                    );
                }
                Ok(self)
            })
            .await
    }

    pub(super) async fn restore(&self, mut git: GitBinary) -> Result<()> {
        ensure!(
            git.git_directory == self.git.git_directory
                && git.working_directory == self.git.working_directory,
            "Cannot undo discard in a different worktree"
        );
        git.envs.insert("GIT_LITERAL_PATHSPECS".into(), "1".into());
        let after = self.after.as_ref().context("Discard did not finish")?;
        let check = async || {
            self.check_index(&git).await?;
            let current = git.working_files(&self.paths, false).await?;
            for path in self.paths.iter() {
                ensure!(
                    current.get(path) == after.get(path),
                    "Cannot undo discard: {path:?} changed since the discard"
                );
            }
            anyhow::Ok(())
        };
        check().await?;
        let mut prepared = git.prepare_restore(&self.before, after).await?;
        let staged: Vec<_> = self.paths.all.iter().chain(&self.paths.added).collect();
        let original = if staged.is_empty() {
            Files::default()
        } else {
            git.discard_entries(&self.paths, Some(&format!("{}^", self.commit)))
                .await?
        };

        // Preparing large blobs can take time. Recheck the entire selection
        // before publishing even the first change.
        let mut metadata = HashMap::default();
        for path in after.keys() {
            metadata.insert(path, fs::symlink_metadata(git.checked_file(path)?)?);
        }
        check().await?;
        self.keep.store(true, Ordering::Release);
        let result: Result<()> = async {
            for chunk in staged.chunks(128) {
                // Unlike --index-info, --cacheinfo rejects a staged file that
                // now occupies an ancestor of a path we're adding.
                let mut args = vec!["update-index".to_owned(), "--add".to_owned()];
                let mut remove = Vec::new();
                for &path in chunk {
                    if let Some(blob) = original.get(path) {
                        args.extend([
                            "--cacheinfo".to_owned(),
                            format!("{:o}", blob.mode),
                            blob.oid.to_string(),
                            path.as_unix_str().to_owned(),
                        ]);
                    } else {
                        remove.push(path.as_unix_str().to_owned());
                    }
                }
                if !remove.is_empty() {
                    args.extend(["--force-remove".to_owned(), "--".to_owned()]);
                    args.extend(remove);
                }
                git.run_mutation_bounded(&args).await?;
            }
            for path in self.paths.iter() {
                let destination = git.checked_file(path)?;
                ensure!(
                    metadata_matches(&destination, metadata.get(path))?,
                    "Cannot undo discard: {path:?} changed during undo"
                );
                if let Some(file) = prepared.remove(path) {
                    if after.contains_key(path) {
                        file.persist(destination)?;
                    } else {
                        fs::create_dir_all(
                            destination.parent().context("Missing parent directory")?,
                        )?;
                        file.persist_noclobber(destination)?;
                    }
                } else if !self.before.contains_key(path) && after.contains_key(path) {
                    fs::remove_file(destination)?;
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            if let Err(warning) = self.keep_for_recovery().await {
                bail!("Undo stopped partway: {error:#}. {warning}");
            }
            bail!(
                "Undo stopped partway: {error:#}. Backup kept at {}",
                self.reference
            );
        }
        self.keep.store(false, Ordering::Release);
        Ok(())
    }
}

impl Drop for DiscardBackup {
    fn drop(&mut self) {
        if self.after.is_some() && !self.kept_for_recovery() {
            Self::delete_refs([&*self]).detach();
        }
    }
}

impl GitBinary {
    fn discard_prefix(&self) -> Result<String> {
        // FNV-1a keeps the sweep prefix stable across Rust upgrades.
        let directory = self.git_directory.canonicalize()?;
        let mut hash = 0xcbf29ce484222325u64;
        for &byte in directory.as_os_str().as_encoded_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        Ok(format!("refs/zed/discard/{hash:016x}"))
    }

    pub(super) async fn start_discard_session(&self) -> Result<Option<fs::File>> {
        // Other windows or processes may still own entries older than a week.
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.git_directory.join("zed-discard.lock"))?;
        match file.try_lock() {
            Ok(()) => {
                self.sweep_discard_refs().await.log_err();
                file.unlock()?;
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error))
                if error.kind() == std::io::ErrorKind::Unsupported =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        }
        file.try_lock_shared()
            .context("Another window is cleaning discard backups. Try again")?;
        Ok(Some(file))
    }

    async fn sweep_discard_refs(&self) -> Result<()> {
        let cutoff = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs()
            .saturating_sub(7 * 86400);
        let refs = Self::run_raw_bounded(
            self.build_command(&[
                "for-each-ref",
                "--format=%(committerdate:unix) %(refname) %(objectname)",
                &self.discard_prefix()?,
            ])
            .kill_on_drop(true),
            16 * 1024 * 1024,
        )
        .await?;
        let mut input = String::new();
        for line in refs.lines() {
            let Some((timestamp, name_and_oid)) = line.split_once(' ') else {
                continue;
            };
            if timestamp.parse::<u64>().is_ok_and(|time| time < cutoff) {
                input.push_str(&format!("delete {name_and_oid}\n"));
            }
        }
        if !input.is_empty() {
            self.delete_discard_refs(&input).await?;
        }
        Ok(())
    }

    async fn delete_discard_refs(&self, input: &str) -> Result<()> {
        Self::discard_input(
            self.build_command(&["update-ref", "--no-deref", "--stdin"])
                .kill_on_drop(false),
            input.as_bytes(),
        )
        .await?;
        Ok(())
    }

    async fn discard_tree(&self, files: &Files) -> Result<String> {
        self.run_bounded(&["read-tree", "--empty"]).await?;
        let mut input = String::new();
        for (path, blob) in files {
            input.push_str(&format!(
                "{:o} {}\t{}\0",
                blob.mode,
                blob.oid,
                path.as_unix_str()
            ));
        }
        Self::discard_input(
            self.build_command(&["update-index", "-z", "--index-info"])
                .kill_on_drop(true),
            input.as_bytes(),
        )
        .await?;
        let tree = self.run_bounded(&["write-tree"]).await?;
        ensure_revision_is_not_an_option(&tree)?;
        Ok(tree)
    }

    async fn prepare_restore(
        &self,
        before: &Files,
        after: &Files,
    ) -> Result<HashMap<RepoPath, TempPath>> {
        let mut prepared = HashMap::default();
        let mut child = self
            .build_command(&["--no-replace-objects", "cat-file", "--batch=%(objectsize)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().context("Missing cat-file stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("Missing cat-file stdout")?);
        for (path, blob) in before {
            if after.get(path) == Some(blob) {
                continue;
            }
            let destination = self.checked_file(path)?;
            // Stage on the same filesystem without creating directories until
            // the second check has ruled out edits across the whole selection.
            let parent = destination
                .ancestors()
                .skip(1)
                .find(|path| path.is_dir())
                .context("Missing parent directory")?;
            stdin
                .write_all(format!("{}\n", blob.oid).as_bytes())
                .await?;
            stdin.flush().await?;
            let mut header = String::new();
            stdout.read_line(&mut header).await?;
            let length: u64 = header
                .trim_end()
                .parse()
                .context("Missing discard backup blob")?;
            let file = if blob.mode == 0o120000 {
                ensure!(length <= 65536, "Invalid symlink target");
                let mut target = vec![0; length as usize];
                stdout.read_exact(&mut target).await?;
                let target = <&Path>::try_from_bytes(&target)?;
                tempfile::Builder::new()
                    .make_in(parent, |path| {
                        #[cfg(unix)]
                        {
                            std::os::unix::fs::symlink(target, path)
                        }
                        #[cfg(windows)]
                        {
                            std::os::windows::fs::symlink_file(target, path)
                        }
                    })?
                    .into_temp_path()
            } else {
                let (file, temporary) = NamedTempFile::new_in(parent)?.into_parts();
                let mut file = smol::fs::File::from(file);
                let copied = smol::io::copy((&mut stdout).take(length), &mut file).await?;
                ensure!(copied == length, "Incomplete discard backup blob");
                file.flush().await?;
                #[cfg(unix)]
                file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(
                    blob.mode & 0o777,
                ))
                .await?;
                temporary
            };
            stdout.read_exact(&mut [0]).await?;
            prepared.insert(path.clone(), file);
        }
        drop(stdin);
        ensure!(
            child.status().await?.success(),
            "Cannot read discard backup"
        );
        Ok(prepared)
    }

    async fn discard_commit<'a>(
        &self,
        tree: &str,
        parents: impl IntoIterator<Item = &'a str>,
        message: &str,
    ) -> Result<String> {
        let mut args = vec!["commit-tree", tree];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        let commit = Self::discard_input(
            self.build_command(&args).kill_on_drop(true),
            message.as_bytes(),
        )
        .await?;
        ensure_revision_is_not_an_option(&commit)?;
        Ok(commit)
    }

    async fn discard_input(command: &mut util::command::Command, input: &[u8]) -> Result<String> {
        let output = Self::output_with_input(
            command
                // The sweep measures retention from commit-tree's timestamp.
                .env_remove("GIT_COMMITTER_DATE")
                .env_remove("GIT_AUTHOR_DATE"),
            Some(input),
            MAX_OID_BYTES,
            MAX_DIAGNOSTIC_BYTES,
        )
        .await?;
        ensure!(
            output.status.success(),
            "Git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
    }

    async fn discard_entries(&self, paths: &DiscardPaths, tree: Option<&str>) -> Result<Files> {
        let command = if let Some(tree) = tree {
            ensure_revision_is_not_an_option(tree)?;
            vec!["ls-tree", "-z", tree, "--"]
        } else {
            vec!["ls-files", "--stage", "-z", "--"]
        };
        let selected: Vec<_> = paths.iter().map(|path| path.as_unix_str()).collect();
        let mut files = Files::default();
        for chunk in selected.chunks(128) {
            let mut args = command.clone();
            args.extend_from_slice(chunk);
            for record in self.run_bounded(&args).await?.split_terminator('\0') {
                let (header, name) = record.split_once('\t').context("Invalid Git file entry")?;
                let path = RepoPath::new(name)?;
                let mut fields = header.split(' ');
                let mode = u32::from_str_radix(fields.next().context("Missing mode")?, 8)?;
                let oid = match (fields.next(), fields.next()) {
                    (Some("blob"), Some(oid)) | (Some(oid), Some("0")) => oid.parse()?,
                    _ => bail!("Cannot back up conflicted file or submodule {path:?}"),
                };
                ensure!(
                    chunk.contains(&name) && mode != 0o160000,
                    "Expected an individual file: {path:?}"
                );
                files.insert(path, Blob { mode, oid });
            }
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
                let oid = Self::discard_input(
                    self.build_command(&hash).kill_on_drop(true),
                    target.as_os_str().as_encoded_bytes(),
                )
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
            let output = self.run_bounded(&args).await?;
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
