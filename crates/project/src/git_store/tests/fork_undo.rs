mod git_flow;

use super::*;
use crate::git_store::fork_undo::{RecordedOperation, RecordedOutcome};
use git::repository::{DiscardPaths, OperationOutcome, RestoreMode};

fn reset(commit: &str, mode: RestoreMode) -> RecordedOperation {
    RecordedOperation::Reset {
        commit: commit.into(),
        mode,
    }
}

async fn record(
    repository: &Entity<Repository>,
    operation: RecordedOperation,
    cx: &mut TestAppContext,
) -> RecordedOutcome {
    repository
        .update(cx, |repository, cx| repository.run_recorded(operation, cx))
        .await
        .expect("record job")
        .expect("run operation")
}

async fn undo(repository: &Entity<Repository>, cx: &mut TestAppContext) -> Result<()> {
    repository
        .update(cx, |repository, cx| repository.undo(None, cx))
        .await?
}

#[gpui::test]
async fn queued_resets_use_live_tips_and_evict_only_the_oldest(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let dot_git = Path::new(util::path!("/project/.git"));
    let first = "1".repeat(40);
    let second = "2".repeat(40);
    fs.set_head_for_repo(dot_git, &[("tracked", "original".into())], &first);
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
    fs.set_head_for_repo(dot_git, &[], &second);
    cx.run_until_parked();
    // Queue both jobs before either starts. Both see the same snapshot.
    let (older, newer) = repository.update(cx, |repository, cx| {
        (
            repository.run_recorded(reset(&first, RestoreMode::Hard), cx),
            repository.run_recorded(reset(&second, RestoreMode::Hard), cx),
        )
    });
    let stale = older
        .await
        .expect("first job")
        .expect("first reset")
        .undo
        .await
        .expect("first undo ID");
    drop(newer.await.expect("second job").expect("second reset"));
    repository
        .update(cx, |repository, cx| repository.undo(Some(stale), cx))
        .await
        .expect("toast job")
        .expect_err("stale toast");
    undo(&repository, cx).await.expect("undo second reset");
    assert_eq!(
        fs.load(Path::new(util::path!("/project/tracked")))
            .await
            .expect("restored file"),
        "original"
    );
    undo(&repository, cx).await.expect("undo first reset");
    for index in 0..51 {
        let target = if index % 2 == 0 { &first } else { &second };
        record(&repository, reset(target, RestoreMode::Hard), cx).await;
    }
    for _ in 0..50 {
        undo(&repository, cx).await.expect("retained undo");
    }
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("oldest evicted")
            .to_string()
            .contains("Nothing to undo")
    );
    fs.with_git_state(dot_git, false, |state| {
        assert_eq!(state.refs.get("HEAD"), Some(&first))
    })
    .expect("check oldest retained tip");
}

async fn git(path: &Path, args: &[&str]) -> String {
    let output = util::command::new_command("git")
        .current_dir(path)
        .env("GIT_CONFIG_SYSTEM", "")
        .env("GIT_CONFIG_GLOBAL", "")
        .args(args)
        .output()
        .await
        .expect("run git");
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("git output")
        .trim()
        .into()
}

async fn real_repository(
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, Entity<Project>, Entity<Repository>) {
    init_test(cx);
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git(path, &["init", "-b", "main"]).await;
    git(path, &["config", "user.name", "test"]).await;
    git(path, &["config", "user.email", "test@zed.dev"]).await;
    git(path, &["config", "commit.gpgsign", "false"]).await;
    for contents in ["base", "tip"] {
        std::fs::write(path.join("tracked"), contents).expect("write file");
        git(path, &["add", "tracked"]).await;
        git(path, &["commit", "-m", contents]).await;
    }
    let project = Project::test(
        fs::RealFs::new(Some("git".into()), cx.executor()),
        [path],
        cx,
    )
    .await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let repository = project.read_with(cx, |project, cx| {
        project.active_repository(cx).expect("repository")
    });
    (directory, project, repository)
}

#[cfg(unix)]
#[gpui::test]
async fn discard_undo_partial_failure_keeps_backup_ref(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    cx.executor().allow_parking();
    if util::command::new_command("id")
        .arg("-u")
        .output()
        .await
        .expect("uid")
        .stdout
        == b"0\n"
    {
        return;
    }
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let state = repository
        .read_with(cx, |repository, _| repository.repository_state.clone())
        .await
        .expect("repository state");
    let RepositoryState::Local(local) = state else {
        panic!("expected local repository")
    };
    local.backend.set_trusted(true);
    let parent = path.join("dir");
    std::fs::create_dir(&parent).expect("dir");
    for file in ["a", "dir/gone"] {
        std::fs::write(path.join(file), "base").expect("write base");
    }
    git(path, &["add", "."]).await;
    git(path, &["commit", "-m", "base"]).await;
    std::fs::write(path.join("a"), "staged").expect("edit");
    git(path, &["add", "a"]).await;
    git(path, &["rm", "dir/gone"]).await;
    record(
        &repository,
        RecordedOperation::Discard(DiscardPaths {
            all: vec![repo_path("a"), repo_path("dir/gone")],
            ..Default::default()
        }),
        cx,
    )
    .await;
    let refs = ["for-each-ref", "--format=%(refname)", "refs/zed/discard"];
    let reference = git(path, &refs).await;
    assert!(!reference.is_empty());
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).expect("lock");
    let error = undo(&repository, cx).await.expect_err("cannot remove file");
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).expect("unlock");
    assert!(
        error.to_string().contains("Undo stopped partway"),
        "{error:#}"
    );
    assert!(error.to_string().contains(&reference));
    assert_eq!(git(path, &["show", ":a"]).await, "staged");
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("popped")
            .to_string()
            .contains("Nothing to undo")
    );
    assert_eq!(git(path, &refs).await, reference);
}

#[gpui::test]
async fn drop_discard_warns_when_recovery_date_cannot_be_refreshed(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    std::fs::write(path.join("file"), "raw").expect("write");
    let id = record(
        &repository,
        RecordedOperation::Discard(DiscardPaths {
            untracked: vec![repo_path("file")],
            ..Default::default()
        }),
        cx,
    )
    .await
    .undo
    .await
    .expect("undo ID");
    let reference = git(
        path,
        &["for-each-ref", "--format=%(refname)", "refs/zed/discard"],
    )
    .await;
    assert!(!reference.is_empty());
    let original = git(path, &["rev-parse", &reference]).await;
    let lock = path.join(".git").join(format!("{reference}.lock"));
    std::fs::write(&lock, "").expect("block ref update");
    let error = repository
        .update(cx, |repository, cx| repository.drop_discard_undo(id, cx))
        .await
        .expect_err("locked ref");
    std::fs::remove_file(lock).expect("unlock");
    let warning = format!("{error:#}");
    assert!(
        warning.contains("seven days count from the original discard"),
        "{warning}"
    );
    assert!(warning.contains(&reference));
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("popped")
            .to_string()
            .contains("Nothing to undo")
    );
    assert_eq!(git(path, &["rev-parse", &reference]).await, original);
}

