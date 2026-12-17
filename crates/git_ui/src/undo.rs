use anyhow::Result;
use git::repository::OperationOutcome;
use gpui::{App, Entity, SharedString, Task, WeakEntity, actions};
use notifications::status_toast::StatusToast;
use project::git_store::{
    Repository,
    fork_undo::{DiscardRefusal, RecordedOperation, UndoId},
};
use util::ResultExt as _;
use workspace::{Workspace, notifications::DetachAndPromptErr};

actions!(
    git,
    [
        /// Undoes the latest recorded Git operation in the active repository.
        Undo,
    ]
);

pub(super) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &Undo, _, cx| {
        let Some(repository) = workspace.project().read(cx).active_repository(cx) else {
            let toast = StatusToast::new("No active Git repository", cx, |toast, _| toast);
            workspace.toggle_status_toast(toast, cx);
            return;
        };
        undo(cx.weak_entity(), repository.downgrade(), None, cx);
    });
}

/// Fork menus use this entry point so the originating workspace owns the toast,
/// even if a different view continues a stopped operation.
pub fn run_recorded(
    workspace: WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    operation: RecordedOperation,
    cx: &mut App,
) -> Task<Result<OperationOutcome>> {
    run_recorded_on(workspace, repository, operation, None, None, cx)
}

pub(super) fn run_recorded_on(
    workspace: WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    operation: RecordedOperation,
    expected_ref: Option<SharedString>,
    expected_tip: Option<SharedString>,
    cx: &mut App,
) -> Task<Result<OperationOutcome>> {
    let label = operation.label();
    let result = repository.update(cx, |repository, cx| {
        repository.run_recorded_on(operation, expected_ref, expected_tip, cx)
    });
    let repository = repository.downgrade();
    cx.spawn(async move |cx| {
        let recorded = result.await??;
        cx.spawn(async move |cx| {
            let Ok(id) = recorded.undo.await else { return };
            workspace
                .update(cx, |workspace, cx| {
                    let workspace_handle = cx.weak_entity();
                    let toast = StatusToast::new(format!("{label} completed"), cx, |toast, _| {
                        with_undo_action(toast, workspace_handle, repository, id)
                    });
                    workspace.toggle_status_toast(toast, cx);
                })
                .ok();
        })
        .detach();
        Ok(recorded.outcome)
    })
}

pub(super) fn with_undo_action(
    toast: StatusToast,
    workspace: WeakEntity<Workspace>,
    repository: WeakEntity<Repository>,
    id: UndoId,
) -> StatusToast {
    toast.action("Undo", move |_, cx| {
        undo(workspace.clone(), repository.clone(), Some(id), cx);
    })
}

// StatusToast doesn't wrap long Git diagnostics. Keep recovery commands visible.
pub(super) fn error_message(error: &anyhow::Error) -> String {
    let message = format!("{error:#}");
    let mut lines = Vec::new();
    for mut line in message.trim_end().lines() {
        while let Some((limit, _)) = line.char_indices().nth(90) {
            let end = line[..limit]
                .rfind(' ')
                .filter(|&index| index > 0)
                .unwrap_or(limit);
            lines.push(&line[..end]);
            line = line[end..].trim_start();
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn undo(
    workspace: WeakEntity<Workspace>,
    repository: WeakEntity<Repository>,
    expected: Option<UndoId>,
    cx: &mut App,
) {
    let job = repository.update(cx, |repository, cx| repository.undo(expected, cx));
    cx.spawn(async move |cx| {
        let result: Result<()> = async { job?.await? }.await;
        let refused = result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<DiscardRefusal>())
            .map(|refusal| refusal.id);
        let message = match result {
            Ok(()) => "Git operation undone".into(),
            Err(error) => {
                log::error!("Git undo failed: {error:#}");
                error_message(&error)
            }
        };
        workspace
            .update(cx, |workspace, cx| {
                let toast = StatusToast::new(message, cx, |toast, _| {
                    let Some(id) = refused else { return toast };
                    toast.action("Drop Undo Entry", move |window, cx| {
                        if let Some(task) = repository
                            .update(cx, |repository, cx| repository.drop_discard_undo(id, cx))
                            .log_err()
                        {
                            task.detach_and_prompt_err(
                                "Discard backup warning",
                                window,
                                cx,
                                |_, _, _| None,
                            );
                        }
                    })
                });
                workspace.toggle_status_toast(toast, cx);
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use askpass::AskPassDelegate;
    use fs::FakeFs;
    use git::repository::{CommitOptions, RestoreMode};
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use std::path::Path;

    #[gpui::test]
    async fn command_and_toast_undo_the_recorded_operation(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::init(workspace::AppState::test(cx), cx);
            editor::init(cx);
            language_model::init(cx);
            crate::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        let root = Path::new(util::path!("/project"));
        let dot_git = root.join(".git");
        fs.insert_tree(root, json!({".git": {}})).await;
        let base = "1".repeat(40);
        let tip = "2".repeat(40);
        fs.set_head_for_repo(&dot_git, &[("file", "base".into())], &base);
        let project = Project::test(fs.clone(), [root], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| {
            project.active_repository(cx).expect("repository")
        });
        let delegate = AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {});
        repository
            .update(cx, |repository, cx| {
                repository.commit(
                    "delete".into(),
                    None,
                    CommitOptions::default(),
                    delegate,
                    cx,
                )
            })
            .await
            .expect("commit job")
            .expect("delete file");
        fs.set_head_for_repo(&dot_git, &[], &tip);
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(window.is_action_available(&Undo, cx));
            assert!(window.is_action_available(&zed_actions::toast::RunAction, cx));
        });
        let assert_tip = |expected: &String| {
            fs.with_git_state(&dot_git, false, |state| {
                assert_eq!(state.refs.get("HEAD"), Some(expected))
            })
            .expect("read tip");
        };
        for from_toast in [true, false] {
            cx.update(|_, cx| {
                run_recorded(
                    workspace.downgrade(),
                    &repository,
                    RecordedOperation::Reset {
                        commit: base.clone(),
                        mode: RestoreMode::Hard,
                    },
                    cx,
                )
            })
            .await
            .expect("record reset");
            cx.run_until_parked();
            assert_tip(&base);
            if from_toast {
                cx.dispatch_action(zed_actions::toast::RunAction);
            } else {
                cx.dispatch_action(Undo);
            }
            cx.run_until_parked();
            assert_tip(&tip);
        }
    }
}
