use super::*;

pub(super) async fn open(
    paths: [PathBuf; 4],
    behavior: cli::OpenBehavior,
    responses: &dyn CliResponseSink,
    app_state: Arc<AppState>,
    cx: &mut AsyncApp,
) {
    let result = async {
        let directory = paths[3]
            .parent()
            .context("MERGED needs a parent directory")?;
        let opened = cx
            .update(|cx| {
                cx.activate(true);
                let mut options =
                    open_options_for_behavior(behavior, &SerializedWorkspaceLocation::Local, cx);
                options.wait = true;
                workspace::open_paths(&[directory.to_owned()], app_state, options, cx)
            })
            .await?;
        let close = opened.window.update(cx, |_, window, cx| {
            opened.workspace.update(cx, |workspace, cx| {
                git_ui::open_merge_tool(paths, workspace, window, cx)
            })
        })?;
        // Holding the workspace would keep the merge tab alive on window close.
        drop(opened);
        let mut close = close.fuse();
        loop {
            let mut timer = cx
                .background_executor()
                .timer(Duration::from_secs(1))
                .fuse();
            futures::select_biased! {
                result = close => return result,
                _ = timer => responses.send(CliResponse::Ping).context("Merge interrupted")?,
            }
        }
    }
    .await;
    let status = i32::from(result.is_err());
    if let Err(error) = result {
        responses
            .send(CliResponse::Stderr {
                message: format!("Merge failed: {error:#}"),
            })
            .log_err();
    }
    responses.send(CliResponse::Exit { status }).log_err();
}
