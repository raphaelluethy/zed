use super::*;
use editor::display_map::{
    BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId,
};
use gpui::{EntityId, StyleRefinement, WeakEntity};
use language::{
    Anchor, Buffer, BufferEvent, LineEnding, OffsetRangeExt as _, Rope, TextBufferSnapshot,
    ToOffset as _, TransactionId,
};
use project::ConflictRegion;
use std::{collections::VecDeque, ops::Range, sync::Arc};
use ui::{Checkbox, ToggleState};

mod diff;
mod merge_regions;
mod navigation;
mod tool_input;
use navigation::Navigation;
use tool_input::ToolChoice;
pub(super) use tool_input::ToolInput;

pub(super) type Stages<T> = ([T; 2], Option<T>);

pub(super) enum SidePanes {
    Pending { ropes: Stages<Rope>, queued: bool },
    Ready([Entity<Editor>; 2], Box<Navigation>),
}

#[derive(Clone, Copy)]
enum Side {
    Ours,
    Theirs,
}

impl Side {
    fn label(self, operation: Option<GitOperation>) -> &'static str {
        let resolution = match self {
            Self::Ours => ConflictResolution::Ours,
            Self::Theirs => ConflictResolution::Theirs,
        };
        resolution_label(resolution, operation).trim_start_matches("Use ")
    }
}

enum Change {
    Toggle(usize, Side),
    ToggleAll(Side),
    Reset,
}

struct ChoiceEdit {
    edit_id: TransactionId,
    undone: bool,
    changes: Vec<(usize, Choice)>,
}

struct Choice {
    range: Range<Anchor>,
    selected: [bool; 2],
    available: bool,
}

fn choice_range(buffer: &TextBufferSnapshot, offsets: Range<usize>) -> Range<Anchor> {
    if offsets.is_empty() {
        buffer.anchor_before(offsets.start)..buffer.anchor_after(offsets.end)
    } else {
        buffer.anchor_after(offsets.start)..buffer.anchor_before(offsets.end)
    }
}

#[derive(Clone)]
enum Sources {
    Markers(Arc<[ConflictRegion]>),
    Projected(Arc<[ToolChoice]>),
}

impl Sources {
    fn offered(&self, index: usize) -> [bool; 2] {
        match self {
            Self::Markers(_) => [true; 2],
            Self::Projected(choices) => choices[index].offered,
        }
    }

    fn opening(&self, index: usize) -> [bool; 2] {
        match self {
            Self::Markers(_) => [false; 2],
            Self::Projected(choices) => choices[index].opening,
        }
    }

    fn parts<'a>(
        &'a self,
        original: &'a TextBufferSnapshot,
        index: usize,
        selected: [bool; 2],
    ) -> impl Iterator<Item = (&'a Rope, Range<usize>)> + Clone {
        let indices = match selected {
            [false, false] => 2..3,
            [true, false] => 0..1,
            [false, true] => 1..2,
            [true, true] => 0..2,
        };
        indices.map(move |source| match self {
            Self::Markers(regions) => {
                let region = &regions[index];
                let range = [&region.ours, &region.theirs, &region.range][source];
                (original.as_rope(), range.to_offset(original))
            }
            Self::Projected(choices) => {
                let rope = &choices[index].sources[source];
                (rope, 0..rope.len())
            }
        })
    }
}

impl Choice {
    fn matches(
        &self,
        current: &TextBufferSnapshot,
        original: &TextBufferSnapshot,
        sources: &Sources,
        index: usize,
    ) -> bool {
        let range = self.range.to_offset(current);
        let parts = sources.parts(original, index, self.selected);
        range.start <= range.end
            && range.len() == parts.clone().map(|(_, range)| range.len()).sum::<usize>()
            && current.bytes_in_range(range).flatten().eq(parts
                .flat_map(|(rope, range)| rope.bytes_in_range(range))
                .flatten())
    }
}

#[derive(Clone)]
pub(crate) struct MergeControls {
    view: WeakEntity<MergeView>,
}

