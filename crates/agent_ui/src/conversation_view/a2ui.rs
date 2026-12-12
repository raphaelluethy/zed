mod protocol;
mod surface;

use super::ThreadView;
use acp_thread::{AcpThreadEvent, AgentThreadEntry, AssistantMessageChunk, ContentBlockView};
use agent_client_protocol::v2::schema as acp;
use editor::{Editor, EditorEvent};
use gpui::{Focusable, WeakEntity};
use serde_json::Value;
pub(super) use surface::Transcript;
use surface::{Node, Position, fenced_payload};
use ui::{Checkbox, Divider, prelude::*};
use util::ResultExt;

pub(super) fn payload<'a>(block: ContentBlockView<'a>, cx: &'a App) -> Option<&'a str> {
    if let Some((resource, _)) = block.embedded_resource() {
        let acp::EmbeddedResourceResource::TextResourceContents(text) = &resource.resource else {
            return None;
        };
        let mime_type: &str = text.mime_type.as_ref()?.as_ref();
        return mime_type
            .split(';')
            .next()?
            .trim()
            .eq_ignore_ascii_case("application/a2ui+json")
            .then_some(&text.text);
    }
    fenced_payload(block.text_content(cx)?)
}

fn payloads<'a>(
    index: usize,
    entry: &'a AgentThreadEntry,
    cx: &'a App,
) -> impl Iterator<Item = (Position, &'a str)> {
    let chunks = match entry {
        AgentThreadEntry::AssistantMessage(message) if !message.is_subagent_output => {
            message.chunks.as_slice()
        }
        _ => &[],
    };
    chunks
        .iter()
        .enumerate()
        .filter_map(|(chunk_index, chunk)| match chunk {
            AssistantMessageChunk::Message { block, .. } => Some((chunk_index, block)),
            AssistantMessageChunk::Thought { .. } => None,
        })
        .flat_map(move |(chunk_index, content)| {
            content
                .blocks()
                .enumerate()
                .filter_map(move |(block_index, block)| {
                    Some(((index, chunk_index, block_index), payload(block, cx)?))
                })
        })
}

impl ThreadView {
    pub(super) fn sync_a2ui(&mut self, event: &AcpThreadEvent, cx: &mut Context<Self>) {
        let Some(transcript) = self.a2ui.get_mut() else {
            return;
        };
        let entries = self.thread.read(cx).entries();
        let changed = match event {
            AcpThreadEvent::NewEntry => entries.len().checked_sub(1),
            AcpThreadEvent::EntryUpdated(index) => Some(*index),
            AcpThreadEvent::EntriesRemoved(range) => {
                if transcript
                    .records
                    .last_key_value()
                    .is_none_or(|(last, _)| last.0 < range.start)
                {
                    return;
                }
                None
            }
            _ => return,
        };
        if let Some(index) = changed
            && let Some(entry) = entries.get(index)
            && let Some(stale) = transcript.sync_entry(index, payloads(index, entry, cx))
        {
            for index in stale {
                self.list_state.remeasure_items(index..index + 1);
            }
        } else {
            self.a2ui.take();
            self.list_state
                .remeasure_items(0..self.list_state.item_count());
        }
    }

