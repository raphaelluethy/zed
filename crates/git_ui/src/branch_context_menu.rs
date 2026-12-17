use super::*;
use git::repository::{OperationOutcome, UndoHead};
use gpui::PromptLevel;
use project::git_store::fork_undo::RecordedOperation;
use std::sync::Arc;
use ui::{ContextMenuEntry, DocumentationSide};

#[derive(Clone)]
pub struct GitMenu {
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    local: bool,
    branches: Arc<[Branch]>,
    head_sha: Option<SharedString>,
    pub(crate) current: Option<Branch>,
    pub(crate) sha: Oid,
}

impl GitMenu {
    pub fn new(
        repository: Option<&WeakEntity<Repository>>,
        workspace: &WeakEntity<Workspace>,
        sha: Oid,
        cx: &App,
    ) -> Option<Self> {
        let repository = repository?.upgrade()?;
        let snapshot = repository.read(cx);
        Some(Self {
            workspace: workspace.clone(),
            local: snapshot.git_store()?.read(cx).is_local(),
            branches: snapshot.branch_list.clone(),
            head_sha: snapshot
                .head_commit
                .as_ref()
                .map(|commit| commit.sha.clone()),
            current: snapshot.branch.clone(),
            repository,
            sha,
        })
    }

    pub(crate) fn branch_for_ref(&self, name: &str) -> Option<&Branch> {
        // Resolve only when the submenu opens. A decoration can name both a local and a remote ref.
        let sha = self.sha.to_string();
        let mut matches = self.branches.iter().filter(|branch| {
            (branch.name() == name || branch.ref_name == name)
                && branch
                    .most_recent_commit
                    .as_ref()
                    .is_some_and(|commit| commit.sha == sha.as_str())
        });
        let branch = matches.next()?;
        matches.next().is_none().then_some(branch)
    }

    pub(crate) fn for_ref(&self, menu: ContextMenu, name: &str) -> ContextMenu {
        if let Some(branch) = self.branch_for_ref(name) {
            self.branch_entries(menu.separator(), branch)
        } else {
            menu
        }
    }

