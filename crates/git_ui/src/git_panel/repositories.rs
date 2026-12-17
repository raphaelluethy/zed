use super::*;
use ui::ListItem;

actions!(
    git,
    [
        /// Fetches all remotes in each project repository.
        FetchAllRepositories,
        /// Pulls each project repository that tracks a remote branch.
        PullAllRepositories,
    ]
);

pub(super) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &FetchAllRepositories, window, cx| {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| panel.sync_repositories(false, window, cx));
        }
    });
    workspace.register_action(|workspace, _: &PullAllRepositories, window, cx| {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| panel.sync_repositories(true, window, cx));
        }
    });
}

#[derive(Default)]
pub(super) struct Section {
    expanded: bool,
    rows: Vec<(RepositoryId, SharedString)>,
}

fn repositories_in_display_order(store: &GitStore, cx: &App) -> Vec<(RepositoryId, SharedString)> {
    let mut rows: Vec<_> = store.display_names(cx).into_iter().collect();
    rows.sort_by_cached_key(|(id, name)| (name.to_lowercase(), *id));
    rows
}

impl Section {
    pub(super) fn invalidate(&mut self, event: &GitStoreEvent) {
        if matches!(
            event,
            GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_)
        ) {
            self.rows.clear();
        }
    }

    pub(super) fn updated(&self, event: &RepositoryEvent, cx: &mut Context<GitPanel>) {
        if self.expanded
            && !self.rows.is_empty()
            && matches!(
                event,
                RepositoryEvent::StatusesChanged | RepositoryEvent::HeadChanged
            )
        {
            cx.notify();
        }
    }
}

