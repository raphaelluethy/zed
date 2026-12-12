use super::Node;
use crate::graph::{self, GraphHost};
use gpui::WeakEntity;
use ui::{Divider, prelude::*};

#[derive(IntoElement)]
struct EmbeddedGraph<H: GraphHost> {
    thread: WeakEntity<H>,
    key: String,
    source: std::sync::Arc<str>,
}

impl<H: GraphHost> RenderOnce for EmbeddedGraph<H> {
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

pub fn render_node<H: GraphHost>(node: &Node, surface_id: &str, cx: &Context<H>) -> AnyElement {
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
                        .map(|child| render_node(child, surface_id, cx)),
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
    }
}
