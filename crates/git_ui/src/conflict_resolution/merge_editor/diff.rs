use super::*;
use editor::{HighlightKey, NavigationOverlayKey};
use language::Point;
use multi_buffer::{MultiBufferOffset, MultiBufferSnapshot};
use std::{sync::atomic::Ordering, time::Duration};

struct ChangedLines;
struct ChangedWords;

type Highlights = Vec<Range<editor::Anchor>>;

impl Navigation {
    pub(super) fn compare(
        &mut self,
        merge: &MergeEditor,
        sides: &[Entity<Editor>; 2],
        debounce: bool,
        cx: &mut Context<MergeView>,
    ) {
        let generation = self.generation.clone();
        let current = generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let result = merge.buffer.read(cx).text_snapshot();
        let original = merge.original.clone();
        let sources = merge.sources.clone();
        let count = merge.choices.len();
        let snapshots = sides
            .iter()
            .chain(&self.base_editor)
            .map(|editor| editor.read(cx).buffer().read(cx).snapshot(cx))
            .collect::<Vec<_>>();
        let mut ranges = self.sides.clone();
        self.diff = Some(cx.spawn(async move |view, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let version = result.version.clone();
            let Some((ranges, highlights)) = cx
                .background_spawn(async move {
                    // Dropping the task cannot interrupt synchronous diff work already in progress.
                    let check_current =
                        || (generation.load(Ordering::Relaxed) == current).then_some(());
                    check_current()?;
                    // line_diff needs contiguous strings. Share Result across comparisons
                    // and release each stage's scratch string before expanding the next.
                    let opening = (ranges[0].len() != count && original.version != result.version)
                        .then(|| original.text());
                    let text = result.text();
                    let mut highlights = Vec::new();
                    for (snapshot, conflicts) in snapshots.iter().zip(&mut ranges) {
                        check_current()?;
                        let stage = snapshot.text();
                        let changes = language::line_diff(&text, &stage);
                        check_current()?;
                        if conflicts.len() != count {
                            let initial = opening
                                .as_ref()
                                .map(|opening| language::line_diff(opening, &stage));
                            let hunks = initial.as_ref().unwrap_or(&changes);
                            *conflicts = (0..count)
                                .map(|index| {
                                    let range = match &sources {
                                        Sources::Markers(regions) => regions[index].range.clone(),
                                        Sources::Projected(choices) => {
                                            choice_range(&original, choices[index].range.clone())
                                        }
                                    };
                                    project_rows(navigation::rows(&range, &original), hunks, false)
                                })
                                .collect();
                        }
                        highlights.push(changed_ranges(
                            &text,
                            &result,
                            &stage,
                            snapshot,
                            &changes,
                            conflicts,
                            check_current,
                        )?);
                    }
                    Some((ranges, highlights))
                })
                .await
            else {
                return;
            };
            view.update(cx, |view, cx| {
                let Some((merge, sides, navigation)) = view.active_merge() else {
                    return;
                };
                if merge.buffer.read(cx).version != version {
                    return;
                }
                navigation.sides = ranges;
                for (editor, (lines, words)) in
                    sides.iter().chain(&navigation.base_editor).zip(highlights)
                {
                    editor.update(cx, |editor, cx| {
                        editor.highlight_background(
                            HighlightKey::NavigationOverlay(NavigationOverlayKey::unique::<
                                ChangedLines,
                            >()),
                            &lines,
                            |_, theme| theme.status().modified_background,
                            cx,
                        );
                        editor.highlight_background(
                            HighlightKey::NavigationOverlay(NavigationOverlayKey::unique::<
                                ChangedWords,
                            >()),
                            &words,
                            |_, theme| theme.colors().version_control_word_added,
                            cx,
                        );
                    });
                }
                navigation.highlight(merge, sides, cx);
            })
            .log_err();
        }));
    }
}

pub(super) fn project_rows(
    rows: Range<u32>,
    changes: &[(Range<u32>, Range<u32>)],
    include_boundary_insertions: bool,
) -> Range<u32> {
    // Inclusive projection absorbs touching empty insertions; exclusive
    // projection leaves them outside so they keep their own highlight or edit.
    let inclusive = include_boundary_insertions || rows.is_empty();
    let boundary = |row, end| {
        let step_past_insertion = end == inclusive;
        let index = changes.partition_point(|(old, _)| {
            old.start < row || (step_past_insertion && old.start == row && old.is_empty())
        });
        let Some((old, new)) = index.checked_sub(1).and_then(|index| changes.get(index)) else {
            return row;
        };
        if row >= old.end {
            new.end + (row - old.end)
        } else if end {
            new.end
        } else {
            new.start
        }
    };
    boundary(rows.start, false)..boundary(rows.end, true)
}

fn changed_ranges(
    text: &str,
    result: &TextBufferSnapshot,
    stage: &str,
    snapshot: &MultiBufferSnapshot,
    changes: &[(Range<u32>, Range<u32>)],
    conflicts: &[Range<u32>],
    check_current: impl Fn() -> Option<()>,
) -> Option<(Highlights, Highlights)> {
    let mut lines = Vec::new();
    let mut words = Vec::new();
    let anchor = |offset| snapshot.anchor_before(MultiBufferOffset(offset));
    let offset = |row| {
        snapshot
            .point_to_offset(Point::new(row, 0).min(snapshot.max_point()))
            .0
    };
    for (old, new) in changes {
        check_current()?;
        let next = conflicts.partition_point(|range| range.end <= new.start);
        if new.is_empty()
            || conflicts
                .get(next)
                .is_some_and(|range| range.start < new.end)
        {
            continue;
        }
        let start = offset(new.start);
        let end = offset(new.end);
        lines.push(anchor(start)..anchor(end));
        if old.is_empty() || old.len() > 8 || new.len() > 8 || end - start > 512 {
            continue;
        }
        let before = result.point_to_offset(Point::new(old.start, 0))
            ..result.point_to_offset(Point::new(old.end, 0));
        if before.len() <= 512 {
            let (_, changed) =
                language::word_diff_ranges(&text[before], &stage[start..end], Default::default());
            words.extend(
                changed
                    .into_iter()
                    .map(|range| anchor(start + range.start)..anchor(start + range.end)),
            );
        }
    }
    Some((lines, words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_rows_inclusive_and_exclusive_boundary_insertions() {
        let insertion_at_end = [(1..1, 1..2)];
        assert_eq!(project_rows(0..1, &insertion_at_end, true), 0..2);
        assert_eq!(project_rows(0..1, &insertion_at_end, false), 0..1);
        assert_eq!(project_rows(1..2, &insertion_at_end, true), 1..3);
        assert_eq!(project_rows(1..2, &insertion_at_end, false), 2..3);
        assert_eq!(project_rows(1..1, &insertion_at_end, false), 1..2);

        let insertion_at_start = [(0..0, 0..2)];
        assert_eq!(project_rows(0..1, &insertion_at_start, false), 2..3);

        let interior_insertion = [(1..1, 1..2)];
        assert_eq!(project_rows(0..2, &interior_insertion, false), 0..3);
    }
}
