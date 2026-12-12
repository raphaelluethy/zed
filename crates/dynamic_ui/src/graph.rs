mod charts;
mod model;

use std::{collections::BTreeSet, rc::Rc};

use anyhow::{Context as _, Result, ensure};
use editor::{Editor, scroll::Autoscroll};
use gpui::{
    Entity, EntityId, EventEmitter, FocusHandle, Focusable, FontWeight, MouseButton, PathBuilder,
    Point, ScrollHandle, Stateful, WeakEntity, canvas, point,
};
use model::{Edge, Graph, Kind, MAX_BYTES, NODE_HEIGHT, NODE_WIDTH, Node};
use project::{Project, ProjectEntryId, ProjectPath, WorktreeId};
use ui::{CopyButton, Tooltip, prelude::*};
use util::{ResultExt, rel_path::RelPath};
use workspace::{
    ItemNavHistory, Workspace,
    item::{Item, ItemEvent},
};

pub trait GraphHost: Sized + 'static {
    fn graph_workspace(&self) -> WeakEntity<Workspace>;
    fn last_graph(&self) -> Option<&Entity<CodeGraph<Self>>>;
    fn remember_graph(&mut self, graph: Entity<CodeGraph<Self>>);
    fn reveal_editor(workspace: &Workspace, window: &Window, cx: &mut App) -> Option<EntityId>;
}

const MIN_ZOOM: f32 = 0.65;
const MAX_ZOOM: f32 = 1.75;

struct CachedGraph<H: GraphHost> {
    source: SharedString,
    view: Option<Entity<CodeGraph<H>>>,
}

pub fn render<H: GraphHost>(
    source: &str,
    message: EntityId,
    offset: impl Into<ElementId>,
    thread: &WeakEntity<H>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    if source.len() > MAX_BYTES {
        return None;
    }

    // A hidden Agent tab loses GPUI element state. Keep just the last graph
    // used for navigation on its thread, keyed by the exact fence and source.
    let offset = offset.into();
    let owner = thread.upgrade()?;
    let owner = owner.read(cx);
    if let Some(view) = owner.last_graph() {
        let graph = view.read(cx);
        if graph
            .origin
            .as_ref()
            .is_some_and(|origin| origin.message == message && origin.offset == offset)
            && graph.source.as_str() == source
        {
            return Some(view.clone().into_any_element());
        }
    }
    let workspace = owner.graph_workspace();
    // A streaming edit may replace a fence without moving its source offset.
    let build = |cx: &mut App| {
        let source: SharedString = source.into();
        let view = Graph::parse(&source).ok().map(|graph| {
            cx.new(|cx| {
                let origin = GraphOrigin {
                    thread: thread.clone(),
                    message,
                    offset: offset.clone(),
                };
                CodeGraph::new(
                    Rc::new(graph),
                    source.clone(),
                    workspace.clone(),
                    Some(origin),
                    cx,
                )
            })
        });
        CachedGraph { source, view }
    };
    let cache = window.with_id(("agent-graph", message), |window| {
        window.use_keyed_state(offset.clone(), cx, |_, cx| build(cx))
    });
    if cache.read(cx).source.as_str() != source {
        cache.update(cx, |cache, cx| *cache = build(cx));
    }
    cache
        .read(cx)
        .view
        .clone()
        .map(|view| view.into_any_element())
}

struct GraphOrigin<H: GraphHost> {
    thread: WeakEntity<H>,
    message: EntityId,
    offset: ElementId,
}

pub struct CodeGraph<H: GraphHost> {
    graph: Rc<Graph>,
    source: SharedString,
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    origin: Option<GraphOrigin<H>>,
    nav_history: Option<ItemNavHistory>,
    hovered: Option<usize>,
    selected: Option<usize>,
    error: Option<SharedString>,
    zoom: Option<f32>,
    available_width: f32,
    scroll: ScrollHandle,
    drag_origin: Option<Point<Pixels>>,
}

enum FileLookup {
    Found(ProjectPath),
    Expand(WorktreeId, ProjectEntryId),
}

