use super::*;
use crate::commit_context_menu::{CommitContextMenuData, CommitContextMenuSource};
use git::{Oid, repository::RangeDiffTooLarge};
use ui::{ContextMenuEntry, DocumentationSide};

impl CommitContextMenuData {
    pub(crate) fn add_compare_entry(
        &self,
        menu: ContextMenu,
        source: CommitContextMenuSource,
        repository: Option<&WeakEntity<Repository>>,
        workspace: &WeakEntity<Workspace>,
        cx: &App,
    ) -> ContextMenu {
        if source != CommitContextMenuSource::GitGraph {
            return menu;
        }
        let pair = self.comparison_pair;
        let local = repository
            .and_then(WeakEntity::upgrade)
            .and_then(|repository| repository.read(cx).git_store())
            .is_some_and(|store| store.read(cx).is_local());
        let entry = compare_entry(local, pair, cx);
        let Some((pair, repository)) = pair.zip(repository.cloned()) else {
            return menu.item(entry);
        };
        let workspace = workspace.clone();
        menu.item(entry.handler(move |window, cx| {
            if let Some((repository, workspace)) = repository.upgrade().zip(workspace.upgrade()) {
                CommitView::open_range(pair, repository, workspace, window, cx);
            }
        }))
    }
}

fn compare_entry(local: bool, pair: Option<[Oid; 2]>, cx: &App) -> ContextMenuEntry {
    let entry = ContextMenuEntry::new("Compare Commits");
    let hint = if !local {
        "Comparing commits is only available in local repositories."
    } else if pair.is_some() {
        return entry;
    } else if cx.platform_info().is_mac() {
        "Cmd-click two commits to compare them."
    } else {
        "Ctrl-click two commits to compare them."
    };
    entry
        .disabled(true)
        .documentation_aside(DocumentationSide::Left, move |_| {
            Label::new(hint).into_any_element()
        })
}

pub(super) struct Comparison {
    pair: [Oid; 2],
    pub(super) title: SharedString,
    pub(super) tooltip: SharedString,
    status: Option<(SharedString, Color)>,
}

impl Comparison {
    fn new([base, head]: [Oid; 2]) -> Self {
        Self {
            pair: [base, head],
            title: format!("{} → {}", base.display_short(), head.display_short()).into(),
            tooltip: format!("Base: {base}\nHead: {head}").into(),
            status: Some(("Loading changes…".into(), Color::Muted)),
        }
    }

    pub(super) fn render_header(&self, cx: &mut Context<CommitView>) -> impl IntoElement + use<> {
        v_flex()
            .w_full()
            .p_2p5()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("Compare Commits").color(Color::Muted))
                    .child(Label::new(self.title.clone()).buffer_font(cx).truncate())
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "swap-commits".into())
                            .child(
                                Button::new("swap-commits", "Swap")
                                    .start_icon(
                                        Icon::new(IconName::ArrowRightLeft).size(IconSize::Small),
                                    )
                                    .tooltip(Tooltip::text("Swap base and head"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.swap_commits(window, cx)
                                    })),
                            ),
                    ),
            )
            .when_some(self.status.clone(), |header, (message, color)| {
                header.child(Label::new(message).color(color))
            })
    }
}

impl CommitView {
    pub(super) fn shows_single_commit(&self, sha: &str) -> bool {
        self.comparison.is_none() && self.commit.sha.as_ref() == sha
    }

    fn open_range(
        pair: [Oid; 2],
        repository: Entity<Repository>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let pane = workspace.read(cx).active_pane().clone();
        pane.update(cx, |pane, cx| {
            let existing = pane.items().position(|item| {
                item.downcast::<Self>().is_some_and(|view| {
                    let view = view.read(cx);
                    view.repository == repository
                        && view
                            .comparison
                            .as_ref()
                            .is_some_and(|range| range.pair == pair)
                })
            });
            if let Some(index) = existing {
                pane.activate_item(index, true, true, window, cx);
            } else {
                let project = workspace.read(cx).project().clone();
                let view =
                    cx.new(|cx| Self::new_range(pair, repository, project, workspace, window, cx));
                pane.add_item(Box::new(view), true, true, None, window, cx);
            }
        });
    }

    pub(super) fn split_comparison(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Self>> {
        let comparison = self.comparison.as_ref()?;
        let workspace = self.workspace.upgrade()?;
        // Swap clears the current multibuffer, so the split needs its own copy.
        Some(cx.new(|cx| {
            Self::new_range(
                comparison.pair,
                self.repository.clone(),
                self.project.clone(),
                workspace,
                window,
                cx,
            )
        }))
    }

    fn new_range(
        pair: [Oid; 2],
        repository: Entity<Repository>,
        project: Entity<Project>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(
            CommitDetails::default(),
            CommitDiff {
                files: Vec::new(),
                is_shallow_boundary: false,
            },
            repository,
            project,
            workspace,
            CommitViewOptions::default(),
            window,
            cx,
        );
        view.load_range(pair, window, cx);
        view
    }

    fn swap_commits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(comparison) = &self.comparison else {
            return;
        };
        let [base, head] = comparison.pair;
        self._load_diff_task = Task::ready(Ok(()));
        self.editor.update(cx, |editor, cx| {
            editor.update_editors(cx, |editor, cx| {
                editor.unregister_addon::<CommitDiffAddon>();
                editor.buffer().update(cx, MultiBuffer::clear);
            });
        });
        self.load_range([head, base], window, cx);
        cx.emit(EditorEvent::TitleChanged);
        cx.notify();
    }

