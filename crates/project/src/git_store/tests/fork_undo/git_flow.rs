use super::*;
use crate::git_store::fork_undo::PartialFlowError;
use git::repository::{
    FlowKind::*,
    FlowOperation::{self, Finish, Start},
};

async fn configure(path: &Path) {
    git(path, &["branch", "next", "HEAD^"]).await;
    for (key, value) in [
        ("gitflow.branch.master", "main"),
        ("gitflow.branch.develop", "next"),
        ("gitflow.prefix.release", "ship-"),
        ("gitflow.prefix.versiontag", "v"),
        ("tag.gpgsign", "false"),
    ] {
        git(path, &["config", key, value]).await;
    }
}

async fn run(
    repository: &Entity<Repository>,
    operation: FlowOperation,
    cx: &mut TestAppContext,
) -> Result<RecordedOutcome> {
    repository
        .update(cx, |repository, cx| {
            repository.run_recorded(RecordedOperation::Flow(operation), cx)
        })
        .await?
}

#[gpui::test]
async fn finish_with_unpushed_upstream_commits_deletes_the_topic(cx: &mut TestAppContext) {
    let (origin, _origin_project, _origin_repository) = real_repository(cx).await;
    let directory = tempfile::tempdir().expect("clone directory");
    let path = directory.path();
    git(
        path,
        &["clone", origin.path().to_str().expect("origin path"), "."],
    )
    .await;
    git(path, &["config", "user.name", "test"]).await;
    git(path, &["config", "user.email", "test@zed.dev"]).await;
    git(path, &["config", "commit.gpgsign", "false"]).await;
    configure(path).await;
    git(path, &["switch", "-c", "feature/1", "next"]).await;
    git(path, &["push", "-u", "origin", "feature/1"]).await;
    let description = "First line\nSecond line";
    git(
        path,
        &["config", "branch.feature/1.description", description],
    )
    .await;
    git(path, &["config", "branch.feature/1.pushRemote", "origin"]).await;
    git(
        path,
        &[
            "config",
            "--add",
            "branch.feature/1.merge",
            "refs/heads/other",
        ],
    )
    .await;
    git(path, &["commit", "--allow-empty", "-m", "local"]).await;
    let local = git(path, &["rev-parse", "HEAD"]).await;
    let before = git(path, &["show-ref"]).await;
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
        project.active_repository(cx).expect("clone")
    });

    run(&repository, Finish(Feature), cx)
        .await
        .expect("finish tracked feature");
    assert!(
        git(path, &["branch", "--list", "feature/1"])
            .await
            .is_empty()
    );
    assert_eq!(git(path, &["rev-parse", "next^2"]).await, local);
    assert!(
        !git(path, &["config", "--local", "--list"])
            .await
            .contains("branch.feature/1.")
    );
    undo(&repository, cx).await.expect("undo finish");
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(
        git(path, &["config", "branch.feature/1.description"]).await,
        description
    );
    assert_eq!(
        git(path, &["config", "branch.feature/1.pushRemote"]).await,
        "origin"
    );
    assert_eq!(
        git(path, &["config", "branch.feature/1.remote"]).await,
        "origin"
    );
    assert_eq!(
        git(path, &["config", "--get-all", "branch.feature/1.merge"]).await,
        "refs/heads/feature/1\nrefs/heads/other"
    );
}