fn lookup_file(project: &Project, path: &RelPath, cx: &App) -> Result<FileLookup> {
    let mut found = None;
    for worktree in project.visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        let relative = path
            .strip_prefix(worktree.root_name())
            .ok()
            .filter(|relative| *relative != path);
        'candidate: for candidate in std::iter::once(path).chain(relative) {
            // Check every parent before requesting a scan. In particular, a
            // symlink to an unindexed directory must never be expanded.
            for ancestor in candidate.ancestors().rev() {
                let Some(entry) = worktree.entry_for_path(ancestor) else {
                    continue 'candidate;
                };
                if entry.canonical_path.is_some() || entry.is_external || entry.is_fifo {
                    continue 'candidate;
                }
                if ancestor == candidate {
                    if entry.is_file() {
                        ensure!(found.is_none(), "File matches multiple project paths");
                        found = Some(ProjectPath {
                            worktree_id: worktree.id(),
                            path: entry.path.clone(),
                        });
                    }
                } else if entry.kind.is_unloaded() {
                    return Ok(FileLookup::Expand(worktree.id(), entry.id));
                }
            }
        }
    }
    found
        .map(FileLookup::Found)
        .context("No matching regular file in this project")
}

async fn resolve_file(
    project: &Entity<Project>,
    file: &str,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<ProjectPath> {
    let path = RelPath::from_unix_str(file)?;
    let mut expanded = BTreeSet::new();
    // Recheck all roots after each asynchronous scan, including already
    // matched files. Another root might contain an ambiguous destination.
    loop {
        match project.read_with(cx, |project, cx| lookup_file(project, path, cx))? {
            FileLookup::Found(path) => return Ok(path),
            FileLookup::Expand(worktree, entry) => {
                ensure!(
                    expanded.len() < 32 && expanded.insert((worktree, entry)),
                    "Cannot resolve this path within the directory scan limit"
                );
                project
                    .update(cx, |project, cx| project.expand_entry(worktree, entry, cx))
                    .context("Project directory is no longer available")?
                    .await?;
            }
        }
    }
}

impl Node {
    fn location(&self) -> Option<String> {
        self.file.as_ref().map(|file| match self.line {
            Some(line) => format!("{file}:{line}"),
            None => file.clone(),
        })
    }
}

impl<H: GraphHost> CodeGraph<H> {
    fn new(
        graph: Rc<Graph>,
        source: SharedString,
        workspace: WeakEntity<Workspace>,
        origin: Option<GraphOrigin<H>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            graph,
            source,
            workspace,
            focus: cx.focus_handle(),
            origin,
            nav_history: None,
            hovered: None,
            selected: None,
            error: None,
            zoom: None,
            available_width: 0.,
            scroll: ScrollHandle::new(),
            drag_origin: None,
        }
    }

    fn open_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        let graph = self.graph.clone();
        let source = self.source.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    H::reveal_editor(workspace, window, cx);
                    let existing = workspace
                        .items_of_type::<Self>(cx)
                        .find(|tab| tab.read(cx).source == source);
                    if let Some(existing) = existing {
                        workspace.activate_item(&existing, true, true, window, cx);
                        return;
                    }
                    let workspace_handle = cx.weak_entity();
                    let tab = cx.new(|cx| Self::new(graph, source, workspace_handle, None, cx));
                    workspace.add_item_to_active_pane(Box::new(tab), None, true, window, cx);
                })
                .log_err();
        });
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(index);
        self.error = None;
        cx.notify();
        let Some(node) = self.graph.nodes.get(index) else {
            return;
        };
        let Some(file) = node.file.clone() else {
            return;
        };
        let line = node.line;
        let graph_tab = if let Some(origin) = &self.origin {
            let graph = cx.entity();
            origin
                .thread
                .update(cx, |thread, _| thread.remember_graph(graph))
                .log_err();
            None
        } else {
            Some(cx.entity_id())
        };
        self.hovered = None;
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<()> = async {
                let project =
                    workspace.read_with(cx, |workspace, _| workspace.project().clone())?;
                let path = resolve_file(&project, &file, cx).await?;
                let (open, from_tab) = workspace.update_in(cx, |workspace, window, cx| {
                    let host = graph_tab.or_else(|| H::reveal_editor(workspace, window, cx));
                    let pane = host
                        .and_then(|item| workspace.pane_for_item_id(item))
                        .map(|pane| pane.downgrade());
                    (
                        workspace.open_path(path, pane, true, window, cx),
                        host.is_some(),
                    )
                })?;
                let item = open.await?;
                if let Some(line) = line
                    && let Some(editor) = item.downcast::<Editor>()
                {
                    editor.update_in(cx, |editor, window, cx| {
                        if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                            let point = buffer
                                .read(cx)
                                .snapshot()
                                .point_from_external_input(line.saturating_sub(1), 0);
                            // Back should return directly to the graph even for a
                            // long jump from the editor's previous cursor position.
                            if from_tab {
                                editor.go_to_singleton_buffer_point_silently(point, window, cx);
                            } else {
                                editor.go_to_singleton_buffer_point(point, window, cx);
                            }
                            editor.request_autoscroll(Autoscroll::center(), cx);
                        }
                    })?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    if this.selected == Some(index) {
                        this.error = Some(format!("Cannot open {file} · {error}").into());
                        cx.notify();
                    }
                })
                .log_err();
            }
        })
        .detach();
    }

    fn scale(&self) -> f32 {
        self.zoom.unwrap_or_else(|| {
            if self.available_width > 0. {
                (self.available_width / self.graph.width).clamp(MIN_ZOOM, 1.)
            } else {
                1.
            }
        })
    }

    fn zoom_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        let old_scale = self.scale();
        self.zoom = if delta == 0. {
            None
        } else {
            Some((old_scale + delta).clamp(MIN_ZOOM, MAX_ZOOM))
        };
        let center = self.scroll.bounds().size.center();
        self.scroll
            .set_offset(center + (self.scroll.offset() - center) * (self.scale() / old_scale));
        cx.notify();
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap_1()
            .p_1()
            .pl_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(IconName::GitGraph)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(self.graph.title.clone())
                        .truncate()
                        .weight(FontWeight::MEDIUM),
                ),
            )
            .when(self.graph.kind == Kind::Flow, |this| {
                let zoom = self.scale();
                this.child(
                    IconButton::new("zoom-out", IconName::Dash)
                        .disabled(zoom <= MIN_ZOOM)
                        .aria_label("Zoom Out")
                        .tooltip(Tooltip::text("Zoom Out"))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_by(-0.15, cx))),
                )
                .child(
                    Button::new("fit-width", format!("{:.0}%", zoom * 100.))
                        .label_size(LabelSize::Small)
                        .tooltip(Tooltip::text("Fit Graph to Width"))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_by(0., cx))),
                )
                .child(
                    IconButton::new("zoom-in", IconName::Plus)
                        .disabled(zoom >= MAX_ZOOM)
                        .aria_label("Zoom In")
                        .tooltip(Tooltip::text("Zoom In"))
                        .on_click(cx.listener(|this, _, _, cx| this.zoom_by(0.15, cx))),
                )
            })
            .child(
                CopyButton::new("copy-graph", self.source.clone()).tooltip_label("Copy Graph JSON"),
            )
            .when(self.origin.is_some(), |header| {
                header.child(
                    div().debug_selector(|| "code-graph-expand".into()).child(
                        IconButton::new("open-graph-tab", IconName::Maximize)
                            .aria_label("Open Graph in Tab")
                            .tooltip(Tooltip::text("Open Graph in Tab"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_tab(window, cx))),
                    ),
                )
            })
    }

    fn node_base(
        &self,
        index: usize,
        node: &Node,
        location: Option<&str>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let value = match self.graph.kind {
            Kind::Table => Some(node.cells.join(" · ")),
            Kind::Line | Kind::Scatter => Some(self.coordinates(node)),
            _ => node.value.map(|value| self.measurement(value)),
        };
        let tooltip = [
            Some(node.label.as_str()),
            value.as_deref(),
            node.detail.as_deref(),
            location,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        v_flex()
            .id(("graph-node", index))
            .debug_selector(move || format!("code-graph-node-{index}"))
            .cursor_pointer()
            .role(if node.file.is_some() {
                gpui::Role::Link
            } else {
                gpui::Role::Button
            })
            .aria_label(tooltip.clone())
            .tooltip(Tooltip::text(tooltip))
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                let next = if *hovered {
                    Some(index)
                } else {
                    this.hovered.filter(|old| *old != index)
                };
                if this.hovered != next {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.origin.is_none() {
                        this.focus.focus(window, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.select(index, window, cx);
            }))
    }

    fn measurement(&self, value: f64) -> String {
        match &self.graph.unit {
            Some(unit) => format!("{value} {unit}"),
            None => value.to_string(),
        }
    }

    fn bars(&self, cx: &Context<Self>) -> impl IntoElement {
        let maximum = self
            .graph
            .nodes
            .iter()
            .filter_map(|node| node.value)
            .fold(0., f64::max);
        let colors = cx.theme().colors();
        let accent = Color::Accent.color(cx);
        v_flex()
            .id("graph-bars")
            .debug_selector(|| "code-graph-bars".into())
            .w_full()
            .min_h_0()
            .when_else(
                self.origin.is_none(),
                |this| this.flex_1(),
                |this| this.max_h(px(440.)),
            )
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.scroll)
            .bg(colors.editor_background)
            .p_2()
            .gap_1()
            .children(self.graph.nodes.iter().enumerate().map(|(index, node)| {
                let location = node.location();
                let active = self.hovered.or(self.selected) == Some(index);
                let value = node.value.unwrap_or_default();
                let fraction = if maximum > 0. {
                    (value / maximum) as f32
                } else {
                    0.
                };
                self.node_base(index, node, location.as_deref(), cx)
                    .w_full()
                    .flex_none()
                    .p_2()
                    .gap_1()
                    .rounded_md()
                    .when(active, |this| this.bg(colors.element_hover))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(node.label.clone())
                                        .weight(FontWeight::MEDIUM)
                                        .truncate(),
                                ),
                            )
                            .child(
                                Label::new(self.measurement(value))
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(7.))
                            .rounded_full()
                            .bg(colors.element_background)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(if active { accent } else { accent.opacity(0.78) }),
                            ),
                    )
                    .when_some(location, |this, path| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Icon::new(IconName::FileCode)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                                .child(
                                    Label::new(path)
                                        .color(Color::Accent)
                                        .size(LabelSize::Small)
                                        .truncate_start(),
                                ),
                        )
                    })
            }))
    }

    fn node(&self, index: usize, node: &Node, scale: f32, cx: &Context<Self>) -> impl IntoElement {
        let focus = self.hovered.or(self.selected);
        let active = focus == Some(index);
        let neighbor = focus.is_some_and(|other| {
            self.graph.edges.iter().any(|edge| {
                (edge.from == index && edge.to == other) || (edge.to == index && edge.from == other)
            })
        });
        let colors = cx.theme().colors();
        let accent = Color::Accent.color(cx);
        let location = node.location();
        let font_size = (14. * scale).max(11.);
        let small = (12. * scale).max(10.);
        self.node_base(index, node, location.as_deref(), cx)
            .absolute()
            .left(px(node.x * scale))
            .top(px(node.y * scale))
            .w(px(NODE_WIDTH * scale))
            .h(px(NODE_HEIGHT * scale))
            .justify_center()
            .px(px(12. * scale))
            .gap(px(3. * scale))
            .rounded_lg()
            .border_1()
            .border_color(if active {
                accent
            } else if neighbor {
                accent.opacity(0.55)
            } else {
                colors.border
            })
            .bg(if active {
                colors.element_hover
            } else {
                colors.panel_background
            })
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(font_size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .line_height(px(font_size + 4. * scale))
                    .child(node.label.clone()),
            )
            .when_some(node.detail.as_ref(), |this, detail| {
                this.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(small))
                        .text_color(colors.text_muted)
                        .line_height(px(small + 3. * scale))
                        .child(detail.clone()),
                )
            })
            .when_some(location, |this, location| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            Icon::new(IconName::FileCode)
                                .size(IconSize::XSmall)
                                .color(Color::Accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_ellipsis_start()
                                .text_size(px(small))
                                .line_height(px(small + 3. * scale))
                                .text_color(accent)
                                .child(location),
                        ),
                )
            })
    }

    fn diagram(&self, scale: f32, cx: &Context<Self>) -> impl IntoElement {
        let focus = self.hovered.or(self.selected);
        let graph = self.graph.clone();
        let colors = cx.theme().colors();
        let accent = Color::Accent.color(cx);
        let neutral = colors.text_muted.opacity(0.75);
        div()
            .relative()
            .flex_none()
            .w(px(graph.width * scale))
            .h(px(graph.height * scale))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let mut normal = None;
                        let mut highlighted = None;
                        for edge in &graph.edges {
                            if let Some(route) = Route::new(&graph, edge) {
                                let stroke = if focus == Some(edge.from) || focus == Some(edge.to) {
                                    highlighted.get_or_insert_with(|| PathBuilder::stroke(px(2.)))
                                } else {
                                    normal.get_or_insert_with(|| PathBuilder::stroke(px(1.25)))
                                };
                                route.append(stroke, bounds.origin, scale);
                            }
                        }
                        for (stroke, color) in [(normal, neutral), (highlighted, accent)] {
                            if let Some(stroke) = stroke
                                && let Some(path) = stroke.build().log_err()
                            {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .children(
                self.graph
                    .edges
                    .iter()
                    .enumerate()
                    .filter_map(|(index, edge)| {
                        let label = edge.label.as_ref()?;
                        let route = Route::new(&self.graph, edge)?;
                        let (x, y) = route.label;
                        let font_size = (12. * scale).max(10.);
                        let width = 104. * scale;
                        Some(
                            h_flex()
                                .absolute()
                                .left(px(x * scale - width / 2.))
                                .top(px(y * scale - (font_size + 4.) / 2.))
                                .w(px(width))
                                .justify_center()
                                .child(
                                    div()
                                        .id(("edge-label", index))
                                        .max_w_full()
                                        .truncate()
                                        .tooltip(Tooltip::text(label.clone()))
                                        .px_1()
                                        .bg(colors.editor_background)
                                        .text_size(px(font_size))
                                        .line_height(px(font_size + 4.))
                                        .text_color(
                                            if focus == Some(edge.from) || focus == Some(edge.to) {
                                                accent
                                            } else {
                                                colors.text_muted
                                            },
                                        )
                                        .child(label.clone()),
                                ),
                        )
                    }),
            )
            .children(
                self.graph
                    .nodes
                    .iter()
                    .enumerate()
                    .map(|(index, node)| self.node(index, node, scale, cx)),
            )
    }

    fn flow(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let scale = self.scale();
        let view = cx.weak_entity();
        div()
            .id("graph-viewport")
            .relative()
            .w_full()
            .min_h_0()
            .when_else(
                self.origin.is_none(),
                |this| this.flex_1(),
                |this| this.h(px(self.graph.height.min(440.))),
            )
            .bg(colors.editor_background)
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .when_else(
                self.drag_origin.is_some(),
                |this| this.cursor_grabbing(),
                |this| this.cursor_grab(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.origin.is_none() {
                        this.focus.focus(window, cx);
                    }
                    this.drag_origin = Some(event.position - this.scroll.offset());
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if let Some(origin) = this.drag_origin
                    && event.dragging()
                {
                    this.scroll.set_offset(event.position - origin);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let width = f32::from(bounds.size.width);
                        view.update(cx, |view, cx| {
                            if width > 0. && (width - view.available_width).abs() > 0.5 {
                                let initial = view.available_width == 0.;
                                view.available_width = width;
                                if view.zoom.is_none() {
                                    let excess = view.graph.width * view.scale() - width;
                                    if initial && excess > 0. {
                                        view.scroll.set_offset(point(px(-excess * 0.5), px(0.)));
                                    }
                                    window.request_animation_frame();
                                    cx.notify();
                                }
                            }
                        })
                        .log_err();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                h_flex()
                    .min_w_full()
                    .min_h(relative(1.))
                    .w(px(self.graph.width * scale))
                    .h(px(self.graph.height * scale))
                    .justify_center()
                    .child(self.diagram(scale, cx)),
            )
    }
}

impl<H: GraphHost> Render for CodeGraph<H> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .id("agent-code-graph")
            .debug_selector(|| "code-graph".into())
            .track_focus(&self.focus)
            .w_full()
            .min_w_0()
            .when_else(
                self.origin.is_none(),
                |this| this.h_full(),
                |this| {
                    this.rounded_lg()
                        .border_1()
                        .border_color(colors.border_variant)
                },
            )
            .overflow_hidden()
            .bg(colors.panel_background)
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, window, cx| {
                // The child scroll listener runs first. Pass the wheel back to
                // the transcript when the viewport hits a boundary.
                let delta = event.delta.pixel_delta(window.line_height()).y;
                let offset = this.scroll.offset().y;
                let limit = this.scroll.max_offset().y;
                if limit > px(0.)
                    && this.scroll.bounds().contains(&event.position)
                    && ((delta < px(0.) && offset - delta > -limit)
                        || (delta > px(0.) && offset - delta < px(0.)))
                {
                    cx.stop_propagation();
                }
            }))
            .child(self.header(cx))
            .child(match self.graph.kind {
                Kind::Bar => self.bars(cx).into_any_element(),
                Kind::Table => self.table(cx).into_any_element(),
                Kind::Line | Kind::Scatter => self.plot(cx).into_any_element(),
                Kind::Flow => self.flow(cx).into_any_element(),
            })
            .when_some(self.error.clone(), |this, message| {
                this.child(
                    div()
                        .debug_selector(|| "code-graph-error".into())
                        .px_2()
                        .py_1()
                        .child(
                            Label::new(message)
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        ),
                )
            })
    }
}

