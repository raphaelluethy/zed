use super::*;
use fs::{FakeFs, Fs};
use git::{
    repository::repo_path,
    status::{UnmergedStatus, UnmergedStatusCode},
};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use settings::SettingsStore;
use std::{path::Path, sync::Arc};
use theme::LoadThemes;
use util::path;
use workspace::{MultiWorkspace, pane::SaveIntent};

const MARKERS: &str = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n";

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

fn window(
    project: Entity<Project>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("workspace");
    cx.run_until_parked();
    (workspace, VisualTestContext::from_window(window.into(), cx))
}

async fn project(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    let root = Path::new(path!("/project"));
    fs.insert_tree(
        root,
        json!({".git": {}, "a.md": MARKERS, "b.txt": MARKERS, "c.bin": "binary"}),
    )
    .await;
    let project = Project::test(fs.clone(), [root], cx).await;
    cx.run_until_parked();
    (fs, project)
}

fn conflict(fs: &FakeFs, operation: GitOperation) {
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.fork_operations.operation_in_progress = Some(operation);
        for name in ["a.md", "b.txt", "c.bin"] {
            state.unmerged_paths.insert(
                repo_path(name),
                UnmergedStatus {
                    first_head: UnmergedStatusCode::Updated,
                    second_head: UnmergedStatusCode::Updated,
                },
            );
            state.fork_operations.conflict_stages.insert(
                repo_path(name),
                ConflictStages {
                    base: Some(b"base".to_vec()),
                    ours: Some(b"ours".to_vec()),
                    theirs: Some(b"theirs".to_vec()),
                    is_binary: name == "c.bin",
                },
            );
        }
    })
    .expect("simulate a conflict from the terminal");
}

fn tab(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<ConflictResolutionView> {
    cx.dispatch_action(ResolveConflicts);
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<ConflictResolutionView>(cx)
            .next()
            .expect("resolution tab")
    })
}

fn select(view: &Entity<ConflictResolutionView>, name: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.select(repo_path(name), window, cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn real_merge_from_terminal_to_continue(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    let tree = util::test::TempTree::new(json!({".git": {}, "file": "base\n"}));
    let git = async |arguments: &[&str]| {
        let output = util::command::new_command("git")
            .current_dir(tree.path())
            .env("GIT_CONFIG_GLOBAL", "")
            .env("GIT_CONFIG_SYSTEM", "")
            .args(arguments)
            .output()
            .await
            .expect("run git");
        assert_eq!(
            output.status.success(),
            arguments.first() != Some(&"merge"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("git output")
    };
    git(&["config", "user.name", "Test"]).await;
    git(&["config", "user.email", "test@example.com"]).await;
    git(&["add", "file"]).await;
    git(&["commit", "-m", "base"]).await;
    git(&["checkout", "-b", "topic"]).await;
    std::fs::write(tree.path().join("file"), "theirs\n").expect("topic file");
    git(&["commit", "-am", "topic"]).await;
    git(&["checkout", "main"]).await;
    std::fs::write(tree.path().join("file"), "ours\n").expect("main file");
    git(&["commit", "-am", "main"]).await;
    git(&["merge", "topic"]).await;

    let project = Project::test(fs::RealFs::new(None, cx.executor()), [tree.path()], cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    let repository = project.read_with(&cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    repository
        .update(&mut cx, |repository, _| repository.barrier())
        .await
        .expect("initial scan");
    workspace.read_with(&cx, |workspace, cx| {
        assert!(workspace.has_notification(&notification_id(repository.read(cx).id)))
    });
    let view = tab(&workspace, &mut cx);
    select(&view, "file", &mut cx);
    view.condition::<ItemEvent>(&cx, |view, _| view.load.is_none())
        .await;
    let editor = view.read_with(&cx, |view, _| {
        view.editors
            .get(&repo_path("file"))
            .expect("editor")
            .clone()
    });
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.set_text("combined\n", window, cx)
    });
    view.update_in(&mut cx, |view, window, cx| {
        view.save(SaveOptions::default(), project, window, cx)
    })
    .await
    .expect("save");
    view.update(&mut cx, ConflictResolutionView::mark_resolved);
    view.condition::<ItemEvent>(&cx, |view, _| view.mutation.is_none())
        .await;
    view.read_with(&cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error)
    });
    assert_eq!(git(&["show", ":file"]).await, "combined\n");
    repository
        .condition::<RepositoryEvent>(&cx, |repository, _| {
            repository.status_summary().conflict == 0
        })
        .await;
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        view.run_operation(OperationAction::Continue, window, cx);
    });
    view.condition::<ItemEvent>(&cx, |view, _| view.mutation.is_none())
        .await;
    view.read_with(&cx, |view, cx| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(repository.read(cx).merge.operation.is_none());
    });
    assert_eq!(git(&["show", "HEAD:file"]).await, "combined\n");
    assert_eq!(
        git(&["rev-list", "--count", "--parents", "--merges", "HEAD"])
            .await
            .trim(),
        "1"
    );
}

