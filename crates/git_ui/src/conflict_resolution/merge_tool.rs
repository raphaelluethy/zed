use super::*;
use futures::channel::oneshot;
use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

async fn read_file(fs: &dyn fs::Fs, path: &Path, remaining: &mut u64) -> Result<Vec<u8>> {
    ensure!(
        fs.is_file(path).await,
        "Not a local file: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    fs.open_sync(path)
        .await?
        .take(*remaining + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= *remaining,
        "Merge input exceeds 32 MiB: {}",
        path.display()
    );
    ensure!(
        !ConflictStages::is_binary_stage(&bytes),
        "Binary merge input: {}",
        path.display()
    );
    *remaining -= bytes.len() as u64;
    Ok(bytes)
}

pub fn open_merge_tool(
    [remote, local, base, merged]: [PathBuf; 4],
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let project = workspace.project().clone();
    let fs = project.read(cx).fs().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        ensure!(
            project.read_with(cx, |project, cx| project.is_local()
                && !project.is_read_only(cx)),
            "Merge requires a writable local project"
        );
        let stages = cx
            .background_spawn({
                let fs = fs.clone();
                let merged = merged.clone();
                async move {
                    let mut remaining = ConflictStages::MAX_BYTES;
                    read_file(fs.as_ref(), &merged, &mut remaining).await?;
                    remaining = ConflictStages::MAX_BYTES;
                    let ours = read_file(fs.as_ref(), &local, &mut remaining).await?;
                    let theirs = read_file(fs.as_ref(), &remote, &mut remaining).await?;
                    let base = read_file(fs.as_ref(), &base, &mut remaining).await?;
                    anyhow::Ok(([ours, theirs], Some(base)))
                }
            })
            .await?;
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer(&merged, cx))
            .await?;
        let (opening, encoding, decode) = buffer.read_with(cx, |buffer, cx| {
            ensure!(
                !buffer.read_only() && !buffer.has_conflict() && !buffer.is_dirty(),
                "Save MERGED before opening a merge"
            );
            anyhow::Ok((
                buffer.text_snapshot(),
                buffer.encoding(),
                MergeEditor::decode(buffer, stages, false, cx),
            ))
        })?;
        let (stages, _) = decode.await;
        let version = opening.version.clone();
        let (stages, input) = cx
            .background_spawn(async move {
                let input = merge_editor::ToolInput::prepare(&opening, &stages);
                (stages, input)
            })
            .await;
        let (send, closed) = oneshot::channel();
        workspace.update_in(cx, |workspace, window, cx| {
            let current = buffer.read(cx);
            ensure!(
                current.version == version
                    && !current.has_conflict()
                    && !current.is_dirty()
                    && !current.read_only(),
                "MERGED changed while opening"
            );
            let item = cx.new(|cx| {
                cx.on_release(move |view: &mut MergeView, cx| {
                    let saved = view.saved_in_tab
                        && !view.invalidated
                        && !view.editor.buffer.read(cx).has_unsaved_edits()
                        && !view.has_conflict(cx);
                    if send.send(saved).is_err() {
                        log::debug!("Merge CLI disconnected before tab closed");
                    }
                })
                .detach();
                MergeView::for_tool(project, buffer, stages, input, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
            anyhow::Ok(())
        })??;
        ensure!(
            closed.await.context("Merge interrupted")?,
            "Result was not saved, was discarded, or conflicted with a change on disk"
        );
        cx.background_spawn(async move {
            let mut remaining = ConflictStages::MAX_BYTES;
            let bytes = read_file(fs.as_ref(), &merged, &mut remaining).await?;
            let (text, _, _) = encoding.decode(&bytes);
            ensure!(
                !text.split(['\n', '\r']).any(is_marker),
                "Saved MERGED still contains conflict markers"
            );
            Ok(())
        })
        .await
    })
}

impl Focusable for MergeView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.result.focus_handle(cx)
    }
}

impl EventEmitter<ItemEvent> for MergeView {}

impl Item for MergeView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        format!(
            "Merge: {}",
            self.editor.result.read(cx).tab_content_text(0, cx)
        )
        .into()
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        visit: &mut dyn FnMut(gpui::EntityId, &dyn ProjectItem),
    ) {
        self.editor.result.read(cx).for_each_project_item(cx, visit);
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Multibuffer
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editor.buffer.read(cx).is_dirty()
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.editor.buffer.read(cx).has_conflict()
    }

    fn can_save(&self, cx: &App) -> bool {
        self.editor.result.read(cx).can_save(cx)
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.invalidated |= self.has_conflict(cx);
        self.editor
            .result
            .update(cx, |editor, cx| editor.save(options, project, window, cx))
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.invalidated = true;
        self.editor
            .result
            .update(cx, |editor, cx| editor.reload(project, window, cx))
    }
}
