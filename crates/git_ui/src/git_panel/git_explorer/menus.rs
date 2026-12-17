use super::*;
use crate::branch_context_menu::GitMenu;
use std::str::FromStr;

#[derive(Clone, Copy)]
enum StashAction {
    Apply,
    Pop,
    Drop,
}

impl GitExplorer {
    pub(super) fn open_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace) = self.workspace.upgrade()
            && let Some(panel) = workspace.read(cx).panel::<GitPanel>(cx)
            && let Some(menu) = self.row_menu(index, window, cx)
        {
            cx.stop_propagation();
            panel.update(cx, |panel, cx| {
                panel.set_context_menu(menu, position, None, window, cx);
            });
        }
    }

    fn row_menu(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        if !self.visible || self.dirty || self.filter_dirty {
            return None;
        }
        let project = self.project.read(cx);
        let repository = project.active_repository(cx)?;
        if Some(repository.read(cx).id) != self.repository {
            return None;
        }
        let writable = !project.is_read_only(cx) && !project.is_via_collab();
        self.select(index, cx);
        let row = self.row(index)?;
        let activate = || {
            let explorer = cx.weak_entity();
            let target = row.target.clone();
            let repository = self.repository;
            move |window: &mut Window, cx: &mut App| {
                explorer
                    .update(cx, |explorer, cx| {
                        let index = explorer.selected;
                        if explorer.repository == repository
                            && explorer.row(index).is_some_and(|row| row.target == target)
                        {
                            explorer.activate(index, window, cx);
                        }
                    })
                    .log_err();
            }
        };
        let menu = match &row.target {
            Target::Folder(_) => return None,
            Target::Branch { name, remote } => {
                let branch = repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .find(|branch| branch.is_remote() == *remote && branch.name() == name.as_ref())?
                    .clone();
                let name = name.to_string();
                ContextMenu::build(window, cx, |mut menu, _, cx| {
                    if writable
                        && let Some(commit) = &branch.most_recent_commit
                        && let Ok(sha) = Oid::from_str(&commit.sha)
                        && let Some(actions) =
                            GitMenu::new(Some(&repository.downgrade()), &self.workspace, sha, cx)
                    {
                        menu = actions.branch_entries(menu, &branch).separator();
                    }
                    menu.entry("Copy Branch Name", None, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                    })
                })
            }
            Target::Worktree(path) => {
                let switch = activate();
                let path = path.clone();
                ContextMenu::build(window, cx, |mut menu, _, cx| {
                    if !self.project.read(cx).is_via_collab() {
                        if !self.worktree_is_open(&path, cx) {
                            menu = menu.entry("Switch to Worktree", None, switch);
                        }
                        menu = menu
                            .action(
                                "Open in New Window",
                                Box::new(zed_actions::OpenWorktreeInNewWindow {
                                    path: path.clone(),
                                }),
                            )
                            .separator();
                    }
                    menu.entry("Copy Worktree Path", None, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            path.to_string_lossy().into_owned(),
                        ));
                    })
                })
            }
            Target::Stash(oid) => {
                let show = activate();
                let stash = repository
                    .read(cx)
                    .stash_entries
                    .entries
                    .iter()
                    .find(|stash| stash.oid == *oid)?
                    .clone();
                ContextMenu::build(window, cx, |mut menu, _, _| {
                    menu = menu.entry("Show Stash", None, show);
                    if writable {
                        for (label, action) in [
                            ("Apply Stash", StashAction::Apply),
                            ("Pop Stash", StashAction::Pop),
                            ("Drop Stash…", StashAction::Drop),
                        ] {
                            let repository = repository.clone();
                            let workspace = self.workspace.clone();
                            menu = menu.entry(label, None, move |window, cx| {
                                action.run(
                                    stash.oid,
                                    repository.clone(),
                                    workspace.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }
                    }
                    menu.separator()
                        .entry("Copy Stash Message", None, move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(stash.message.clone()));
                        })
                })
            }
        };
        Some(menu)
    }
}

impl StashAction {
    fn run(
        self,
        oid: Oid,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let confirm = matches!(self, Self::Drop).then(|| {
            window.prompt(
                PromptLevel::Warning,
                "Drop this stash?",
                Some("This removes the stash without applying its changes."),
                &["Drop Stash", "Cancel"],
                cx,
            )
        });
        let target = workspace.clone();
        window
            .spawn(cx, async move |cx| {
                if let Some(confirm) = confirm
                    && confirm.await? != 0
                {
                    return anyhow::Ok(());
                }
                // New stashes renumber every existing entry, including while a prompt is open.
                let index = target.read_with(cx, |workspace, cx| {
                    let project = workspace.project().read(cx);
                    anyhow::ensure!(
                        project.active_repository(cx).as_ref() == Some(&repository)
                            && !project.is_read_only(cx)
                            && !project.is_via_collab(),
                        "Repository changed. Reopen the stash menu."
                    );
                    repository
                        .read(cx)
                        .stash_entries
                        .entries
                        .iter()
                        .find(|entry| entry.oid == oid)
                        .map(|entry| entry.index)
                        .context("The stash no longer exists")
                })??;
                match self {
                    Self::Apply => {
                        repository
                            .update(cx, |repo, cx| repo.stash_apply(Some(index), cx))
                            .await?
                    }
                    Self::Pop => {
                        repository
                            .update(cx, |repo, cx| repo.stash_pop(Some(index), cx))
                            .await?
                    }
                    Self::Drop => {
                        repository
                            .update(cx, |repo, cx| repo.stash_drop(Some(index), cx))
                            .await??
                    }
                }
                Ok(())
            })
            .detach_and_notify_err(workspace, window, cx);
    }
}
