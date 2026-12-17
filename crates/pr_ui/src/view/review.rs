use multi_buffer::{MultiBufferRow, ToPoint};

use super::*;

enum Refresh {
    Threads(comments::Threads),
    Detail(Box<PullRequestDetail>),
}

impl PullRequestView {
    pub(super) fn compose(
        &mut self,
        action: ReviewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.is_some() || self.submitting.is_some() {
            return;
        }
        let input = matches!(
            action,
            ReviewAction::Comment { .. }
                | ReviewAction::Reply(_)
                | ReviewAction::Approve
                | ReviewAction::RequestChanges
        )
        .then(|| {
            let input = cx.new(|cx| Editor::auto_height(2, 6, window, cx));
            window.focus(&input.focus_handle(cx), cx);
            input
        });
        self.composer = Some((action, input));
        self.message = None;
        cx.notify();
    }

    fn comment_target(&self, cx: &App) -> Option<ReviewAction> {
        let file = self.changes.as_ref()?.files.get(self.selected)?;
        if file.status == StatusCode::Unmodified || self.error.is_some() {
            return None;
        }
        let editor = self.editor.as_ref()?.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let row = editor
            .selections
            .newest_anchor()
            .head()
            .to_point(&snapshot)
            .row;
        // GitHub accepts inline comments on changed rows and three rows of context.
        let end = snapshot.max_point();
        if (row == end.row && end.column == 0)
            || !snapshot
                .row_infos(MultiBufferRow(row.saturating_sub(3)))
                .take_while(|info| info.multibuffer_row.is_some_and(|line| line.0 <= row + 3))
                .any(|info| info.diff_status.is_some())
        {
            return None;
        }
        let info = snapshot.row_infos(MultiBufferRow(row)).next()?;
        let side = if info.diff_status.is_some_and(|status| status.is_deleted()) {
            DiffSide::Left
        } else {
            DiffSide::Right
        };
        let line = info.buffer_row?;
        let base_line = if info.diff_status.is_none() {
            let buffer = snapshot.as_singleton()?;
            let diff = snapshot.diff_for_buffer_id(buffer.remote_id())?;
            Some(
                diff.buffer_point_to_base_text_point(language::Point::new(line, 0), buffer)
                    .row
                    + 1,
            )
        } else {
            None
        };
        Some(ReviewAction::Comment {
            path: file.path.clone(),
            previous_path: file.previous_path.clone(),
            line: line + 1,
            base_line,
            side,
        })
    }