    pub(super) fn render_a2ui(
        &self,
        position: Position,
        fallback: impl FnOnce() -> AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        // The list is virtualized. The first visible block can reference an offscreen createSurface.
        let transcript = self.a2ui.get_or_init(|| {
            let mut transcript = Box::<Transcript>::default();
            for (index, entry) in self.thread.read(cx).entries().iter().enumerate() {
                for (position, source) in payloads(index, entry, cx) {
                    transcript.append(position, source);
                }
            }
            transcript
        });
        let record = transcript.records.get(&position);
        let error = match record {
            Some(record) => record.error.as_deref(),
            None => Some("A2UI size or history limit reached"),
        };
        if let Some(error) = error {
            return v_flex()
                .gap_1()
                .child(
                    Label::new(format!("Cannot display A2UI · {error}"))
                        .color(Color::Warning)
                        .size(LabelSize::Small),
                )
                .child(fallback())
                .into_any_element();
        }

        let mut views = transcript
            .views
            .iter()
            .filter(|(_, view)| view.position == position)
            .peekable();
        if views.peek().is_none() {
            let message = if record.is_some_and(|record| record.deleted) {
                "Agent UI removed"
            } else {
                "Agent UI updated below"
            };
            return Label::new(message)
                .color(Color::Muted)
                .size(LabelSize::Small)
                .into_any_element();
        }

        v_flex()
            .gap_2()
            .children(views.map(|(id, view)| {
                v_flex()
                    .id(format!("a2ui-{id}"))
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().elevated_surface_background)
                    .child(
                        Label::new(format!("Agent UI · {}", self.agent_display_name))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(render_node(&view.root, id, position, cx))
                    .when_some(view.error.as_ref(), |this, error| {
                        this.child(Label::new(error.clone()).color(Color::Error))
                    })
            }))
            .into_any_element()
    }

    fn edit_a2ui(
        &mut self,
        id: &str,
        position: Position,
        path: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        if let Some(transcript) = self.a2ui.get_mut() {
            transcript.edit(id, position, path, value);
            self.list_state.remeasure_items(position.0..position.0 + 1);
            cx.notify();
        }
    }

    fn draft_a2ui_action(
        &mut self,
        id: &str,
        position: Position,
        component_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transcript) = self.a2ui.get_mut() else {
            return;
        };
        let editor = self.message_editor.read(cx).editor().read(cx);
        let action = if self.editing_message.is_some()
            || !editor.is_empty(cx)
            || editor.read_only(cx)
            || self.is_loading_contents
        {
            Err(anyhow::anyhow!(
                "Finish your current draft before preparing an action."
            ))
        } else {
            transcript.action(id, position, component_id)
        };
        let Some(view) = transcript
            .views
            .get_mut(id)
            .filter(|view| view.position == position)
        else {
            return;
        };
        match action {
            Ok(text) => {
                view.error = None;
                self.message_editor
                    .update(cx, |editor, cx| editor.insert_text(&text, window, cx));
                window.focus(&self.message_editor.focus_handle(cx), cx);
            }
            Err(error) => view.error = Some(error.to_string()),
        }
        self.list_state.remeasure_items(position.0..position.0 + 1);
        cx.notify();
    }
}

fn render_node(
    node: &Node,
    surface_id: &str,
    position: Position,
    cx: &Context<ThreadView>,
) -> AnyElement {
    match node {
        Node::Pending => Label::new("Waiting for agent UI…")
            .color(Color::Muted)
            .into_any_element(),
        Node::Container {
            row,
            card,
            children,
        } => {
            let container = if *row { h_flex().flex_wrap() } else { v_flex() };
            container
                .min_w_0()
                .gap_2()
                .when(*card, |this| {
                    this.p_2()
                        .rounded_md()
                        .bg(cx.theme().colors().panel_background)
                })
                .children(
                    children
                        .iter()
                        .map(|child| render_node(child, surface_id, position, cx)),
                )
                .into_any_element()
        }
        Node::Divider => Divider::horizontal().into_any_element(),
        Node::Text { text, variant } => div()
            .min_w_0()
            .when(
                matches!(variant.as_str(), "h1" | "h2" | "h3" | "h4" | "h5"),
                |this| this.font_weight(gpui::FontWeight::SEMIBOLD),
            )
            .when(variant == "caption", |this| {
                this.text_sm().text_color(cx.theme().colors().text_muted)
            })
            .child(text.clone())
            .into_any_element(),
        Node::Button {
            id,
            text,
            primary,
            enabled,
        } => {
            let component_id = id.clone();
            let surface_id = surface_id.to_owned();
            Button::new(id.clone(), text.clone())
                .style(if *primary {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Outlined
                })
                .disabled(!*enabled || text.is_empty())
                .tooltip(ui::Tooltip::text(
                    "Prepare an action to review in the message editor",
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.draft_a2ui_action(&surface_id, position, &component_id, window, cx);
                }))
                .into_any_element()
        }
        Node::CheckBox {
            id,
            label,
            path,
            checked,
        } => {
            let surface_id = surface_id.to_owned();
            let path = path.clone();
            Checkbox::new(id.clone(), (*checked).into())
                .label(label.clone())
                .on_click(cx.listener(move |this, state: &ToggleState, _, cx| {
                    this.edit_a2ui(
                        &surface_id,
                        position,
                        &path,
                        Value::Bool(state.selected()),
                        cx,
                    );
                }))
                .into_any_element()
        }
        Node::TextField {
            id,
            label,
            path,
            text,
        } => v_flex()
            .gap_1()
            .min_w_0()
            .child(Label::new(label.clone()).size(LabelSize::Small))
            .child(TextField {
                thread: cx.weak_entity(),
                id: id.clone(),
                surface: surface_id.to_owned(),
                position,
                path: path.clone(),
                text: text.clone(),
            })
            .into_any_element(),
    }
}