    pub fn branch_entries(&self, mut menu: ContextMenu, branch: &Branch) -> ContextMenu {
        let name = branch.name();
        let remote = branch.is_remote();
        let remote_head = remote && name.ends_with("/HEAD");
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let short_name = name.to_owned();
        // change_branch looks up a short name locally before checking remote refs.
        let shadowed = remote
            && self
                .branches
                .iter()
                .any(|other| !other.is_remote() && other.name() == name);
        let checkout_name = if remote {
            name.split_once('/').map(|(_, local)| local)
        } else {
            Some(name)
        };
        if branch.is_head && !name.starts_with('-') {
            menu = menu.entry("Rename Branch…", None, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            RenameBranchModal::new(
                                short_name.clone(),
                                repository.clone(),
                                window,
                                cx,
                            )
                        });
                    })
                    .log_err();
            });
        } else if !shadowed
            && !remote_head
            && !name.starts_with('-')
            && checkout_name.is_some_and(|local| !local.starts_with('-'))
        {
            menu = menu.entry("Check Out Branch", None, move |window, cx| {
                let checkout = repository.update(cx, |repository, _| {
                    repository.change_branch(short_name.clone())
                });
                cx.spawn(async move |_| checkout.await?)
                    .detach_and_notify_err(workspace.clone(), window, cx);
            });
        }
        menu = menu.item(self.branch_from_here());
        if branch.is_head {
            return menu;
        }
        if let Some(current) = &self.current {
            let current = current.name();
            menu = menu
                .item(self.recorded_entry(
                    format!("Merge into {current}"),
                    RecordedOperation::Merge(branch.ref_name.to_string()),
                    None,
                ))
                .item(self.recorded_entry(
                    format!("Rebase {current} onto {name}"),
                    RecordedOperation::Rebase(branch.ref_name.to_string()),
                    None,
                ));
        }
        if remote_head {
            return menu;
        }
        let label = if remote {
            "Delete Remote-Tracking Branch"
        } else {
            "Delete Branch"
        };
        menu.item(self.recorded_entry(
            format!("{label}…"),
            RecordedOperation::DeleteBranch(UndoHead {
                reference: branch.ref_name.to_string(),
                oid: self.sha,
            }),
            Some(("Delete", format!("Delete {name} from this repository?"))),
        ))
    }

    pub(crate) fn disabled_remote_entry(entry: ContextMenuEntry) -> ContextMenuEntry {
        entry
            .disabled(true)
            .documentation_aside(DocumentationSide::Left, |_| {
                Label::new("Only available in local repositories.").into_any_element()
            })
    }

    pub(crate) fn recorded_entry(
        &self,
        label: impl Into<SharedString>,
        operation: RecordedOperation,
        confirmation: Option<(&'static str, String)>,
    ) -> ContextMenuEntry {
        let entry = ContextMenuEntry::new(label);
        if !self.local {
            return Self::disabled_remote_entry(entry);
        }
        let actions = self.clone();
        entry.handler(move |window, cx| {
            let answer = confirmation.as_ref().map(|(verb, message)| {
                window.prompt(PromptLevel::Warning, message, None, &[verb, "Cancel"], cx)
            });
            let actions = actions.clone();
            let operation = operation.clone();
            let workspace = actions.workspace.clone();
            cx.spawn(async move |cx| {
                if let Some(answer) = answer
                    && answer.await != Ok(0)
                {
                    return Ok(());
                }
                let reference = actions
                    .current
                    .map_or_else(|| "HEAD".into(), |branch| branch.ref_name);
                let outcome = cx
                    .update(|cx| {
                        undo::run_recorded_on(
                            actions.workspace,
                            &actions.repository,
                            operation,
                            Some(reference),
                            actions.head_sha,
                            cx,
                        )
                    })
                    .await?;
                if outcome == OperationOutcome::Stopped {
                    anyhow::bail!(
                        "Git stopped. Resolve conflicts, then continue or abort the operation."
                    );
                }
                anyhow::Ok(())
            })
            .detach_and_notify_err(workspace, window, cx);
        })
    }

    pub(crate) fn interactive_rebase(&self) -> ContextMenuEntry {
        let entry = ContextMenuEntry::new("Interactive Rebase onto This Commit…");
        if !self.local {
            return Self::disabled_remote_entry(entry);
        }
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();
        let sha = self.sha;
        entry.handler(move |window, cx| {
            let load = repository.read(cx).rebase_plan(sha.to_string(), cx);
            crate::interactive_rebase::open(
                &workspace,
                &repository,
                load,
                crate::interactive_rebase::Mode::Interactive,
                window,
                cx,
            );
        })
    }

    pub(crate) fn branch_from_here(&self) -> ContextMenuEntry {
        let sha = self.sha;
        let workspace = self.workspace.clone();
        let repository = self.repository.clone();
        ContextMenuEntry::new("Branch from Here…").handler(move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| BranchFromCommit {
                        editor: cx.new(|cx| {
                            let mut editor = Editor::single_line(window, cx);
                            editor.set_placeholder_text("New branch name", window, cx);
                            editor
                        }),
                        repository: repository.clone(),
                        sha,
                    });
                })
                .log_err();
        })
    }
}

struct BranchFromCommit {
    editor: Entity<Editor>,
    repository: Entity<Repository>,
    sha: Oid,
}

impl ModalView for BranchFromCommit {}
impl EventEmitter<DismissEvent> for BranchFromCommit {}

impl Focusable for BranchFromCommit {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for BranchFromCommit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("BranchFromCommit")
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                let name = this.editor.read(cx).text(cx);
                let name = name.trim();
                if name.is_empty() {
                    return;
                }
                this.repository
                    .read(cx)
                    .create_branch_at(name.to_owned(), this.sha, cx)
                    .detach_and_prompt_err("Failed to create branch", window, cx, |_, _, _| None);
                cx.emit(DismissEvent);
            }))
            .elevation_2(cx)
            .w(rems(34.))
            .p_3()
            .gap_2()
            .child(
                Headline::new(format!("Branch from {}", self.sha.display_short()))
                    .size(HeadlineSize::XSmall),
            )
            .child(self.editor.clone())
    }
}