#[cfg(unix)]
#[gpui::test]
async fn discard_stops_if_selection_changes_before_checkout(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let state = repository
        .read_with(cx, |repository, _| repository.repository_state.clone())
        .await
        .expect("repository state");
    let RepositoryState::Local(local) = state else {
        panic!("expected local repository")
    };
    local.backend.set_trusted(true);
    std::fs::write(path.join("second"), "staged").expect("second");
    git(path, &["add", "second"]).await;
    std::fs::write(path.join("second"), "working").expect("edit second");
    std::fs::write(path.join("tracked"), "edited").expect("edit first");
    std::fs::write(path.join(".gitattributes"), "tracked filter=edit-second\n").expect("filter");
    git(
        path,
        &[
            "config",
            "filter.edit-second.smudge",
            "printf later >> second; cat",
        ],
    )
    .await;
    let discard = RecordedOperation::Discard(DiscardPaths {
        all: vec![repo_path("tracked")],
        unstaged: vec![repo_path("second")],
        ..Default::default()
    });
    let error = repository
        .update(cx, |repository, cx| repository.run_recorded(discard, cx))
        .await
        .expect("discard job")
        .expect_err("second file changed");
    assert!(error.to_string().contains("second"), "{error:#}");
    assert_eq!(
        std::fs::read(path.join("second")).expect("read"),
        b"workinglater"
    );
    let reference = git(
        path,
        &["for-each-ref", "--format=%(refname)", "refs/zed/discard"],
    )
    .await;
    assert!(!reference.is_empty() && error.to_string().contains(&reference));
    assert_eq!(
        git(path, &["show", &format!("{reference}:tracked")]).await,
        "edited"
    );
}

#[gpui::test]
async fn discard_failed_session_does_not_create_backup(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    std::fs::write(path.join("file"), "raw").expect("write");
    std::fs::create_dir(path.join(".git/zed-discard.lock")).expect("block session setup");
    let discard = RecordedOperation::Discard(DiscardPaths {
        untracked: vec![repo_path("file")],
        ..Default::default()
    });
    repository
        .update(cx, |repository, cx| repository.run_recorded(discard, cx))
        .await
        .expect("discard job")
        .expect_err("blocked");
    assert_eq!(std::fs::read(path.join("file")).expect("file"), b"raw");
    assert!(
        git(path, &["for-each-ref", "refs/zed/discard"])
            .await
            .is_empty()
    );
}

#[gpui::test]
async fn discard_bulk_trash_round_trip(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let mut paths = DiscardPaths::default();
    for index in 0..1000 {
        let name = format!("untracked-{index}");
        std::fs::write(path.join(&name), &name).expect("write");
        paths.untracked.push(repo_path(&name));
    }
    record(&repository, RecordedOperation::Discard(paths), cx).await;
    assert!(git(path, &["ls-files", "--others"]).await.is_empty());
    undo(&repository, cx).await.expect("undo");
    for index in 0..1000 {
        let name = format!("untracked-{index}");
        assert_eq!(
            std::fs::read_to_string(path.join(&name)).expect("read"),
            name
        );
    }
}

#[gpui::test]
async fn recorded_discard_restores_only_the_selection_and_keeps_failed_undo(
    cx: &mut TestAppContext,
) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let state = repository
        .read_with(cx, |repository, _| repository.repository_state.clone())
        .await
        .expect("repository state");
    let RepositoryState::Local(local) = state else {
        panic!("expected local repository")
    };
    local.backend.set_trusted(true);
    let write = |file: &str, value: &str| std::fs::write(path.join(file), value).expect("write");
    let read = |file: &str| std::fs::read_to_string(path.join(file)).expect("read");
    for file in ["deleted", "full", "unrelated"] {
        write(file, "original");
    }
    git(path, &["add", "."]).await;
    git(path, &["commit", "-m", "files"]).await;
    git(path, &["rm", "deleted"]).await;
    // The added file's literal path would match an unrelated file as a pathspec.
    let partial = ["tracked", "full", "new,file", "[u]nrelated"];
    for file in partial {
        write(file, "staged");
    }
    git(path, &["add", "."]).await;
    for file in partial {
        write(file, "unstaged");
    }
    write("-untracked", "raw");
    write("unrelated", "leave alone");
    let saved = record(
        &repository,
        RecordedOperation::Discard(DiscardPaths {
            all: vec![repo_path("full"), repo_path("deleted")],
            unstaged: vec![repo_path("tracked"), repo_path("[u]nrelated")],
            added: vec![repo_path("new,file")],
            untracked: vec![repo_path("-untracked")],
        }),
        cx,
    )
    .await;
    let id = saved.undo.await.expect("undo id");
    assert_eq!(read("full"), "original");
    assert_eq!(read("deleted"), "original");
    assert_eq!(read("tracked"), "staged");
    assert_eq!(read("[u]nrelated"), "staged");
    assert_eq!(git(path, &["show", ":tracked"]).await, "staged");
    assert!(!path.join("new,file").exists());
    assert!(!path.join("-untracked").exists());
    assert_eq!(read("unrelated"), "leave alone");
    assert!(git(path, &["stash", "list"]).await.is_empty());
    git(path, &["gc", "--prune=now"]).await;
    git(path, &["stash", "push", "--", "unrelated"]).await;
    let stash = git(path, &["rev-parse", "refs/stash"]).await;
    write("unrelated", "later");
    git(path, &["add", "unrelated"]).await;
    write("tracked", "later");
    let error = undo(&repository, cx)
        .await
        .expect_err("later worktree edit");
    assert!(error.to_string().contains("tracked"));
    let reference = git(
        path,
        &["for-each-ref", "--format=%(refname)", "refs/zed/discard"],
    )
    .await;
    assert!(!reference.is_empty());
    assert!(
        error.to_string().ends_with(&format!(
            "Choose Drop Undo Entry to keep the backup at {reference}"
        )),
        "{error:#}"
    );
    assert_eq!(read("full"), "original");
    assert_eq!(read("tracked"), "later");
    git(path, &["add", "tracked"]).await;
    write("tracked", "staged");
    let error = undo(&repository, cx).await.expect_err("later staged edit");
    assert!(error.to_string().contains("index"));
    assert_eq!(git(path, &["show", ":tracked"]).await, "later");
    git(path, &["add", "tracked"]).await;
    git(path, &["switch", "-c", "other"]).await;
    undo(&repository, cx).await.expect_err("branch changed");
    git(path, &["switch", "main"]).await;
    repository
        .update(cx, |repository, cx| repository.undo(Some(id), cx))
        .await
        .expect("undo job")
        .expect("retry");
    for file in partial {
        assert_eq!(read(file), "unstaged");
        assert_eq!(git(path, &["show", &format!(":{file}")]).await, "staged");
    }
    assert!(!path.join("deleted").exists());
    assert_eq!(read("-untracked"), "raw");
    assert!(
        git(path, &["ls-files", "--", "deleted", "-untracked"])
            .await
            .is_empty()
    );
    assert_eq!(read("unrelated"), "later");
    assert_eq!(git(path, &["show", ":unrelated"]).await, "later");
    assert_eq!(git(path, &["rev-parse", "refs/stash"]).await, stash);
    assert!(
        git(path, &["for-each-ref", "refs/zed/discard"])
            .await
            .is_empty()
    );
}

