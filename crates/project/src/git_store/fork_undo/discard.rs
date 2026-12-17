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
            "{:#}. Choose Drop Undo Entry to keep the backup at {}",
            self.error, self.reference
        )
    }
}

impl std::error::Error for DiscardRefusal {}

impl UndoLog {
    fn release_backups(&self) -> Task<()> {
        DiscardBackup::delete_refs(self.entries.borrow().iter().filter_map(|entry| {
            match &entry.restore {
                Restore::Discard(backup) if Arc::strong_count(backup) == 1 => Some(backup.as_ref()),
                _ => None,
            }
        }))
    }
}

impl Drop for UndoLog {
    fn drop(&mut self) {
        if self.quit.is_some() {
            self.release_backups().detach();
        }
    }
}

impl Repository {
    pub fn drop_discard_undo(&mut self, id: UndoId, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(log) = self.undo_log.as_ref().map(|log| log.entries.clone()) else {
            return Task::ready(Ok(()));
        };
        let job = self.local_mutation(
            "drop_discard_undo",
            "Drop Undo Entry".into(),
            cx,
            async move |_| {
                let (index, backup) = {
                    let log = log.borrow();
                    let Some((index, entry)) =
                        log.iter().enumerate().find(|(_, entry)| entry.id == id)
                    else {
                        return Ok(());
                    };
                    let Restore::Discard(backup) = &entry.restore else {
                        return Ok(());
                    };
                    (index, backup.clone())
                };
                let result = backup.keep_for_recovery().await;
                log.borrow_mut().remove(index);
                result.context("Dropped the undo entry")
            },
        );
        cx.spawn(async move |_, _| job.await?)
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
    cx: &mut AsyncApp,
) -> Result<DiscardBackup> {
    let first = repository.read_with(cx, |repository, cx| {
        repository.check_discard_buffers(paths.iter(), cx)?;
        anyhow::Ok(
            repository
                .undo_log
                .as_ref()
                .is_none_or(|log| log.quit.is_none()),
        )
    })??;
    if first {
        let mut lock = local.backend.start_discard_session().await?;
        repository.update(cx, |repository, cx| {
            repository.undo_log.get_or_insert_default().quit =
                Some(cx.on_app_quit(move |repository, _| {
                    let cleanup = repository.undo_log.as_ref().map(UndoLog::release_backups);
                    let lock = lock.take();
                    async move {
                        if let Some(cleanup) = cleanup {
                            cleanup.await;
                        }
                        drop(lock);
                    }
                }));
        })?;
    }
    let backup = local.backend.backup_discard(paths).await?;
    let preflight = repository.read_with(cx, |repository, cx| {
        repository.check_discard_buffers(backup.paths().iter(), cx)?;
        anyhow::Ok(repository.work_directory_abs_path.clone())
    });
    let root = match preflight.and_then(|result| result) {
        Ok(root) => root,
        Err(error) => {
            DiscardBackup::delete_refs([&backup]).await;
            return Err(error);
        }
    };
    cx.background_spawn(async move {
        let outcome = async {
            let LocalRepositoryState { backend, fs, .. } = local;
            let paths = backup.paths();
            // Use the same environment as the backup. Project overrides like
            // GIT_INDEX_FILE could otherwise redirect just the checkout.
            let mut environment = HashMap::default();
            environment.insert("GIT_LITERAL_PATHSPECS".into(), "1".into());
            let environment = Arc::new(environment);
            for (commit, entries) in [(Some("HEAD"), &paths.all), (None, &paths.unstaged)] {
                for chunk in entries.chunks(128) {
                    backup.check_files(chunk)?;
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
                backup.check_files(chunk)?;
                backend
                    .unstage_paths(chunk.to_vec(), environment.clone())
                    .await?;
            }
            for path in paths.trash() {
                if backup.existed(path) {
                    backup.check_files(std::slice::from_ref(path))?;
                    fs.trash(&root.join(path.as_std_path()), RemoveOptions::default())
                        .await?;
                }
            }
            Ok(())
        }
        .await;
        backup.finish(outcome).await
    })
    .await
}