#[gpui::test]
async fn undo_restores_only_the_exact_topic_configuration(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "feature/A+1.2-x", "next"]).await;
    let topic = "branch.feature/A+1.2-x.description";
    let sibling = "branch.feature/A+1.2-x.other.description";
    git(path, &["config", topic, "original"]).await;
    git(path, &["config", sibling, "unrelated"]).await;
    let config = path.join(".git/config");
    let contents = std::fs::read_to_string(&config).expect("read config");
    std::fs::write(
        &config,
        format!("{contents}\n[branch \"feature/A+1.2-x\"]\n\trebase\n"),
    )
    .expect("set a valueless boolean");
    run(&repository, Finish(Feature), cx).await.expect("finish");
    let finished = git(path, &["show-ref"]).await;
    let checkouts = git(path, &["reflog", "show", "--format=%gs", "HEAD"]).await;
    git(path, &["config", topic, "new edit"]).await;
    undo(&repository, cx)
        .await
        .expect_err("preserve newer configuration");
    assert_eq!(
        git(path, &["reflog", "show", "--format=%gs", "HEAD"]).await,
        checkouts
    );
    assert!(
        git(path, &["branch", "--list", "feature/A+1.2-x"])
            .await
            .is_empty()
    );
    assert_eq!(git(path, &["show-ref"]).await, finished);
    assert_eq!(git(path, &["config", topic]).await, "new edit");
    git(path, &["config", "--unset", topic]).await;
    undo(&repository, cx).await.expect("retry undo");
    assert_eq!(git(path, &["config", "--get-all", topic]).await, "original");
    assert_eq!(
        git(path, &["config", "--get-all", sibling]).await,
        "unrelated"
    );
    assert_eq!(
        git(path, &["config", "--bool", "branch.feature/A+1.2-x.rebase"]).await,
        "true"
    );
}

#[cfg(unix)]
async fn install_hook(
    path: &Path,
    repository: &Entity<Repository>,
    name: &str,
    body: &str,
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::PermissionsExt as _;

    let state = repository
        .read_with(cx, |repository, _| repository.repository_state.clone())
        .await
        .expect("repository state");
    let RepositoryState::Local(local) = state else {
        panic!("expected local repository")
    };
    local.backend.set_trusted(true);
    let hooks = path.join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("create hook directory");
    git(path, &["config", "core.hooksPath", ".git/hooks"]).await;
    let hook = hooks.join(name);
    std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).expect("install hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("enable hook");
}

#[cfg(unix)]
#[gpui::test]
async fn undo_retries_when_config_locks_after_the_first_restored_key(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "feature/topic", "next"]).await;
    git(path, &["commit", "--allow-empty", "-m", "topic"]).await;
    let key = "branch.feature/topic.description";
    git(path, &["config", key, "original"]).await;
    let before = git(path, &["show-ref"]).await;
    run(&repository, Finish(Feature), cx).await.expect("finish");
    install_hook(
        path,
        &repository,
        "reference-transaction",
        r#"
        if test "$1" = prepared && grep -q ' refs/heads/next$' &&
            test "$(git config --local branch.feature/topic.description)" = original; then
            touch .git/config.lock
            exit 1
        fi"#,
        cx,
    )
    .await;
    let error = undo(&repository, cx).await.expect_err("config locked");
    assert!(
        format!("{error:#}").contains("git config --local --remove-section branch.feature/topic"),
        "{error:#}"
    );
    assert_eq!(git(path, &["branch", "--show-current"]).await, "next");
    assert_eq!(git(path, &["config", key]).await, "original");
    std::fs::remove_file(path.join(".git/config.lock")).expect("release config");
    std::fs::remove_file(path.join(".git/hooks/reference-transaction")).expect("remove hook");
    undo(&repository, cx).await.expect("retry undo");
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(git(path, &["config", "--get-all", key]).await, "original");
}

#[gpui::test]
async fn finish_commits_even_when_the_target_defaults_to_no_commit(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["config", "branch.next.mergeOptions", "--no-commit"]).await;
    git(path, &["switch", "-c", "feature/topic", "next"]).await;
    git(path, &["commit", "--allow-empty", "-m", "topic"]).await;
    let tip = git(path, &["rev-parse", "HEAD"]).await;
    run(&repository, Finish(Feature), cx).await.expect("finish");
    assert_eq!(git(path, &["rev-parse", "next^2"]).await, tip);
    assert!(!path.join(".git/MERGE_HEAD").exists());
}

