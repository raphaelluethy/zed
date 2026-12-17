use super::*;
use collections::{HashMap, HashSet};
use git::repository::{OperationOutcome, RebaseAction, RebaseCommit, RebasePlan};
use gpui::uniform_list;
use project::git_store::fork_undo::RecordedOperation;
use std::ops::Range;
use ui::{Headline, HeadlineSize, PopoverMenu, Tooltip};

#[derive(PartialEq, Eq)]
pub(super) enum Mode {
    Preview,
    Interactive,
    Squash(HashSet<Oid>),
}

pub(super) fn open(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    load: Task<anyhow::Result<RebasePlan>>,
    mode: Mode,
    window: &mut Window,
    cx: &mut App,
) {
    workspace
        .update(cx, |workspace, cx| {
            let handle = cx.weak_entity();
            workspace.toggle_modal(window, cx, |_, cx| {
                let task = cx.spawn(async move |this, cx| {
                    let result = load.await;
                    this.update(cx, |this: &mut InteractiveRebase, cx| {
                        this.error = result
                            .and_then(|plan| this.set_plan(plan))
                            .err()
                            .map(|error| error.to_string().into());
                        cx.notify();
                    })
                    .log_err();
                });
                InteractiveRebase {
                    mode,
                    workspace: handle,
                    repository: repository.clone(),
                    focus: cx.focus_handle(),
                    plan: None,
                    rows: Vec::new(),
                    editors: HashMap::default(),
                    error: None,
                    _load: task,
                }
            });
        })
        .log_err();
}

struct InteractiveRebase {
    mode: Mode,
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    focus: FocusHandle,
    plan: Option<RebasePlan>,
    rows: Vec<(RebaseCommit, RebaseAction)>,
    editors: HashMap<Oid, Entity<Editor>>,
    error: Option<SharedString>,
    _load: Task<()>,
}

impl ModalView for InteractiveRebase {}
impl EventEmitter<DismissEvent> for InteractiveRebase {}
impl Focusable for InteractiveRebase {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn action_label(action: &RebaseAction) -> &'static str {
    match action {
        RebaseAction::Pick => "Pick",
        RebaseAction::Reword(_) | RebaseAction::RewordSubject(_) => "Reword",
        RebaseAction::Edit => "Edit",
        RebaseAction::Squash => "Squash",
        RebaseAction::Fixup => "Fixup",
        RebaseAction::Drop => "Drop",
    }
}

fn ensure_no_merge_commits(mode: &Mode, plan: &RebasePlan) -> anyhow::Result<()> {
    let message = match mode {
        Mode::Preview => "Rebasing would flatten merges. Choose a range without merge commits.",
        Mode::Interactive | Mode::Squash(_) => {
            "Interactive rebase would flatten merges. Choose a range without merge commits."
        }
    };
    anyhow::ensure!(
        !plan.commits.iter().any(|commit| commit.is_merge),
        "{message}"
    );
    Ok(())
}

