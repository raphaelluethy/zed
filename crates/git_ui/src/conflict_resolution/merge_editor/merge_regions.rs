use super::*;
use language::Point;

pub(in crate::conflict_resolution) struct Seed {
    opening: TextBufferSnapshot,
    edits: Vec<(Range<usize>, Arc<str>)>,
}

impl Seed {
    pub(super) fn for_git(opening: TextBufferSnapshot, stages: &Stages<Rope>) -> Option<Self> {
        let ([ours, _], _) = stages;
        if opening.len() != ours.len()
            || !opening
                .bytes_in_range(0..opening.len())
                .flatten()
                .eq(ours.bytes_in_range(0..ours.len()).flatten())
            || marker_line(ours).is_some()
        {
            return None;
        }
        let mut edits = Vec::new();
        for region in merge_regions(stages, &[]) {
            if !region.changed[1] {
                continue;
            }
            let range = region.sides[0].clone();
            let replacement = if region.changed[0] {
                region.markers(stages)
            } else {
                stages.0[1].slice(region.sides[1].clone()).to_string()
            };
            edits.push((range, replacement.into()));
        }
        (!edits.is_empty()).then_some(Self { opening, edits })
    }

    pub(in crate::conflict_resolution) fn apply(self, buffer: &Entity<Buffer>, cx: &mut App) {
        buffer.update(cx, |buffer, cx| {
            if buffer.version == self.opening.version
                && !buffer.read_only()
                && !buffer.is_dirty()
                && !buffer.has_conflict()
            {
                buffer.finalize_last_transaction();
                buffer.edit(self.edits, None, cx);
                buffer.finalize_last_transaction();
            }
        });
    }
}

pub(super) struct Region {
    pub base: Range<u32>,
    pub sides: [Range<usize>; 2],
    pub changed: [bool; 2],
}

impl Region {
    pub(super) fn markers(&self, (sides, _): &Stages<Rope>) -> String {
        let mut markers = String::new();
        for (index, label) in ["<<<<<<< LOCAL\n", "=======\n"].into_iter().enumerate() {
            markers.push_str(label);
            markers.extend(sides[index].chunks_in_range(self.sides[index].clone()));
            if !markers.ends_with('\n') {
                markers.push('\n');
            }
        }
        markers.push_str(">>>>>>> REMOTE\n");
        markers
    }
}

pub(super) fn merge_regions(
    (sides, base): &Stages<Rope>,
    result_changes: &[(Range<u32>, Range<u32>)],
) -> Vec<Region> {
    let reference = base.as_ref().unwrap_or(&sides[0]).to_string();
    let changes = sides
        .each_ref()
        .map(|side| language::line_diff(&reference, &side.to_string()));
    // Group touching changes in ancestor coordinates. An insertion occupies
    // no ancestor rows, but still belongs to both changes at its boundary.
    let mut intervals = changes
        .iter()
        .enumerate()
        .flat_map(|(index, hunks)| {
            hunks.iter().map(move |(old, _)| {
                // A supplied resolution can replace several conflicts in one hunk.
                // Never give two checkbox rows ownership of the same result text.
                let mut rows = old.clone();
                let first = result_changes.partition_point(|(range, _)| range.end <= old.start);
                for (range, _) in &result_changes[first..] {
                    if range.start >= old.end {
                        break;
                    }
                    rows.start = rows.start.min(range.start);
                    rows.end = rows.end.max(range.end);
                }
                (rows, index)
            })
        })
        .collect::<Vec<_>>();
    intervals.sort_unstable_by_key(|(rows, _)| rows.start);
    let mut intervals = intervals.into_iter().peekable();
    let mut regions = Vec::new();
    while let Some((mut rows, first)) = intervals.next() {
        let mut changed = [base.is_none(); 2];
        changed[first] = true;
        while let Some((next, side)) = intervals.next_if(|(next, _)| next.start <= rows.end) {
            rows.end = rows.end.max(next.end);
            changed[side] = true;
        }
        let ranges = std::array::from_fn(|index| {
            let rows = diff::project_rows(rows.clone(), &changes[index], true);
            let offset = |row| sides[index].point_to_offset(Point::new(row, 0));
            offset(rows.start)..offset(rows.end)
        });
        if changed == [true; 2]
            && ranges[0].len() == ranges[1].len()
            && sides[0]
                .bytes_in_range(ranges[0].clone())
                .flatten()
                .eq(sides[1].bytes_in_range(ranges[1].clone()).flatten())
        {
            changed[1] = false;
        }
        regions.push(Region {
            base: rows,
            sides: ranges,
            changed,
        });
    }
    regions
}