#[cfg(unix)]
#[gpui::test]
async fn finish_preserves_a_topic_moved_during_merge(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "feature/1", "next"]).await;
    git(path, &["commit", "--allow-empty", "-m", "feature"]).await;
    git(path, &["config", "branch.feature/1.description", "keep"]).await;
    install_hook(
        path,
        &repository,
        "post-merge",
        "git update-ref refs/heads/feature/1 HEAD",
        cx,
    )
    .await;
    let error = run(&repository, Finish(Feature), cx)
        .await
        .expect_err("topic moved");
    assert!(error.to_string().contains("feature/1"), "{error:#}");
    assert_eq!(
        git(path, &["rev-parse", "feature/1"]).await,
        git(path, &["rev-parse", "next"]).await
    );
    assert_eq!(
        git(path, &["config", "branch.feature/1.description"]).await,
        "keep"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn undo_recovers_from_a_failing_post_checkout_hook(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "ship-1", "next"]).await;
    git(path, &["commit", "--allow-empty", "-m", "release"]).await;
    let before = git(path, &["show-ref"]).await;
    run(&repository, Finish(Release), cx).await.expect("finish");
    let finished = git(path, &["show-ref"]).await;
    install_hook(path, &repository, "post-checkout", "exit 2", cx).await;
    undo(&repository, cx).await.expect_err("hook failed");
    assert_eq!(git(path, &["show-ref"]).await, finished);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "next");
    install_hook(
        path,
        &repository,
        "post-checkout",
        "if test \"$(git branch --show-current)\" = next; then touch .git/refs/heads/ship-1.lock; fi\nexit 2",
        cx,
    ).await;
    let error = undo(&repository, cx)
        .await
        .expect_err("cannot clean up recreated branch");
    assert!(
        format!("{error:#}").contains("git branch -D ship-1"),
        "{error:#}"
    );
    std::fs::remove_file(path.join(".git/refs/heads/ship-1.lock")).expect("unlock topic");
    git(path, &["branch", "-D", "ship-1"]).await;
    std::fs::remove_file(path.join(".git/hooks/post-checkout")).expect("remove hook");
    undo(&repository, cx).await.expect("retry undo");
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "ship-1");
}

#[gpui::test]
async fn start_finish_and_undo_use_live_config_and_both_original_tips(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    let production = git(path, &["rev-parse", "main"]).await;
    let development = git(path, &["rev-parse", "next"]).await;
    let initial = git(path, &["show-ref"]).await;
    for (kind, branch, base) in [
        (Feature, "feature/1", &development),
        (Release, "ship-1", &development),
        (Hotfix, "hotfix/1", &production),
    ] {
        run(&repository, Start(kind, "1".into()), cx)
            .await
            .expect("start");
        assert_eq!(git(path, &["branch", "--show-current"]).await, branch);
        assert_eq!(&git(path, &["rev-parse", "HEAD"]).await, base);
        undo(&repository, cx).await.expect("undo start");
        assert_eq!(git(path, &["show-ref"]).await, initial);
        assert_eq!(git(path, &["branch", "--show-current"]).await, "main");

        run(&repository, Start(kind, "1".into()), cx)
            .await
            .expect("restart");
        git(path, &["commit", "--allow-empty", "-m", "work"]).await;
        let source = git(path, &["rev-parse", "HEAD"]).await;
        let before = git(path, &["show-ref"]).await;
        let finished = run(&repository, Finish(kind), cx).await.expect("finish");
        let id = finished.undo.await.expect("undo ID");
        assert_eq!(git(path, &["branch", "--show-current"]).await, "next");
        assert!(git(path, &["branch", "--list", branch]).await.is_empty());
        assert_eq!(git(path, &["rev-parse", "next^1"]).await, development);
        assert_eq!(git(path, &["rev-parse", "next^2"]).await, source);
        if kind == Feature {
            assert_eq!(git(path, &["rev-parse", "main"]).await, production);
            assert!(git(path, &["tag"]).await.is_empty());
        } else {
            assert_eq!(git(path, &["rev-parse", "main^1"]).await, production);
            assert_eq!(git(path, &["rev-parse", "main^2"]).await, source);
            assert_eq!(git(path, &["cat-file", "-t", "v1"]).await, "tag");
            assert_eq!(
                git(path, &["rev-parse", "v1^{}"]).await,
                git(path, &["rev-parse", "main"]).await
            );
        }
        repository
            .update(cx, |repository, cx| repository.undo(Some(id), cx))
            .await
            .expect("undo job")
            .expect("undo finish");
        assert_eq!(git(path, &["show-ref"]).await, before);
        assert_eq!(git(path, &["branch", "--show-current"]).await, branch);
        git(path, &["switch", "main"]).await;
        git(path, &["branch", "-D", branch]).await;
    }
}

