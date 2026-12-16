use super::*;

#[derive(Debug)]
pub struct DiscardRefusal {
    pub id: UndoId,
    pub(super) reference: String,
    pub(super) error: anyhow::Error,
}

impl std::fmt::Display for DiscardRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{:#}. Backup kept at {}",
            self.error, self.reference
        )
    }
}

impl std::error::Error for DiscardRefusal {}

impl Repository {
    pub fn drop_discard_undo(&mut self, id: UndoId, cx: &mut Context<Self>) {
        let Some(log) = self.undo_log.clone() else {
            return;
        };
        let job = self.local_mutation(
            "drop_discard_undo",
            "Drop Undo Entry".into(),
            cx,
            async move |_| {
                let mut log = log.borrow_mut();
                if let Some(index) = log.iter().position(|entry| entry.id == id)
                    && let Some(UndoEntry {
                        restore: Restore::Discard(backup),
                        ..
                    }) = log.get(index)
                {
                    backup.keep_for_recovery();
                    log.remove(index);
                }
                Ok(())
            },
        );
        cx.spawn(async move |_, _| job.await?)
            .detach_and_log_err(cx);
    }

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
                for chunk in entries.chunks(128) {
                    backend
                        .checkout_files(
                            commit.map(str::to_owned),
                            chunk.to_vec(),
                            environment.clone(),
                        )
                        .await?;
                }
            }
            for chunk in paths.added.chunks(128) {
                backend
                    .unstage_paths(chunk.to_vec(), environment.clone())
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
