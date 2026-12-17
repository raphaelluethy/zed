use super::*;
use git::repository::{FlowKind, FlowOperation};
use gpui::{Action, actions};
use project::git_store::fork_undo::{PartialFlowError, RecordedOperation};
use ui::{Headline, HeadlineSize};

actions!(
    git_flow,
    [
        /// Starts a feature from the Git Flow development branch.
        StartFeature,
        /// Merges the current feature into development and deletes its local branch.
        FinishFeature,
        /// Starts a release from the Git Flow development branch.
        StartRelease,
        /// Merges and tags the release on production, merges it into development and deletes its local branch.
        FinishRelease,
        /// Starts a hotfix from the Git Flow production branch.
        StartHotfix,
        /// Merges and tags the hotfix on production, merges it into development and deletes its local branch.
        FinishHotfix,
    ]
);

pub(super) fn register(workspace: &mut Workspace) {
    register_pair::<StartFeature, FinishFeature>(workspace, FlowKind::Feature);
    register_pair::<StartRelease, FinishRelease>(workspace, FlowKind::Release);
    register_pair::<StartHotfix, FinishHotfix>(workspace, FlowKind::Hotfix);
}

fn register_pair<Start: Action, Finish: Action>(workspace: &mut Workspace, kind: FlowKind) {
    workspace.register_action(move |workspace, _: &Start, window, cx| {
        let Some(repository) = active_repository(workspace, cx) else {
            return;
        };
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, |window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                let placeholder = match kind {
                    FlowKind::Feature => "Feature name",
                    FlowKind::Release | FlowKind::Hotfix => "Version number",
                };
                editor.set_placeholder_text(placeholder, window, cx);
                editor
            });
            StartFlow {
                kind,
                editor,
                workspace: handle,
                repository,
            }
        });
    });
    workspace.register_action(move |workspace, _: &Finish, _, cx| {
        if let Some(repository) = active_repository(workspace, cx) {
            run(
                cx.weak_entity(),
                &repository,
                FlowOperation::Finish(kind),
                cx,
            );
        }
    });
}

fn active_repository(workspace: &mut Workspace, cx: &mut App) -> Option<Entity<Repository>> {
    let project = workspace.project().read(cx);
    let message = if project.is_remote() {
        "Git Flow is only available in local repositories"
    } else if let Some(repository) = project.active_repository(cx) {
        return Some(repository);
    } else {
        "No active Git repository"
    };
    let toast = StatusToast::new(message, cx, |toast, _| toast);
    workspace.toggle_status_toast(toast, cx);
    None
}

fn run(
    workspace: WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    operation: FlowOperation,
    cx: &mut App,
) {
    let result = undo::run_recorded(
        workspace.clone(),
        repository,
        RecordedOperation::Flow(operation),
        cx,
    );
    let repository = repository.downgrade();
    // The repository owns the mutation. Its result must outlive the name prompt.
    cx.spawn(async move |cx| {
        if let Err(error) = result.await {
            log::error!("Git Flow failed: {error:#}");
            workspace
                .update(cx, |workspace, cx| {
                    let message = undo::error_message(&error);
                    let workspace_handle = cx.weak_entity();
                    let toast = StatusToast::new(message, cx, |toast, _| {
                        let toast = toast.icon(Icon::new(IconName::Warning).color(Color::Error));
                        if let Some(partial) = error.downcast_ref::<PartialFlowError>() {
                            undo::with_undo_action(toast, workspace_handle, repository, partial.id)
                        } else {
                            toast
                        }
                    });
                    workspace.toggle_status_toast(toast, cx);
                })
                .log_err();
        }
    })
    .detach();
}

struct StartFlow {
    kind: FlowKind,
    editor: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
}

impl ModalView for StartFlow {}
impl EventEmitter<DismissEvent> for StartFlow {}

