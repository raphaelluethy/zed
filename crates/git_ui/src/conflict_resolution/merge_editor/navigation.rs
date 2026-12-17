use super::*;
use editor::{
    DisplayPoint, HighlightKey, NavigationOverlayKey,
    display_map::{DisplayRow, DisplaySnapshot},
};
use gpui::HighlightStyle;
use language::{Bias, Point, ToPoint as _};
use std::sync::atomic::{AtomicUsize, Ordering};

struct ActiveConflict;
const DIMMED: HighlightKey =
    HighlightKey::NavigationOverlay(NavigationOverlayKey::unique::<ActiveConflict>());

#[derive(Default)]
pub(in crate::conflict_resolution) struct Navigation {
    pub(super) sides: [Arc<[Range<u32>]>; 3],
    pub(super) base: Option<Rope>,
    pub(in crate::conflict_resolution) base_editor: Option<Entity<Editor>>,
    pub(super) diff: Option<Task<()>>,
    pub(super) generation: Arc<AtomicUsize>,
    syncing: bool,
    subscriptions: Vec<Subscription>,
}

impl Drop for Navigation {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn rows(range: &Range<Anchor>, buffer: &TextBufferSnapshot) -> Range<u32> {
    let end = range.end.to_point(buffer);
    range.start.to_point(buffer).row..end.row + u32::from(end.column > 0)
}

fn display_row(snapshot: &DisplaySnapshot, row: u32) -> f64 {
    let point = Point::new(row, 0).min(snapshot.buffer_snapshot().max_point());
    f64::from(snapshot.point_to_display_point(point, Bias::Left).row().0)
}

impl Navigation {
    #[cfg(test)]
    pub(in crate::conflict_resolution) fn clear_side_ranges_for_test(&mut self) {
        self.sides = Default::default();
    }

    #[cfg(test)]
    pub(in crate::conflict_resolution) fn is_syncing_for_test(&self) -> bool {
        self.syncing
    }

    pub(super) fn connect(
        &mut self,
        merge: &MergeEditor,
        sides: &[Entity<Editor>; 2],
        window: &mut Window,
        cx: &mut Context<MergeView>,
    ) {
        self.subscriptions.clear();
        for (source, editor) in std::iter::once(&merge.result)
            .chain(sides)
            .chain(&self.base_editor)
            .enumerate()
        {
            self.subscriptions.push(cx.subscribe_in(
                editor,
                window,
                move |view, editor, event, window, cx| {
                    let Some((merge, sides, navigation)) = view.active_merge() else {
                        return;
                    };
                    match event {
                        EditorEvent::BufferEdited if source == 0 => {
                            navigation.compare(merge, sides, true, cx)
                        }
                        EditorEvent::ScrollPositionChanged { local: true, .. }
                            if !navigation.syncing =>
                        {
                            let top = editor.update(cx, |editor, cx| {
                                let position = editor.scroll_position(cx).y;
                                let snapshot = editor.display_snapshot(cx);
                                let point = DisplayPoint::new(DisplayRow(position as u32), 0)
                                    .min(snapshot.max_point());
                                let row = point.to_point(&snapshot).row;
                                let start = display_row(&snapshot, row);
                                // Blocks above a line belong to the preceding display interval.
                                let (row, start, end) = if row > 0 && start > position {
                                    (row - 1, display_row(&snapshot, row - 1), start)
                                } else {
                                    (row, start, display_row(&snapshot, row + 1))
                                };
                                let height = end - start;
                                f64::from(row) + ((position - start) / height.max(1.)).clamp(0., 1.)
                            });
                            navigation.scroll(merge, sides, Some((source, top)), window, cx);
                        }
                        EditorEvent::SelectionsChanged { local: true } => {
                            let row = editor.update(cx, |editor, cx| {
                                let snapshot = editor.display_snapshot(cx);
                                editor.selections.newest::<Point>(&snapshot).head().row
                            });
                            if let Some(index) = navigation.previous(merge, source, row, cx)
                                && index != merge.active
                                && let Some(range) = navigation.range(merge, source, index, cx)
                                && (range.contains(&row) || row == range.start)
                            {
                                merge.active = index;
                                navigation.highlight(merge, sides, cx);
                            }
                        }
                        _ => {}
                    }
                },
            ));
        }
        self.refresh(merge, sides, cx);
    }

