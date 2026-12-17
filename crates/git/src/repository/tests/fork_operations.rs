use super::*;

pub(super) fn setup_repository(cx: &mut TestAppContext) -> (tempfile::TempDir, RealGitRepository) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository directory");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("tracked"), "initial\n").expect("write tracked file");
    git_command(path, ["add", "tracked"]);
    git_command(path, ["commit", "-m", "initial"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    (directory, repository)
}

#[cfg(unix)]
#[gpui::test]
async fn recorded_delete_refuses_a_branch_moved_after_preflight(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (directory, mut repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["branch", "--track", "topic", "main"]);
    let original = git_command_output(path, ["rev-parse", "topic"]);
    git_command(path, ["commit", "--allow-empty", "-m", "new"]);
    let wrapper = path.join("git-wrapper");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
case " $* " in
    *" -d "*) git update-ref refs/heads/topic HEAD || exit 1 ;;
esac
exec git "$@"
"#,
    )
    .expect("write git wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("make executable");
    repository.any_git_binary_path = wrapper;
    Arc::new(repository)
        .delete_branch_recorded(UndoHead {
            reference: "refs/heads/topic".into(),
            oid: original.trim().parse().expect("original tip"),
        })
        .await
        .expect_err("tip moved during deletion");
    assert_eq!(
        git_command_output(path, ["rev-parse", "topic"]),
        git_command_output(path, ["rev-parse", "HEAD"])
    );
    assert_eq!(
        git_command_output(path, ["config", "branch.topic.merge"]).trim(),
        "refs/heads/main"
    );
}

#[gpui::test]
async fn recorded_delete_checks_upstream_and_linked_worktrees(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let repository = Arc::new(repository);
    let path = directory.path();
    git_command(path, ["branch", "base"]);
    git_command(path, ["commit", "--allow-empty", "-m", "new"]);
    git_command(path, ["branch", "topic"]);
    git_command(path, ["branch", "--set-upstream-to=base", "topic"]);
    let original = git_command_output(path, ["rev-parse", "topic"]);
    let delete = || {
        repository.clone().delete_branch_recorded(UndoHead {
            reference: "refs/heads/topic".into(),
            oid: original.trim().parse().expect("tip"),
        })
    };
    delete().await.expect_err("not merged into upstream");
    git_command(path, ["branch", "--unset-upstream", "topic"]);
    git_command(path, ["worktree", "add", "other", "topic"]);
    delete().await.expect_err("checked out elsewhere");
    assert_eq!(git_command_output(path, ["rev-parse", "topic"]), original);

    git_command(path, ["worktree", "remove", "other"]);
    git_command(path, ["init", "--separate-git-dir=store.git"]);
    git_command(path, ["worktree", "add", "other", "topic"]);
    let linked = RealGitRepository::new(
        &path.join("other/.git"),
        None,
        Some("git".into()),
        cx.executor(),
    )
    .expect("open linked worktree");
    Arc::new(linked)
        .delete_branch_recorded(UndoHead {
            reference: "refs/heads/main".into(),
            oid: original.trim().parse().expect("tip"),
        })
        .await
        .expect_err("checked out in the main worktree");
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), original);
}

#[gpui::test]
async fn bounded_reads_reject_truncation(cx: &mut TestAppContext) {
    use crate::repository::fork_operations::{OutputTooLarge, read_file_bounded};

    let (directory, repository) = setup_repository(cx);
    let path = directory.path().join("tracked");
    assert_eq!(
        read_file_bounded(&path, 8).expect("exact limit"),
        "initial\n"
    );
    let error = read_file_bounded(&path, 7).expect_err("over limit");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("7 byte limit"));

    let git = repository.git_binary();
    let command = || git.build_command(&["cat-file", "blob", "HEAD:tracked"]);
    let output = GitBinary::output_bounded(command().kill_on_drop(true), 8, 1)
        .await
        .expect("exact limit");
    assert_eq!(output.stdout, b"initial\n");
    let error = GitBinary::output_bounded(command().kill_on_drop(true), 7, 1)
        .await
        .expect_err("over limit");
    assert_eq!(
        error
            .downcast::<OutputTooLarge>()
            .expect("size error")
            .limit,
        7
    );
}

#[gpui::test]
async fn git_failure_takes_precedence_over_a_closed_stdin(cx: &mut TestAppContext) {
    let (_directory, repository) = setup_repository(cx);
    let mut command = repository
        .git_binary()
        .build_command(&["hash-object", "--bogus"]);
    let output = GitBinary::output_with_input(
        command.kill_on_drop(true),
        Some(&vec![0; 1024 * 1024]),
        1024,
        1024,
    )
    .await
    .expect("Git rejected the command before reading stdin");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("bogus"));
}