    pub(super) fn comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(action) = self.comment_target(cx) {
            self.compose(action, window, cx);
        }
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((action, input)), Some(changes), None) =
            (&self.composer, &self.changes, &self.submitting)
        else {
            return;
        };
        let body = input
            .as_ref()
            .map(|input| input.read(cx).text(cx))
            .unwrap_or_default();
        if input.is_some() && body.trim().is_empty() && !matches!(action, ReviewAction::Approve) {
            self.message = Some("Enter a comment before submitting.".into());
            cx.notify();
            return;
        }
        let action = action.clone();
        let session = self.session.clone();
        let detail = changes.detail.clone();
        self.message = None;
        self.submitting = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    session
                        .host()?
                        .submit_review(
                            &session.target.remote,
                            &detail,
                            &action,
                            &body,
                            &session.token,
                            session.client.as_ref(),
                        )
                        .await?;
                    let number = detail.summary.pull_request.number;
                    let refresh = if matches!(action, ReviewAction::Comment { .. } | ReviewAction::Reply(_)) {
                        comments::load(&session, number).await.map(Refresh::Threads)
                    } else {
                        session.host()?.get_pull_request(&session.target.remote, number, Some(&session.token), session.client.as_ref()).await.map(|detail| Refresh::Detail(Box::new(detail)))
                    };
                    anyhow::Ok(refresh)
                })
                .await;
            if let Some(view) = this.upgrade() {
                view.update_in(cx, |view, window, cx| {
                    view.submitting = None;
                    match result {
                        Err(error) => view.message = Some(error.to_string().into()),
                        Ok(_) if view.changes.is_none() => {
                            view.composer = None;
                            view.message =
                                Some(format!("Submitted as {}", view.session.login).into());
                        }
                        Ok(refresh) => {
                            view.composer = None;
                            view.message = Some(match refresh {
                                Ok(Refresh::Threads(threads)) => {
                                    if let Some(changes) = &mut view.changes {
                                        comments::include_files(&threads, &mut changes.files);
                                        changes.threads = threads;
                                        changes.comment_error = None;
                                        changes.update_labels();
                                        view.select(view.selected, window, cx);
                                    }
                                    "Submitted".into()
                                }
                                Ok(Refresh::Detail(detail)) => {
                                    if let Some(changes) = &mut view.changes {
                                        if detail.head_sha != changes.detail.head_sha || detail.base_sha != changes.detail.base_sha {
                                            view.changes = None;
                                            view.error = Some("Submitted. The diff changed. Reopen this pull request.".into());
                                        } else {
                                            changes.detail = *detail;
                                            changes.update_labels();
                                        }
                                    }
                                    "Submitted".into()
                                }
                                Err(error) => {
                                    format!("Submitted, but refresh failed: {error}").into()
                                }
                            });
                        }
                    }
                    cx.notify();
                })
                .ok();
            }
        }));
        cx.notify();
    }

    pub(super) fn review_bar(&self, detail: &PullRequestDetail, cx: &Context<Self>) -> AnyElement {
        if let Some((action, input)) = &self.composer {
            let label: SharedString = match action {
                ReviewAction::Comment {
                    path, line, side, ..
                } => format!("{}:{line} ({side:?})", path.as_unix_str()).into(),
                ReviewAction::Reply(_) => "Reply".into(),
                ReviewAction::Approve => "Approve (optional comment)".into(),
                ReviewAction::RequestChanges => "Request changes".into(),
                ReviewAction::Merge { squash: false } => {
                    format!("Merge into {}?", detail.target_branch).into()
                }
                ReviewAction::Merge { squash: true } => {
                    format!("Squash and merge into {}?", detail.target_branch).into()
                }
                ReviewAction::SetDraft(true) => "Convert to draft?".into(),
                ReviewAction::SetDraft(false) => "Mark ready for review?".into(),
                ReviewAction::Close => "Close this pull request?".into(),
                ReviewAction::Reopen => "Reopen this pull request?".into(),
                ReviewAction::RequestReviewers(users) => format!(
                    "Request review from {}?",
                    users
                        .iter()
                        .map(|user| user.login.as_ref())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .into(),
                ReviewAction::Retract if detail.start_sha.is_some() => {
                    "Withdraw your GitLab approval? Existing notes will remain.".into()
                }
                ReviewAction::Retract => {
                    "Retract your latest verdict? This leaves a public dismissal message on GitHub."
                        .into()
                }
            };
            let busy = self.submitting.is_some();
            return v_flex()
                .gap_1()
                .child(Label::new(label))
                .children(input.clone())
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("submit", if busy { "Submitting…" } else { "Submit" })
                                .style(ButtonStyle::Filled)
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.submit(window, cx)),
                                ),
                        )
                        .child(Button::new("cancel", "Cancel").disabled(busy).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.composer = None;
                                this.message = None;
                                cx.notify();
                            }),
                        )),
                )
                .into_any_element();
        }
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("comment", "Comment on line")
                    .disabled(self.comment_target(cx).is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.comment(window, cx))),
            )
            .when(
                detail.summary.author.as_ref() != Some(&self.session.login)
                    && detail.summary.state == PullRequestState::Open,
                |this| {
                    this.children(
                        [
                            ("Approve", ReviewAction::Approve),
                            ("Request changes", ReviewAction::RequestChanges),
                            ("Retract", ReviewAction::Retract),
                        ]
                        .map(|(label, action)| {
                            Button::new(label, label).on_click(cx.listener(
                                move |this, _, window, cx| this.compose(action.clone(), window, cx),
                            ))
                        }),
                    )
                },
            )
            .child(self.author_actions(detail, cx))
            .into_any_element()
    }
}