impl editor::Addon for MergeControls {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl MergeControls {
    // Inserting a second set of interleaved blocks is expensive on large
    // merges. Share the marker parser's snapshot and the existing button row.
    pub(crate) fn for_editor(
        editor: &Editor,
        conflict_set: &project::ConflictSetSnapshot,
        cx: &mut Context<Editor>,
    ) -> Option<Self> {
        let controls = editor.addon::<Self>()?;
        let regions = &conflict_set.conflicts;
        if regions.is_empty() {
            return None;
        }
        let id = cx.entity_id();
        controls
            .view
            .update(cx, |view, cx| {
                let editor = &mut view.editor;
                let Sources::Markers(markers) = &mut editor.sources else {
                    return;
                };
                if editor.result.entity_id() != id || !markers.is_empty() {
                    return;
                }
                // Parsing may finish after the user has edited the opening snapshot.
                // Newly typed markers have no source text in that snapshot.
                let current = editor.buffer.read(cx);
                let unchanged = current.version == editor.original.version;
                *markers = if unchanged {
                    regions.clone()
                } else {
                    regions
                        .iter()
                        .filter(|region| {
                            [&region.range, &region.ours, &region.theirs]
                                .into_iter()
                                .all(|range| {
                                    editor.original.can_resolve(&range.start)
                                        && editor.original.can_resolve(&range.end)
                                })
                        })
                        .cloned()
                        .collect()
                };
                let markers = markers.clone();
                editor.choices = markers
                    .iter()
                    .enumerate()
                    .map(|(index, region)| {
                        let mut choice = Choice {
                            range: region.range.clone(),
                            selected: [false; 2],
                            available: unchanged,
                        };
                        if !unchanged {
                            choice.available =
                                choice.matches(current, &editor.original, &editor.sources, index);
                        }
                        choice
                    })
                    .collect();
                editor.blocks.resize(editor.choices.len(), None);
                if editor.choices.iter().any(|choice| choice.available) {
                    editor.headers = [Some(ToggleState::Unselected); 2];
                }
                let view = cx.entity();
                cx.defer(move |cx| view.update(cx, MergeView::refresh_navigation));
                cx.notify();
            })
            .log_err()?;
        Some(controls.clone())
    }

    pub(crate) fn block(
        &self,
        anchor: editor::Anchor,
        conflict: &ConflictRegion,
        editor: WeakEntity<Editor>,
    ) -> BlockProperties<editor::Anchor> {
        let controls = self.clone();
        let conflict = conflict.clone();
        BlockProperties {
            placement: BlockPlacement::Above(anchor),
            height: Some(2),
            style: BlockStyle::Sticky,
            // Empty resolutions can share this row and must precede it.
            priority: usize::MAX,
            render: Arc::new(move |cx| {
                let buttons =
                    crate::conflict_view::render_conflict_buttons(&conflict, editor.clone(), cx);
                controls.render(&conflict, buttons, cx)
            }),
        }
    }

    fn render(
        &self,
        region: &ConflictRegion,
        buttons: AnyElement,
        cx: &mut BlockContext,
    ) -> AnyElement {
        let gutter = cx.margins.gutter.width;
        let buttons = h_flex()
            .id(cx.block_id)
            .mr(cx.margins.right)
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .on_scroll(|event, window, cx| {
                let delta = event.delta.pixel_delta(window.line_height());
                if delta.x.abs() > delta.y.abs() {
                    cx.stop_propagation();
                }
            })
            // Replace the upstream row's fixed gutter with one that shrinks before scrolling.
            .child(div().w(gutter))
            .child(div().flex_none().child(div().ml(-gutter).child(buttons)))
            .into_any_element();
        let controls = self.view.upgrade().and_then(|view| {
            let editor = &view.read(cx).editor;
            let buffer = editor.buffer.read(cx);
            let index = editor
                .choices
                .binary_search_by(|choice| choice.range.start.cmp(&region.range.start, buffer))
                .ok()?;
            let id = editor.result.entity_id();
            Some(checkbox_row(&self.view, id, index, [false; 2], cx).into_any_element())
        });
        v_flex()
            .child(controls.unwrap_or_else(|| div().h(cx.line_height).into_any_element()))
            .child(buttons)
            .into_any_element()
    }
}

fn checkbox_row(
    view: &WeakEntity<MergeView>,
    id: EntityId,
    index: usize,
    selected: [bool; 2],
    cx: &mut BlockContext,
) -> impl IntoElement + use<> {
    let owner = view.upgrade();
    let owner = owner.as_ref().map(|owner| owner.read(cx));
    let operation = owner.and_then(|owner| owner.operation(cx));
    let offered = owner.and_then(|view| {
        let editor = view.choosable_editor(id, cx)?;
        let choice = editor.choices.get(index)?;
        (choice.available && choice.selected == selected).then(|| editor.sources.offered(index))
    });
    h_flex()
        .id(("merge-region", index))
        .h(cx.line_height)
        .ml(cx.margins.gutter.width)
        .gap_2()
        .when_some(offered, |row, offered| {
            row.children(
                [Side::Ours, Side::Theirs]
                    .into_iter()
                    .filter(|side| offered[*side as usize])
                    .map(|side| {
                        let view = view.clone();
                        div()
                            .debug_selector(move || format!("merge-{}-{index}", side.label(None)))
                            .child(
                                Checkbox::new(side.label(None), selected[side as usize].into())
                                    .label(side.label(operation))
                                    .label_size(LabelSize::Small)
                                    .on_click(move |_, window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.choose(
                                                id,
                                                Change::Toggle(index, side),
                                                window,
                                                cx,
                                            );
                                        })
                                        .log_err();
                                    }),
                            )
                    }),
            )
        })
}