impl InteractiveRebase {
    fn set_plan(&mut self, plan: RebasePlan) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.mode == Mode::Preview || !plan.commits.is_empty(),
            "There are no commits to replay."
        );
        ensure_no_merge_commits(&self.mode, &plan)?;
        let mut rows: Vec<_> = plan
            .commits
            .iter()
            .cloned()
            .map(|commit| (commit, RebaseAction::Pick))
            .collect();
        if let Mode::Squash(selected) = &self.mode {
            rows.sort_by_key(|(commit, _)| !selected.contains(&commit.sha));
            anyhow::ensure!(
                rows.get(..selected.len()).is_some_and(|group| group
                    .iter()
                    .all(|(commit, _)| selected.contains(&commit.sha))),
                "Select only commits in the current branch's history."
            );
            for (_, action) in rows.iter_mut().take(selected.len()).skip(1) {
                *action = RebaseAction::Squash;
            }
            self.mode = Mode::Interactive;
        }
        self.rows = rows;
        self.plan = Some(plan);
        Ok(())
    }

    fn set_action(
        &mut self,
        index: usize,
        action: RebaseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((commit, current)) = self.rows.get_mut(index) else {
            return;
        };
        if matches!(action, RebaseAction::RewordSubject(_)) {
            let editor = self.editors.entry(commit.sha).or_insert_with(|| {
                cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_text(commit.subject.as_str(), window, cx);
                    editor.select_all(&Default::default(), window, cx);
                    editor
                })
            });
            window.focus(&editor.focus_handle(cx), cx);
        }
        *current = action;
        self.error = None;
        cx.notify();
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else { return };
        if self.mode == Mode::Preview {
            return self.run(RecordedOperation::RebasePreview(plan.clone()), window, cx);
        }
        let actions = self
            .rows
            .iter()
            .map(|(commit, action)| {
                let action = match action {
                    RebaseAction::RewordSubject(_) => RebaseAction::RewordSubject(
                        self.editors
                            .get(&commit.sha)
                            .map(|editor| editor.read(cx).text(cx))
                            .unwrap_or_default(),
                    ),
                    other => other.clone(),
                };
                (commit.sha, action)
            })
            .collect::<Vec<_>>();
        if let Err(error) = plan.validate_actions(&actions) {
            self.error = Some(error.to_string().into());
            cx.notify();
            return;
        }
        self.run(
            RecordedOperation::InteractiveRebase(plan.clone(), actions),
            window,
            cx,
        );
    }

    fn run(&self, operation: RecordedOperation, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let repository = self.repository.clone();
        let result = undo::run_recorded(workspace.clone(), &repository, operation, cx);
        cx.emit(DismissEvent);
        // The repository owns the queued write. Keep its result alive after dismissing the plan.
        window
            .spawn(cx, {
                let workspace = workspace.clone();
                async move |cx| {
                    if result.await? == OperationOutcome::Stopped {
                        workspace.update_in(cx, |workspace, window, cx| {
                            conflict_resolution::open(workspace, repository, window, cx);
                        })?;
                    }
                    anyhow::Ok(())
                }
            })
            .detach_and_notify_err(workspace, window, cx);
    }

    fn row(&self, index: usize, cx: &Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let (commit, action) = self.rows.get(index)?;
        let row = h_flex()
            .id(("rebase-row", index))
            .debug_selector(move || format!("rebase-row-{index}"))
            .w_full()
            .h(rems(2.25))
            .px_2()
            .gap_2();
        let sha = Label::new(commit.sha.display_short())
            .buffer_font(cx)
            .size(LabelSize::Small)
            .color(Color::Muted);
        let subject = Label::new(commit.subject.clone()).truncate();
        if self.mode == Mode::Preview {
            return Some(row.child(sha).child(subject));
        }
        let modal = cx.weak_entity();
        let selector = PopoverMenu::new(("action", index))
            .trigger(
                Button::new("trigger", action_label(action))
                    .color(if *action == RebaseAction::Drop {
                        Color::Error
                    } else {
                        Color::Default
                    })
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
            )
            .menu(move |window, cx| {
                Some(ContextMenu::build(window, cx, |mut menu, _, _| {
                    use RebaseAction::*;
                    for action in [
                        Pick,
                        RewordSubject(String::new()),
                        Edit,
                        Squash,
                        Fixup,
                        Drop,
                    ] {
                        let modal = modal.clone();
                        menu = menu.entry(action_label(&action), None, move |window, cx| {
                            modal
                                .update(cx, |this, cx| {
                                    this.set_action(index, action.clone(), window, cx)
                                })
                                .log_err();
                        });
                    }
                    menu
                }))
            });
        let editor = self
            .editors
            .get(&commit.sha)
            .filter(|_| matches!(action, RebaseAction::RewordSubject(_)));
        let arrow = |icon, label: &'static str, to: Option<usize>| {
            IconButton::new(label, icon)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(label))
                .disabled(to.is_none())
                .when_some(to, |button, to| {
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        this.rows.swap(index, to);
                        this.error = None;
                        cx.notify();
                    }))
                })
        };
        Some(
            row.hover(|style| style.bg(cx.theme().colors().element_hover))
                .child(div().w(rems(6.)).child(selector))
                .child(sha)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .map(|cell| match editor {
                            Some(editor) => cell.child(editor.clone()),
                            None => {
                                cell.child(subject.when(*action == RebaseAction::Drop, |label| {
                                    label.strikethrough().color(Color::Muted)
                                }))
                            }
                        }),
                )
                .child(arrow(
                    IconName::ArrowUp,
                    "Move Earlier",
                    index.checked_sub(1),
                ))
                .child(arrow(
                    IconName::ArrowDown,
                    "Move Later",
                    (index + 1 < self.rows.len()).then_some(index + 1),
                )),
        )
    }
}

