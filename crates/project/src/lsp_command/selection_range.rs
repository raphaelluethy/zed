use super::*;

pub(crate) fn selection_range_chain(
    buffer: &Buffer,
    position: usize,
    selection: lsp::SelectionRange,
) -> Vec<Range<usize>> {
    let mut chain = Vec::new();
    let mut previous = position..position;
    let mut next = Some(selection);
    while let Some(selection) = next {
        let start = point_from_lsp(selection.range.start);
        let end = point_from_lsp(selection.range.end);
        if buffer.clip_point_utf16(start, Bias::Left) != start.0
            || buffer.clip_point_utf16(end, Bias::Left) != end.0
        {
            break;
        }
        let range = buffer.point_utf16_to_offset(start.0)..buffer.point_utf16_to_offset(end.0);
        if range.start > previous.start || range.end < previous.end {
            break;
        }
        if range != previous {
            previous = range.clone();
            chain.push(range);
        }
        next = selection.parent.map(|parent| *parent);
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    #[gpui::test]
    fn selection_range_chain_validates_utf16_and_parent_containment(cx: &mut gpui::TestAppContext) {
        let buffer = cx.new(|cx| Buffer::local("😀foo", cx));
        let chain = |columns: &[Range<u32>]| {
            let mut parent = None;
            for range in columns.iter().rev() {
                parent = Some(Box::new(lsp::SelectionRange {
                    range: lsp::Range::new(
                        lsp::Position::new(0, range.start),
                        lsp::Position::new(0, range.end),
                    ),
                    parent,
                }));
            }
            buffer.read_with(cx, |buffer, _| {
                selection_range_chain(buffer, 5, *parent.expect("nonempty test chain"))
            })
        };
        assert_eq!(chain(&[3..3, 2..4, 2..4, 0..5]), vec![4..6, 0..7]);
        assert_eq!(chain(&[2..4, 3..5, 0..5]), vec![4..6]);
        assert!(chain(&[1..4]).is_empty());
        assert!(chain(&[2..6]).is_empty());
        assert!(chain(&[4..5]).is_empty());
    }
}