#[gpui::test]
async fn failed_tag_and_delete_stop_at_that_step_and_leave_one_undo(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "ship-1", "next"]).await;
    git(path, &["commit", "--allow-empty", "-m", "release"]).await;
    let before = git(path, &["show-ref"]).await;
    let development = git(path, &["rev-parse", "next"]).await;
    let production = git(path, &["rev-parse", "main"]).await;
    for (file, step, current) in [
        ("refs/tags/v1", "create tag", "main"),
        ("refs/heads/ship-1", "delete branch", "next"),
        ("config", "remove configuration", "next"),
    ] {
        // A lock makes Git reject the write without hiding the file during preflight.
        let lock = path.join(format!(".git/{file}.lock"));
        std::fs::write(&lock, "").expect("lock file");
        let error = run(&repository, Finish(Release), cx)
            .await
            .expect_err("locked file");
        std::fs::remove_file(lock).expect("unlock file");
        assert!(error.to_string().contains(step), "{error:#}");
        assert!(format!("{error:#}").contains("lock"), "{error:#}");
        let id = error
            .downcast_ref::<PartialFlowError>()
            .expect("undo for partial finish")
            .id;
        assert_eq!(git(path, &["branch", "--show-current"]).await, current);
        assert_ne!(git(path, &["rev-parse", "main"]).await, production);
        let branch = git(path, &["branch", "--list", "ship-1"]).await;
        assert_eq!(branch, if file == "config" { "" } else { "ship-1" });
        if current == "main" {
            assert!(git(path, &["tag"]).await.is_empty());
            assert_eq!(git(path, &["rev-parse", "next"]).await, development);
        } else {
            assert_eq!(git(path, &["tag"]).await, "v1");
            assert_ne!(git(path, &["rev-parse", "next"]).await, development);
        }
        repository
            .update(cx, |repository, cx| repository.undo(Some(id), cx))
            .await
            .expect("undo job")
            .expect("undo partial finish");
        assert_eq!(git(path, &["show-ref"]).await, before);
        assert_eq!(git(path, &["branch", "--show-current"]).await, "ship-1");
        undo(&repository, cx).await.expect_err("no more entries");
    }
}

#[gpui::test]
async fn undo_rejects_changed_refs_and_rolls_back_a_failed_transaction(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "-c", "ship-1"]).await;
    git(
        path,
        &["config", "branch.ship-1.description", "version one"],
    )
    .await;
    git(path, &["commit", "--allow-empty", "-m", "release"]).await;
    let before = git(path, &["show-ref"]).await;
    run(&repository, Finish(Release), cx).await.expect("finish");
    let finished = git(path, &["show-ref"]).await;
    let tag = git(path, &["rev-parse", "v1"]).await;
    git(path, &["tag", "-f", "v1", "main"]).await;
    undo(&repository, cx)
        .await
        .expect_err("same commit but different tag object");
    assert_eq!(git(path, &["cat-file", "-t", "v1"]).await, "commit");
    git(path, &["update-ref", "refs/tags/v1", &tag]).await;
    let lock = path.join(".git/refs/tags/v1.lock");
    std::fs::write(&lock, "").expect("lock tag");
    undo(&repository, cx).await.expect_err("cannot delete tag");
    assert_eq!(git(path, &["show-ref"]).await, finished);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "next");
    assert!(
        !git(path, &["config", "--local", "--list"])
            .await
            .contains("branch.ship-1.")
    );
    std::fs::remove_file(lock).expect("unlock tag");
    undo(&repository, cx).await.expect("retry undo");
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(
        git(path, &["config", "--get-all", "branch.ship-1.description"]).await,
        "version one"
    );
}