#[gpui::test]
async fn branch_from_commit_validates_the_name_and_never_moves_an_existing_ref(
    cx: &mut TestAppContext,
) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    let parent = git(path, &["rev-parse", "HEAD^"]).await;
    let create = |name: &str, cx: &mut TestAppContext| {
        repository.read_with(cx, |repository, cx| {
            repository.create_branch_at(name.into(), parent.parse().expect("parent"), cx)
        })
    };
    for name in ["-d", "@{-1}", "bad..name", "HEAD", "main"] {
        create(name, cx).await.expect_err("refused branch");
    }
    let events = cx.events::<RepositoryEvent, _>(&repository);
    create("topic/one", cx).await.expect("create branch");
    assert!(
        events
            .any(|event| futures::future::ready(event == RepositoryEvent::BranchListChanged))
            .now_or_never()
            .expect("branch change")
    );
    assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["rev-parse", "topic/one"]).await, parent);
}

#[gpui::test]
async fn undo_branch_delete_restores_only_the_missing_tip(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let parent = git(path, &["rev-parse", "HEAD^"]).await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    for reference in ["refs/heads/topic", "refs/remotes/origin/topic"] {
        let delete = RecordedOperation::DeleteBranch(git::repository::UndoHead {
            reference: reference.into(),
            oid: parent.parse().expect("parent"),
        });
        git(path, &["update-ref", reference, &tip]).await;
        repository
            .update(cx, |repo, cx| repo.run_recorded(delete.clone(), cx))
            .await
            .expect("job")
            .expect_err("stale menu");
        git(path, &["update-ref", reference, &parent]).await;
        record(&repository, delete, cx)
            .await
            .undo
            .await
            .expect("undo available");
        assert_eq!(git(path, &["for-each-ref", reference]).await, "");
        git(path, &["update-ref", reference, &tip]).await;
        undo(&repository, cx).await.expect_err("name reused");
        assert_eq!(git(path, &["rev-parse", reference]).await, tip);
        git(path, &["update-ref", "-d", reference]).await;
        undo(&repository, cx).await.expect("retry");
        assert_eq!(git(path, &["rev-parse", reference]).await, parent);
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    }
}

#[gpui::test]
async fn undo_branch_delete_restores_tracking_and_local_settings(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["branch", "--track", "topic", "main"]).await;
    git(path, &["config", "branch.topic.rebase", "true"]).await;
    let oid = git(path, &["rev-parse", "topic"])
        .await
        .parse()
        .expect("tip");
    record(
        &repository,
        RecordedOperation::DeleteBranch(git::repository::UndoHead {
            reference: "refs/heads/topic".into(),
            oid,
        }),
        cx,
    )
    .await;
    git(path, &["config", "branch.topic.rebase", "false"]).await;
    undo(&repository, cx).await.expect_err("new configuration");
    assert_eq!(git(path, &["for-each-ref", "refs/heads/topic"]).await, "");
    git(path, &["config", "--remove-section", "branch.topic"]).await;
    undo(&repository, cx).await.expect("retry");
    assert_eq!(
        git(path, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]).await,
        "main"
    );
    assert_eq!(git(path, &["config", "branch.topic.rebase"]).await, "true");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
}

#[gpui::test]
async fn graph_rebase_previews_the_dragged_branch_and_undo_restores_its_tip(
    cx: &mut TestAppContext,
) {
    use git::repository::RebaseAction;
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let main = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["checkout", "-b", "topic", "HEAD^"]).await;
    git(path, &["commit", "--allow-empty", "-m", "topic"]).await;
    let topic = git(path, &["rev-parse", "HEAD"]).await;
    for interactive in [false, true] {
        git(path, &["checkout", "main"]).await;
        let plan = repository
            .read_with(cx, |repo, cx| {
                repo.graph_rebase_plan(
                    main.parse().expect("main"),
                    topic.parse().expect("topic"),
                    Some("refs/heads/topic".into()),
                    cx,
                )
            })
            .await
            .expect("preview");
        assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
        assert_eq!(plan.commits.len(), 1);
        assert_eq!(plan.head.to_string(), topic);
        let operation = if interactive {
            let actions = vec![(plan.head, RebaseAction::Reword("new".into()))];
            RecordedOperation::InteractiveRebase(plan, actions)
        } else {
            RecordedOperation::RebasePreview(plan)
        };
        let file = path.join("untracked");
        std::fs::write(&file, "dirty").expect("dirty");
        let error = repository
            .update(cx, |repo, cx| repo.run_recorded(operation.clone(), cx))
            .await
            .expect("job")
            .err()
            .expect("dirty tree");
        assert!(error.to_string().contains("stash"));
        assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
        std::fs::remove_file(file).expect("clean");
        let recorded = record(&repository, operation, cx).await;
        assert_eq!(recorded.outcome, OperationOutcome::Completed);
        assert_eq!(git(path, &["branch", "--show-current"]).await, "topic");
        assert_eq!(git(path, &["rev-parse", "HEAD^"]).await, main);
        undo(&repository, cx).await.expect("undo topic");
        assert_eq!(git(path, &["rev-parse", "topic"]).await, topic);
        assert_eq!(git(path, &["rev-parse", "main"]).await, main);
    }
}

#[gpui::test]
async fn undo_interactive_rebase_after_amending_an_edit(cx: &mut TestAppContext) {
    use git::repository::RebaseAction;
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let plan = repository
        .read_with(cx, |repo, cx| repo.rebase_plan("HEAD^".into(), cx))
        .await
        .expect("plan");
    let actions = vec![(plan.head, RebaseAction::Edit)];
    let stopped = record(
        &repository,
        RecordedOperation::InteractiveRebase(plan, actions),
        cx,
    )
    .await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    git(path, &["commit", "--amend", "-m", "amended"]).await;
    repository
        .update(cx, |repo, cx| repo.continue_operation(cx))
        .await
        .expect("job")
        .expect("continue");
    assert_eq!(git(path, &["log", "-1", "--format=%s"]).await, "amended");
    let id = stopped.undo.await.expect("undo after edit");
    repository
        .update(cx, |repo, cx| repo.undo(Some(id), cx))
        .await
        .expect("job")
        .expect("undo");
    assert_eq!(git(path, &["rev-parse", "main"]).await, original);
}

#[gpui::test]
async fn recorded_rebase_leaves_other_branches_in_place(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["config", "rebase.updateRefs", "true"]).await;
    git(path, &["branch", "mid"]).await;
    let mid = git(path, &["rev-parse", "mid"]).await;
    git(path, &["switch", "-c", "other", "HEAD^"]).await;
    git(path, &["commit", "--allow-empty", "-m", "other"]).await;
    git(path, &["switch", "main"]).await;
    git(path, &["commit", "--allow-empty", "-m", "last"]).await;
    record(
        &repository,
        RecordedOperation::Rebase("refs/heads/other".into()),
        cx,
    )
    .await;
    undo(&repository, cx).await.expect("undo rebase");
    assert_eq!(git(path, &["rev-parse", "mid"]).await, mid);
}

