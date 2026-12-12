use std::{ops::Range, sync::Arc, time::Duration};

use edit_prediction_types::{
    EditPrediction, EditPredictionDelegate, EditPredictionDiscardReason, EditPredictionIconSet,
    EditPredictionRequestTrigger,
};
use gpui::{App, Context, Entity, Task, TaskExt as _};
use language::{Anchor, Buffer, EditPreview, ToOffset, ToPointUtf16, point_from_lsp};
use lsp::{InlineCompletionTriggerKind, LanguageServerId, OneOf};
use project::{
    LspStore,
    lsp_store::inline_completion::{InlineCompletionItem, StringValue},
};
use snippet::Snippet;
use text::{Bias, BufferSnapshot, LineEnding};
use ui::IconName;
use util::ResultExt as _;

pub struct LspEditPredictionDelegate {
    store: Entity<LspStore>,
    pending: Option<Task<()>>,
    completion: Option<Completion>,
}

struct Completion {
    server_id: LanguageServerId,
    version: clock::Global,
    cursor: Anchor,
    edit: CompletionEdit,
    preview: EditPreview,
}

struct CompletionEdit {
    range: Range<Anchor>,
    text: Arc<str>,
    snippet: Option<Snippet>,
    command: Option<lsp::Command>,
}

impl CompletionEdit {
    fn from_item(
        item: InlineCompletionItem,
        cursor: Anchor,
        snapshot: &BufferSnapshot,
    ) -> Option<Self> {
        let cursor = cursor.to_offset(snapshot);
        let mut range = if let Some(range) = item.range {
            let start = point_from_lsp(range.start);
            let end = point_from_lsp(range.end);
            if start.0.row != end.0.row
                || snapshot.clip_point_utf16(start, Bias::Left) != start.0
                || snapshot.clip_point_utf16(end, Bias::Right) != end.0
            {
                return None;
            }
            let range = start.0.to_offset(snapshot)..end.0.to_offset(snapshot);
            if !(range.start..=range.end).contains(&cursor) {
                return None;
            }
            range
        } else {
            cursor..cursor
        };

        let (mut text, mut snippet) = match item.insert_text {
            OneOf::Left(mut text) => {
                LineEnding::normalize(&mut text);
                (text, None)
            }
            OneOf::Right(StringValue::Snippet(mut source)) => {
                LineEnding::normalize(&mut source);
                let snippet = Snippet::parse(&source).log_err()?;
                (snippet.text.clone(), Some(snippet))
            }
        };
        let replaced = snapshot.text_for_range(range.clone()).collect::<String>();
        let filter = item
            .filter_text
            .as_deref()
            .filter(|text| !text.is_empty())
            .unwrap_or(&text);
        if !filter.starts_with(&replaced) || text == replaced {
            return None;
        }

        // Show just the new suffix as ghost text, retaining any tabstops in the prefix.
        if !replaced.is_empty()
            && text.starts_with(&replaced)
            && snippet.as_ref().is_none_or(|snippet| {
                snippet
                    .tabstops
                    .iter()
                    .flat_map(|stop| &stop.ranges)
                    .all(|stop| stop.start >= replaced.len() as isize)
            })
        {
            range.start = range.end;
            text.drain(..replaced.len());
            if let Some(snippet) = &mut snippet {
                snippet.text = text.clone();
                for stop in snippet
                    .tabstops
                    .iter_mut()
                    .flat_map(|stop| &mut stop.ranges)
                {
                    stop.start -= replaced.len() as isize;
                    stop.end -= replaced.len() as isize;
                }
            }
        }
        Some(Self {
            range: snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end),
            text: text.into(),
            snippet,
            command: item.command,
        })
    }
}

impl LspEditPredictionDelegate {
    pub fn new(store: Entity<LspStore>) -> Self {
        Self {
            store,
            pending: None,
            completion: None,
        }
    }
}