#[gpui::test]
async fn notifies_once_per_operation_even_for_external_merges(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    assert!(cx.update(|window, cx| window.is_action_available(&ResolveConflicts, cx)));
    let id = project.read_with(&cx, |project, cx| {
        assert!(resolve_button(project).is_some());
        notification_id(
            project
                .active_repository(cx)
                .expect("repository")
                .read(cx)
                .id,
        )
    });
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    workspace.update(&mut cx, |workspace, cx| {
        assert!(workspace.has_notification(&id));
        assert!(
            workspace
                .items_of_type::<ConflictResolutionView>(cx)
                .next()
                .is_none()
        );
        workspace.dismiss_notification(&id, cx);
    });
    fs.insert_tree(path!("/project"), json!({"other": "unrelated change"}))
        .await;
    cx.run_until_parked();
    assert!(!workspace.read_with(&cx, |workspace, _| workspace.has_notification(&id)));
    let view = tab(&workspace, &mut cx);
    assert_eq!(view, tab(&workspace, &mut cx));
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Abort, window, cx)
    });
    cx.simulate_prompt_answer("Abort");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(view.repository.read(cx).merge.operation, None);
        assert!(view.files.is_empty());
    });
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    assert!(workspace.read_with(&cx, |workspace, _| workspace.has_notification(&id)));
}

#[gpui::test]
async fn no_notification_button_or_action_in_remote_projects(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    project.update(cx, |project, _| project.mark_as_collab_for_testing());
    let (workspace, mut cx) = window(project.clone(), cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    workspace.read_with(&cx, |workspace, cx| {
        let project = project.read(cx);
        assert!(resolve_button(project).is_none());
        let repository = project.active_repository(cx).expect("repository");
        assert_eq!(
            repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(!workspace.has_notification(&notification_id(repository.read(cx).id)));
    });
    assert!(!cx.update(|window, cx| window.is_action_available(&ResolveConflicts, cx)));
}

#[gpui::test]
async fn unsaved_resolution_survives_switch_and_close_prompts(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let (workspace, mut cx) = window(project, cx);
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        let editor = view.editors.get(&repo_path("a.md")).expect("first editor");
        editor.update(cx, |editor, cx| {
            editor.set_text("my resolution", window, cx)
        });
    });
    select(&view, "b.txt", &mut cx);
    view.read_with(&cx, |view, cx| {
        assert!(view.is_dirty(cx));
        assert_eq!(view.editors.len(), 2);
        assert!(!view.can_run(OperationAction::Abort, cx));
    });
    let pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    let close = pane.update_in(&mut cx, |pane, window, cx| {
        pane.close_item_by_id(view.entity_id(), SaveIntent::Close, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    close.await.expect("cancel close");
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state
            .fork_operations
            .conflict_stages
            .get_mut(&repo_path("a.md"))
            .expect("a.md stages")
            .is_binary = true;
    })
    .expect("replace stages");
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        assert!(matches!(view.preview, Some(Preview::WholeFile(_))));
        assert_eq!(view.editors.len(), 1, "release clean editors");
        let editor = view
            .editors
            .get(&repo_path("a.md"))
            .expect("retained editor");
        assert_eq!(editor.read(cx).text(cx), "my resolution");
        assert!(editor.focus_handle(cx).is_rendered(window));
    });
    assert_eq!(
        fs.load(path!("/project/a.md").as_ref())
            .await
            .expect("working file"),
        MARKERS
    );
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        state.unmerged_paths.clear();
    })
    .expect("stage externally");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(view.repository.read(cx).status_summary().conflict, 0);
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(!view.can_run(OperationAction::Continue, cx));
    });
}

async fn open_editor(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let path = workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .active_repository(cx)
            .expect("repository")
            .read(cx)
            .repo_path_to_project_path(&repo_path(name), cx)
            .expect("project path")
    });
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(path, None, true, window, cx)
        })
        .await
        .expect("open file")
        .downcast::<Editor>()
        .expect("editor")
}

