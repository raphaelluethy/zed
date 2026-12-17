use super::*;
use util::command::Stdio;

impl Repository {
    /// Creates the branch without switching the working tree, including on remote projects.
    pub fn create_branch_at(&self, name: String, commit: Oid, cx: &App) -> Task<Result<()>> {
        let binary = self.git_binary_path(cx);
        let this = self.this.clone();
        let check = cx.background_spawn(async move {
            anyhow::ensure!(
                !name.starts_with('-') && !matches!(name.as_str(), "HEAD" | "@"),
                "Invalid branch name: {name}"
            );
            // --branch can expand @{-1} against an unrelated client checkout.
            let reference = format!("refs/heads/{name}");
            if let Some(binary) = binary.await {
                let status = util::command::new_command(binary)
                    .args(["check-ref-format", &reference])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .status()
                    .await
                    .context("Could not run git check-ref-format")?;
                anyhow::ensure!(status.success(), "Invalid branch name: {name}");
            }
            anyhow::Ok(reference)
        });
        cx.spawn(async move |cx| {
            let reference = check.await?;
            this.update(cx, |repository, _| {
                repository.create_ref(reference, commit.to_string())
            })?
            .await??;
            this.update(cx, |_, cx| cx.emit(RepositoryEvent::BranchListChanged))
        })
    }
}