#[derive(IntoElement)]
struct TextField {
    thread: WeakEntity<ThreadView>,
    id: String,
    surface: String,
    position: Position,
    path: String,
    text: String,
}

impl RenderOnce for TextField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let editor = window.use_keyed_state(
            (ElementId::from(self.id), self.path.clone()),
            cx,
            |window, cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(self.text.clone(), window, cx);
                cx.subscribe_self(move |editor: &mut Editor, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::Edited { .. }) {
                        let text = editor.text(cx);
                        self.thread
                            .update(cx, |thread, cx| {
                                thread.edit_a2ui(
                                    &self.surface,
                                    self.position,
                                    &self.path,
                                    Value::String(text),
                                    cx,
                                );
                            })
                            .log_err();
                    }
                })
                .detach();
                editor
            },
        );
        if editor.read(cx).text(cx) != self.text {
            editor.update(cx, |editor, cx| editor.set_text(self.text, window, cx));
        }
        div()
            .min_w_0()
            .p_1p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .child(editor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp_thread::{AssistantMessage, MessageContent, MessageIdentity};
    use language::LanguageRegistry;
    use std::sync::Arc;
    use util::paths::PathStyle;

    #[gpui::test]
    fn only_complete_assistant_payloads_are_renderable(cx: &mut gpui::TestAppContext) {
        crate::test_support::init_test(cx);
        cx.update(|cx| {
            let languages = Arc::new(LanguageRegistry::test(cx.background_executor().clone()));
            let mut block =
                MessageContent::new("```a2ui\n{}".into(), &languages, PathStyle::local(), cx);
            assert!(block.blocks().all(|block| payload(block, cx).is_none()));
            block.append("\n```".into(), &languages, PathStyle::local(), cx);
            for mime in ["text/plain", "application/a2ui+json; charset=utf-8"] {
                block.append(
                    acp::ContentBlock::Resource(acp::EmbeddedResource::new(
                        acp::EmbeddedResourceResource::TextResourceContents(
                            acp::TextResourceContents::new("[]", "test://surface")
                                .mime_type(mime.to_owned()),
                        ),
                    )),
                    &languages,
                    PathStyle::local(),
                    cx,
                );
            }
            let mut entry = AgentThreadEntry::AssistantMessage(AssistantMessage {
                chunks: vec![
                    AssistantMessageChunk::Thought {
                        identity: MessageIdentity::Legacy(None),
                        meta: None,
                        block: MessageContent::new(
                            "```a2ui\nsecret\n```".into(),
                            &languages,
                            PathStyle::local(),
                            cx,
                        ),
                    },
                    AssistantMessageChunk::Message {
                        identity: MessageIdentity::Legacy(None),
                        meta: None,
                        block,
                    },
                ],
                indented: false,
                is_subagent_output: false,
            });
            assert_eq!(
                payloads(2, &entry, cx).collect::<Vec<_>>(),
                [((2, 1, 0), "{}"), ((2, 1, 2), "[]")]
            );
            if let AgentThreadEntry::AssistantMessage(message) = &mut entry {
                message.is_subagent_output = true;
            }
            assert_eq!(payloads(2, &entry, cx).count(), 0);
        });
    }
}