impl GitPanel {
    fn sync_repositories(&mut self, pull: bool, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.project.read(cx).git_store().clone();
        if !self.can_push_and_pull(cx)
            || !self.has_write_access(cx)
            || store.read(cx).repositories().len() < 2
        {
            return;
        }
        let (operation, command, verb) = if pull {
            (RemoteOperationKind::Pull, "git pull", "Pulled")
        } else {
            (RemoteOperationKind::Fetch, "git fetch", "Fetched")
        };
        if !self.start_remote_operation(operation, cx) {
            return;
        }
        let repositories = repositories_in_display_order(store.read(cx), cx);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let _clear = cx.on_drop(&this, |panel, cx| panel.clear_remote_operation(cx));
            let total = repositories.len();
            let mut succeeded = 0;
            let mut skipped = 0;
            let mut errors = Vec::new();
            for (id, name) in repositories {
                let request = this.update_in(cx, |panel, window, cx| {
                    let repository = store.read(cx).repositories().get(&id)?.clone();
                    let remote = if pull {
                        let upstream = repository.read(cx).branch.as_ref()?.upstream.as_ref()?;
                        upstream.tracking.status()?;
                        Some(SharedString::from(upstream.remote_name()?.to_owned()))
                    } else {
                        None
                    };
                    let askpass = panel.askpass_delegate(format!("{command} ({name})"), window, cx);
                    Some(repository.update(cx, |repository, cx| match remote {
                        Some(remote) => repository.pull(None, remote, false, askpass, cx),
                        None => repository.fetch(FetchOptions::All, Some(askpass), cx),
                    }))
                })?;
                let Some(request) = request else {
                    skipped += 1;
                    continue;
                };
                match request
                    .await
                    .context("operation cancelled")
                    .and_then(|result| result)
                {
                    Ok(_) => succeeded += 1,
                    Err(error)
                        if format!("{error:#}")
                            .contains(git::repository::REMOTE_CANCELLED_BY_USER) =>
                    {
                        if errors.is_empty() {
                            return anyhow::Ok(());
                        }
                        break;
                    }
                    Err(error) => errors.push(format!("{name}: {error}")),
                }
            }
            let mut summary = format!("{verb} {succeeded}/{total} repositories");
            if skipped > 0 {
                summary.push_str(&format!(", {skipped} skipped"));
            }
            workspace.update(cx, |workspace, cx| {
                if !errors.is_empty() {
                    workspace.show_error(format!("{summary}\n{}", errors.join("\n")), cx);
                } else if pull && skipped == total {
                    workspace.show_toast(
                        workspace::Toast::new(
                            NotificationId::unique::<PullAllRepositories>(),
                            "No branches to pull. None track an existing remote branch.",
                        )
                        .autohide(),
                        cx,
                    );
                } else {
                    let toast =
                        StatusToast::new(summary, cx, |toast, _| toast.dismiss_button(true));
                    workspace.toggle_status_toast(toast, cx);
                }
            })?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn render_repositories(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let store = self.project.read(cx).git_store().read(cx);
        let count = store.repositories().len();
        if count < 2 {
            return None;
        }
        let expanded = self.repositories.expanded;
        if expanded && self.repositories.rows.is_empty() {
            self.repositories.rows = repositories_in_display_order(store, cx);
        }
        let disabled = !self.can_push_and_pull(cx)
            || !self.has_write_access(cx)
            || self.pending_remote_operation.is_some();
        let header = h_flex()
            .px_1()
            .gap_1()
            .h_7()
            .child(
                h_flex()
                    .id("repositories")
                    .flex_1()
                    .gap_1()
                    .cursor_pointer()
                    .debug_selector(|| "git-repositories".into())
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::Small),
                    )
                    .child(Label::new(format!("Repositories ({count})")).size(LabelSize::Small))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.repositories.expanded = !panel.repositories.expanded;
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("fetch-repositories", IconName::Download)
                    .disabled(disabled)
                    .tooltip(Tooltip::text("Fetch all repositories"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(FetchAllRepositories), cx)
                    }),
            )
            .child(
                IconButton::new("pull-repositories", IconName::ArrowCircle)
                    .disabled(disabled)
                    .tooltip(Tooltip::text("Pull all repositories with an upstream"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(PullAllRepositories), cx)
                    }),
            )
            .child(
                IconButton::new("open-repository-graph", IconName::GitBranch)
                    .tooltip(Tooltip::text("Open Git Graph"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::git_graph::Open), cx)
                    }),
            );
        Some(
            v_flex()
                .flex_none()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(header)
                .when(expanded, |section| {
                    section.child(
                        uniform_list(
                            "repositories-list",
                            count,
                            cx.processor(|panel, range: Range<usize>, _, cx| {
                                range
                                    .filter_map(|index| panel.repository_row(index, cx))
                                    .collect()
                            }),
                        )
                        .h(rems(count.min(4) as f32 * 1.5))
                        .w_full(),
                    )
                }),
        )
    }

    fn repository_row(&self, index: usize, cx: &App) -> Option<ListItem> {
        let store = self.project.read(cx).git_store().read(cx);
        let (id, name) = self.repositories.rows.get(index)?;
        let repository = store.repositories().get(id)?.clone();
        let snapshot = repository.read(cx);
        let active = store.active_repository().as_ref() == Some(&repository);
        let dirty = snapshot.status_summary().count;
        let branch = snapshot.branch.as_ref();
        let tracking = branch.and_then(|branch| branch.upstream.as_ref()?.tracking.status());
        Some(
            ListItem::new(("repository", index))
                .height(rems(1.5))
                .toggle_state(active)
                .start_slot(
                    Icon::new(if active {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    })
                    .size(IconSize::Small),
                )
                .child(
                    h_flex()
                        .debug_selector(move || format!("git-repository-{index}"))
                        .min_w_0()
                        .flex_1()
                        .gap_2()
                        .child(Label::new(name.clone()).size(LabelSize::Small).truncate())
                        .child(
                            Label::new(branch.map_or("(detached)", Branch::name).to_owned())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                        .when_some(tracking, |row, status| {
                            row.when(status.ahead > 0, |row| {
                                row.child(
                                    Label::new(format!("↑{}", status.ahead)).size(LabelSize::Small),
                                )
                            })
                            .when(status.behind > 0, |row| {
                                row.child(
                                    Label::new(format!("↓{}", status.behind))
                                        .size(LabelSize::Small),
                                )
                            })
                        })
                        .when(dirty > 0, |row| {
                            row.child(
                                Label::new(dirty.to_string())
                                    .color(Color::Modified)
                                    .size(LabelSize::Small),
                            )
                        }),
                )
                .on_click(move |_, _, cx| {
                    repository.update(cx, |repo, cx| repo.set_as_active_repository(cx))
                }),
        )
    }
}