#[gpui::test]
async fn rebase_continue_non_conflict_stop_reports_error_and_keeps_undo(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["switch", "-c", "other", "HEAD^"]).await;
    std::fs::write(path.join("tracked"), "other").expect("diverge");
    git(path, &["commit", "-am", "other"]).await;
    git(path, &["switch", "main"]).await;
    std::fs::write(path.join("later"), "committed").expect("write later");
    git(path, &["add", "later"]).await;
    git(path, &["commit", "-m", "later"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let stopped = record(
        &repository,
        RecordedOperation::Rebase("refs/heads/other".into()),
        cx,
    )
    .await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "");
    let stopped_head = git(path, &["rev-parse", "HEAD"]).await;
    std::fs::write(path.join("tracked"), "resolved").expect("resolve first commit");
    git(path, &["add", "tracked"]).await;
    std::fs::write(path.join("later"), "untracked").expect("block second commit");
    repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect_err("second commit blocked");
    assert_ne!(git(path, &["rev-parse", "HEAD"]).await, stopped_head);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "");
    std::fs::remove_file(path.join("later")).expect("remove blocker");
    repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect("finish rebase");
    let id = stopped.undo.await.expect("original toast is ready");
    repository
        .update(cx, |repository, cx| repository.undo(Some(id), cx))
        .await
        .expect("undo job")
        .expect("undo rebase");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

#[cfg(unix)]
#[gpui::test]
async fn rebase_abort_failure_after_head_moves_returns_error(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    cx.executor().allow_parking();
    if util::command::new_command("id")
        .arg("-u")
        .output()
        .await
        .expect("uid")
        .stdout
        == b"0\n"
    {
        return;
    }
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["switch", "-c", "other", "HEAD^"]).await;
    std::fs::write(path.join("tracked"), "other").expect("diverge");
    git(path, &["commit", "-am", "other"]).await;
    git(path, &["switch", "main"]).await;
    git(path, &["checkout", "--detach", "main"]).await;
    let stopped = record(
        &repository,
        RecordedOperation::Rebase("refs/heads/other".into()),
        cx,
    )
    .await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    let rebase_state = path.join(".git/rebase-merge");
    assert!(rebase_state.is_dir());
    let before_abort = git(path, &["rev-parse", "HEAD"]).await;
    std::fs::set_permissions(&rebase_state, std::fs::Permissions::from_mode(0o555))
        .expect("lock rebase state");
    let error = repository
        .update(cx, |repository, cx| repository.abort_operation(cx))
        .await
        .expect("abort job")
        .expect_err("abort failed");
    std::fs::set_permissions(&rebase_state, std::fs::Permissions::from_mode(0o755))
        .expect("unlock rebase state");
    assert!(
        error.to_string().contains("rebase-merge"),
        "expected removal failure, got {error:#}"
    );
    assert_ne!(git(path, &["rev-parse", "HEAD"]).await, before_abort);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "");
    assert!(rebase_state.is_dir());
}

