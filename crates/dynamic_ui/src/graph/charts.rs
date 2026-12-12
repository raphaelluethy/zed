use super::{CodeGraph, GraphHost, Kind, Node};
use gpui::{FontWeight, PathBuilder, canvas, point};
use ui::prelude::*;
use util::ResultExt as _;

#[derive(Clone, Copy)]
struct Axis {
    min: f64,
    max: f64,
}

impl Axis {
    fn range(values: impl Iterator<Item = f64>) -> Self {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for value in values {
            min = min.min(value);
            max = max.max(value);
        }
        if min == max {
            let padding = (min.abs() * 0.1).max(1.);
            min -= padding;
            max += padding;
        }
        Self { min, max }
    }

    fn fraction(self, value: f64) -> f32 {
        ((value - self.min) / (self.max - self.min)) as f32
    }

    fn tick(self, fraction: f64) -> String {
        let value = self.min + fraction * (self.max - self.min);
        if value == 0. {
            return "0".into();
        }
        if !(0.001..1_000_000.).contains(&value.abs()) {
            return format!("{value:.2e}");
        }
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .into()
    }
}

impl<H: GraphHost> CodeGraph<H> {
    pub(super) fn table(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let active = self.hovered.or(self.selected);
        let cell = |value: &str, header: bool, linked: bool| {
            div().min_w_0().flex_1().px_2().py_1p5().child(
                Label::new(value.to_owned())
                    .size(LabelSize::Small)
                    .when(header, |label| label.weight(FontWeight::SEMIBOLD))
                    .when(linked, |label| label.color(Color::Accent))
                    .truncate(),
            )
        };
        v_flex()
            .id("graph-table")
            .debug_selector(|| "code-graph-table".into())
            .w_full()
            .min_h_0()
            .when_else(
                self.origin.is_none(),
                |this| this.flex_1(),
                |this| this.max_h(px(440.)),
            )
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .bg(colors.editor_background)
            .child(
                v_flex()
                    .flex_none()
                    .w_full()
                    .min_w(px(112. * self.graph.columns.len() as f32))
                    .child(
                        h_flex().bg(colors.panel_background).children(
                            self.graph
                                .columns
                                .iter()
                                .map(|name| cell(name, true, false)),
                        ),
                    )
                    .children(self.graph.nodes.iter().enumerate().map(|(index, node)| {
                        self.node_base(index, node, node.location().as_deref(), cx)
                            .flex_row()
                            .items_center()
                            .border_t_1()
                            .border_color(colors.border_variant)
                            .when(active == Some(index), |row| row.bg(colors.element_hover))
                            .child(cell(&node.label, false, node.file.is_some()))
                            .children(node.cells.iter().map(|text| cell(text, false, false)))
                    })),
            )
    }

    pub(super) fn plot(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let accent = Color::Accent.color(cx);
        let line = self.graph.kind == Kind::Line;
        let active = self.hovered.or(self.selected);
        let graph = &self.graph;
        let x = Axis::range(graph.nodes.iter().filter_map(|node| node.x_value));
        let y = Axis::range(graph.nodes.iter().filter_map(|node| node.value));
        let coordinates = move |node: &Node| {
            point(
                x.fraction(node.x_value.unwrap_or_default()),
                1. - y.fraction(node.value.unwrap_or_default()),
            )
        };
        let selected = active.and_then(|index| graph.nodes.get(index));
        let caption = selected
            .map(|node| format!("{}  ·  {}", node.label, self.coordinates(node)))
            .unwrap_or_else(|| {
                format!(
                    "{}  ×  {}",
                    graph.x_unit.as_deref().unwrap_or("X"),
                    graph.unit.as_deref().unwrap_or("Y")
                )
            });
        let data = graph.clone();
        v_flex()
            .debug_selector(move || {
                if line {
                    "code-graph-line".into()
                } else {
                    "code-graph-scatter".into()
                }
            })
            .w_full()
            .min_w_0()
            .bg(colors.editor_background)
            .when_else(
                self.origin.is_none(),
                |this| this.flex_1().min_h_0(),
                |this| this.h(px(264.)),
            )
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .child(Label::new(caption).size(LabelSize::Small).truncate()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .mt_4()
                    .mb(px(34.))
                    .ml(px(76.))
                    .mr(px(42.))
                    .children((0..=4).map(|tick| {
                        let fraction = tick as f64 / 4.;
                        div()
                            .absolute()
                            .top(relative(1. - fraction as f32))
                            .w_full()
                            .h(px(1.))
                            .bg(colors.border_variant)
                            .child(
                                div()
                                    .absolute()
                                    .left(px(-74.))
                                    .top(px(-10.))
                                    .w(px(63.))
                                    .text_right()
                                    .child(
                                        Label::new(y.tick(fraction))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            )
                    }))
                    .children([0., 0.5, 1.].map(|fraction| {
                        div()
                            .absolute()
                            .left(relative(fraction as f32))
                            .ml(px(-38.))
                            .bottom(px(-26.))
                            .w(px(76.))
                            .text_center()
                            .child(
                                Label::new(x.tick(fraction))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                    }))
                    .when(line && data.nodes.len() > 1, |this| {
                        this.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    let mut path = PathBuilder::stroke(px(2.));
                                    for (index, node) in data.nodes.iter().enumerate() {
                                        let p = coordinates(node);
                                        let position = bounds.origin
                                            + point(
                                                bounds.size.width * p.x,
                                                bounds.size.height * p.y,
                                            );
                                        if index == 0 {
                                            path.move_to(position);
                                        } else {
                                            path.line_to(position);
                                        }
                                    }
                                    if let Some(path) = path.build().log_err() {
                                        window.paint_path(path, accent.opacity(0.8));
                                    }
                                },
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                    })
                    .children(graph.nodes.iter().enumerate().map(|(index, node)| {
                        let position = coordinates(node);
                        self.node_base(index, node, node.location().as_deref(), cx)
                            .absolute()
                            .left(relative(position.x))
                            .top(relative(position.y))
                            .ml(px(-10.))
                            .mt(px(-10.))
                            .size(px(20.))
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .size(px(if active == Some(index) { 14. } else { 10. }))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(colors.editor_background)
                                    .bg(accent),
                            )
                    })),
            )
    }

    pub(super) fn coordinates(&self, node: &Node) -> String {
        format!(
            "{}{} · {}",
            node.x_value.unwrap_or_default(),
            self.graph
                .x_unit
                .as_ref()
                .map(|unit| format!(" {unit}"))
                .unwrap_or_default(),
            self.measurement(node.value.unwrap_or_default())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Axis;

    #[test]
    fn plot_coordinates_preserve_signed_ranges_and_constant_series() {
        let signed = Axis::range([-9., 3., 7.].into_iter());
        assert_eq!(signed.fraction(3.), 0.75);
        assert_eq!(signed.tick(0.5), "-1");
        for value in [0., 5., -2., 1e12] {
            let constant = Axis::range([value, value].into_iter());
            assert_eq!(constant.fraction(value), 0.5);
        }
    }
}