impl<H: GraphHost> Focusable for CodeGraph<H> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<H: GraphHost> EventEmitter<ItemEvent> for CodeGraph<H> {}

impl<H: GraphHost> Item for CodeGraph<H> {
    type Event = ItemEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.graph.title.clone().into()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitGraph).color(Color::Muted))
    }

    fn set_nav_history(&mut self, history: ItemNavHistory, _: &mut Window, _: &mut Context<Self>) {
        self.nav_history = Some(history);
    }

    fn deactivated(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.nav_history {
            history.push::<()>(None, None, cx);
        }
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &ItemEvent, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }
}

struct Route {
    start: Point<f32>,
    end: Point<f32>,
    side: Option<f32>,
    label: (f32, f32),
}

impl Route {
    fn new(graph: &Graph, edge: &Edge) -> Option<Self> {
        let from = graph.nodes.get(edge.from)?;
        let to = graph.nodes.get(edge.to)?;
        let start = point(from.x + NODE_WIDTH * 0.5, from.y + NODE_HEIGHT);
        let end = point(to.x + NODE_WIDTH * 0.5, to.y);
        let gap = end.y - start.y;
        // Adjacent ranks have a clear gap. Skips, loops and back edges must
        // run around the outside to avoid crossing unrelated cards.
        let (side, label) = if gap > 0. && gap < NODE_HEIGHT {
            (None, ((start.x + end.x) * 0.5, (start.y + end.y) * 0.5))
        } else {
            let left = start.x + end.x < graph.width;
            let side = if left { 12. } else { graph.width - 12. };
            (Some(side), ((start.x + side) * 0.5, start.y + 14.))
        };
        Some(Self {
            start,
            end,
            side,
            label,
        })
    }

    fn append(&self, stroke: &mut PathBuilder, origin: Point<Pixels>, scale: f32) {
        let at = |x: f32, y: f32| origin + point(px(x * scale), px(y * scale));
        let start = self.start;
        let end = self.end;
        stroke.move_to(at(start.x, start.y));
        if let Some(side) = self.side {
            stroke.line_to(at(start.x, start.y + 14.));
            stroke.line_to(at(side, start.y + 14.));
            stroke.line_to(at(side, end.y - 14.));
            stroke.line_to(at(end.x, end.y - 14.));
            stroke.line_to(at(end.x, end.y));
        } else {
            let middle = (start.y + end.y) * 0.5;
            stroke.cubic_bezier_to(at(end.x, end.y), at(start.x, middle), at(end.x, middle));
        }
        stroke.move_to(at(end.x - 4., end.y - 6.));
        stroke.line_to(at(end.x, end.y));
        stroke.line_to(at(end.x + 4., end.y - 6.));
    }
}