impl Focusable for StartFlow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for StartFlow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match self.kind {
            FlowKind::Feature => "Start Feature",
            FlowKind::Release => "Start Release",
            FlowKind::Hotfix => "Start Hotfix",
        };
        v_flex()
            .key_context("GitFlow")
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                let name = this.editor.read(cx).text(cx);
                let name = name.trim();
                if name.is_empty() {
                    return;
                }
                run(
                    this.workspace.clone(),
                    &this.repository,
                    FlowOperation::Start(this.kind, name.to_owned()),
                    cx,
                );
                cx.emit(DismissEvent);
            }))
            .elevation_2(cx)
            .w(rems(34.))
            .px_3()
            .pt_2()
            .pb_3()
            .gap_1()
            .child(
                h_flex()
                    .gap_1p5()
                    .child(Icon::new(IconName::GitBranch).size(IconSize::XSmall))
                    .child(Headline::new(title).size(HeadlineSize::XSmall)),
            )
            .child(self.editor.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{cell::Cell, path::Path, rc::Rc};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::init(workspace::AppState::test(cx), cx);
            editor::init(cx);
            language_model::init(cx);
            crate::init(cx);
        });
    }

    #[gpui::test]
    async fn partial_finish_toast_undo_restores_the_release(cx: &mut TestAppContext) {
        use futures::{StreamExt as _, channel::mpsc};

        init_test(cx);
        cx.executor().allow_parking();
        let tree = util::test::TempTree::new(serde_json::json!({".git": {}}));
        let root = tree.path();
        let git = async |args: &[&str]| {
            let output = util::command::new_command("git")
                .current_dir(root)
                .env("GIT_CONFIG_SYSTEM", "")
                .env("GIT_CONFIG_GLOBAL", "")
                .args(args)
                .output()
                .await
                .expect("run git");
            assert!(output.status.success(), "{args:?}: {output:?}");
            output.stdout
        };
        for (key, value) in [
            ("user.name", "test"),
            ("user.email", "test@zed.dev"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("gitflow.branch.master", "main"),
            ("gitflow.branch.develop", "develop"),
        ] {
            git(&["config", key, value]).await;
        }
        git(&["commit", "--allow-empty", "-m", "base"]).await;
        git(&["branch", "develop"]).await;
        git(&["switch", "-c", "release/1"]).await;
        git(&["commit", "--allow-empty", "-m", "release"]).await;
        let before = git(&["show-ref"]).await;
        let lock = root.join(".git/refs/tags/1.lock");
        std::fs::write(&lock, "").expect("lock tag");
        let fs = fs::RealFs::new(Some("git".into()), cx.executor());
        let project = project::Project::test(fs, [root], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let (_multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        cx.run_until_parked();
        let (sender, mut actions) = mpsc::unbounded();
        let _subscription = cx.update(|_, cx| {
            cx.observe_new::<StatusToast>(move |toast, _, _| {
                let action = workspace::ToastView::action(toast).map(|action| action.label);
                sender.unbounded_send(action).expect("send toast action");
            })
        });
        cx.dispatch_action(FinishRelease);
        assert_eq!(actions.next().await, Some(Some("Undo".into())));
        assert_ne!(git(&["show-ref"]).await, before);
        assert_eq!(git(&["branch", "--show-current"]).await, b"main\n");
        std::fs::remove_file(lock).expect("unlock tag");
        cx.dispatch_action(zed_actions::toast::RunAction);
        assert_eq!(actions.next().await, Some(None));
        assert_eq!(git(&["show-ref"]).await, before);
        assert_eq!(git(&["branch", "--show-current"]).await, b"release/1\n");
    }

    #[gpui::test]
    async fn flow_commands_focus_and_dismiss_the_prompt_and_report_errors(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        let root = Path::new(util::path!("/project"));
        fs.insert_tree(root, serde_json::json!({".git": {}})).await;
        let project = project::Project::test(fs, [root], cx).await;
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi.read_with(&*cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        let toasts = Rc::new(Cell::new(0));
        let _subscription = cx.update(|window, cx| {
            assert!(window.is_action_available(&StartRelease, cx));
            assert!(window.is_action_available(&StartHotfix, cx));
            assert!(window.is_action_available(&FinishFeature, cx));
            assert!(window.is_action_available(&FinishRelease, cx));
            let toasts = toasts.clone();
            cx.observe_new::<StatusToast>(move |toast, _, _| {
                assert!(workspace::ToastView::action(toast).is_none());
                toasts.set(toasts.get() + 1);
            })
        });
        cx.dispatch_action(StartFeature);
        cx.run_until_parked();
        let modal = workspace
            .read_with(&*cx, |workspace, cx| {
                workspace.active_modal::<StartFlow>(cx)
            })
            .expect("feature name prompt");
        cx.update(|window, cx| assert!(modal.focus_handle(cx).is_focused(window)));
        cx.dispatch_action(Confirm);
        cx.run_until_parked();
        assert!(workspace.read_with(&*cx, |workspace, cx| {
            workspace.active_modal::<StartFlow>(cx).is_some()
        }));
        cx.dispatch_action(Cancel);
        cx.run_until_parked();
        assert!(workspace.read_with(&*cx, |workspace, cx| {
            workspace.active_modal::<StartFlow>(cx).is_none()
        }));
        assert_eq!(toasts.get(), 0);
        cx.dispatch_action(StartRelease);
        cx.run_until_parked();
        cx.simulate_input("2.0");
        cx.dispatch_action(Confirm);
        cx.run_until_parked();
        assert!(workspace.read_with(&*cx, |workspace, cx| {
            workspace.active_modal::<StartFlow>(cx).is_none()
        }));
        assert_eq!(toasts.get(), 1);
        cx.dispatch_action(FinishHotfix);
        cx.run_until_parked();
        assert_eq!(toasts.get(), 2);

        let project = workspace.read_with(&*cx, |workspace, _| workspace.project().clone());
        project.update(cx, |project, _| project.mark_as_collab_for_testing());
        cx.dispatch_action(StartHotfix);
        cx.run_until_parked();
        assert!(workspace.read_with(&*cx, |workspace, cx| {
            workspace.active_modal::<StartFlow>(cx).is_none()
        }));
        assert_eq!(toasts.get(), 3);
    }
}