#[gpui::test]
async fn recorded_rebase_and_drop_stopped_by_untracked_file(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let selected = git(path, &["rev-parse", "HEAD"])
        .await
        .parse()
        .expect("tip");
    git(path, &["switch", "-c", "other", "HEAD^"]).await;
    git(path, &["commit", "--allow-empty", "-m", "other"]).await;
    git(path, &["switch", "main"]).await;
    let file = path.join("u");
    std::fs::write(&file, "tracked").expect("write");
    git(path, &["add", "u"]).await;
    git(path, &["commit", "-m", "add u"]).await;
    git(path, &["rm", "u"]).await;
    git(path, &["commit", "-m", "remove u"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    for operation in [
        RecordedOperation::Rebase("refs/heads/other".into()),
        RecordedOperation::DropCommit(selected),
    ] {
        for abort in [true, false] {
            std::fs::write(&file, "untracked").expect("obstruct replay");
            let stopped = record(&repository, operation.clone(), cx).await;
            assert_eq!(stopped.outcome, OperationOutcome::Stopped);
            assert_eq!(git(path, &["branch", "--show-current"]).await, "");
            std::fs::remove_file(&file).expect("unblock replay");
            if abort {
                repository
                    .update(cx, |repo, cx| repo.abort_operation(cx))
                    .await
                    .expect("job")
                    .expect("abort");
                stopped.undo.await.expect_err("no toast after abort");
                undo(&repository, cx)
                    .await
                    .expect_err("abort needs no undo");
            } else {
                repository
                    .update(cx, |repo, cx| repo.continue_operation(cx))
                    .await
                    .expect("job")
                    .expect("continue");
                assert_ne!(git(path, &["rev-parse", "HEAD"]).await, original);
                let id = stopped.undo.await.expect("original toast is ready");
                repository
                    .update(cx, |repo, cx| repo.undo(Some(id), cx))
                    .await
                    .expect("job")
                    .expect("undo continued rewrite");
            }
            assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
            assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
        }
    }
}

#[gpui::test]
async fn undo_rebase_after_a_conflict_restores_the_original_branch(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["switch", "-c", "other", "HEAD^"]).await;
    std::fs::write(path.join("tracked"), "conflict").expect("diverge");
    git(path, &["commit", "-am", "other"]).await;
    git(path, &["switch", "main"]).await;
    let stopped = record(
        &repository,
        RecordedOperation::Rebase("refs/heads/other".into()),
        cx,
    )
    .await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    repository
        .update(cx, |repo, cx| repo.skip_operation(cx))
        .await
        .expect("job")
        .expect("skip");
    stopped.undo.await.expect("ready");
    undo(&repository, cx).await.expect("undo");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

#[gpui::test]
async fn drop_replays_later_commits_and_undo_restores_the_original_tip(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let selected = git(path, &["rev-parse", "HEAD"])
        .await
        .parse()
        .expect("tip");
    std::fs::write(path.join("later"), "keep").expect("later change");
    git(path, &["add", "later"]).await;
    git(path, &["commit", "-m", "later"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let dropped = record(&repository, RecordedOperation::DropCommit(selected), cx).await;
    assert_eq!(dropped.outcome, OperationOutcome::Completed);
    dropped.undo.await.expect("ready");
    assert_eq!(git(path, &["log", "--format=%s"]).await, "later\nbase");
    assert_eq!(git(path, &["show", "HEAD:later"]).await, "keep");
    assert_eq!(git(path, &["show", "HEAD:tracked"]).await, "base");
    undo(&repository, cx).await.expect("undo drop");
    assert_eq!(git(path, &["rev-parse", "main"]).await, original);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

#[gpui::test]
async fn drop_refuses_root_side_branch_and_merges_without_moving_head(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let root = git(path, &["rev-parse", "HEAD^"]).await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["switch", "-c", "side", &root]).await;
    git(path, &["commit", "--allow-empty", "-m", "side"]).await;
    let side = git(path, &["rev-parse", "side"]).await;
    git(path, &["switch", "main"]).await;
    for selected in [&root, &side, &tip] {
        if selected == &tip {
            git(path, &["merge", "--no-edit", "side"]).await;
        }
        let original = git(path, &["rev-parse", "HEAD"]).await;
        let operation = RecordedOperation::DropCommit(selected.parse().expect("selected"));
        repository
            .update(cx, |repo, cx| repo.run_recorded(operation, cx))
            .await
            .expect("job")
            .expect_err("unsafe drop");
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
        assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
    }
    undo(&repository, cx).await.expect_err("nothing to undo");
}

#[gpui::test]
async fn queued_checkout_cannot_redirect_a_confirmed_hard_reset(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["branch", "other"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let (checkout, reset) = repository.update(cx, |repo, cx| {
        let checkout = repo.change_branch("other".into());
        let reset = repo.run_recorded_on(
            reset("HEAD^", RestoreMode::Hard),
            Some("refs/heads/main".into()),
            Some(original.clone().into()),
            cx,
        );
        (checkout, reset)
    });
    checkout.await.expect("job").expect("checkout");
    reset.await.expect("job").expect_err("wrong branch");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "other");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
}

#[gpui::test]
async fn confirmed_reset_refuses_a_new_commit_on_the_same_branch(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["commit", "--allow-empty", "-m", "concurrent"]).await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    repository
        .update(cx, |repo, cx| {
            repo.run_recorded_on(
                reset("HEAD^", RestoreMode::Hard),
                Some("refs/heads/main".into()),
                Some(original.into()),
                cx,
            )
        })
        .await
        .expect("job")
        .expect_err("tip moved");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
}

#[gpui::test]
async fn hard_undo_checks_head_and_tree_and_retries(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    let base = git(path, &["rev-parse", "HEAD^"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    git(path, &["switch", "-c", "other"]).await;
    undo(&repository, cx)
        .await
        .expect_err("different branch at same SHA");
    git(path, &["switch", "main"]).await;
    git(path, &["update-ref", "refs/heads/main", &tip]).await;
    let error = undo(&repository, cx).await.expect_err("HEAD moved");
    assert!(error.to_string().contains("HEAD moved"));
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["show", ":tracked"]).await, "base");
    git(path, &["reset", "--hard", &base]).await;
    std::fs::write(path.join("tracked"), "dirty").expect("edit");
    undo(&repository, cx).await.expect_err("dirty tree");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(
        std::fs::read_to_string(path.join("tracked")).expect("local edit"),
        "dirty"
    );
    git(path, &["restore", "tracked"]).await;
    undo(&repository, cx).await.expect("retry");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["show", ":tracked"]).await, "tip");
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
    undo(&repository, cx).await.expect_err("already undone");
}

#[gpui::test]
async fn hard_undo_only_refuses_colliding_untracked_files(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    std::fs::write(path.join("added"), "committed").expect("add file");
    git(path, &["add", "added"]).await;
    git(path, &["commit", "-m", "add file"]).await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    let base = git(path, &["rev-parse", "HEAD"]).await;
    let index = git(path, &["write-tree"]).await;
    std::fs::write(path.join("added"), "collision").expect("create collision");
    std::fs::write(path.join("unrelated"), "keep").expect("create unrelated file");
    undo(&repository, cx)
        .await
        .expect_err("untracked collision");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(git(path, &["write-tree"]).await, index);
    assert_eq!(
        std::fs::read_to_string(path.join("added")).expect("collision"),
        "collision"
    );
    std::fs::write(path.join(".gitignore"), "added\n").expect("ignore collision");
    assert_eq!(git(path, &["status", "--porcelain", "-uno"]).await, "");
    let reflog = git(path, &["reflog", "show", "main"]).await;
    let error = undo(&repository, cx).await.expect_err("ignored collision");
    assert_eq!(error.to_string(), "Undo would overwrite added");
    assert_eq!(git(path, &["reflog", "show", "main"]).await, reflog);
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(git(path, &["write-tree"]).await, index);
    assert_eq!(
        std::fs::read_to_string(path.join("added")).expect("ignored file"),
        "collision"
    );
    std::fs::remove_file(path.join(".gitignore")).expect("remove ignore rule");
    std::fs::remove_file(path.join("added")).expect("clear collision");
    undo(&repository, cx)
        .await
        .expect("retry with unrelated untracked file");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "?? unrelated");
    assert_eq!(
        std::fs::read_to_string(path.join("unrelated")).expect("unrelated file"),
        "keep"
    );
}

async fn stage_gitlink(path: &Path, submodule: &str, commit: &str) {
    git(
        path,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            commit,
            submodule,
        ],
    )
    .await;
}

async fn check_ignored_gitlink_collision(
    path: &Path,
    repository: &Entity<Repository>,
    cx: &mut TestAppContext,
) -> (String, String) {
    let base = git(path, &["rev-parse", "HEAD"]).await;
    stage_gitlink(path, "sub", &base).await;
    // Git 2.34 otherwise considers the gitlink-only commit empty.
    git(
        path,
        &[
            "-c",
            "diff.ignoreSubmodules=none",
            "commit",
            "-m",
            "add submodule",
        ],
    )
    .await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    record(repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    std::fs::write(path.join(".gitignore"), "sub\n").expect("ignore sub");
    std::fs::write(path.join("sub"), "local").expect("create ignored file");
    let error = undo(repository, cx)
        .await
        .expect_err("ignored file at gitlink");
    assert_eq!(error.to_string(), "Undo would overwrite sub");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(
        std::fs::read_to_string(path.join("sub")).expect("local file"),
        "local"
    );
    (base, tip)
}

#[gpui::test]
async fn hard_undo_gitlink_ignored_by_gitmodules_protects_ignored_file(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    std::fs::write(
        path.join(".gitmodules"),
        "[submodule \"sub\"]\n\tpath = sub\n\tignore = all\n",
    )
    .expect("ignore submodule");
    git(path, &["add", ".gitmodules"]).await;
    git(path, &["commit", "-m", "ignore submodule"]).await;
    check_ignored_gitlink_collision(path, &repository, cx).await;
}

#[gpui::test]
async fn hard_undo_gitlink_protects_ignored_files_and_accepts_empty_directory(
    cx: &mut TestAppContext,
) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    git(path, &["config", "diff.ignoreSubmodules", "all"]).await;
    let (base, tip) = check_ignored_gitlink_collision(path, &repository, cx).await;
    std::fs::remove_file(path.join("sub")).expect("clear collision");
    std::fs::create_dir(path.join("sub")).expect("empty submodule directory");
    undo(&repository, cx).await.expect("restore gitlink");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["rev-parse", ":sub"]).await, base);
}