pub(super) struct MergeEditor {
    pub result: Entity<Editor>,
    pub buffer: Entity<Buffer>,
    original: TextBufferSnapshot,
    last_edit: TextBufferSnapshot,
    sources: Sources,
    can_reset: bool,
    active: usize,
    choices: Vec<Choice>,
    blocks: Vec<Option<CustomBlockId>>,
    headers: [Option<ToggleState>; 2],
    // A side can be empty or identical to the other side. Text alone cannot
    // tell us which boxes were checked before an undo in another editor.
    history: VecDeque<ChoiceEdit>,
    _subscription: Subscription,
}

impl MergeEditor {
    pub(super) fn decode(
        buffer: &Buffer,
        (stages, base): Stages<Vec<u8>>,
        seed_markerless: bool,
        cx: &App,
    ) -> Task<(Stages<Rope>, Option<merge_regions::Seed>)> {
        let encoding = buffer.encoding();
        let opening = (seed_markerless && !buffer.is_dirty()).then(|| buffer.text_snapshot());
        cx.background_spawn(async move {
            let decode = |bytes: Vec<u8>| {
                let (text, _, _) = encoding.decode(&bytes);
                if text.contains('\r') {
                    let mut text = text.into_owned();
                    LineEnding::normalize(&mut text);
                    Rope::from(text.as_str())
                } else {
                    Rope::from(text.as_ref())
                }
            };
            let stages = (stages.map(decode), base.map(decode));
            let seed = opening.and_then(|opening| merge_regions::Seed::for_git(opening, &stages));
            (stages, seed)
        })
    }