impl EditPredictionDelegate for LspEditPredictionDelegate {
    fn name() -> &'static str {
        "lsp"
    }

    fn display_name() -> &'static str {
        "Language Server"
    }

    fn show_predictions_in_menu() -> bool {
        true
    }

    fn supports_jump_to_edit() -> bool {
        false
    }

    fn icons(&self, _: &App) -> EditPredictionIconSet {
        EditPredictionIconSet::new(IconName::BoltOutlined)
    }

    fn is_enabled(&self, buffer: &Entity<Buffer>, _: Anchor, cx: &App) -> bool {
        self.store
            .read(cx)
            .supports_inline_completions(buffer.read(cx), cx)
    }

    fn is_refreshing(&self, _: &App) -> bool {
        self.pending.is_some()
    }

    fn refresh(
        &mut self,
        buffer: Entity<Buffer>,
        cursor: Anchor,
        debounce: Duration,
        trigger: EditPredictionRequestTrigger,
        cx: &mut Context<Self>,
    ) {
        let trigger_kind = if trigger == EditPredictionRequestTrigger::Explicit {
            InlineCompletionTriggerKind::Invoked
        } else {
            InlineCompletionTriggerKind::Automatic
        };
        let store = self.store.clone();
        let version = buffer.read(cx).version();
        self.pending = Some(cx.spawn(async move |this, cx| {
            if !debounce.is_zero() {
                cx.background_executor().timer(debounce).await;
            }
            let completion = async {
                let snapshot = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
                if snapshot.version() != &version {
                    return None;
                }
                let position = cursor.to_point_utf16(&snapshot);
                let (server_id, items) = store
                    .update(cx, |store, cx| {
                        store.inline_completions(&buffer, position, trigger_kind, cx)
                    })
                    .await
                    .log_err()??;
                let edit = items
                    .into_iter()
                    .find_map(|item| CompletionEdit::from_item(item, cursor, &snapshot))?;
                let preview = buffer
                    .read_with(cx, |buffer, cx| {
                        if buffer.as_text_snapshot().version() != &version {
                            return None;
                        }
                        Some(buffer.preview_edits(
                            Arc::from([(edit.range.clone(), edit.text.clone())]),
                            cx,
                        ))
                    })?
                    .await;
                Some(Completion {
                    server_id,
                    version,
                    cursor,
                    edit,
                    preview,
                })
            }
            .await;
            this.update(cx, |this, cx| {
                this.pending = None;
                this.completion = completion;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn snippet(&self) -> Option<Snippet> {
        self.completion.as_ref()?.edit.snippet.clone()
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        if let Some(completion) = self.completion.take()
            && let Some(command) = completion.edit.command
        {
            self.store
                .update(cx, |store, cx| {
                    store.execute_lsp_command(
                        completion.server_id,
                        command.command,
                        command.arguments.unwrap_or_default(),
                        cx,
                    )
                })
                .detach_and_log_err(cx);
        }
    }

    fn discard(&mut self, _: EditPredictionDiscardReason, _: &mut Context<Self>) {
        self.pending = None;
        self.completion = None;
    }

    fn suggest(
        &mut self,
        buffer: &Entity<Buffer>,
        cursor: Anchor,
        cx: &mut Context<Self>,
    ) -> Option<EditPrediction> {
        let completion = self.completion.as_ref()?;
        let buffer = buffer.read(cx);
        if completion.cursor.buffer_id != buffer.remote_id()
            || buffer.as_text_snapshot().version() != &completion.version
            || cursor.to_offset(buffer) != completion.cursor.to_offset(buffer)
            || !self.store.read(cx).supports_inline_completion_from(
                buffer,
                completion.server_id,
                cx,
            )
        {
            return None;
        }
        Some(EditPrediction::Local {
            id: None,
            edits: vec![(completion.edit.range.clone(), completion.edit.text.clone())],
            cursor_position: None,
            edit_preview: Some(completion.preview.clone()),
        })
    }
}