#[gpui::test]
async fn mixed_undo_checks_staged_gitlinks_even_when_ignored(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Mixed), cx).await;
    let base = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["config", "diff.ignoreSubmodules", "all"]).await;
    stage_gitlink(path, "sub", &tip).await;
    let error = undo(&repository, cx).await.expect_err("staged gitlink");
    assert!(error.to_string().contains("staged changes"));
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(git(path, &["rev-parse", ":sub"]).await, tip);
}

#[gpui::test]
async fn hard_undo_replaces_a_tracked_directory_only_without_ignored_files(
    cx: &mut TestAppContext,
) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let folder = path.join("folder");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(folder.join("tracked"), "nested").expect("nested file");
    git(path, &["add", "folder"]).await;
    git(path, &["commit", "-m", "directory"]).await;
    git(path, &["rm", "-r", "folder"]).await;
    std::fs::write(&folder, "replacement").expect("replace directory");
    git(path, &["add", "folder"]).await;
    git(path, &["commit", "-m", "file"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    std::fs::write(path.join(".gitignore"), "local\n").expect("ignore local");
    std::fs::write(folder.join("local"), "keep").expect("ignored file");
    let error = undo(&repository, cx).await.expect_err("ignored child");
    assert_eq!(error.to_string(), "Undo would overwrite folder");
    assert_eq!(
        std::fs::read_to_string(folder.join("local")).expect("local file"),
        "keep"
    );
    std::fs::remove_file(folder.join("local")).expect("clear collision");
    undo(&repository, cx).await.expect("restore file");
    assert_eq!(
        std::fs::read_to_string(&folder).expect("file"),
        "replacement"
    );
}

#[gpui::test]
async fn hard_undo_replaces_a_tracked_directory_only_without_nested_gitlinks(
    cx: &mut TestAppContext,
) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let base = git(path, &["rev-parse", "HEAD"]).await;
    let folder = path.join("folder");
    std::fs::create_dir(&folder).expect("create folder");
    std::fs::write(folder.join("tracked"), "nested").expect("nested file");
    git(path, &["add", "folder"]).await;
    stage_gitlink(path, "folder/sub", &base).await;
    git(path, &["commit", "-m", "directory with submodule"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["rm", "-r", "--cached", "folder"]).await;
    std::fs::remove_dir_all(&folder).expect("remove folder");
    std::fs::write(&folder, "replacement").expect("replace directory");
    git(path, &["add", "folder"]).await;
    git(path, &["commit", "-m", "file"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    std::fs::create_dir_all(folder.join("sub")).expect("create submodule directory");
    let local = folder.join("sub/local");
    std::fs::write(&local, "keep").expect("local file");
    let error = undo(&repository, cx).await.expect_err("nested gitlink");
    assert_eq!(error.to_string(), "Undo would overwrite folder");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert_eq!(std::fs::read_to_string(local).expect("local file"), "keep");
}

#[gpui::test]
async fn hard_undo_does_not_write_into_a_populated_submodule(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let base = git(path, &["rev-parse", "HEAD"]).await;
    stage_gitlink(path, "sub", &base).await;
    git(path, &["commit", "-m", "submodule"]).await;
    let original = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["rm", "--cached", "sub"]).await;
    let sub = path.join("sub");
    std::fs::create_dir(&sub).expect("create directory");
    std::fs::write(sub.join("parent"), "parent file").expect("write parent file");
    git(path, &["add", "sub"]).await;
    git(path, &["commit", "-m", "directory"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    git(path, &["clone", "--local", "--no-checkout", ".", "sub"]).await;
    git(&sub, &["checkout", "--detach", &base]).await;
    let error = undo(&repository, cx)
        .await
        .expect_err("populated submodule");
    assert_eq!(error.to_string(), "Undo would overwrite sub");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert!(!sub.join("parent").exists());
    assert_eq!(git(&sub, &["status", "--porcelain"]).await, "");
}

#[cfg(unix)]
#[gpui::test]
async fn hard_undo_protects_an_ignored_symlink_ancestor(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    std::fs::create_dir_all(path.join("folder/nested")).expect("create directory");
    std::fs::write(path.join("folder/nested/file"), "tracked").expect("new file");
    git(path, &["add", "folder"]).await;
    git(path, &["commit", "-m", "nested file"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    std::fs::write(path.join(".gitignore"), "folder\n").expect("ignore link");
    std::fs::create_dir(path.join("dest")).expect("create destination");
    std::os::unix::fs::symlink("dest", path.join("folder")).expect("create link");
    let error = undo(&repository, cx).await.expect_err("ignored symlink");
    assert_eq!(error.to_string(), "Undo would overwrite folder");
    assert_eq!(
        std::fs::read_link(path.join("folder")).expect("link"),
        Path::new("dest")
    );
    assert!(!path.join("dest/nested").exists());
}

#[gpui::test]
async fn soft_and_mixed_undo_preserve_local_changes(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    for mode in [RestoreMode::Soft, RestoreMode::Mixed] {
        record(&repository, reset("HEAD^", mode), cx).await;
        std::fs::write(path.join("tracked"), "staged").expect("change index");
        git(path, &["add", "tracked"]).await;
        std::fs::write(path.join("tracked"), "unstaged").expect("edit");
        if mode == RestoreMode::Mixed {
            undo(&repository, cx).await.expect_err("new staged change");
            assert_eq!(git(path, &["show", ":tracked"]).await, "staged");
            git(path, &["restore", "--staged", "tracked"]).await;
        }
        undo(&repository, cx).await.expect("undo reset");
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
        assert_eq!(
            git(path, &["show", ":tracked"]).await,
            if mode == RestoreMode::Soft {
                "staged"
            } else {
                "tip"
            }
        );
        assert_eq!(
            std::fs::read_to_string(path.join("tracked")).expect("local edit"),
            "unstaged"
        );
        git(path, &["reset", "--hard"]).await;
    }
}

#[gpui::test]
async fn detached_reset_and_checkout_restore_the_original_head(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    record(
        &repository,
        RecordedOperation::CheckoutDetached("HEAD^".into()),
        cx,
    )
    .await;
    record(&repository, reset(&tip, RestoreMode::Hard), cx).await;
    undo(&repository, cx).await.expect("restore detached HEAD");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "");
    assert_eq!(git(path, &["show", "HEAD:tracked"]).await, "base");
    git(path, &["branch", "-f", "main", "HEAD"]).await;
    undo(&repository, cx)
        .await
        .expect_err("original branch moved");
    git(path, &["branch", "-f", "main", &tip]).await;
    git(path, &["worktree", "add", "other", "main"]).await;
    undo(&repository, cx).await.expect_err("branch in use");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "");
    assert_eq!(git(path, &["show", "HEAD:tracked"]).await, "base");
    assert_eq!(git(path, &["status", "--porcelain", "-uno"]).await, "");
    git(path, &["worktree", "remove", "other"]).await;
    undo(&repository, cx).await.expect("reattach main");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "main");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

#[gpui::test]
async fn undo_cherry_pick_and_revert_skips_no_op_merge(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = git(path, &["rev-parse", "HEAD"]).await;
    record(
        &repository,
        RecordedOperation::Revert(vec![original.clone()]),
        cx,
    )
    .await;
    let reverted = git(path, &["rev-parse", "HEAD"]).await;
    assert_eq!(git(path, &["show", "HEAD:tracked"]).await, "base");
    record(
        &repository,
        RecordedOperation::CherryPick(vec![original.clone()]),
        cx,
    )
    .await;
    assert_eq!(git(path, &["show", "HEAD:tracked"]).await, "tip");
    let unchanged = record(&repository, RecordedOperation::Merge("main".into()), cx).await;
    unchanged.undo.await.expect_err("no toast for a no-op");
    undo(&repository, cx).await.expect("undo cherry-pick");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, reverted);
    undo(&repository, cx).await.expect("undo revert");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

async fn topic_picks(path: &Path, files: [&str; 3]) -> RecordedOperation {
    git(path, &["switch", "-c", "topic", "HEAD^"]).await;
    for file in files {
        std::fs::write(path.join(file), "topic").expect("write change");
        git(path, &["add", file]).await;
        git(path, &["commit", "-m", file]).await;
    }
    git(path, &["switch", "main"]).await;
    RecordedOperation::CherryPick(vec!["topic^^".into(), "topic^".into(), "topic".into()])
}

async fn partial_multi_pick(
    path: &Path,
    repository: &Entity<Repository>,
    conflict: bool,
    collision: &str,
    cx: &mut TestAppContext,
) -> String {
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let first = if conflict { "tracked" } else { "first" };
    let picks = topic_picks(path, [first, "second", "third"]).await;
    std::fs::write(path.join(collision), "local").expect("create collision");
    let result = repository
        .update(cx, |repository, cx| repository.run_recorded(picks, cx))
        .await
        .expect("pick job");
    if conflict {
        let stopped = result.expect("conflict");
        assert_eq!(stopped.outcome, OperationOutcome::Stopped);
        std::fs::write(path.join(first), "resolved").expect("resolve");
        git(path, &["add", first]).await;
        repository
            .update(cx, |repository, cx| repository.continue_operation(cx))
            .await
            .expect("continue job")
            .expect_err("second pick failed");
        stopped.undo.await.expect_err("no success toast on error");
    } else {
        result.expect_err("pick failed");
    }
    assert_eq!(
        git(path, &["rev-parse", "HEAD"]).await == original,
        collision == first
    );
    assert!(
        undo(repository, cx)
            .await
            .expect_err("active sequencer")
            .to_string()
            .contains("Continue or abort")
    );
    original
}

#[gpui::test]
async fn undo_partial_multi_pick_after_start_or_continue_fails(cx: &mut TestAppContext) {
    for conflict in [false, true] {
        let (directory, _project, repository) = real_repository(cx).await;
        let path = directory.path();
        let original = partial_multi_pick(path, &repository, conflict, "second", cx).await;
        git(path, &["cherry-pick", "--quit"]).await;
        undo(&repository, cx).await.expect("undo partial pick");
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
        assert_eq!(git(path, &["status", "--porcelain"]).await, "?? second");
        assert_eq!(
            std::fs::read_to_string(path.join("second")).expect("local file"),
            "local"
        );
    }
}

#[gpui::test]
async fn partial_multi_pick_abort_preserves_the_original_tip(cx: &mut TestAppContext) {
    for external in [false, true] {
        let (directory, _project, repository) = real_repository(cx).await;
        let path = directory.path();
        let original = partial_multi_pick(path, &repository, false, "second", cx).await;
        let expected = if external {
            git(path, &["cherry-pick", "--abort"]).await;
            "HEAD moved"
        } else {
            repository
                .update(cx, |repository, cx| repository.abort_operation(cx))
                .await
                .expect("abort job")
                .expect("abort");
            "Nothing to undo"
        };
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
        let error = undo(&repository, cx).await.expect_err("aborted");
        assert!(error.to_string().contains(expected), "{error:#}");
        assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
        assert_eq!(git(path, &["status", "--porcelain"]).await, "?? second");
    }
}

#[gpui::test]
async fn continue_partial_multi_pick_requires_explicit_skip(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = partial_multi_pick(path, &repository, false, "second", cx).await;
    let partial = git(path, &["rev-parse", "HEAD"]).await;
    let error = repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect_err("cannot implicitly skip second pick");
    assert_eq!(
        error.to_string(),
        "Git could not apply the next commit. Abort, or Skip to drop it."
    );
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, partial);
    let outcome = repository
        .update(cx, |repository, cx| repository.skip_operation(cx))
        .await
        .expect("skip job")
        .expect("explicitly skip second pick");
    assert_eq!(outcome, OperationOutcome::Completed);
    assert_ne!(git(path, &["rev-parse", "HEAD"]).await, partial);
    assert_eq!(git(path, &["show", "HEAD:third"]).await, "topic");
    undo(&repository, cx).await.expect("undo entire sequence");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "?? second");
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("only one entry")
            .to_string()
            .contains("Nothing to undo")
    );
}

#[gpui::test]
async fn skip_after_external_reset_keeps_undo(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = git(path, &["rev-parse", "HEAD"]).await;
    let picks = topic_picks(path, ["first", "tracked", "third"]).await;
    let stopped = record(&repository, picks, cx).await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    git(path, &["reset", "--merge"]).await;
    repository
        .update(cx, |repository, cx| repository.skip_operation(cx))
        .await
        .expect("skip job")
        .expect("skip conflicting pick");
    assert_eq!(git(path, &["show", "HEAD:first"]).await, "topic");
    assert_eq!(git(path, &["show", "HEAD:third"]).await, "topic");
    undo(&repository, cx).await.expect("undo both picks");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
}

#[gpui::test]
async fn skip_after_first_pick_failed_is_undoable(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let file = path.join("discarded");
    std::fs::write(&file, "local edits").expect("create untracked file");
    let discard = record(
        &repository,
        RecordedOperation::Discard(DiscardPaths {
            untracked: vec![repo_path("discarded")],
            ..Default::default()
        }),
        cx,
    )
    .await;
    let id = discard
        .undo
        .await
        .expect("record discard without moving HEAD");
    let original = partial_multi_pick(path, &repository, false, "first", cx).await;
    repository
        .update(cx, |repository, cx| repository.skip_operation(cx))
        .await
        .expect("skip job")
        .expect("explicit skip");
    assert_eq!(git(path, &["show", "HEAD:second"]).await, "topic");
    assert_eq!(git(path, &["show", "HEAD:third"]).await, "topic");
    undo(&repository, cx).await.expect("undo picks after skip");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "?? first");
    repository
        .update(cx, |repository, cx| repository.undo(Some(id), cx))
        .await
        .expect("undo job")
        .expect("earlier discard survives the sequencer");
    assert_eq!(std::fs::read(file).expect("restore file"), b"local edits");
}