    fn new(
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        git: bool,
        window: &mut Window,
        cx: &mut Context<MergeView>,
    ) -> Self {
        let view = cx.weak_entity();
        let result = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), Some(project), window, cx);
            if git {
                editor.register_addon(MergeControls { view });
            }
            editor
        });
        let original = buffer.read(cx).text_snapshot();
        let subscription = cx.subscribe(&buffer, move |view, _, event, cx| {
            let editor = &mut view.editor;
            match event {
                BufferEvent::Operation {
                    operation: language::Operation::Buffer(text::Operation::Undo(undo)),
                    ..
                } => {
                    for (edit, count) in &undo.counts {
                        editor.undo(*edit, count % 2 == 1, cx);
                    }
                }
                BufferEvent::Edited { .. } => editor.edited(cx),
                BufferEvent::Reloaded => {
                    editor.reloaded(cx);
                    view.refresh_navigation(cx);
                }
                _ => {}
            }
        });
        Self {
            result,
            buffer,
            last_edit: original.clone(),
            original,
            choices: Vec::new(),
            blocks: Vec::new(),
            sources: Sources::Markers(Arc::default()),
            can_reset: false,
            active: 0,
            headers: [None; 2],
            history: VecDeque::new(),
            _subscription: subscription,
        }
    }

    fn side_editor(&self, text: Rope, window: &mut Window, cx: &mut App) -> Entity<Editor> {
        let language = self.buffer.read(cx).language().cloned();
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local_normalized(text, LineEnding::Unix, cx);
            buffer.set_capability(language::Capability::ReadOnly, cx);
            buffer.set_language_async(language, cx);
            buffer
        });
        cx.new(|cx| Editor::for_buffer(buffer, None, window, cx))
    }

    fn reloaded(&mut self, cx: &mut Context<MergeView>) {
        if self.buffer.read(cx).has_conflict() {
            return;
        }
        let removed: collections::HashSet<_> = self.blocks.drain(..).flatten().collect();
        if !removed.is_empty() {
            self.result
                .update(cx, |editor, cx| editor.remove_blocks(removed, None, cx));
        }
        self.history.clear();
        self.sources = Sources::Markers(Arc::default());
        self.can_reset = false;
        self.active = 0;
        self.choices.clear();
        self.headers = [None; 2];
        self.original = self.buffer.read(cx).text_snapshot();
        self.last_edit = self.original.clone();
        cx.notify();
    }

    fn undo(&mut self, edit: TransactionId, undone: bool, cx: &mut Context<MergeView>) {
        let Some(entry) = self
            .history
            .iter_mut()
            .rev()
            .find(|entry| entry.edit_id == edit)
        else {
            return;
        };
        if entry.undone == undone {
            return;
        }
        entry.undone = undone;
        let current = self.buffer.read(cx);
        for (index, choice) in &mut entry.changes {
            std::mem::swap(&mut self.choices[*index], choice);
            let restored = &mut self.choices[*index];
            restored.available = restored.matches(current, &self.original, &self.sources, *index);
        }
        let changed = entry
            .changes
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>();
        self.update_blocks(changed, cx);
    }

    fn edited(&mut self, cx: &mut Context<MergeView>) {
        let buffer = self.buffer.read(cx);
        if buffer.version == self.last_edit.version || self.choices.is_empty() {
            return;
        }
        // Ordinary typing moves the anchors automatically. Only check regions
        // touching an edit, including undo of a manual resolution.
        let mut changed = Vec::new();
        for edit in buffer.edits_since::<usize>(self.last_edit.version()) {
            let first = self
                .choices
                .partition_point(|choice| choice.range.end.to_offset(buffer) < edit.new.start);
            for (index, choice) in self.choices.iter_mut().enumerate().skip(first) {
                if choice.range.start.to_offset(buffer) > edit.new.end {
                    break;
                }
                let available = choice.matches(buffer, &self.original, &self.sources, index);
                if choice.available != available {
                    choice.available = available;
                    changed.push(index);
                }
            }
        }
        self.last_edit = buffer.text_snapshot();
        changed.sort_unstable();
        changed.dedup();
        self.update_blocks(changed, cx);
    }

    fn apply(&mut self, change: Change, window: &mut Window, cx: &mut Context<MergeView>) {
        let current = self.buffer.read(cx).text_snapshot();
        let mut edits = Vec::new();
        let mut replacements = Vec::new();
        let mut delta = 0isize;
        for (index, choice) in self.choices.iter().enumerate() {
            if !choice.available {
                continue;
            }
            let mut selected = choice.selected;
            match change {
                Change::Toggle(target, side)
                    if target == index && self.sources.offered(index)[side as usize] =>
                {
                    selected[side as usize] ^= true
                }
                Change::Toggle(..) => {}
                Change::ToggleAll(side) => {
                    selected[side as usize] = self.sources.offered(index)[side as usize]
                        && !self.headers[side as usize].is_some_and(|state| state.selected())
                }
                Change::Reset => selected = self.sources.opening(index),
            }
            // An empty result spans both biases. Re-anchor it when another
            // choice inserts text at the same position, in original file order.
            if selected == choice.selected && choice.range.start.bias != language::Bias::Left {
                continue;
            }
            if !choice.matches(&current, &self.original, &self.sources, index) {
                continue;
            }
            let range = choice.range.to_offset(&current);
            let start = range.start.saturating_add_signed(delta);
            let mut end = start;
            if selected != choice.selected {
                let text: String = self
                    .sources
                    .parts(&self.original, index, selected)
                    .flat_map(|(rope, range)| rope.chunks_in_range(range))
                    .collect();
                end += text.len();
                delta += text.len() as isize - range.len() as isize;
                edits.push((range, text));
            }
            replacements.push((index, start..end, selected));
        }
        if edits.is_empty() {
            return;
        }
        let mut edit = None;
        self.result.update(cx, |editor, cx| {
            editor.finalize_last_transaction(cx);
            editor.transact(window, cx, |_, _, cx| {
                edit = self
                    .buffer
                    .update(cx, |buffer, cx| buffer.edit_non_coalesce(edits, None, cx));
            });
            editor.finalize_last_transaction(cx);
        });
        let after = self.buffer.read(cx);
        let mut changes = Vec::new();
        for (index, offsets, selected) in replacements {
            let range = choice_range(after, offsets);
            let choice = &mut self.choices[index];
            if choice.range != range || choice.selected != selected {
                changes.push((
                    index,
                    std::mem::replace(
                        choice,
                        Choice {
                            range,
                            selected,
                            available: true,
                        },
                    ),
                ));
            }
        }
        self.last_edit = after.text_snapshot();
        self.update_blocks(changes.iter().map(|(index, _)| *index), cx);
        // Switching between empty sides changes the controls without a text edit.
        let Some(edit_id) = edit else {
            return;
        };
        let mut retained = changes.len();
        let keep = self
            .history
            .iter()
            .rev()
            .take_while(|older| {
                retained += older.changes.len();
                retained <= 4096
            })
            .count();
        self.history.drain(..self.history.len() - keep);
        self.history.push_back(ChoiceEdit {
            edit_id,
            undone: false,
            changes,
        });
    }

    fn update_blocks(
        &mut self,
        changed: impl IntoIterator<Item = usize>,
        cx: &mut Context<MergeView>,
    ) {
        let mut changed = changed.into_iter().peekable();
        if changed.peek().is_none() {
            return;
        }
        let view = cx.entity();
        cx.defer(move |cx| view.update(cx, MergeView::refresh_highlights));
        let view = cx.weak_entity();
        let id = self.result.entity_id();
        self.result.update(cx, |editor, cx| {
            let git = editor.addon::<MergeControls>().is_some();
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let mut removed = collections::HashSet::default();
            let mut added = Vec::new();
            let mut blocks = Vec::new();
            for index in changed {
                removed.extend(self.blocks[index].take());
                let choice = &self.choices[index];
                if !choice.available || (git && choice.selected == [false; 2]) {
                    continue;
                }
                let Some(anchor) = snapshot.anchor_in_buffer(choice.range.start) else {
                    continue;
                };
                let view = view.clone();
                let selected = choice.selected;
                added.push(index);
                blocks.push(BlockProperties {
                    placement: BlockPlacement::Above(anchor),
                    height: Some(1),
                    priority: index + 1,
                    style: BlockStyle::Sticky,
                    render: Arc::new(move |cx| {
                        checkbox_row(&view, id, index, selected, cx).into_any_element()
                    }),
                });
            }
            if !removed.is_empty() {
                editor.remove_blocks(removed, None, cx);
            }
            if !blocks.is_empty() {
                let ids = editor.insert_blocks(blocks, None, cx);
                for (index, block) in added.into_iter().zip(ids) {
                    self.blocks[index] = Some(block);
                }
            }
        });
        self.can_reset = self.choices.iter().enumerate().any(|(index, choice)| {
            choice.available && choice.selected != self.sources.opening(index)
        });
        self.headers = [Side::Ours, Side::Theirs].map(|side| {
            let mut states = self
                .choices
                .iter()
                .enumerate()
                .filter(|(index, choice)| {
                    choice.available && self.sources.offered(*index)[side as usize]
                })
                .map(|(_, choice)| choice.selected[side as usize]);
            let first = states.next()?;
            if states.all(|state| state == first) {
                Some(first.into())
            } else {
                Some(ToggleState::Indeterminate)
            }
        });
        cx.notify();
    }

    pub(super) fn panes(
        &self,
        sides: &SidePanes,
        view: &MergeView,
        cx: &Context<MergeView>,
    ) -> impl IntoElement + use<> {
        let (ours, theirs, base) = match sides {
            SidePanes::Pending { .. } => (None, None, None),
            SidePanes::Ready([ours, theirs], navigation) => {
                (Some(ours), Some(theirs), navigation.base_editor.as_ref())
            }
        };
        let id = self.result.entity_id();
        let disabled = view.choosable_editor(id, cx).is_none();
        h_flex().size_full().children(
            base.map(|editor| (None, Some(editor)))
                .into_iter()
                .chain([
                    (Some(Side::Ours), ours),
                    (None, Some(&self.result)),
                    (Some(Side::Theirs), theirs),
                ])
                .map(|(side, editor)| {
                    let is_result = editor == Some(&self.result);
                    let header = h_flex()
                        .h_8()
                        .flex_none()
                        .px_2()
                        .gap_1()
                        .border_b_1()
                        .border_color(cx.theme().colors().border_variant);
                    let header = if let Some(side) = side {
                        let state = self.headers[side as usize];
                        header.child(
                            div()
                                .debug_selector(move || format!("merge-all-{}", side.label(None)))
                                .child(
                                    Checkbox::new(
                                        side.label(None),
                                        state.unwrap_or(ToggleState::Unselected),
                                    )
                                    .label(side.label(view.operation(cx)))
                                    .disabled(disabled || state.is_none())
                                    .tooltip(ui::Tooltip::text("Toggle this side in all conflicts"))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.choose(id, Change::ToggleAll(side), window, cx)
                                        },
                                    )),
                                ),
                        )
                    } else if !is_result {
                        header.child(Label::new("Base"))
                    } else {
                        header
                            .child(Label::new("Result"))
                            .child(div().flex_1())
                            .child(
                                div().debug_selector(|| "merge-reset".into()).child(
                                    Button::new("merge-reset", "Reset")
                                        .size(ButtonSize::Compact)
                                        .disabled(disabled || !self.can_reset)
                                        .tooltip(ui::Tooltip::text(
                                            "Restore the original checkbox resolutions",
                                        ))
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.choose(id, Change::Reset, window, cx)
                                        })),
                                ),
                            )
                    };
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .when(is_result, |pane| {
                            pane.flex_basis(rems(2.))
                                .border_x_1()
                                .border_color(cx.theme().colors().border)
                        })
                        .child(header)
                        .child(div().flex_1().min_h_0().when_some(editor, |body, editor| {
                            body.child(
                                editor
                                    .clone()
                                    .cached(StyleRefinement::default().size_full()),
                            )
                        }))
                }),
        )
    }
}