    fn refresh(
        &mut self,
        merge: &MergeEditor,
        sides: &[Entity<Editor>; 2],
        cx: &mut Context<MergeView>,
    ) {
        self.sides = Default::default();
        self.compare(merge, sides, false, cx);
    }

    fn range(
        &self,
        merge: &MergeEditor,
        pane: usize,
        index: usize,
        cx: &App,
    ) -> Option<Range<u32>> {
        if pane == 0 {
            Some(rows(
                &merge.choices.get(index)?.range,
                merge.buffer.read(cx),
            ))
        } else {
            self.sides[pane - 1].get(index).cloned()
        }
    }

    fn previous(&self, merge: &MergeEditor, pane: usize, row: u32, cx: &App) -> Option<usize> {
        let end = if pane == 0 {
            let buffer = merge.buffer.read(cx);
            merge
                .choices
                .partition_point(|choice| choice.range.start.to_point(buffer).row <= row)
        } else {
            self.sides[pane - 1].partition_point(|range| range.start <= row)
        };
        end.checked_sub(1)
    }

    pub(super) fn highlight(
        &self,
        merge: &MergeEditor,
        sides: &[Entity<Editor>; 2],
        cx: &mut Context<MergeView>,
    ) {
        for (pane, editor) in std::iter::once(&merge.result)
            .chain(sides)
            .chain(&self.base_editor)
            .enumerate()
        {
            editor.update(cx, |editor, cx| {
                editor.clear_gutter_highlights::<ActiveConflict>(cx);
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let anchor =
                    |row| snapshot.anchor_before(Point::new(row, 0).min(snapshot.max_point()));
                if let Some(range) = self.range(merge, pane, merge.active, cx) {
                    editor.insert_gutter_highlight::<ActiveConflict>(
                        anchor(range.start)..anchor(range.end.max(range.start + 1)),
                        |cx| cx.theme().colors().text_accent,
                        cx,
                    );
                }
                // Result already distinguishes the two sides with the inline conflict colors.
                if pane > 0 {
                    let dimmed = self.sides[pane - 1]
                        .iter()
                        .enumerate()
                        .filter_map(|(index, range)| {
                            (index != merge.active
                                && !range.is_empty()
                                && range.start <= snapshot.max_point().row)
                                .then(|| anchor(range.start)..anchor(range.end))
                        })
                        .collect();
                    editor.highlight_text(
                        DIMMED,
                        dimmed,
                        HighlightStyle {
                            fade_out: Some(0.48),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            });
        }
        cx.notify();
    }

    fn scroll(
        &mut self,
        merge: &MergeEditor,
        sides: &[Entity<Editor>; 2],
        source: Option<(usize, f64)>,
        window: &mut Window,
        cx: &mut Context<MergeView>,
    ) {
        let previous = source.and_then(|(source, row)| {
            let index = self.previous(merge, source, row as u32, cx)?;
            Some((index, self.range(merge, source, index, cx)?))
        });
        for (pane, editor) in std::iter::once(&merge.result)
            .chain(sides)
            .chain(&self.base_editor)
            .enumerate()
        {
            let target = if let Some((source, row)) = source {
                if pane == source {
                    continue;
                }
                let (next, from, to) = match &previous {
                    Some((index, from)) => {
                        let Some(to) = self.range(merge, pane, *index, cx) else {
                            continue;
                        };
                        (index + 1, from.clone(), to)
                    }
                    None => (0, 0..0, 0..0),
                };
                let interpolate = |from: Range<u32>, to: Range<u32>| {
                    f64::from(to.start)
                        + (row - f64::from(from.start)) * to.len() as f64 / from.len() as f64
                };
                if row < f64::from(from.end) {
                    interpolate(from, to)
                } else if let Some(next_from) = self.range(merge, source, next, cx)
                    && from.end < next_from.start
                    && let Some(next_to) = self.range(merge, pane, next, cx)
                {
                    interpolate(from.end..next_from.start, to.end..next_to.start)
                } else {
                    row - f64::from(from.end) + f64::from(to.end)
                }
            } else if let Some(active) = self.range(merge, pane, merge.active, cx) {
                f64::from(active.start)
            } else {
                continue;
            };
            editor.update(cx, |editor, cx| {
                let snapshot = editor.display_snapshot(cx);
                let row = target as u32;
                let start = display_row(&snapshot, row);
                let top = if source.is_some() {
                    let end = display_row(&snapshot, row + 1);
                    start + target.fract() * (end - start)
                } else {
                    (start - 3.).max(0.)
                };
                let mut position = editor.scroll_position(cx);
                if (position.y - top).abs() > 0.01 {
                    position.y = top;
                    editor.set_scroll_position(position, window, cx);
                }
            });
        }
        // GPUI delivers the resulting scroll events after this callback returns.
        self.syncing = true;
        cx.defer_in(window, |view, _, _| {
            if let Some((_, _, navigation)) = view.active_merge() {
                navigation.syncing = false;
            }
        });
    }
}

impl MergeView {
    pub(super) fn active_merge(
        &mut self,
    ) -> Option<(&mut MergeEditor, &[Entity<Editor>; 2], &mut Navigation)> {
        let SidePanes::Ready(sides, navigation) = self.sides.as_mut()? else {
            return None;
        };
        Some((&mut self.editor, sides, navigation))
    }

    pub(super) fn refresh_navigation(&mut self, cx: &mut Context<Self>) {
        if let Some((merge, sides, navigation)) = self.active_merge() {
            navigation.refresh(merge, sides, cx);
        }
    }

    pub(in crate::conflict_resolution) fn base_toggle(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let SidePanes::Ready(_, navigation) = self.sides.as_ref()? else {
            return None;
        };
        navigation.base.as_ref()?;
        Some(
            div().debug_selector(|| "toggle-base".into()).child(
                Button::new(
                    "toggle-base",
                    if navigation.base_editor.is_some() {
                        "Hide Base"
                    } else {
                        "Show Base"
                    },
                )
                .size(ButtonSize::Compact)
                .on_click(cx.listener(|view, _, window, cx| {
                    if let Some((merge, sides, navigation)) = view.active_merge() {
                        if navigation.base_editor.take().is_none() {
                            navigation.base_editor = navigation
                                .base
                                .clone()
                                .map(|text| merge.side_editor(text, window, cx));
                        }
                        navigation.connect(merge, sides, window, cx);
                        cx.notify();
                    }
                })),
            ),
        )
    }

    pub(super) fn refresh_highlights(&mut self, cx: &mut Context<Self>) {
        if let Some((merge, sides, navigation)) = self.active_merge() {
            navigation.highlight(merge, sides, cx);
        }
    }

    fn navigate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((merge, sides, navigation)) = self.active_merge() else {
            return;
        };
        if index < merge.choices.len() {
            merge.active = index;
            navigation.highlight(merge, sides, cx);
            navigation.scroll(merge, sides, None, window, cx);
        }
    }

    #[cfg(test)]
    pub(in crate::conflict_resolution) fn navigate_for_test(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(index, window, cx);
    }

    pub(in crate::conflict_resolution) fn navigation(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let SidePanes::Ready(_, _) = self.sides.as_ref()? else {
            return None;
        };
        let merge = &self.editor;
        let total = merge.choices.len();
        let index = merge.active;
        if total == 0 {
            return None;
        }
        let arrow = |id: &'static str, icon, tooltip: &'static str, target: usize| {
            div().debug_selector(move || id.into()).child(
                IconButton::new(id, icon)
                    .tooltip(ui::Tooltip::text(tooltip))
                    .disabled(target >= total)
                    .on_click(
                        cx.listener(move |view, _, window, cx| view.navigate(target, window, cx)),
                    ),
            )
        };
        Some(
            h_flex()
                .gap_1()
                .child(arrow(
                    "previous-conflict",
                    IconName::ChevronUp,
                    "Previous conflict",
                    index.wrapping_sub(1),
                ))
                .child(
                    Button::new(
                        "conflict-counter",
                        format!("Conflict {} of {}", index + 1, total),
                    )
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.navigate((index + 1) % total, window, cx)
                    })),
                )
                .child(arrow(
                    "next-conflict",
                    IconName::ChevronDown,
                    "Next conflict",
                    index + 1,
                )),
        )
    }
}