#[gpui::test]
async fn continue_after_first_pick_failed_preserves_manual_commit(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    partial_multi_pick(path, &repository, false, "first", cx).await;
    git(path, &["add", "first"]).await;
    git(path, &["commit", "-m", "manual resolution"]).await;
    let manual = git(path, &["rev-parse", "HEAD"]).await;
    let outcome = repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect("manual commit");
    assert_eq!(outcome, OperationOutcome::Completed);
    assert_eq!(git(path, &["show", "HEAD:third"]).await, "topic");
    undo(&repository, cx).await.expect("undo remaining picks");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, manual);
    assert_eq!(git(path, &["show", "HEAD:first"]).await, "local");
    undo(&repository, cx).await.expect_err("keep manual commit");
}

#[gpui::test]
async fn failed_continue_after_manual_commit_keeps_partial_undo(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let original = partial_multi_pick(path, &repository, false, "second", cx).await;
    let partial = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["add", "second"]).await;
    git(path, &["commit", "-m", "manual resolution"]).await;
    std::fs::write(path.join("third"), "local").expect("block third pick");
    repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect_err("third pick failed");
    git(path, &["cherry-pick", "--quit"]).await;
    undo(&repository, cx).await.expect_err("keep manual commit");
    git(path, &["reset", "--hard", &partial]).await;
    undo(&repository, cx).await.expect("undo first pick");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, original);
}