#[gpui::test]
async fn unsaved_resolution_in_ordinary_editor_blocks_abort(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let editor = open_editor(&workspace, "a.md", &mut cx).await;
    let view = tab(&workspace, &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.editors.is_empty());
        view.run_operation(OperationAction::Abort, window, cx);
    });
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.set_text("ordinary tab edit", window, cx);
    });
    cx.simulate_prompt_answer("Abort");
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("a.md"))
        );
        assert_eq!(editor.read(cx).text(cx), "ordinary tab edit");
    });
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Abort, window, cx);
    });
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn dirty_ordinary_editor_blocks_continue_after_external_staging(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
        state.refs.insert("MERGE_HEAD".into(), "merge-sha".into());
    })
    .expect("set merge head");
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    fs.insert_tree(
        path!("/project"),
        json!({"a.md": "resolved", "b.txt": "resolved"}),
    )
    .await;
    fs.with_git_state(path!("/project/.git").as_ref(), true, |state| {
        for name in ["a.md", "b.txt"] {
            state.unmerged_paths.remove(&repo_path(name));
            state
                .index_contents
                .insert(repo_path(name), b"resolved".to_vec());
        }
    })
    .expect("stage text files externally");
    cx.run_until_parked();
    select(&view, "c.bin", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        view.resolve(ConflictResolution::Ours, window, cx);
    });
    cx.simulate_prompt_answer("Use Ours");
    cx.run_until_parked();
    let editor = open_editor(&workspace, "a.md", &mut cx).await;
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.set_text("unsaved edit after staging", window, cx);
    });
    assert_eq!(view, tab(&workspace, &mut cx));
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        assert!(view.editors.is_empty());
        view.run_operation(OperationAction::Continue, window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert_eq!(
            view.repository.read(cx).merge.operation,
            Some(GitOperation::Merge)
        );
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("a.md"))
        );
    });
}

#[gpui::test]
async fn switching_files_during_validation_identifies_the_failing_file(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    view.update_in(&mut cx, |view, window, cx| {
        view.mark_resolved(cx);
        view.select(repo_path("b.txt"), window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, _| {
        assert_eq!(view.selected, Some(repo_path("b.txt")));
        let error = view.error.as_ref().expect("validation failure");
        assert!(
            error.starts_with("a.md: Remove the conflict marker on line 1 "),
            "{error}"
        );
    });
}

#[gpui::test]
async fn mark_resolved_checks_saved_snapshot_and_accepts_markdown(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project.clone(), cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    select(&view, "a.md", &mut cx);
    let editor = view.read_with(&cx, |view, _| {
        view.editors
            .get(&repo_path("a.md"))
            .expect("editor")
            .clone()
    });
    let staged = || {
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            state.index_contents.get(&repo_path("a.md")).cloned()
        })
        .expect("read index")
    };
    for (text, marker_line) in [
        (MARKERS, Some(1)),
        ("before\n>>>>>>> branch\n", Some(2)),
        ("||||||| base\n", Some(1)),
        ("<<<<<<< HEAD\n", Some(1)),
        ("<<<<<<<<<< HEAD\n", Some(1)),
        ("|||||||\n", Some(1)),
        ("x\n>>>>>>>", Some(2)),
        ("Heading\n=======\n", None),
    ] {
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.set_text(text, window, cx)
        });
        view.update(&mut cx, ConflictResolutionView::mark_resolved);
        cx.run_until_parked();
        assert!(staged().is_none());
        view.update_in(&mut cx, |view, window, cx| {
            view.save(
                SaveOptions {
                    format: false,
                    ..Default::default()
                },
                project.clone(),
                window,
                cx,
            )
        })
        .await
        .expect("save");
        cx.run_until_parked();
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), text);
        view.update(&mut cx, ConflictResolutionView::mark_resolved);
        cx.run_until_parked();
        if let Some(line) = marker_line {
            assert!(staged().is_none(), "staged {text:?}");
            view.read_with(&cx, |view, _| {
                let error = view.error.as_ref().expect("marker warning");
                assert!(error.contains(&format!("on line {line} ")), "{error}");
                assert!(error.contains("stage the file from the Git panel"));
            });
        } else {
            assert_eq!(staged().as_deref(), Some(text.as_bytes()));
        }
    }
}

