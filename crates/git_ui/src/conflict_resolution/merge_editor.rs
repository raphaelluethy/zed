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
use navigation::Navigation;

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

impl Choice {
    fn sources(
        region: &ConflictRegion,
        selected: [bool; 2],
    ) -> impl Iterator<Item = Range<Anchor>> {
        let (first, second) = match selected {
            [false, false] => (&region.range, None),
            [true, false] => (&region.ours, None),
            [false, true] => (&region.theirs, None),
            [true, true] => (&region.ours, Some(&region.theirs)),
        };
        std::iter::once(first).chain(second).cloned()
    }

    fn matches(
        &self,
        current: &TextBufferSnapshot,
        original: &TextBufferSnapshot,
        region: &ConflictRegion,
    ) -> bool {
        let range = self.range.to_offset(current);
        range.start <= range.end
            && range.len()
                == Self::sources(region, self.selected)
                    .map(|source| source.to_offset(original).len())
                    .sum::<usize>()
            && current
                .bytes_in_range(range)
                .flatten()
                .eq(Self::sources(region, self.selected)
                    .flat_map(|source| original.bytes_in_range(source))
                    .flatten())
    }
}

#[derive(Clone)]
pub(crate) struct MergeControls {
    view: WeakEntity<ConflictResolutionView>,
    path: RepoPath,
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
                let Some(editor) = view.editors.get_mut(&controls.path) else {
                    return;
                };
                if editor.result.entity_id() != id || !editor.regions.is_empty() {
                    return;
                }
                // Parsing may finish after the user has edited the opening snapshot.
                // Newly typed markers have no source text in that snapshot.
                let current = editor.buffer.read(cx);
                let unchanged = current.version == editor.original.version;
                editor.regions = if unchanged {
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
                editor.choices = editor
                    .regions
                    .iter()
                    .map(|region| {
                        let mut choice = Choice {
                            range: region.range.clone(),
                            selected: [false; 2],
                            available: unchanged,
                        };
                        if !unchanged {
                            choice.available = choice.matches(current, &editor.original, region);
                        }
                        choice
                    })
                    .collect();
                editor.blocks.resize(editor.choices.len(), None);
                editor.has_choices = editor.choices.iter().any(|choice| choice.available);
                let view = cx.entity();
                cx.defer(move |cx| view.update(cx, ConflictResolutionView::refresh_navigation));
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
            let editor = view.read(cx).editors.get(&self.path)?;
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
    view: &WeakEntity<ConflictResolutionView>,
    id: EntityId,
    index: usize,
    selected: [bool; 2],
    cx: &mut BlockContext,
) -> impl IntoElement + use<> {
    let owner = view.upgrade();
    let owner = owner.as_ref().map(|owner| owner.read(cx));
    let operation = owner.and_then(|owner| owner.repository.read(cx).merge.operation);
    let enabled = owner.is_some_and(|view| {
        view.choosable_editor(id, cx)
            .and_then(|editor| editor.choices.get(index))
            .is_some_and(|choice| choice.available && choice.selected == selected)
    });
    h_flex()
        .id(("merge-region", index))
        .h(cx.line_height)
        .ml(cx.margins.gutter.width)
        .gap_2()
        .when(enabled, |row| {
            row.children([Side::Ours, Side::Theirs].map(|side| {
                let view = view.clone();
                div()
                    .debug_selector(move || format!("merge-{}-{index}", side.label(None)))
                    .child(
                        Checkbox::new(side.label(None), selected[side as usize].into())
                            .label(side.label(operation))
                            .label_size(LabelSize::Small)
                            .on_click(move |_, window, cx| {
                                view.update(cx, |view, cx| {
                                    view.choose(id, Change::Toggle(index, side), window, cx);
                                })
                                .log_err();
                            }),
                    )
            }))
        })
}

pub(super) struct MergeEditor {
    pub result: Entity<Editor>,
    pub buffer: Entity<Buffer>,
    original: TextBufferSnapshot,
    last_edit: TextBufferSnapshot,
    regions: Arc<[ConflictRegion]>,
    active: usize,
    choices: Vec<Choice>,
    blocks: Vec<Option<CustomBlockId>>,
    has_choices: bool,
    headers: [ToggleState; 2],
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