#[cfg(unix)]
#[gpui::test]
async fn dropping_an_operation_lets_git_release_its_lock(cx: &mut TestAppContext) {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    let (directory, mut repository) = setup_repository(cx);
    let path = directory.path();
    git_command(
        path,
        ["-c", "alias.make-pipes=!mkfifo events resume", "make-pipes"],
    );
    let wrapper = path.join("git-wrapper");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
: >.git/index.lock
exec 3>events
read -r line <resume
rm .git/index.lock && echo done >&3
"#,
    )
    .expect("write Git wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("make wrapper executable");
    repository.any_git_binary_path = wrapper;
    let git = repository.git_binary_in_worktree().expect("worktree");
    let command = git.build_command(&["merge", "topic"]);
    let mut operation = Box::pin(git.run_operation(command, None));
    assert!(futures::poll!(&mut operation).is_pending());
    let mut events = fs::File::open(path.join("events")).expect("wait for lock");
    let resume = fs::File::create(path.join("resume")).expect("wait for reader");
    assert!(path.join(".git/index.lock").exists());
    drop(operation);
    drop(resume);
    let mut result = String::new();
    events.read_to_string(&mut result).expect("wait for exit");
    assert_eq!(result, "done\n");
    assert!(!path.join(".git/index.lock").exists());
}

#[gpui::test]
async fn operation_priority_is_local_to_the_worktree(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    git_command(
        directory.path(),
        ["worktree", "add", "-b", "topic", "other"],
    );
    let other = RealGitRepository::new(
        &directory.path().join("other/.git"),
        None,
        Some("git".into()),
        cx.executor(),
    )
    .expect("open linked worktree");
    for (marker, operation) in [
        ("REVERT_HEAD", GitOperation::Revert),
        ("CHERRY_PICK_HEAD", GitOperation::CherryPick),
        ("MERGE_HEAD", GitOperation::Merge),
        (crate::REBASE_APPLY_DIR, GitOperation::Rebase),
        (crate::REBASE_MERGE_DIR, GitOperation::Rebase),
    ] {
        let path = other.git_dir.join(marker);
        if operation == GitOperation::Rebase {
            fs::create_dir(&path).expect("create rebase directory");
        } else {
            fs::write(&path, "HEAD").expect("write marker");
        }
        if marker == crate::REBASE_APPLY_DIR {
            fs::write(path.join("applying"), "").expect("mark git am");
            assert_eq!(
                other.operation_in_progress().await.expect("git am"),
                Some(GitOperation::Merge)
            );
            fs::remove_file(path.join("applying")).expect("remove git am marker");
            assert_eq!(
                other.operation_in_progress().await.expect("git am cleanup"),
                Some(GitOperation::Merge)
            );
            fs::write(path.join("rebasing"), "").expect("mark apply rebase");
        }
        assert_eq!(
            other.operation_in_progress().await.expect("operation"),
            Some(operation)
        );
        if operation == GitOperation::Rebase {
            fs::remove_dir_all(path).expect("remove rebase directory");
        }
    }
    assert_eq!(
        repository
            .operation_in_progress()
            .await
            .expect("main worktree"),
        None
    );
}

pub(super) fn operation_environment() -> Arc<HashMap<String, String>> {
    Arc::new(HashMap::from_iter([
        ("GIT_CONFIG_GLOBAL".into(), String::new()),
        ("GIT_CONFIG_SYSTEM".into(), String::new()),
        ("GIT_COMMITTER_NAME".into(), "test".into()),
        ("GIT_COMMITTER_EMAIL".into(), "test@zed.dev".into()),
        ("GIT_AUTHOR_NAME".into(), "test".into()),
        ("GIT_AUTHOR_EMAIL".into(), "test@zed.dev".into()),
        ("GIT_EDITOR".into(), "false".into()),
    ]))
}

fn create_topic(path: &Path) {
    git_command(path, ["checkout", "-b", "topic"]);
    fs::write(path.join("tracked"), "topic\n").expect("write topic");
    git_command(path, ["commit", "-am", "topic change"]);
    git_command(path, ["checkout", "main"]);
}

pub(super) fn diverge(path: &Path) {
    create_topic(path);
    fs::write(path.join("tracked"), "main\n").expect("write main");
    git_command(path, ["commit", "-am", "main change"]);
}

