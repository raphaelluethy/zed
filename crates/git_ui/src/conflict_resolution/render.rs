use super::*;
use gpui::uniform_list;
use std::ops::Range;
use ui::{ListItem, TintColor, Tooltip};

impl ConflictResolutionView {
    fn operation_bar(&self, operation: GitOperation, cx: &Context<Self>) -> impl IntoElement {
        let button = |action, label: &'static str| {
            Button::new(label, label)
                .when(action == OperationAction::Continue, |button| {
                    button.style(ButtonStyle::Tinted(TintColor::Accent))
                })
                .disabled(self.mutation.is_some() || !self.can_run(action, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_operation(action, window, cx);
                }))
        };
        h_flex()
            .flex_wrap()
            .flex_none()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(Icon::new(IconName::GitMergeConflict).color(Color::Warning))
            .child(Label::new(operation_name(operation)))
            .child(div().flex_1())
            .child(button(OperationAction::Abort, "Abort"))
            .when(operation != GitOperation::Merge, |bar| {
                bar.child(button(OperationAction::Skip, "Skip"))
            })
            .child(button(OperationAction::Continue, "Continue"))
    }

    fn file_list(&self, cx: &Context<Self>) -> impl IntoElement {
        uniform_list(
            "conflicted-files",
            self.files.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let path = this.files.get(index)?.clone();
                        let label: SharedString = path.as_unix_str().to_owned().into();
                        Some(
                            ListItem::new(("conflict-file", index))
                                .toggle_state(this.selected.as_ref() == Some(&path))
                                .child(Label::new(label.clone()).truncate_start())
                                .when(this.file_dirty(&path, cx), |item| {
                                    item.end_slot(ui::Indicator::dot().color(Color::Accent))
                                })
                                .tooltip(move |_, cx| Tooltip::simple(label.clone(), cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select(path.clone(), window, cx);
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .h_full()
        .w(rems(16.))
        .max_w(relative(0.35))
        .py_1()
        .border_r_1()
        .border_color(cx.theme().colors().border)
        .bg(cx.theme().colors().panel_background)
    }

    fn file_panel(&self, path: &RepoPath, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(self.file_header(path, cx))
            .when_some(self.editors.get(path), |panel, editor| {
                let body = div().flex_1().min_h_0();
                panel.child(if let Some(sides) = &self.sides {
                    body.child(editor.panes(sides, self, cx))
                } else {
                    body.child(editor.result.clone())
                })
            })
    }

    fn file_header(&self, path: &RepoPath, cx: &Context<Self>) -> impl IntoElement {
        let (summary, editable) = match &self.preview {
            Some(Preview::Text(summary)) => (summary.clone(), true),
            Some(Preview::WholeFile(summary)) => (summary.clone(), false),
            Some(Preview::Failed(error)) => {
                return v_flex()
                    .p_3()
                    .child(Label::new(error.clone()).color(Color::Error));
            }
            None => {
                return v_flex()
                    .p_3()
                    .child(Label::new("Loading file versions…").color(Color::Muted));
            }
        };
        let operation = self.repository.read(cx).merge.operation;
        let dirty = self.file_dirty(path, cx);
        let disabled = dirty || self.mutation.is_some() || !self.writable(cx);
        let actions = h_flex()
            .flex_wrap()
            .gap_1()
            .children(
                [
                    ConflictResolution::Ours,
                    ConflictResolution::Theirs,
                    ConflictResolution::Delete,
                ]
                .map(|resolution| {
                    let label = resolution_label(resolution, operation);
                    Button::new(label, label)
                        .style(ButtonStyle::Outlined)
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resolve(resolution, window, cx);
                        }))
                }),
            )
            .when(editable, |actions| {
                actions.child(div().flex_1()).child(
                    Button::new("mark-resolved", "Mark Resolved")
                        .style(ButtonStyle::Tinted(TintColor::Accent))
                        .disabled(disabled)
                        .on_click(cx.listener(|this, _, _, cx| this.mark_resolved(cx))),
                )
            });
        v_flex()
            .p_2()
            .gap_1()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(path.as_unix_str().to_owned()).truncate_start())
                    .child(div().flex_1())
                    .children(self.base_toggle(cx))
                    .children(self.navigation(cx)),
            )
            .child(
                Label::new(summary)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when(self.unmerged(path, cx), |header| header.child(actions))
            .when(dirty, |header| {
                header.child(
                    Label::new("Save your changes before resolving this file.")
                        .size(LabelSize::Small)
                        .color(Color::Warning),
                )
            })
    }
}

impl Render for ConflictResolutionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        self.queue_side_panes(window, cx);
        let operation = self.repository.read(cx).merge.operation;
        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .when_some(operation, |view, operation| {
                view.child(self.operation_bar(operation, cx))
            })
            .when_some(self.error.as_ref(), |view, error| {
                view.child(
                    div()
                        .id("conflict-error")
                        .max_h(rems(8.))
                        .overflow_y_scroll()
                        .p_2()
                        .child(Label::new(error.clone()).color(Color::Error)),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(!self.files.is_empty(), |view| {
                        view.child(self.file_list(cx))
                    })
                    .map(|body| {
                        if let Some(path) = &self.selected {
                            body.child(self.file_panel(path, cx))
                        } else {
                            let message = if !self.files.is_empty() {
                                "Select a file to resolve conflicts."
                            } else if operation.is_some() {
                                "No unresolved conflicts. Continue when ready."
                            } else {
                                "No conflicts or Git operation in progress."
                            };
                            body.child(
                                h_flex()
                                    .flex_1()
                                    .justify_center()
                                    .child(Label::new(message).color(Color::Muted)),
                            )
                        }
                    }),
            )
    }
}