    pub(super) fn new(
        path: RepoPath,
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        window: &mut Window,
        cx: &mut Context<ConflictResolutionView>,
    ) -> Self {
        let view = cx.weak_entity();
        let result = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), Some(project), window, cx);
            editor.register_addon(MergeControls {
                view,
                path: path.clone(),
            });
            editor
        });
        let original = buffer.read(cx).text_snapshot();
        let subscription = cx.subscribe(&buffer, move |view, _, event, cx| {
            let Some(editor) = view.editors.get_mut(&path) else {
                return;
            };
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
            has_choices: false,
            regions: Arc::default(),
            active: 0,
            headers: [ToggleState::Unselected; 2],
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

    fn reloaded(&mut self, cx: &mut Context<ConflictResolutionView>) {
        if self.buffer.read(cx).has_conflict() {
            return;
        }
        let removed: collections::HashSet<_> = self.blocks.drain(..).flatten().collect();
        if !removed.is_empty() {
            self.result
                .update(cx, |editor, cx| editor.remove_blocks(removed, None, cx));
        }
        self.history.clear();
        self.regions = Arc::default();
        self.active = 0;
        self.choices.clear();
        self.headers = [ToggleState::Unselected; 2];
        self.has_choices = false;
        self.original = self.buffer.read(cx).text_snapshot();
        self.last_edit = self.original.clone();
        cx.notify();
    }

    fn undo(
        &mut self,
        edit: TransactionId,
        undone: bool,
        cx: &mut Context<ConflictResolutionView>,
    ) {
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
        for (index, choice) in &mut entry.changes {
            std::mem::swap(&mut self.choices[*index], choice);
        }
        let changed = entry
            .changes
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>();
        self.update_blocks(changed, cx);
    }

    fn edited(&mut self, cx: &mut Context<ConflictResolutionView>) {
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
            for (index, choice) in self.choices.iter().enumerate().skip(first) {
                if choice.range.start.to_offset(buffer) > edit.new.end {
                    break;
                }
                if choice.available != choice.matches(buffer, &self.original, &self.regions[index])
                {
                    changed.push(index);
                }
            }
        }
        self.last_edit = buffer.text_snapshot();
        changed.sort_unstable();
        changed.dedup();
        self.update_blocks(changed, cx);
    }

    fn apply(
        &mut self,
        change: Change,
        window: &mut Window,
        cx: &mut Context<ConflictResolutionView>,
    ) {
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
                Change::Toggle(target, side) if target == index => selected[side as usize] ^= true,
                Change::Toggle(..) => {}
                Change::ToggleAll(side) => {
                    selected[side as usize] = !self.headers[side as usize].selected()
                }
                Change::Reset => selected = [false; 2],
            }
            // An empty result spans both biases. Re-anchor it when another
            // choice inserts text at the same position, in original file order.
            if selected == choice.selected && choice.range.start.bias != language::Bias::Left {
                continue;
            }
            let region = &self.regions[index];
            if !choice.matches(&current, &self.original, region) {
                continue;
            }
            let range = choice.range.to_offset(&current);
            let start = range.start.saturating_add_signed(delta);
            let mut end = start;
            if selected != choice.selected {
                let text: String = Choice::sources(region, selected)
                    .flat_map(|source| self.original.text_for_range(source))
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
            let range = if offsets.is_empty() {
                after.anchor_before(offsets.start)..after.anchor_after(offsets.end)
            } else {
                after.anchor_after(offsets.start)..after.anchor_before(offsets.end)
            };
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
        cx: &mut Context<ConflictResolutionView>,
    ) {
        let mut changed = changed.into_iter().peekable();
        if changed.peek().is_none() {
            return;
        }
        let view = cx.entity();
        cx.defer(move |cx| view.update(cx, ConflictResolutionView::refresh_highlights));
        let view = cx.weak_entity();
        let id = self.result.entity_id();
        self.result.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let current = self.buffer.read(cx);
            let mut removed = collections::HashSet::default();
            let mut added = Vec::new();
            let mut blocks = Vec::new();
            for index in changed {
                removed.extend(self.blocks[index].take());
                let choice = &mut self.choices[index];
                choice.available = choice.matches(current, &self.original, &self.regions[index]);
                if !choice.available || choice.selected == [false; 2] {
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
        self.has_choices = self.choices.iter().any(|choice| choice.available);
        self.headers = [Side::Ours, Side::Theirs].map(|side| {
            let mut states = self
                .choices
                .iter()
                .filter(|choice| choice.available)
                .map(|choice| choice.selected[side as usize]);
            let first = states.next().unwrap_or_default();
            if states.all(|state| state == first) {
                first.into()
            } else {
                ToggleState::Indeterminate
            }
        });
        cx.notify();
    }

    pub(super) fn panes(
        &self,
        sides: &SidePanes,
        view: &ConflictResolutionView,
        cx: &Context<ConflictResolutionView>,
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
                        header.child(
                            div()
                                .debug_selector(move || format!("merge-all-{}", side.label(None)))
                                .child(
                                    Checkbox::new(side.label(None), self.headers[side as usize])
                                        .label(side.label(view.repository.read(cx).merge.operation))
                                        .disabled(disabled)
                                        .tooltip(ui::Tooltip::text(
                                            "Toggle this side in all conflicts",
                                        ))
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.choose(id, Change::ToggleAll(side), window, cx)
                                        })),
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
                                        .disabled(
                                            disabled
                                                || self.headers == [ToggleState::Unselected; 2],
                                        )
                                        .tooltip(ui::Tooltip::text(
                                            "Restore conflict markers for checkbox resolutions",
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

impl ConflictResolutionView {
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
        let path = self.selected.clone();
        window.on_next_frame(move |window, cx| {
            let Some(view) = view.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                if view.selected == path
                    && let Some(editor) = path.as_ref().and_then(|path| view.editors.get(path))
                    && let Some(SidePanes::Pending {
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
        let path = self.selected.as_ref()?;
        let editor = self.editors.get(path)?;
        (editor.result.entity_id() == id
            && editor.has_choices
            && self.sides.is_some()
            && self.mutation.is_none()
            && !editor.buffer.read(cx).read_only()
            && self.writable(cx)
            && self.unmerged(path, cx))
        .then_some(editor)
    }

    fn choose(
        &mut self,
        id: EntityId,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.choosable_editor(id, cx).is_some()
            && let Some(path) = &self.selected
            && let Some(editor) = self.editors.get_mut(path)
        {
            if let Change::Toggle(index, _) = change {
                editor.active = index;
            }
            editor.apply(change, window, cx);
            window.focus(&editor.result.focus_handle(cx), cx);
        }
    }
}
