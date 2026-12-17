use std::collections::BTreeMap;

use editor::display_map::{BlockPlacement, BlockProperties, BlockStyle};
use multi_buffer::{Anchor, MultiBufferRow, MultiBufferSnapshot};

use super::*;

pub(super) type Threads = BTreeMap<RepoPath, Vec<Arc<Vec<ReviewComment>>>>;

pub(super) async fn load(session: &Session, number: u32) -> Result<Threads> {
    let mut cursor = None;
    let mut grouped = BTreeMap::<SharedString, Vec<ReviewComment>>::new();
    let mut bytes = 0;
    for _ in 0..50 {
        let page = session
            .host()?
            .review_comments(
                &session.target.remote,
                number,
                cursor.as_ref(),
                Some(&session.token),
                session.client.as_ref(),
            )
            .await?;
        for comment in page.items {
            bytes += comment.body.len();
            ensure!(bytes <= 16 * 1024 * 1024, "Comments exceed 16 MiB");
            grouped
                .entry(comment.thread_id.clone())
                .or_default()
                .push(comment);
        }
        cursor = page.next_page;
        if cursor.is_none() {
            break;
        }
    }
    ensure!(cursor.is_none(), "Too many comments");
    let mut threads = Threads::new();
    for mut thread in grouped.into_values() {
        thread.sort_by_key(|comment| comment.id);
        if let Some(root) = thread.first() {
            threads
                .entry(root.path.clone())
                .or_default()
                .push(Arc::new(thread));
        }
    }
    Ok(threads)
}

pub(super) fn include_files(threads: &Threads, files: &mut Vec<PullRequestFile>) {
    let mut missing = threads.keys().collect::<std::collections::BTreeSet<_>>();
    for file in files.iter() {
        missing.remove(&file.path);
    }
    files.extend(missing.into_iter().map(|path| PullRequestFile {
        path: path.clone(),
        previous_path: None,
        status: StatusCode::Unmodified,
        blob_id: None,
        diff_stat: Default::default(),
        patch: None,
    }));
}

pub(super) fn blocks(
    snapshot: &MultiBufferSnapshot,
    threads: Vec<Arc<Vec<ReviewComment>>>,
    view: gpui::WeakEntity<PullRequestView>,
) -> Vec<BlockProperties<Anchor>> {
    let mut anchors = BTreeMap::new();
    for thread in &threads {
        if let Some(root) = thread.first()
            && let Some(line) = root.line
        {
            anchors.insert((root.side == Some(DiffSide::Left), line), None);
        }
    }
    // Expanded deletions carry base-buffer row numbers, not head row numbers.
    if !anchors.is_empty() {
        let mut base_line = 0;
        for row in snapshot.row_infos(MultiBufferRow(0)) {
            let (Some(line), Some(display)) = (row.buffer_row, row.multibuffer_row) else {
                continue;
            };
            let deleted = row.diff_status.is_some_and(|status| status.is_deleted());
            let anchor = || snapshot.anchor_before(language::Point::new(display.0, 0));
            if !deleted && let Some(right) = anchors.get_mut(&(false, line + 1)) {
                *right = Some(anchor());
            }
            if deleted || row.diff_status.is_none() {
                base_line += 1;
                if let Some(left) = anchors.get_mut(&(true, base_line)) {
                    *left = Some(anchor());
                }
            }
        }
    }
    threads
        .into_iter()
        .filter_map(|thread| {
            let root = thread.first()?;
            let anchor = root.line.and_then(|line| {
                anchors
                    .get(&(root.side == Some(DiffSide::Left), line))
                    .copied()
                    .flatten()
            });
            let location: SharedString = match (anchor, root.line.or(root.original_line)) {
                (None, Some(line)) => format!("Outdated · line {line}").into(),
                (_, Some(line)) => format!("Line {line}").into(),
                _ => "File comment".into(),
            };
            let id = root.id;
            let reply = ReviewAction::Reply(root.thread_id.clone());
            let view = view.clone();
            Some(BlockProperties {
                placement: anchor
                    .map(BlockPlacement::Below)
                    .unwrap_or(BlockPlacement::Above(Anchor::Min)),
                height: Some((thread.len() as u32 * 3 + 2).min(14)),
                style: BlockStyle::Sticky,
                priority: id as usize,
                render: Arc::new(move |cx| {
                    v_flex()
                        .id(("thread", id))
                        .overflow_y_scroll()
                        .w_full()
                        .h(cx.line_height * cx.height as f32)
                        .bg(cx.app.theme().colors().panel_background)
                        .px_3()
                        .py_1()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Label::new(location.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Button::new("reply", "Reply")
                                        .size(ButtonSize::Compact)
                                        .on_click({
                                            let reply = reply.clone();
                                            let view = view.clone();
                                            move |_, window, cx| {
                                                if let Some(view) = view.upgrade() {
                                                    view.update(cx, |view, cx| {
                                                        view.compose(reply.clone(), window, cx)
                                                    });
                                                }
                                            }
                                        }),
                                ),
                        )
                        .children(thread.iter().enumerate().map(|(index, comment)| {
                            v_flex()
                                .flex_none()
                                .when(index > 0, |this| this.pl_4())
                                .child(
                                    Label::new(
                                        comment
                                            .author
                                            .clone()
                                            .unwrap_or_else(|| "Unknown author".into()),
                                    )
                                    .color(Color::Accent),
                                )
                                .child(comment.body.clone())
                        }))
                        .into_any_element()
                }),
            })
        })
        .collect()
}