#[gpui::test]
async fn merge_reports_completion_conflicts_and_failures(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    fs::write(path.join("tracked"), "dirty\n").expect("dirty worktree");
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect_err("merge would overwrite unstaged changes");
    repository
        .cherry_pick(vec!["topic".into()], operation_environment())
        .await
        .expect_err("pick would overwrite unstaged changes");
    repository
        .revert(vec!["HEAD".into()], operation_environment())
        .await
        .expect_err("revert would overwrite unstaged changes");
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("worktree"),
        "dirty\n"
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        None
    );
    git_command(path, ["restore", "tracked"]);
    repository
        .merge("missing".into(), operation_environment())
        .await
        .expect_err("missing branch");
    assert_eq!(
        repository
            .merge("topic".into(), operation_environment())
            .await
            .expect("conflicted merge"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::Merge)
    );
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect_err("already merging");
    git_command(path, ["merge", "--abort"]);
    assert_eq!(
        repository
            .operation_in_progress()
            .await
            .expect("after external abort"),
        None
    );
    git_command(path, ["reset", "--hard", "HEAD^"]);
    git_command(path, ["commit", "--allow-empty", "-m", "other change"]);
    assert_eq!(
        repository
            .merge("topic".into(), operation_environment())
            .await
            .expect("merge"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD^2"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
    let error = repository
        .revert(vec!["HEAD".into()], operation_environment())
        .await
        .expect_err("merge requires a mainline");
    assert!(error.to_string().contains("-m"), "{error}");
}

#[gpui::test]
async fn cherry_pick_stops_on_conflicting_and_empty_commits(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    repository
        .cherry_pick(Vec::new(), operation_environment())
        .await
        .expect_err("empty list");
    let pick = || repository.cherry_pick(vec!["topic".into()], operation_environment());
    assert_eq!(pick().await.expect("conflict"), OperationOutcome::Stopped);
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::CherryPick)
    );
    git_command(path, ["cherry-pick", "--abort"]);
    git_command(path, ["reset", "--hard", "HEAD^"]);
    assert_eq!(
        pick().await.expect("apply commit"),
        OperationOutcome::Completed
    );
    assert_eq!(git_command_output(path, ["show", "HEAD:tracked"]), "topic");
    assert_eq!(
        pick().await.expect("already applied"),
        OperationOutcome::Stopped
    );
    assert_eq!(git_command_output(path, ["ls-files", "-u"]), "");
    let error = repository
        .continue_operation(operation_environment())
        .await
        .expect_err("still empty");
    assert!(error.to_string().contains("--allow-empty"), "{error}");
}

#[gpui::test]
async fn continuing_a_pick_distinguishes_a_new_empty_stop(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    git_command(path, ["checkout", "topic"]);
    git_command(path, ["commit", "--allow-empty", "-m", "empty"]);
    git_command(path, ["checkout", "main"]);
    let pick = || {
        repository.cherry_pick(
            vec!["topic^".into(), "topic".into()],
            operation_environment(),
        )
    };
    assert_eq!(pick().await.expect("pick"), OperationOutcome::Stopped);
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("skip to empty pick"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "CHERRY_PICK_HEAD"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
    git_command(path, ["cherry-pick", "--abort"]);
    assert_eq!(pick().await.expect("pick again"), OperationOutcome::Stopped);
    repository
        .resolve_conflict(
            repo_path("tracked"),
            ConflictResolution::Ours,
            operation_environment(),
        )
        .await
        .expect("resolve back to HEAD");
    let error = repository
        .continue_operation(operation_environment())
        .await
        .expect_err("empty resolution");
    assert!(error.to_string().contains("--allow-empty"), "{error}");
    fs::write(path.join("tracked"), "resolved\n").expect("resolve with changes");
    git_command(path, ["add", "tracked"]);
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("next empty pick"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "CHERRY_PICK_HEAD"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
}

#[gpui::test]
async fn revert_reports_conflict_and_reverses_commits_in_order(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    repository
        .revert(Vec::new(), operation_environment())
        .await
        .expect_err("empty list");
    assert_eq!(
        repository
            .revert(vec!["topic".into()], operation_environment())
            .await
            .expect("conflict"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::Revert)
    );
    git_command(path, ["revert", "--abort"]);
    fs::write(path.join("tracked"), "next\n").expect("next version");
    git_command(path, ["commit", "-am", "next"]);
    assert_eq!(
        repository
            .revert(vec!["HEAD".into(), "HEAD^".into()], operation_environment())
            .await
            .expect("undo both"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["show", "HEAD:tracked"]),
        "initial"
    );
}

fn start_edit_rebase(path: &Path) {
    for message in ["first", "second"] {
        fs::write(path.join("tracked"), message).expect("write change");
        git_command(path, ["commit", "-am", message]);
    }
    git_command(
        path,
        [
            "-c",
            "sequence.editor=sed -i.bak -e s/^pick/edit/",
            "rebase",
            "-i",
            "HEAD~2",
        ],
    );
}

#[gpui::test]
async fn continue_refuses_unresolved_conflicts(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    diverge(directory.path());
    for (operation, arguments) in [
        (GitOperation::Rebase, vec!["rebase", "--merge", "topic"]),
        (GitOperation::Rebase, vec!["rebase", "--apply", "topic"]),
        (GitOperation::Merge, vec!["merge", "topic"]),
        (GitOperation::CherryPick, vec!["cherry-pick", "topic"]),
        (GitOperation::Revert, vec!["revert", "topic"]),
    ] {
        let git = repository.git_binary_in_worktree().expect("git");
        git.envs(Arc::unwrap_or_clone(operation_environment()))
            .run(&arguments)
            .await
            .expect_err("conflict");
        assert_eq!(
            repository.operation_in_progress().await.expect("operation"),
            Some(operation)
        );
        let error = repository
            .continue_operation(operation_environment())
            .await
            .expect_err("still conflicted");
        assert!(
            error.to_string().contains("unresolved conflicts"),
            "{error}"
        );
        repository
            .abort_operation(operation_environment())
            .await
            .expect("abort");
    }
}

#[gpui::test]
async fn continue_commits_resolved_merge_without_editor(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect("start merge");
    fs::write(path.join("tracked"), "resolved\n").expect("resolve");
    git_command(path, ["add", "tracked"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        repository.set_trusted(true);
        let hooks = path.join(".git/hooks");
        fs::create_dir_all(&hooks).expect("create hooks directory");
        let hook = hooks.join("pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\necho rejected:$GIT_COMMITTER_EMAIL >&2\nexit 1\n",
        )
        .expect("write hook");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("enable hook");
        let error = repository
            .continue_operation(operation_environment())
            .await
            .expect_err("hook rejected the commit");
        assert!(error.to_string().contains("rejected:test@zed.dev"));
        fs::remove_file(hook).expect("remove hook");
    }
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("finish merge"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["show", "HEAD:tracked"]),
        "resolved"
    );
}

fn conflicting_sequence(path: &Path) -> Vec<String> {
    diverge(path);
    git_command(path, ["checkout", "topic"]);
    fs::write(path.join("tracked"), "next\n").expect("write next change");
    git_command(path, ["commit", "-am", "next"]);
    git_command(path, ["checkout", "main"]);
    vec!["topic^".into(), "topic".into()]
}

#[gpui::test]
async fn manual_commit_leaves_only_the_sequencer(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let commits = conflicting_sequence(path);
    assert_eq!(
        repository
            .cherry_pick(commits.clone(), operation_environment())
            .await
            .expect("first"),
        OperationOutcome::Stopped
    );
    fs::write(path.join("tracked"), "manual\n").expect("resolve");
    git_command(path, ["commit", "-am", "manual resolution"]);
    assert!(repository.git_dir.join("sequencer/todo").is_file());
    assert_eq!(
        repository.operation_in_progress().await.expect("state"),
        Some(GitOperation::CherryPick)
    );
    repository
        .cherry_pick(commits, operation_environment())
        .await
        .expect_err("unfinished sequence");
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("continue after manual commit"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "CHERRY_PICK_HEAD"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
}

#[gpui::test]
async fn detects_revert_from_sequencer_todo(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    fs::write(path.join("other"), "other").expect("add other");
    git_command(path, ["add", "other"]);
    git_command(path, ["commit", "-m", "add other"]);
    git_command(path, ["rm", "tracked"]);
    git_command(path, ["commit", "-m", "delete tracked"]);
    fs::write(path.join("tracked"), "local").expect("create collision");
    let original = git_command_output(path, ["rev-parse", "HEAD"]);
    repository
        .revert(vec!["HEAD".into(), "HEAD^".into()], operation_environment())
        .await
        .expect_err("cannot re-add tracked");
    assert_eq!(
        repository.operation_in_progress().await.expect("state"),
        Some(GitOperation::Revert)
    );
    let error = repository
        .continue_operation(operation_environment())
        .await
        .expect_err("must not silently skip first revert");
    assert_eq!(
        error.to_string(),
        "Git could not apply the next commit. Abort, or Skip to drop it."
    );
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), original);
    repository
        .skip_operation(operation_environment())
        .await
        .expect("explicitly skip first revert");
    assert!(!path.join("other").exists());
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("local file"),
        "local"
    );
}

