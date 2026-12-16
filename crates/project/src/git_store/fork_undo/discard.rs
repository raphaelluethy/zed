use super::*;

impl Repository {
    pub fn check_discard_buffers<'a>(
        &self,
        paths: impl Iterator<Item = &'a RepoPath>,
        cx: &App,
    ) -> Result<()> {
        let buffers = self.buffer_store(cx).context("Project closed")?;
        for path in paths {
            if let Some(project_path) = self.repo_path_to_project_path(path, cx)
                && let Some(buffer) = buffers.read(cx).get_by_path(&project_path)
                && buffer.read(cx).is_dirty()
            {
                bail!("Save changes to {path:?} first");
            }
        }
        Ok(())
    }
}

pub(super) async fn run(
    local: LocalRepositoryState,
    paths: DiscardPaths,
    repository: WeakEntity<Repository>,
    cx: &AsyncApp,
) -> Result<DiscardBackup> {
    repository.read_with(cx, |repository, cx| {
        repository.check_discard_buffers(paths.iter(), cx)
    })??;
    let backup = local.backend.backup_discard(paths).await?;
    let reference = backup.reference().to_owned();
    let result = async {
        let root = repository.read_with(cx, |repository, cx| {
            repository.check_discard_buffers(backup.paths().iter(), cx)?;
            anyhow::Ok(repository.work_directory_abs_path.clone())
        })??;
        cx.background_spawn(async move {
            let LocalRepositoryState { backend, fs, .. } = local;
            let paths = backup.paths();
            // Use the same environment as the backup. Project overrides like
            // GIT_INDEX_FILE could otherwise redirect just the checkout.
            let mut environment = HashMap::default();
            environment.insert("GIT_LITERAL_PATHSPECS".into(), "1".into());
            let environment = Arc::new(environment);
            for (commit, entries) in [(Some("HEAD"), &paths.all), (None, &paths.unstaged)] {
                if !entries.is_empty() {
                    backend
                        .checkout_files(
                            commit.map(str::to_owned),
                            entries.clone(),
                            environment.clone(),
                        )
                        .await?;
                }
            }
            if !paths.added.is_empty() {
                backend
                    .unstage_paths(paths.added.clone(), environment)
                    .await?;
            }
            for path in paths.trash() {
                if backup.existed(path) {
                    fs.trash(&root.join(path.as_std_path()), RemoveOptions::default())
                        .await?;
                }
            }
            backup.finish().await
        })
        .await
    }
    .await;
    result.map_err(|error| anyhow!("Discard failed: {error:#}. Backup kept at {reference}"))
}