#[gpui::test]
async fn only_the_selected_file_loads_and_superseded_loads_are_dropped(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Rebase);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    let completed = std::rc::Rc::new(std::cell::Cell::new(false));
    view.update_in(&mut cx, |view, window, cx| {
        assert_eq!(view.files.len(), 3);
        assert!(view.load.is_none() && view.preview.is_none() && view.editors.is_empty());
        view.select(repo_path("a.md"), window, cx);
        let first = view.load.take().expect("first load");
        view.load = Some(cx.spawn({
            let completed = completed.clone();
            async move |_, _| {
                first.await;
                completed.set(true);
            }
        }));
        view.select(repo_path("c.bin"), window, cx);
    });
    cx.run_until_parked();
    assert!(!completed.get());
    assert_eq!(std::rc::Rc::strong_count(&completed), 1);
    view.read_with(&cx, |view, _| {
        assert!(view.editors.is_empty());
        assert!(
            matches!(&view.preview, Some(Preview::WholeFile(summary)) if summary.contains("Binary"))
        );
    });
    let oversized = ConflictStagesTooLarge {
        path: repo_path("large"),
        limit_bytes: 1,
    };
    assert!(matches!(
        Preview::from_stages(Err(oversized.into())),
        Preview::WholeFile(_)
    ));
    view.update_in(&mut cx, |view, window, cx| {
        view.run_operation(OperationAction::Skip, window, cx)
    });
    cx.simulate_prompt_answer("Skip");
    cx.run_until_parked();
    assert!(view.read_with(&cx, |view, cx| {
        view.repository.read(cx).merge.operation.is_none()
    }));
}

#[gpui::test]
async fn operation_bar_shows_skip_for_sequenced_operations(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    cx.simulate_accessibility_activation();
    let view = tab(&workspace, &mut cx);
    for operation in [
        GitOperation::Merge,
        GitOperation::CherryPick,
        GitOperation::Revert,
        GitOperation::Rebase,
    ] {
        conflict(&fs, operation);
        cx.run_until_parked();
        let tree = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().expect("operation bar")
        });
        assert!(tree.contains("\"Continue\""), "{operation:?}: {tree}");
        assert_eq!(
            tree.contains("\"Skip\""),
            operation != GitOperation::Merge,
            "{operation:?}"
        );
        assert_eq!(
            view.read_with(&cx, |view, cx| view.can_run(OperationAction::Skip, cx)),
            operation != GitOperation::Merge,
            "{operation:?}"
        );
    }
    for (path, resolution, label, expected) in [
        (
            "a.md",
            ConflictResolution::Ours,
            "Use Rebase Target",
            "ours",
        ),
        (
            "b.txt",
            ConflictResolution::Theirs,
            "Use Replayed Commit",
            "theirs",
        ),
    ] {
        select(&view, path, &mut cx);
        view.update_in(&mut cx, |view, window, cx| {
            view.resolve(resolution, window, cx)
        });
        cx.simulate_prompt_answer(label);
        cx.run_until_parked();
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            assert_eq!(
                state
                    .index_contents
                    .get(&repo_path(path))
                    .map(Vec::as_slice),
                Some(expected.as_bytes())
            );
        })
        .expect("read index");
    }
}

#[gpui::test]
async fn whole_file_choices_stage_before_continue(cx: &mut TestAppContext) {
    let (fs, project) = project(cx).await;
    let (workspace, mut cx) = window(project, cx);
    conflict(&fs, GitOperation::Merge);
    cx.run_until_parked();
    let view = tab(&workspace, &mut cx);
    for (name, choice, answer, expected) in [
        ("a.md", ConflictResolution::Ours, "Use Ours", Some("ours")),
        (
            "c.bin",
            ConflictResolution::Theirs,
            "Use Theirs",
            Some("theirs"),
        ),
        ("b.txt", ConflictResolution::Delete, "Delete", None),
    ] {
        select(&view, name, &mut cx);
        view.update_in(&mut cx, |view, window, cx| {
            assert!(!view.can_run(OperationAction::Continue, cx));
            assert!(!view.can_run(OperationAction::Skip, cx));
            view.resolve(choice, window, cx);
        });
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        fs.with_git_state(path!("/project/.git").as_ref(), false, |state| {
            assert!(!state.unmerged_paths.contains_key(&repo_path(name)));
            assert_eq!(
                state
                    .index_contents
                    .get(&repo_path(name))
                    .map(Vec::as_slice),
                expected.map(str::as_bytes)
            );
        })
        .expect("read index");
    }
    view.update_in(&mut cx, |view, window, cx| {
        assert!(view.can_run(OperationAction::Continue, cx));
        view.run_operation(OperationAction::Continue, window, cx);
    });
    cx.run_until_parked();
    view.read_with(&cx, |view, cx| {
        assert!(view.error.is_none());
        assert_eq!(view.repository.read(cx).merge.operation, None);
        assert!(view.files.is_empty());
    });
}