#[gpui::test]
async fn skip_advances_a_sequence_but_refuses_a_merge(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let commits = conflicting_sequence(path);
    assert_eq!(
        repository
            .cherry_pick(commits, operation_environment())
            .await
            .expect("first"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("second"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "CHERRY_PICK_HEAD"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("finish"),
        OperationOutcome::Completed
    );
    assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect("merge");
    repository
        .skip_operation(operation_environment())
        .await
        .expect_err("merge cannot skip");
    assert_eq!(
        repository
            .operation_in_progress()
            .await
            .expect("still merging"),
        Some(GitOperation::Merge)
    );
}

#[gpui::test]
async fn abort_restores_rebase_edit_and_conflicted_revert(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    start_edit_rebase(path);
    assert_eq!(git_command_output(path, ["ls-files", "-u"]), "");
    assert_eq!(
        repository
            .abort_operation(operation_environment())
            .await
            .expect("abort edit"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "main"
    );
    assert_eq!(git_command_output(path, ["show", "HEAD:tracked"]), "second");
    assert_eq!(
        repository
            .revert(vec!["HEAD^".into()], operation_environment())
            .await
            .expect("conflict"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository
            .abort_operation(operation_environment())
            .await
            .expect("abort revert"),
        OperationOutcome::Completed
    );
    assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
    repository
        .abort_operation(operation_environment())
        .await
        .expect_err("nothing to abort");
}

fn set_gitlink(path: &Path, commit: &str) {
    git_command(
        path,
        [
            "update-index",
            "--add",
            "--cacheinfo",
            crate::commit::GITLINK_MODE,
            commit,
            "modules/example",
        ],
    );
}

#[gpui::test]
async fn conflict_stages_ignore_unmerged_descendants(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["rm", "tracked"]);
    let empty = git_command_output(path, ["write-tree"]);
    fs::create_dir(path.join("tracked")).expect("create conflicting directory");
    for index in 0..6 {
        fs::write(path.join(format!("tracked/{index}")), "child").expect("write child");
    }
    git_command(path, ["add", "tracked"]);
    let theirs = git_command_output(path, ["write-tree"]);
    git_command(path, ["read-tree", "HEAD"]);
    git_command(
        path,
        ["read-tree", "-i", "--reset", &empty, "HEAD", &theirs],
    );
    let stages = repository
        .load_conflict_stages(repo_path("tracked"))
        .await
        .expect("load exact file despite directory conflict");
    assert_eq!(stages.ours.as_deref(), Some(b"initial\n".as_slice()));
    assert!(stages.theirs.is_none());
}

#[gpui::test]
async fn conflict_stages_use_checkout_filters_and_cap_total_bytes(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect("conflict");
    fs::write(
        path.join(".gitattributes"),
        "tracked text eol=crlf filter=marker -merge\n",
    )
    .expect("set filter");
    git_command(
        path,
        ["config", "filter.marker.smudge", "echo ran > marker; cat"],
    );
    let tracked = repo_path("tracked");
    repository.set_trusted(false);
    let raw = repository
        .load_conflict_stages(tracked.clone())
        .await
        .expect("raw stages");
    assert!(!path.join("marker").exists());
    assert_eq!(raw.base.as_deref(), Some(b"initial\n".as_slice()));
    assert_eq!(raw.ours.as_deref(), Some(b"main\n".as_slice()));
    assert_eq!(raw.theirs.as_deref(), Some(b"topic\n".as_slice()));
    repository.set_trusted(true);
    let stages = repository
        .load_conflict_stages_with_limit(tracked.clone(), 22)
        .await
        .expect("exact budget");
    assert!(path.join("marker").is_file());
    assert_eq!(stages.base.as_deref(), Some(b"initial\r\n".as_slice()));
    assert_eq!(stages.ours.as_deref(), Some(b"main\r\n".as_slice()));
    assert_eq!(stages.theirs.as_deref(), Some(b"topic\r\n".as_slice()));
    assert!(!stages.is_binary);
    assert!(stages.uses_binary_merge);
    for limit_bytes in [7, 21] {
        let error = repository
            .load_conflict_stages_with_limit(tracked.clone(), limit_bytes)
            .await
            .expect_err("oversized raw or filtered stage");
        let error = error
            .downcast_ref::<ConflictStagesTooLarge>()
            .expect("size error");
        assert_eq!(error.path, tracked);
        assert_eq!(error.limit_bytes, limit_bytes);
    }
    fs::write(path.join("diagnostic"), vec![b'x'; 1024 * 1024]).expect("large diagnostic");
    git_command(path, ["config", "filter.marker.required", "true"]);
    git_command(
        path,
        [
            "config",
            "filter.marker.smudge",
            "echo filter-rejected >&2; cat diagnostic >&2 && echo done > drained; exit 1",
        ],
    );
    let error = repository
        .load_conflict_stages(tracked)
        .await
        .expect_err("filter failed")
        .to_string();
    assert!(path.join("drained").is_file());
    let start = error.find("filter-rejected").expect("filter diagnostic");
    assert_eq!(error.len() - start, 64 * 1024);
}

#[gpui::test]
async fn conflict_stages_flag_binary_files_and_skip_gitlinks(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    set_gitlink(path, "1111111111111111111111111111111111111111");
    git_command(path, ["commit", "-m", "base"]);
    git_command(path, ["checkout", "-b", "topic"]);
    set_gitlink(path, "2222222222222222222222222222222222222222");
    fs::write(path.join("tracked"), b"\0\0binary\xff").expect("binary change");
    fs::write(path.join("utf16"), b"\xff\xfea\0").expect("UTF-16 LE");
    git_command(path, ["add", "tracked", "utf16"]);
    git_command(path, ["commit", "-m", "topic change"]);
    git_command(path, ["checkout", "main"]);
    set_gitlink(path, "3333333333333333333333333333333333333333");
    fs::write(path.join("tracked"), b"text\n").expect("text change");
    fs::write(path.join("utf16"), b"\xfe\xff\0b").expect("UTF-16 BE");
    git_command(path, ["add", "tracked", "utf16"]);
    git_command(path, ["commit", "-m", "main change"]);
    git_command(path, ["read-tree", "-m", "HEAD^", "HEAD", "topic"]);
    assert_eq!(
        git_command_output(path, ["ls-files", "-u", "--", "modules/example"])
            .lines()
            .count(),
        3
    );
    let link = repository
        .load_conflict_stages(repo_path("modules/example"))
        .await
        .expect("skip gitlinks");
    assert_eq!(link, ConflictStages::default());
    repository
        .resolve_conflict(
            repo_path("modules/example"),
            ConflictResolution::Theirs,
            operation_environment(),
        )
        .await
        .expect_err("cannot resolve a gitlink as a file");
    let text = repository
        .load_conflict_stages(repo_path("utf16"))
        .await
        .expect("load UTF-16");
    assert_eq!(text.theirs.as_deref(), Some(b"\xff\xfea\0".as_slice()));
    assert_eq!(text.ours.as_deref(), Some(b"\xfe\xff\0b".as_slice()));
    assert!(!text.is_binary);
    let stages = repository
        .load_conflict_stages(repo_path("tracked"))
        .await
        .expect("load binary");
    assert!(stages.is_binary);
    assert_eq!(stages.theirs.as_deref(), Some(b"\0\0binary\xff".as_slice()));
}

#[gpui::test]
async fn whole_file_resolution_stages_only_the_literal_path(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    create_topic(path);
    for branch in ["topic", "main"] {
        git_command(path, ["checkout", branch]);
        for name in ["[a]", "a", "-delete"] {
            fs::write(path.join(name), branch).expect("add file");
        }
        if branch == "main" {
            git_command(path, ["rm", "tracked"]);
        }
        git_command(path, ["add", "."]);
        git_command(path, ["commit", "-m", branch]);
    }
    repository
        .merge("topic".into(), operation_environment())
        .await
        .expect("conflict");
    let resolve = |name: &str, resolution| {
        repository.resolve_conflict(repo_path(name), resolution, operation_environment())
    };
    resolve("[a]", ConflictResolution::Ours)
        .await
        .expect("take ours");
    assert_eq!(git_command_output(path, ["show", ":[a]"]), "main");
    resolve("[a]", ConflictResolution::Delete)
        .await
        .expect_err("stale resolution");
    assert_eq!(fs::read_to_string(path.join("[a]")).expect("ours"), "main");
    resolve("a", ConflictResolution::Theirs)
        .await
        .expect("take theirs");
    assert_eq!(git_command_output(path, ["show", ":a"]), "topic");
    resolve("-delete", ConflictResolution::Delete)
        .await
        .expect("delete");
    let stages = repository
        .load_conflict_stages(repo_path("tracked"))
        .await
        .expect("delete/modify");
    assert_eq!(stages.base.as_deref(), Some(b"initial\n".as_slice()));
    assert_eq!(stages.ours, None);
    assert_eq!(stages.theirs.as_deref(), Some(b"topic\n".as_slice()));
    resolve("tracked", ConflictResolution::Ours)
        .await
        .expect("ours was deleted");
    assert!(!path.join("-delete").exists());
    assert!(!path.join("tracked").exists());
    assert_eq!(git_command_output(path, ["ls-files"]), "[a]\na");
    assert_eq!(git_command_output(path, ["ls-files", "-u"]), "");
    assert_eq!(git_command_output(path, ["diff", "--name-only"]), "");
}

#[gpui::test]
async fn hard_reset_moves_branch_and_discards_staged_and_unstaged_changes(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let initial = git_command_output(path, ["rev-parse", "HEAD"]);
    let file = path.join("tracked");
    fs::write(&file, "second\n").expect("change tracked file");
    git_command(path, ["commit", "-am", "second"]);
    fs::write(&file, "staged\n").expect("write staged version");
    git_command(path, ["add", "tracked"]);
    fs::write(&file, "unstaged\n").expect("write unstaged version");

    repository
        .hard_reset(initial.clone(), Arc::default())
        .await
        .expect("reset to initial commit");

    assert_eq!(
        git_command_output(path, ["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), initial);
    assert_eq!(
        fs::read_to_string(file).expect("read tracked file"),
        "initial\n"
    );
    assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
}

#[gpui::test]
async fn checkout_detached_leaves_both_branches_in_place(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let initial = git_command_output(path, ["rev-parse", "HEAD"]);
    git_command(path, ["branch", "target"]);
    fs::write(path.join("tracked"), "second\n").expect("change tracked file");
    git_command(path, ["commit", "-am", "second"]);
    let second = git_command_output(path, ["rev-parse", "HEAD"]);

    repository
        .checkout_detached("target".into(), Arc::default())
        .await
        .expect("detach at target");

    assert_eq!(git_command_output(path, ["branch", "--show-current"]), "");
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), initial);
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), second);
    assert_eq!(git_command_output(path, ["rev-parse", "target"]), initial);
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("read tracked file"),
        "initial\n"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn detached_checkout_passes_project_environment_to_hooks(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (directory, repository) = setup_repository(cx);
    repository.set_trusted(true);
    let hooks = directory.path().join(".git/hooks");
    fs::create_dir_all(&hooks).expect("create hooks directory");
    let hook = hooks.join("post-checkout");
    fs::write(
        &hook,
        "#!/bin/sh\nprintf %s \"$PROJECT_CHECKOUT_VALUE\" > hook-result\n",
    )
    .expect("write hook");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("make hook executable");

    let mut environment = HashMap::default();
    environment.insert("PROJECT_CHECKOUT_VALUE".into(), "project value".into());
    repository
        .checkout_detached("HEAD".into(), Arc::new(environment))
        .await
        .expect("detach at HEAD");
    assert_eq!(
        fs::read_to_string(directory.path().join("hook-result")).expect("hook output"),
        "project value"
    );
}

#[gpui::test]
async fn range_diff_compares_branch_tips_instead_of_the_merge_base(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["branch", "feature"]);
    fs::write(path.join("deleted"), "only on main\n").expect("write deleted file");
    fs::write(path.join("tracked"), "main\n").expect("write base version");
    git_command(path, ["add", "."]);
    git_command(path, ["commit", "-m", "main tip"]);
    let base = git_command_output(path, ["rev-parse", "HEAD"]);

    git_command(path, ["checkout", "feature"]);
    fs::create_dir(path.join("nested")).expect("create subdirectory");
    fs::write(path.join("nested/added"), b"binary\0bytes").expect("write binary file");
    git_command(path, ["add", "."]);
    git_command(path, ["commit", "-m", "add file"]);
    fs::write(path.join("tracked"), "feature\n").expect("write head version");
    git_command(path, ["commit", "-am", "feature tip"]);
    let head = git_command_output(path, ["rev-parse", "HEAD"]);
    fs::write(path.join("tracked"), "uncommitted\n").expect("dirty worktree");

    let expected = git_command_output(
        path,
        ["diff", "--no-renames", "--name-status", &base, &head, "--"],
    );
    let diff = repository
        .load_range_diff(base, head)
        .await
        .expect("compare tips");
    assert!(!diff.is_shallow_boundary);
    let statuses = diff
        .files
        .iter()
        .map(|file| {
            let code = match file.status() {
                CommitFileStatus::Added => 'A',
                CommitFileStatus::Deleted => 'D',
                CommitFileStatus::Modified => 'M',
            };
            format!("{code}\t{}", file.path.as_unix_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(statuses.join("\n"), expected);
    let [deleted, added, modified] = diff.files.as_slice() else {
        panic!("unexpected changes: {:?}", diff.files);
    };
    assert_eq!(
        deleted.old_content.as_deref(),
        Some(b"only on main\n".as_slice())
    );
    assert_eq!(deleted.new_content, None);
    assert!(added.is_binary);
    assert_eq!(added.old_content, None);
    assert_eq!(
        added.new_content.as_deref(),
        Some(b"binary\0bytes".as_slice())
    );
    assert!(!modified.is_binary);
    assert_eq!(modified.old_content.as_deref(), Some(b"main\n".as_slice()));
    assert_eq!(
        modified.new_content.as_deref(),
        Some(b"feature\n".as_slice())
    );
}

#[gpui::test]
async fn range_diff_splits_renames_and_includes_mode_and_gitlink_changes(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    fs::write(path.join("before"), "moved\n").expect("write file to rename");
    git_command(path, ["add", "before"]);
    set_gitlink(path, "1111111111111111111111111111111111111111");
    git_command(path, ["commit", "-m", "base"]);
    git_command(path, ["mv", "before", "after"]);
    git_command(path, ["update-index", "--chmod=+x", "tracked"]);
    set_gitlink(path, "2222222222222222222222222222222222222222");
    git_command(path, ["commit", "-m", "head"]);

    let diff = repository
        .load_range_diff("HEAD^".into(), "HEAD".into())
        .await
        .expect("compare trees");
    let [added, deleted, gitlink, executable] = diff.files.as_slice() else {
        panic!("unexpected changes: {:?}", diff.files);
    };
    assert_eq!(added.path, repo_path("after"));
    assert_eq!(added.old_content, None);
    assert_eq!(added.new_content.as_deref(), Some(b"moved\n".as_slice()));
    assert_eq!(deleted.path, repo_path("before"));
    assert_eq!(deleted.old_content, added.new_content);
    assert_eq!(deleted.new_content, None);
    assert_eq!(gitlink.path, repo_path("modules/example"));
    assert_eq!(
        gitlink.old_content.as_deref(),
        Some(b"Subproject commit 1111111111111111111111111111111111111111\n".as_slice())
    );
    assert_eq!(
        gitlink.new_content.as_deref(),
        Some(b"Subproject commit 2222222222222222222222222222222222222222\n".as_slice())
    );
    assert_eq!(executable.path, repo_path("tracked"));
    assert_eq!(executable.status(), CommitFileStatus::Modified);
    assert_eq!(
        executable.old_content.as_deref(),
        Some(b"initial\n".as_slice())
    );
    assert_eq!(executable.new_content, executable.old_content);
}

#[gpui::test]
async fn range_budget_counts_both_sides_across_files(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    fs::write(path.join("added"), b"a\0b").expect("add binary file");
    fs::write(path.join("tracked"), "new\n").expect("change tracked file");
    git_command(path, ["add", "."]);
    git_command(path, ["commit", "-m", "second"]);

    // 3 binary bytes, 4 new bytes and 8 old bytes ("initial\n").
    let error = repository
        .load_range_diff_with_limit("HEAD^".into(), "HEAD".into(), 14)
        .await
        .expect_err("one byte over budget");
    let error = error
        .downcast_ref::<RangeDiffTooLarge>()
        .expect("typed size error");
    assert_eq!(error.total_bytes, 15);
    assert_eq!(error.limit_bytes, 14);

    let range = repository
        .load_range_diff_with_limit("HEAD^".into(), "HEAD".into(), 15)
        .await
        .expect("exactly at budget");
    assert_eq!(range.files.len(), 2);
}

#[gpui::test]
async fn range_diff_matches_load_commit(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    fs::write(path.join("deleted"), "gone\n").expect("write deleted file");
    fs::write(path.join("link"), "regular file\n").expect("write regular file");
    git_command(path, ["add", "."]);
    set_gitlink(path, &git_command_output(path, ["rev-parse", "HEAD"]));
    git_command(path, ["commit", "-m", "base"]);
    let base = git_command_output(path, ["rev-parse", "HEAD"]);
    let target = git_command_output(path, ["rev-parse", "HEAD:tracked"]);

    fs::write(path.join("tracked"), "edited\n").expect("edit tracked file");
    fs::write(path.join("binary"), b"data\0bytes").expect("write binary file");
    fs::write(path.join("latin1"), b"Z\xfcrich\n").expect("write non-UTF-8 file");
    git_command(path, ["rm", "deleted"]);
    git_command(path, ["add", "."]);
    git_command(
        path,
        ["update-index", "--cacheinfo", "120000", &target, "link"],
    );
    set_gitlink(path, &base);
    git_command(path, ["commit", "-m", "mixed changes"]);

    let range = repository
        .load_range_diff("HEAD~1".into(), "HEAD".into())
        .await
        .expect("read range");
    let commit = repository
        .load_commit("HEAD".into(), false, cx.to_async())
        .await
        .expect("read single commit");
    assert_eq!(commit.files.len(), 6);
    assert_eq!(range.files.len(), commit.files.len());
    assert_eq!(range.is_shallow_boundary, commit.is_shallow_boundary);
    for (actual, expected) in range.files.iter().zip(&commit.files) {
        assert_eq!(actual.path, expected.path);
        assert_eq!(actual.old_content, expected.old_content);
        assert_eq!(actual.new_content, expected.new_content);
        assert_eq!(actual.is_binary, expected.is_binary);
    }
}

#[cfg(unix)]
#[gpui::test]
async fn range_diff_only_starts_cat_file_for_blobs_and_checks_its_exit(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (directory, mut repository) = setup_repository(cx);
    let path = directory.path();
    let base = git_command_output(path, ["rev-parse", "HEAD"]);
    set_gitlink(path, &base);
    git_command(path, ["commit", "-m", "gitlink only"]);
    let wrapper = path.join("git-wrapper");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = cat-file ]; then
        echo started >> cat-file-log
        if [ -f truncate ]; then
            read -r oid
            printf '8\nshort'
            exit 0
        fi
        git "$@" || exit $?
        exit 42
    fi
done
exec git "$@"
"#,
    )
    .expect("write git wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("make wrapper executable");
    repository.any_git_binary_path = wrapper;

    for (base, count) in [("HEAD", 0), ("HEAD~1", 1)] {
        let range = repository
            .load_range_diff(base.into(), "HEAD".into())
            .await
            .expect("read without cat-file");
        assert_eq!(range.files.len(), count);
    }
    let log = path.join("cat-file-log");
    assert!(!log.exists());
    fs::write(path.join("tracked"), "changed\n").expect("edit tracked file");
    git_command(path, ["commit", "-m", "edit", "--", "tracked"]);
    let error = repository
        .load_range_diff("HEAD~1".into(), "HEAD".into())
        .await
        .expect_err("cat-file failed after returning both blobs");
    assert!(error.to_string().contains("42"));
    assert_eq!(fs::read_to_string(log).expect("cat-file log"), "started\n");

    fs::write(path.join("truncate"), "").expect("request truncated output");
    let error = repository
        .load_range_diff("HEAD~1".into(), "HEAD".into())
        .await
        .expect_err("unexpected EOF during a blob");
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .expect("read error")
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

#[gpui::test]
async fn rejects_option_like_revisions(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let option = "--output=x";
    for error in [
        repository
            .merge(option.into(), Arc::default())
            .await
            .expect_err("merge revision"),
        repository
            .cherry_pick(vec!["HEAD".into(), option.into()], Arc::default())
            .await
            .expect_err("cherry-pick revision"),
        repository
            .revert(vec!["HEAD".into(), option.into()], Arc::default())
            .await
            .expect_err("revert revision"),
        repository
            .hard_reset(option.into(), Arc::default())
            .await
            .expect_err("reset revision"),
        repository
            .checkout_detached(option.into(), Arc::default())
            .await
            .expect_err("checkout revision"),
        repository
            .load_range_diff(option.into(), "HEAD".into())
            .await
            .expect_err("base revision"),
        repository
            .load_range_diff("HEAD".into(), option.into())
            .await
            .expect_err("head revision"),
    ] {
        assert!(
            error
                .to_string()
                .contains("revisions cannot start with '-'")
        );
    }
    assert!(!directory.path().join("x").exists());
}