    fn load_range(&mut self, [base, head]: [Oid; 2], window: &mut Window, cx: &mut Context<Self>) {
        let diff = self
            .repository
            .read(cx)
            .load_range_diff(base.to_string(), head.to_string(), cx);
        self.show_range([base, head], diff, window, cx);
    }

    fn show_range(
        &mut self,
        pair: [Oid; 2],
        diff: Task<Result<CommitDiff>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit.sha = pair[1].to_string().into();
        self.comparison = Some(Box::new(Comparison::new(pair)));
        let head = self.commit.sha.clone();
        let repository = self.repository.clone();
        let project = self.project.clone();
        let languages = project.read(cx).languages().clone();
        let collapse_files = !EditorSettings::get_global(cx).commit_view.expand_files;
        self._load_diff_task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let files = diff.await?.files;
                if files.is_empty() {
                    return Ok(Some((
                        "No changes between these commits.".into(),
                        Color::Muted,
                    )));
                }
                let mut file_statuses = HashMap::default();
                for file in files {
                    let fold = collapse_files || file.is_binary;
                    let (buffer_id, status) = Self::append_commit_file(
                        &this,
                        file,
                        &repository,
                        &project,
                        &head,
                        &languages,
                        fold,
                        cx,
                    )
                    .await?;
                    file_statuses.insert(buffer_id, status);
                }
                this.update(cx, |view, cx| {
                    let editor = view.editor.read(cx).rhs_editor().clone();
                    editor.update(cx, |editor, _| {
                        editor.register_addon(CommitDiffAddon {
                            file_statuses,
                            commit_view: this.clone(),
                        });
                    });
                })?;
                anyhow::Ok(None)
            }
            .await;
            this.update(cx, |view, cx| {
                if let Some(comparison) = &mut view.comparison {
                    comparison.status = result
                        .unwrap_or_else(|error| Some((comparison_error(&error), Color::Error)));
                    cx.notify();
                }
            })
        });
    }
}

fn comparison_error(error: &anyhow::Error) -> SharedString {
    if let Some(size) = error.downcast_ref::<RangeDiffTooLarge>() {
        format!(
            "Comparison too large: at least {} bytes of file content (limit: {} MiB).",
            size.total_bytes,
            size.limit_bytes / (1024 * 1024)
        )
        .into()
    } else {
        format!("Could not compare commits: {error}").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit_view::tests::{init_test, open_test_commit_view};
    use gpui::TestAppContext;

    #[gpui::test]
    fn remote_comparison_is_not_selectable(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let pair = [1, 2].map(|byte| Oid::from_bytes(&[byte; 20]).expect("commit ID"));
        for local in [false, true] {
            let menu = cx.update(|window, cx| {
                ContextMenu::build(window, cx, |menu, _, cx| {
                    menu.item(compare_entry(local, Some(pair), cx))
                })
            });
            menu.update_in(cx, |menu, window, cx| {
                menu.select_first(&menu::SelectFirst, window, cx);
                assert_eq!(menu.selected_index(), local.then_some(0));
            });
        }
    }

    #[gpui::test]
    async fn oversized_comparison_reports_lower_bound_and_limit(cx: &mut TestAppContext) {
        init_test(cx);
        let (view, cx) = open_test_commit_view(None, cx).await;
        let pair = [1, 2].map(|byte| Oid::from_bytes(&[byte; 20]).expect("commit ID"));
        let error = anyhow::Error::new(RangeDiffTooLarge {
            total_bytes: 268_435_457,
            limit_bytes: 256 * 1024 * 1024,
        })
        .context("reading a blob");
        view.update_in(cx, |view, window, cx| {
            view.show_range(pair, Task::ready(Err(error)), window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let comparison = view.comparison.as_ref().expect("comparison");
            let (message, color) = comparison.status.as_ref().expect("error message");
            assert_eq!(
                message.as_ref(),
                "Comparison too large: at least 268435457 bytes of file content (limit: 256 MiB)."
            );
            assert_eq!(*color, Color::Error);
        });
    }

    #[gpui::test]
    async fn swapping_or_closing_comparison_cancels_load(cx: &mut TestAppContext) {
        init_test(cx);
        let (view, cx) = open_test_commit_view(None, cx).await;
        let pair = [1, 2].map(|byte| Oid::from_bytes(&[byte; 20]).expect("commit ID"));
        let start_load = |cx: &mut gpui::VisualTestContext| {
            let (sender, receiver) = futures::channel::oneshot::channel();
            view.update_in(cx, |view, window, cx| {
                let diff = cx.background_spawn(async move { Ok(receiver.await?) });
                view.show_range(pair, diff, window, cx);
            });
            cx.run_until_parked();
            assert!(!sender.is_canceled());
            sender
        };
        let first = start_load(cx);
        view.update_in(cx, |view, window, cx| view.swap_commits(window, cx));
        cx.run_until_parked();
        assert!(first.is_canceled());
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.comparison.as_ref().expect("swapped").pair,
                [pair[1], pair[0]]
            );
        });

        let sender = start_load(cx);
        let pane = view.read_with(cx, |view, cx| {
            view.workspace
                .upgrade()
                .expect("workspace")
                .read(cx)
                .active_pane()
                .clone()
        });
        let item_id = view.entity_id();
        drop(view);
        pane.update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(item_id, SaveIntent::Skip, window, cx)
        })
        .await
        .expect("close tab");
        cx.run_until_parked();
        assert!(sender.is_canceled());
    }
}