impl Render for InteractiveRebase {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = self.mode == Mode::Preview;
        let height = (window.viewport_size().height * 0.5)
            .min(window.rem_size() * (2.25 * self.rows.len() as f32));
        v_flex()
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .elevation_2(cx)
            .w(rems(45.))
            .max_w(window.viewport_size().width * 0.92)
            .child(
                v_flex()
                    .p_3()
                    .gap_1()
                    .child(
                        Headline::new(if preview {
                            "Rebase Branch"
                        } else {
                            "Interactive Rebase"
                        })
                        .size(HeadlineSize::XSmall),
                    )
                    .when_some(self.plan.as_ref(), |header, plan| {
                        let branch = plan
                            .head_ref
                            .strip_prefix("refs/heads/")
                            .unwrap_or(&plan.head_ref);
                        let switch = plan
                            .checkout
                            .as_ref()
                            .is_some_and(|head| head.reference != plan.head_ref);
                        let order = if self.rows.is_empty() {
                            "Fast-forward"
                        } else {
                            "Oldest first"
                        };
                        header
                            .child(
                                Label::new(format!(
                                    "Rebase {branch} onto {} · {order}",
                                    plan.upstream_oid.display_short()
                                ))
                                .truncate()
                                .color(Color::Muted),
                            )
                            .when(switch, |header| {
                                header.child(
                                    Label::new(format!(
                                        "Zed will check out {branch}. Undo and Abort leave it checked out."
                                    ))
                                    .size(LabelSize::Small),
                                )
                            })
                    }),
            )
            .when(!self.rows.is_empty(), |modal| {
                modal.child(
                    uniform_list(
                        "rebase-plan",
                        self.rows.len(),
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            range.filter_map(|index| this.row(index, cx)).collect()
                        }),
                    )
                    .w_full()
                    .h(height)
                    .border_y_1()
                    .border_color(cx.theme().colors().border),
                )
            })
            .when_some(self.error.clone(), |modal, error| {
                modal.child(div().px_3().child(Label::new(error).color(Color::Error)))
            })
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .when(self.plan.is_none() && self.error.is_none(), |footer| {
                        footer.child(Label::new("Loading commits…").color(Color::Muted))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel", "Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .when(preview && !self.rows.is_empty(), |footer| {
                        footer.child(div().debug_selector(|| "edit-plan".into()).child(
                            Button::new("interactive", "Interactive…").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.mode = Mode::Interactive;
                                    cx.notify();
                                },
                            )),
                        ))
                    })
                    .child(
                        div().debug_selector(|| "start-rebase".into()).child(
                            Button::new(
                                "start-rebase",
                                if preview { "Rebase" } else { "Start Rebase" },
                            )
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .disabled(self.plan.is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with_merge() -> RebasePlan {
        let sha = Oid::from_bytes(&[1; 20]).expect("commit ID");
        let upstream_oid = Oid::from_bytes(&[2; 20]).expect("upstream commit ID");
        RebasePlan {
            upstream: "main".into(),
            upstream_oid,
            head: sha,
            head_ref: "refs/heads/main".into(),
            checkout: None,
            commits: [RebaseCommit {
                sha,
                subject: "merge".into(),
                is_merge: true,
            }]
            .into(),
        }
    }

    #[test]
    fn merge_plan_error_matches_the_mode() {
        let plan = plan_with_merge();
        let preview =
            ensure_no_merge_commits(&Mode::Preview, &plan).expect_err("preview rejects merges");
        assert_eq!(
            preview.to_string(),
            "Rebasing would flatten merges. Choose a range without merge commits."
        );
        let interactive = ensure_no_merge_commits(&Mode::Interactive, &plan)
            .expect_err("interactive rejects merges");
        assert_eq!(
            interactive.to_string(),
            "Interactive rebase would flatten merges. Choose a range without merge commits."
        );
    }
}