#[gpui::test]
async fn preflight_does_not_change_refs_or_checkout(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    let error = run(&repository, Start(Feature, "topic".into()), cx)
        .await
        .expect_err("no config");
    assert!(error.to_string().contains("not initialized"));
    assert!(!error.is::<PartialFlowError>());
    configure(path).await;
    for name in ["-f", "@{-1}", "two..dots", "bad name"] {
        run(&repository, Start(Feature, name.into()), cx)
            .await
            .expect_err("invalid branch");
    }
    git(path, &["switch", "-c", "ship-1"]).await;
    git(path, &["commit", "--allow-empty", "-m", "release"]).await;
    run(&repository, Finish(Hotfix), cx)
        .await
        .expect_err("wrong prefix");
    for (key, value, expected) in [
        ("gitflow.branch.develop", "missing", "missing"),
        ("gitflow.branch.master", "--help", "revision"),
        ("gitflow.prefix.versiontag", "bad..", "Invalid tag"),
    ] {
        let original = git(path, &["config", key]).await;
        git(path, &["config", key, value]).await;
        let error = run(&repository, Finish(Release), cx)
            .await
            .expect_err("bad config");
        assert!(error.to_string().contains(expected), "{error:#}");
        git(path, &["config", key, &original]).await;
    }
    let before = git(path, &["show-ref"]).await;
    std::fs::write(path.join("untracked"), "local").expect("write file");
    run(&repository, Finish(Release), cx)
        .await
        .expect_err("dirty tree");
    std::fs::remove_file(path.join("untracked")).expect("remove file");
    git(path, &["tag", "v1"]).await;
    run(&repository, Finish(Release), cx)
        .await
        .expect_err("existing tag");
    git(path, &["tag", "-d", "v1"]).await;
    let config = path.join(".git/config");
    let contents = std::fs::read_to_string(&config).expect("read config");
    std::fs::write(
        config,
        format!(
            "{contents}\n[branch \"ship-1\"]\n\tdescription = {}\n",
            "x".repeat(65536)
        ),
    )
    .expect("oversized branch config");
    let error = run(&repository, Finish(Release), cx)
        .await
        .expect_err("cannot record configuration");
    assert!(error.to_string().contains("too large"), "{error:#}");
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "ship-1");
    undo(&repository, cx).await.expect_err("no undo entries");
}

#[gpui::test]
async fn conflict_on_the_second_target_never_deletes_the_source(cx: &mut TestAppContext) {
    let (directory, _project, repository) = real_repository(cx).await;
    let path = directory.path();
    configure(path).await;
    git(path, &["switch", "next"]).await;
    std::fs::write(path.join("tracked"), "development").expect("edit");
    git(path, &["commit", "-am", "development"]).await;
    git(path, &["switch", "-c", "hotfix/1", "main"]).await;
    std::fs::write(path.join("tracked"), "fix").expect("edit");
    git(path, &["commit", "-am", "fix"]).await;
    let before = git(path, &["show-ref"]).await;
    let error = run(&repository, Finish(Hotfix), cx)
        .await
        .expect_err("second merge conflicts");
    assert!(error.to_string().contains("next"), "{error:#}");
    let help = util::command::new_command("git")
        .args(["merge-tree", "-h"])
        .output()
        .await
        .expect("merge-tree help");
    if String::from_utf8_lossy(&help.stdout).contains("--write-tree") {
        undo(&repository, cx)
            .await
            .expect_err("preflight must not mutate anything");
    } else {
        assert!(
            error
                .to_string()
                .contains("Abort the merge, then undo the finish")
        );
        assert_eq!(git(path, &["tag"]).await, "v1");
        repository
            .update(cx, |repository, cx| repository.abort_operation(cx))
            .await
            .expect("abort job")
            .expect("abort merge on older Git");
        undo(&repository, cx)
            .await
            .expect("undo first merge and tag");
    }
    assert_eq!(git(path, &["show-ref"]).await, before);
    assert_eq!(git(path, &["branch", "--show-current"]).await, "hotfix/1");
}