pub(super) struct MergeView {
    pub editor: MergeEditor,
    pub sides: Option<SidePanes>,
    git: Option<WeakEntity<ConflictResolutionView>>,
    pub saved_in_tab: bool,
    pub invalidated: bool,
}

impl Render for MergeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.queue_side_panes(window, cx);
        let Some(sides) = &self.sides else {
            return self.editor.result.clone().into_any_element();
        };
        let panes = self.editor.panes(sides, self, cx);
        if self.git.is_some() {
            return panes.into_any_element();
        }
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .children(self.base_toggle(cx))
                    .children(self.navigation(cx)),
            )
            .child(div().flex_1().min_h_0().child(panes))
            .into_any_element()
    }
}

impl MergeView {
    pub(super) fn for_git(
        git: WeakEntity<ConflictResolutionView>,
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            editor: MergeEditor::new(project, buffer, true, window, cx),
            sides: None,
            git: Some(git),
            saved_in_tab: false,
            invalidated: false,
        }
    }

    fn operation(&self, cx: &App) -> Option<GitOperation> {
        self.git
            .as_ref()?
            .upgrade()?
            .read(cx)
            .repository
            .read(cx)
            .merge
            .operation
    }

    // Wait until Result has laid out once. Keep the ropes on the tab, so
    // switching files or closing it releases them even in a hidden window.
    pub(super) fn queue_side_panes(&mut self, window: &mut Window, cx: &Context<Self>) {
        let Some(SidePanes::Pending { queued, .. }) = &mut self.sides else {
            return;
        };
        if std::mem::replace(queued, true) {
            return;
        }
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                let editor = &view.editor;
                if let Some(SidePanes::Pending {
                    ropes,
                    queued: true,
                }) = &mut view.sides
                {
                    let (sides, base) = std::mem::take(ropes);
                    let editors = sides.map(|text| editor.side_editor(text, window, cx));
                    let mut navigation = Box::new(Navigation::default());
                    navigation.base = base;
                    navigation.connect(editor, &editors, window, cx);
                    view.sides = Some(SidePanes::Ready(editors, navigation));
                    cx.notify();
                }
            });
        });
    }

    fn choosable_editor(&self, id: EntityId, cx: &App) -> Option<&MergeEditor> {
        if let Some(git) = &self.git {
            let git = git.upgrade()?;
            let host = git.read(cx);
            if host.mutation.is_some()
                || !host.writable(cx)
                || !host.unmerged(host.selected.as_ref()?, cx)
            {
                return None;
            }
        }
        let editor = &self.editor;
        (editor.result.entity_id() == id
            && editor.headers.iter().any(Option::is_some)
            && self.sides.is_some()
            && !editor.buffer.read(cx).read_only())
        .then_some(editor)
    }

    fn choose(
        &mut self,
        id: EntityId,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.choosable_editor(id, cx).is_some() {
            let editor = &mut self.editor;
            if let Change::Toggle(index, _) = change {
                editor.active = index;
            }
            editor.apply(change, window, cx);
            window.focus(&editor.result.focus_handle(cx), cx);
        }
    }
}
