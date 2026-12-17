use super::*;
use language::Point;
use merge_regions::merge_regions;

pub(in crate::conflict_resolution) struct ToolInput {
    sources: Sources,
    fill: Option<Arc<str>>,
}

pub(super) struct ToolChoice {
    pub range: Range<usize>,
    pub offered: [bool; 2],
    pub opening: [bool; 2],
    pub sources: [Rope; 3],
}

impl ToolInput {
    pub(in crate::conflict_resolution) fn prepare(
        opening: &TextBufferSnapshot,
        stages: &Stages<Rope>,
    ) -> Self {
        let (sides, base) = stages;
        let Some(base) = base
            .as_ref()
            .filter(|_| marker_line(opening.as_rope()).is_none())
        else {
            return Self {
                sources: Sources::Markers(project::ConflictSet::parse(opening).conflicts),
                fill: None,
            };
        };
        let mut choices = Vec::new();
        let mut merged = String::new();
        let fill = opening.is_empty();
        let result = if fill { base } else { opening.as_rope() };
        let result_changes = if fill {
            Vec::new()
        } else {
            language::line_diff(&base.to_string(), &result.to_string())
        };
        let mut offset = 0;
        for region in merge_regions(stages, &result_changes) {
            let rows = diff::project_rows(region.base.clone(), &result_changes, false);
            let range = result.point_to_offset(Point::new(rows.start, 0))
                ..result.point_to_offset(Point::new(rows.end, 0));
            let current = result.slice(range.clone());
            let mut unchecked = base.slice_rows(region.base.clone());
            let mut selected = [false; 2];
            let [ours, theirs] = std::array::from_fn(|side| {
                let mut contents = sides[side].slice(region.sides[side].clone());
                if !contents.is_empty() && range.end < result.len() && !contents.ends_with("\n") {
                    contents.push("\n");
                }
                contents
            });
            let matches = |text: &Rope| {
                current.len() == text.len()
                    && current
                        .bytes_in_range(0..current.len())
                        .flatten()
                        .eq(text.bytes_in_range(0..text.len()).flatten())
            };
            let unresolved = region.changed == [true; 2];
            if !fill && region.changed[0] && matches(&ours) {
                selected[0] = true;
            } else if !fill && region.changed[1] && matches(&theirs) {
                selected[1] = true;
            } else if fill && !unresolved {
                selected = region.changed;
            }
            if !fill && selected == [false; 2] {
                unchecked = current;
            } else if unresolved {
                unchecked = Rope::from(region.markers(stages).as_str());
            }
            let sources = [ours, theirs, unchecked];
            let range = if fill {
                merged.extend(base.chunks_in_range(offset..range.start));
                offset = range.end;
                let start = merged.len();
                let chosen = &sources[selected.iter().position(|taken| *taken).unwrap_or(2)];
                merged.extend(chosen.chunks());
                start..merged.len()
            } else {
                range
            };
            choices.push(ToolChoice {
                range,
                opening: selected,
                offered: region.changed,
                sources,
            });
        }
        if fill {
            merged.extend(base.chunks_in_range(offset..base.len()));
        }
        Self {
            sources: Sources::Projected(choices.into()),
            fill: (!merged.is_empty()).then(|| merged.into()),
        }
    }
}

impl MergeView {
    pub(in crate::conflict_resolution) fn for_tool(
        project: Entity<Project>,
        buffer: Entity<Buffer>,
        stages: Stages<Rope>,
        input: ToolInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(fill) = input.fill {
            buffer.update(cx, |buffer, cx| {
                buffer.finalize_last_transaction();
                buffer.edit([(0..0, fill)], None, cx);
                buffer.finalize_last_transaction();
            });
        }
        let mut editor = MergeEditor::new(project, buffer, false, window, cx);
        editor.sources = input.sources;
        editor.choices = match &editor.sources {
            Sources::Markers(markers) => markers
                .iter()
                .map(|region| Choice {
                    range: region.range.clone(),
                    selected: [false; 2],
                    available: true,
                })
                .collect(),
            Sources::Projected(choices) => choices
                .iter()
                .map(|choice| Choice {
                    range: choice_range(&editor.original, choice.range.clone()),
                    selected: choice.opening,
                    available: true,
                })
                .collect(),
        };
        editor.blocks.resize(editor.choices.len(), None);
        editor.update_blocks(0..editor.choices.len(), cx);
        cx.subscribe(&editor.result, |view, _, event, cx| match event {
            EditorEvent::Saved => {
                view.saved_in_tab = true;
                cx.emit(ItemEvent::UpdateTab);
            }
            EditorEvent::DirtyChanged => cx.emit(ItemEvent::UpdateTab),
            EditorEvent::BufferEdited => cx.emit(ItemEvent::Edit),
            _ => {}
        })
        .detach();
        Self {
            editor,
            git: None,
            saved_in_tab: false,
            invalidated: false,
            sides: Some(SidePanes::Pending {
                ropes: stages,
                queued: false,
            }),
        }
    }
}
