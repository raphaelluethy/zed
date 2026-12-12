use super::{Node, Position};
use crate::graph::{self, GraphHost};
use editor::{Editor, EditorEvent};
use gpui::WeakEntity;
use serde_json::Value;
use ui::{Checkbox, Divider, prelude::*};
use util::ResultExt;

pub trait FormHost: GraphHost {
    fn edit_a2ui(
        &mut self,
        id: &str,
        position: Position,
        path: &str,
        value: Value,
        cx: &mut Context<Self>,
    );
    fn draft_a2ui_action(
        &mut self,
        id: &str,
        position: Position,
        component_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
}

#[derive(IntoElement)]
struct EmbeddedGraph<H: FormHost> {
    thread: WeakEntity<H>,
    key: String,
    source: std::sync::Arc<str>,
}

impl<H: FormHost> RenderOnce for EmbeddedGraph<H> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        graph::render(
            &self.source,
            self.thread.entity_id(),
            self.key,
            &self.thread,
            window,
            cx,
        )
        .unwrap_or_else(|| div().into_any_element())
    }
}

pub fn render_node<H: FormHost>(
    node: &Node,
    surface_id: &str,
    position: Position,
    cx: &Context<H>,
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
        Node::Graph { id, source } => EmbeddedGraph {
            thread: cx.weak_entity(),
            key: format!("{}:{surface_id}:{id}", surface_id.len()),
            source: source.clone(),
        }
        .into_any_element(),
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
struct TextField<H: FormHost> {
    thread: WeakEntity<H>,
    id: String,
    surface: String,
    position: Position,
    path: String,
    text: String,
}

impl<H: FormHost> RenderOnce for TextField<H> {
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