#[gpui::test]
async fn quit_after_first_pick_failed_leaves_no_undo(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    partial_multi_pick(path, &repository, false, "first", cx).await;
    git(path, &["cherry-pick", "--quit"]).await;
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("no commits applied")
            .to_string()
            .contains("Nothing to undo")
    );
}

async fn discard_and_undo_unrelated_file(
    path: &Path,
    repository: &Entity<Repository>,
    cx: &mut TestAppContext,
) {
    std::fs::write(path.join("unrelated"), "local").expect("write");
    let discard = record(
        repository,
        RecordedOperation::Discard(DiscardPaths {
            untracked: vec![repo_path("unrelated")],
            ..Default::default()
        }),
        cx,
    )
    .await;
    assert!(!path.join("unrelated").exists());
    let id = discard.undo.await.expect("discard id");
    repository
        .update(cx, |repository, cx| repository.undo(Some(id), cx))
        .await
        .expect("undo job")
        .expect("undo during stopped operation");
    assert_eq!(
        std::fs::read(path.join("unrelated")).expect("restored"),
        b"local"
    );
    std::fs::remove_file(path.join("unrelated")).expect("remove test file");
}

#[gpui::test]
async fn discard_undo_after_failed_pick_with_active_sequencer(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    partial_multi_pick(path, &repository, false, "second", cx).await;
    discard_and_undo_unrelated_file(path, &repository, cx).await;
    git(path, &["cherry-pick", "--abort"]).await;
}

#[gpui::test]
async fn stopped_merge_undo_follows_continue_and_abort(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["switch", "-c", "topic", "HEAD^"]).await;
    std::fs::write(path.join("tracked"), "other").expect("diverge");
    git(path, &["commit", "-am", "other"]).await;
    git(path, &["switch", "main"]).await;
    let merge = || RecordedOperation::Merge("topic".into());
    let stopped = record(&repository, merge(), cx).await;
    assert_eq!(stopped.outcome, OperationOutcome::Stopped);
    undo(&repository, cx).await.expect_err("pending merge");
    let conflicts = git(path, &["ls-files", "-u"]).await;
    discard_and_undo_unrelated_file(path, &repository, cx).await;
    assert_eq!(git(path, &["ls-files", "-u"]).await, conflicts);
    repository
        .update(cx, |repository, cx| repository.abort_operation(cx))
        .await
        .expect("abort job")
        .expect("abort");
    stopped.undo.await.expect_err("no toast after abort");
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("aborted")
            .to_string()
            .contains("Nothing to undo")
    );

    let stopped = record(&repository, merge(), cx).await;
    git(path, &["merge", "--abort"]).await;
    assert!(
        undo(&repository, cx)
            .await
            .expect_err("external abort")
            .to_string()
            .contains("outside Zed")
    );
    stopped
        .undo
        .await
        .expect_err("external finish invalidates entry");

    let stopped = record(&repository, merge(), cx).await;
    git(path, &["merge", "--abort"]).await;
    let error = repository
        .update(cx, |repository, cx| {
            repository.run_recorded(reset("HEAD^", RestoreMode::Hard), cx)
        })
        .await
        .expect("reset job")
        .expect_err("report external abort before starting reset");
    assert!(error.to_string().contains("outside Zed"));
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    stopped.undo.await.expect_err("no stale toast");

    let stopped = record(&repository, merge(), cx).await;
    repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect_err("conflicts remain");
    std::fs::write(path.join("tracked"), "resolution").expect("resolve");
    git(path, &["add", "tracked"]).await;
    repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect("continue");
    let id = stopped.undo.await.expect("original toast is ready");
    assert_ne!(git(path, &["rev-parse", "HEAD"]).await, tip);
    repository
        .update(cx, |repository, cx| repository.undo(Some(id), cx))
        .await
        .expect("undo job")
        .expect("undo merge");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}

#[cfg(unix)]
#[gpui::test]
async fn undo_rolls_back_the_ref_if_a_file_changes_after_precheck(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    record(&repository, reset("HEAD^", RestoreMode::Hard), cx).await;
    let base = git(path, &["rev-parse", "HEAD"]).await;
    git(path, &["branch", "other"]).await;
    let state = repository
        .read_with(cx, |repository, _| repository.repository_state.clone())
        .await
        .expect("repository state");
    let RepositoryState::Local(local) = state else {
        panic!("expected local repository")
    };
    local.backend.set_trusted(true);
    let hook = path.join(".git/hooks/reference-transaction");
    std::fs::create_dir_all(path.join(".git/hooks")).expect("create hook directory");
    git(path, &["config", "core.hooksPath", ".git/hooks"]).await;
    std::fs::write(
        &hook,
        "#!/bin/sh\nif test \"$1\" = committed; then printf concurrent > tracked; fi\n",
    )
    .expect("install hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("enable hook");
    undo(&repository, cx).await.expect_err("concurrent change");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, base);
    assert_eq!(git(path, &["show", ":tracked"]).await, "base");
    assert_eq!(
        std::fs::read_to_string(path.join("tracked")).expect("concurrent edit"),
        "concurrent"
    );
    git(path, &["restore", "tracked"]).await;
    std::fs::write(
        &hook,
        "#!/bin/sh\nif test \"$1\" = committed; then git -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/other; fi\n",
    )
    .expect("switch HEAD after CAS");
    let error = undo(&repository, cx)
        .await
        .expect_err("concurrent checkout");
    assert!(error.to_string().contains("HEAD changed"), "{error:#}");
    assert_eq!(git(path, &["branch", "--show-current"]).await, "other");
    assert_eq!(git(path, &["rev-parse", "main"]).await, base);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
    std::fs::remove_file(hook).expect("remove hook");
    git(path, &["switch", "main"]).await;
    undo(&repository, cx).await.expect("retry after rollback");
    assert_eq!(git(path, &["rev-parse", "HEAD"]).await, tip);
    assert_eq!(git(path, &["status", "--porcelain"]).await, "");
}
