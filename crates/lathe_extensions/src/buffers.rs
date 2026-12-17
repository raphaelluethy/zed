use std::{
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context as _, Result, ensure};
use editor::Editor;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, AsyncWindowContext, Entity, WeakEntity};
use language::Buffer;
use lathe_extension_host::{
    Request,
    buffers::{BufferEdit, BufferSnapshot, ByteRange},
};
use text::{Bias, ToOffset as _};
use workspace::Workspace;

#[derive(Default)]
pub(super) struct Call {
    editor: Option<WeakEntity<Editor>>,
    buffer: Option<WeakEntity<Buffer>>,
    latest: Option<(u64, text::BufferSnapshot)>,
}

impl Call {
    pub fn command(workspace: &Workspace, cx: &App) -> Self {
        let editor = workspace.active_item_as::<Editor>(cx);
        let buffer = editor
            .as_ref()
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
        Self {
            editor: editor.map(|editor| editor.downgrade()),
            buffer: buffer.map(|buffer| buffer.downgrade()),
            latest: None,
        }
    }

    pub async fn serve(
        &mut self,
        mut requests: mpsc::UnboundedReceiver<Request>,
        cx: &mut AsyncWindowContext,
    ) {
        while let Some(request) = requests.next().await {
            let cancelled = match request {
                Request::Read(reply) => reply.send(self.read(cx).await).is_err(),
                Request::Edit(version, edits, reply) => {
                    reply.send(self.edit(version, edits, cx).await).is_err()
                }
                Request::Select(version, ranges, reply) => {
                    reply.send(self.select(version, ranges, cx).await).is_err()
                }
            };
            if cancelled {
                break;
            }
        }
    }

    fn target(&self, cx: &App) -> Result<(Entity<Buffer>, Option<Entity<Editor>>)> {
        let buffer = self
            .buffer
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .context("buffer closed")?;
        let editor = self
            .editor
            .as_ref()
            .map(|editor| editor.upgrade().context("editor closed"))
            .transpose()?;
        if let Some(editor) = &editor {
            ensure!(
                editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(&buffer),
                "editor changed buffers"
            );
        }
        Ok((buffer, editor))
    }

    async fn read(&mut self, cx: &mut AsyncWindowContext) -> Result<Option<BufferSnapshot>> {
        static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);
        if self.buffer.is_none() {
            return Ok(None);
        }
        let (mut result, snapshot) = cx.update(|_, cx| -> Result<_> {
            let (buffer, editor) = self.target(cx)?;
            let mut selections = Vec::new();
            if let Some(editor) = editor {
                let display = editor.update(cx, |editor, cx| editor.display_snapshot(cx));
                let editor = editor.read(cx);
                let offset = |anchor| {
                    let (anchor, buffer) =
                        display.buffer_snapshot().anchor_to_buffer_anchor(anchor)?;
                    Some(anchor.to_offset(buffer) as u64)
                };
                for selection in editor.selections.all_anchors(&display).iter() {
                    selections.push(ByteRange {
                        start: offset(selection.start).context("invalid selection start")?,
                        end: offset(selection.end).context("invalid selection end")?,
                    });
                }
            }
            let buffer = buffer.read(cx);
            let file = buffer.file();
            let absolute = file
                .and_then(|file| file.as_local())
                .map(|file| file.abs_path(cx));
            let root = absolute.as_ref().and_then(|path| {
                path.ancestors()
                    .nth(file?.path().components().count().max(1))
            });
            let result = BufferSnapshot {
                version: NEXT_VERSION.fetch_add(1, Ordering::Relaxed),
                path: file.map(|file| file.path().as_unix_str().to_owned()),
                abs_path: absolute
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                worktree_root: root.map(|path| path.to_string_lossy().into_owned()),
                language: buffer
                    .language()
                    .map(|language| language.name().to_string()),
                selections,
                text: String::new(),
            };
            Ok((result, buffer.text_snapshot()))
        })??;
        ensure!(
            snapshot.len() <= 16 * 1024 * 1024,
            "buffer exceeds the 16 MiB read limit"
        );
        self.latest = Some((result.version, snapshot.clone()));
        result.text = cx.background_spawn(async move { snapshot.text() }).await;
        Ok(Some(result))
    }

    fn claim(&mut self, version: u64) -> Result<text::BufferSnapshot> {
        let (latest, snapshot) = self.latest.take().context("read the buffer first")?;
        ensure!(version == latest, "stale buffer snapshot");
        Ok(snapshot)
    }

    async fn edit(
        &mut self,
        version: u64,
        edits: Vec<BufferEdit>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let snapshot = self.claim(version)?;
        let expected = snapshot.version().clone();
        let edits = cx
            .background_spawn(async move {
                let mut changes = Vec::with_capacity(edits.len());
                for edit in edits {
                    changes.push((checked_range(&snapshot, edit.range)?, edit.text));
                }
                changes.sort_by_key(|(range, _)| (range.start, range.end));
                ensure!(
                    changes
                        .windows(2)
                        .all(|pair| pair[0].0.end <= pair[1].0.start),
                    "overlapping edits"
                );
                anyhow::Ok(changes)
            })
            .await?;
        cx.update(|_, cx| {
            let (buffer, editor) = self.target(cx)?;
            ensure!(
                !editor.is_some_and(|editor| editor.read(cx).read_only(cx)),
                "editor is read-only"
            );
            buffer.update(cx, |buffer, cx| {
                ensure!(!buffer.read_only(), "buffer is read-only");
                ensure!(buffer.version() == expected, "stale buffer snapshot");
                buffer.finalize_last_transaction();
                buffer.edit(edits, None, cx);
                buffer.finalize_last_transaction();
                Ok(())
            })
        })?
    }

    async fn select(
        &mut self,
        version: u64,
        ranges: Vec<ByteRange>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        ensure!(!ranges.is_empty(), "expected at least one selection");
        let snapshot = self.claim(version)?;
        let expected = snapshot.version().clone();
        let ranges = cx
            .background_spawn(async move {
                ranges
                    .into_iter()
                    .map(|range| {
                        let range = checked_range(&snapshot, range)?;
                        Ok(snapshot.anchor_before(range.start)..snapshot.anchor_before(range.end))
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .await?;
        cx.update(|window, cx| {
            let (buffer, editor) = self.target(cx)?;
            ensure!(
                buffer.read(cx).version() == expected,
                "stale buffer snapshot"
            );
            editor.context("no editor")?.update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let ranges = ranges
                    .into_iter()
                    .map(|range| {
                        snapshot
                            .anchor_range_in_buffer(range)
                            .context("invalid selection")
                    })
                    .collect::<Result<Vec<_>>>()?;
                editor.change_selections(Default::default(), window, cx, |selections| {
                    selections.select_ranges(ranges)
                });
                Ok(())
            })
        })?
    }
}

fn checked_range(snapshot: &text::BufferSnapshot, range: ByteRange) -> Result<Range<usize>> {
    let range = usize::try_from(range.start)?..usize::try_from(range.end)?;
    ensure!(
        range.start <= range.end
            && range.end <= snapshot.len()
            && [range.start, range.end]
                .into_iter()
                .all(|offset| snapshot.clip_offset(offset, Bias::Left) == offset),
        "invalid UTF-8 byte range"
    );
    Ok(range)
}
