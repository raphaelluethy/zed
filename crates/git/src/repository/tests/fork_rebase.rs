use super::fork_operations::{diverge, operation_environment, setup_repository};
use super::*;

fn diverge_without_conflicts(path: &Path) {
    git_command(path, ["checkout", "-b", "topic"]);
    git_command(path, ["commit", "--allow-empty", "-m", "topic change"]);
    git_command(path, ["checkout", "main"]);
    git_command(path, ["commit", "--allow-empty", "-m", "main change"]);
}

#[cfg(unix)]
fn install_hook(repository: &RealGitRepository, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    repository.set_trusted(true);
    let hooks = repository.git_dir.join("hooks");
    fs::create_dir_all(&hooks).expect("hooks");
    let hook = hooks.join(name);
    fs::write(&hook, format!("#!/bin/sh\nset -e\n{script}\n")).expect("write hook");
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).expect("enable hook");
}

#[gpui::test]
async fn rebase_replays_the_current_branch(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    repository
        .rebase("--abort".into(), operation_environment())
        .await
        .expect_err("option-like upstream");
    assert_eq!(
        repository
            .rebase("topic".into(), operation_environment())
            .await
            .expect("rebase"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "main"
    );
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "main change\ntopic change\ninitial"
    );
}

#[gpui::test]
async fn rebase_conflict_continues_through_operation_api(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    assert_eq!(
        repository
            .rebase("topic".into(), operation_environment())
            .await
            .expect("conflict"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::Rebase)
    );
    fs::write(path.join("tracked"), "resolved\n").expect("resolve");
    git_command(path, ["add", "tracked"]);
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("continue"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["show", "HEAD:tracked"]),
        "resolved"
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD^"]),
        git_command_output(path, ["rev-parse", "topic"])
    );
}

#[gpui::test]
async fn skip_resolves_a_plain_rebase_conflict(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    let target = git_command_output(path, ["rev-parse", "topic"]);
    assert_eq!(
        repository
            .rebase("topic".into(), operation_environment())
            .await
            .expect("conflict"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("skip conflicting commit"),
        OperationOutcome::Completed
    );
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), target);
    assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
}

#[gpui::test]
async fn rebase_branch_passes_both_revisions_to_one_command(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    repository
        .rebase_branch("main".into(), "--abort".into(), operation_environment())
        .await
        .expect_err("option-like source");
    let trace = path.join(".git/trace");
    let mut environment = operation_environment();
    Arc::make_mut(&mut environment)
        .insert("GIT_TRACE".into(), trace.to_string_lossy().into_owned());
    assert_eq!(
        repository
            .rebase_branch("main".into(), "topic".into(), environment)
            .await
            .expect("rebase topic"),
        OperationOutcome::Completed
    );
    let trace = fs::read_to_string(trace).expect("trace");
    // Older Git versions run checkout themselves after starting the rebase.
    let first_command = trace.lines().find_map(|line| line.split_once("built-in: "));
    assert_eq!(
        first_command.map(|(_, command)| command),
        Some("git rebase main topic"),
        "{trace}"
    );
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "topic"
    );
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "topic change\nmain change\ninitial"
    );
}

#[gpui::test]
async fn graph_rebase_checks_row_ancestry_and_rejects_stale_sources(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    let oid = |name| {
        git_command_output(path, ["rev-parse", name])
            .parse::<Oid>()
            .expect("revision")
    };
    let (main, topic, base) = (oid("main"), oid("topic"), oid("main^"));
    let plan = repository
        .graph_rebase_plan(topic, base, None)
        .await
        .expect("older row");
    assert_eq!(plan.head, main);
    assert_eq!(plan.commits.first().map(|commit| commit.sha), Some(main));
    for (target, dragged, branch) in [
        (main, main, None),
        (base, main, None),
        (main, topic, None),
        (main, topic, Some("refs/remotes/origin/topic".into())),
        (main, topic, Some("refs/heads/--abort".into())),
    ] {
        repository
            .graph_rebase_plan(target, dragged, branch)
            .await
            .expect_err("invalid drop");
    }
    let plan = repository
        .graph_rebase_plan(main, topic, Some("refs/heads/topic".into()))
        .await
        .expect("topic");
    git_command(path, ["branch", "-f", "topic", "main^"]);
    let error = repository
        .rebase_previewed(plan, operation_environment())
        .await
        .expect_err("moved source");
    assert!(error.to_string().contains("stale"));
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "main"
    );
    assert_eq!(oid("topic"), base);
}

#[gpui::test]
async fn graph_rebase_rejects_a_branch_named_head(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    let oid = |name| {
        git_command_output(path, ["rev-parse", name])
            .parse::<Oid>()
            .expect("revision")
    };
    let (main, topic) = (oid("main"), oid("topic"));
    git_command(path, ["update-ref", "refs/heads/HEAD", &topic.to_string()]);
    let error = repository
        .graph_rebase_plan(main, topic, Some("refs/heads/HEAD".into()))
        .await
        .expect_err("branch named HEAD");
    assert!(error.to_string().contains("HEAD"), "{error:#}");
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "main"
    );
    assert_eq!(oid("HEAD"), main);
    assert_eq!(oid("refs/heads/HEAD"), topic);
}

#[gpui::test]
async fn graph_rebase_refuses_to_leave_detached_commits(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    git_command(path, ["checkout", "--detach"]);
    git_command(path, ["commit", "--allow-empty", "-m", "detached"]);
    let detached = git_command_output(path, ["rev-parse", "HEAD"]);
    let main = git_command_output(path, ["rev-parse", "main"])
        .parse()
        .expect("main");
    let topic = git_command_output(path, ["rev-parse", "topic"])
        .parse()
        .expect("topic");
    let error = repository
        .graph_rebase_plan(main, topic, Some("refs/heads/topic".into()))
        .await
        .expect_err("detached HEAD");
    assert!(error.to_string().contains("Check out a branch"));
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), detached);
}

#[gpui::test]
async fn plan_rejects_oversized_ranges_instead_of_truncating(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    for subject in ["a", "b"] {
        git_command(
            path,
            ["commit", "--allow-empty", "-m", subject, "-m", "Body"],
        );
    }
    let git = repository.git_binary_in_worktree().expect("git");
    let oid_length = git_command_output(path, ["rev-parse", "HEAD"]).len() as u64;
    // Each record has two IDs, one subject byte, three NULs and a newline.
    let bytes = 2 * (2 * oid_length + 5);
    let plan = git
        .rebase_plan_with_limits("HEAD~2".into(), None, 2, bytes)
        .await
        .expect("exact limits");
    assert_eq!(plan.commits.len(), 2);
    for (count, size, expected) in [
        (1, bytes, RebasePlanTooLarge::CommitCount { limit: 1 }),
        (2, bytes - 1, RebasePlanTooLarge::Bytes { limit: bytes - 1 }),
    ] {
        let error = git
            .rebase_plan_with_limits("HEAD~2".into(), None, count, size)
            .await
            .expect_err("oversized plan");
        assert_eq!(error.downcast_ref::<RebasePlanTooLarge>(), Some(&expected));
    }
}

#[gpui::test]
async fn reword_byte_limits_apply_before_git_starts(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    for _ in 0..9 {
        git_command(path, ["commit", "--allow-empty", "-m", "change"]);
    }
    let plan = repository.rebase_plan("HEAD~9".into()).await.expect("plan");
    let trace = path.join(".git/trace");
    let mut environment = operation_environment();
    Arc::make_mut(&mut environment)
        .insert("GIT_TRACE".into(), trace.to_string_lossy().into_owned());
    let message = "é".repeat(512 * 1024);
    let mut actions: Vec<_> = plan
        .commits
        .iter()
        .map(|commit| (commit.sha, RebaseAction::Reword(message.clone())))
        .collect();
    let last = actions.last_mut().expect("last");
    last.1 = RebaseAction::Pick;
    plan.validate_actions(&actions)
        .expect("exactly 1 MiB each and 8 MiB total");
    actions.last_mut().expect("last").1 = RebaseAction::Reword("x".into());
    let error = repository
        .rebase_interactive(plan.clone(), actions, environment.clone())
        .await
        .expect_err("over total");
    assert!(error.to_string().contains("Combined reword messages"));
    let mut actions: Vec<_> = plan
        .commits
        .iter()
        .map(|commit| (commit.sha, RebaseAction::Pick))
        .collect();
    actions.first_mut().expect("first").1 = RebaseAction::Reword(message + "x");
    let error = repository
        .rebase_interactive(plan, actions, environment)
        .await
        .expect_err("over per-message limit");
    assert!(error.to_string().contains("Reword message for"));
    assert!(!trace.exists());
    assert!(!repository.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn reword_identifies_the_commit_with_an_invalid_utf8_body(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let tree = git_command_output(path, ["rev-parse", "HEAD^{tree}"]);
    let parent = git_command_output(path, ["rev-parse", "HEAD"]);
    let mut raw_commit = format!(
        "tree {tree}\nparent {parent}\nauthor Test <test@zed.dev> 1000000000 +0000\n\
         committer Test <test@zed.dev> 1000000000 +0000\n\nOriginal\n\nbody "
    )
    .into_bytes();
    raw_commit.extend_from_slice(b"\xff bytes\n");
    fs::write(path.join(".git/raw-commit"), raw_commit).expect("write raw commit");
    let sha = git_command_output(
        path,
        ["hash-object", "-t", "commit", "-w", ".git/raw-commit"],
    );
    git_command(path, ["reset", "--hard", &sha]);
    let plan = repository.rebase_plan("HEAD^".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::RewordSubject("New".into()))];
    let error = repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("invalid UTF-8 body");
    assert!(
        format!("{error:#}").contains(&format!("Commit body of {sha} is not valid UTF-8")),
        "{error:#}"
    );
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), sha);
}

#[gpui::test]
async fn reword_identifies_the_commit_with_an_oversized_body(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    fs::write(
        path.join(".git/message"),
        format!("Original\n\n{}", "x".repeat(1024 * 1024)),
    )
    .expect("write message");
    git_command(path, ["commit", "--allow-empty", "-F", ".git/message"]);
    let plan = repository.rebase_plan("HEAD^".into()).await.expect("plan");
    let sha = plan.head;
    let actions = vec![(sha, RebaseAction::RewordSubject("New".into()))];
    let error = repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("oversized body");
    assert_eq!(
        format!("{error:#}"),
        format!("Reword message for {sha} exceeds 1048576 bytes")
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD"]),
        sha.to_string()
    );
}

#[gpui::test]
async fn detached_plan_accepts_non_utf8_subjects(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["checkout", "--detach"]);
    git_command(path, ["commit", "--allow-empty", "-m", "Zürich"]);
    git_command(path, ["config", "i18n.logOutputEncoding", "ISO-8859-1"]);
    let plan = repository
        .rebase_plan("main".into())
        .await
        .expect("detached plan");
    assert_eq!(plan.head_ref, "HEAD");
    let [commit] = plan.commits.as_ref() else {
        panic!("expected one commit")
    };
    assert_eq!(commit.sha, plan.head);
    assert_eq!(commit.subject.as_str(), "Z�rich");
    let actions = vec![(plan.head, RebaseAction::Pick)];
    repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect("rebase detached HEAD");
    assert_eq!(git_command_output(path, ["branch", "--show-current"]), "");
}

#[gpui::test]
async fn plan_excludes_other_branches_and_identifies_merges(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["branch", "base"]);
    diverge_without_conflicts(path);
    git_command(path, ["commit", "--allow-empty", "-m", "second change"]);
    repository
        .rebase_plan("--all".into())
        .await
        .expect_err("option-like upstream");
    let plan = repository.rebase_plan("base".into()).await.expect("plan");
    assert_eq!(plan.head_ref, "refs/heads/main");
    assert_eq!(
        plan.upstream_oid.to_string(),
        git_command_output(path, ["rev-parse", "base"])
    );
    let [first, second] = plan.commits.as_ref() else {
        panic!("unexpected plan {plan:?}")
    };
    assert_eq!(first.subject.as_str(), "main change");
    assert_eq!(second.subject.as_str(), "second change");
    assert_eq!(second.sha, plan.head);
    assert!(!first.is_merge && !second.is_merge);
    git_command(path, ["merge", "--no-edit", "topic"]);
    let plan = repository
        .rebase_plan("base".into())
        .await
        .expect("plan with merge");
    assert_eq!(plan.commits.len(), 4);
    let merges = plan
        .commits
        .iter()
        .filter(|commit| commit.is_merge)
        .map(|commit| commit.sha)
        .collect::<Vec<_>>();
    assert_eq!(merges, [plan.head]);
    let picks = plan
        .commits
        .iter()
        .map(|commit| (commit.sha, RebaseAction::Pick))
        .collect();
    let error = repository
        .rebase_interactive(plan, picks, operation_environment())
        .await
        .expect_err("would flatten merge");
    assert!(error.to_string().contains("merge commits"));
    assert!(!repository.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn interactive_rebase_reorders_combines_drops_and_stops_for_edit(cx: &mut TestAppContext) {
    use RebaseAction::*;
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["branch", "base"]);
    for name in ["first", "second", "combine", "fix", "remove", "last"] {
        fs::write(path.join(name), name).expect("write");
        git_command(path, ["add", name]);
        git_command(path, ["commit", "-m", name]);
    }
    let plan = repository.rebase_plan("base".into()).await.expect("plan");
    let [first, second, combine, fix, remove, last] = plan.commits.as_ref() else {
        panic!("unexpected plan")
    };
    let actions = vec![
        (second.sha, Pick),
        (first.sha, Pick),
        (combine.sha, Squash),
        (fix.sha, Fixup),
        (remove.sha, Drop),
        (last.sha, Edit),
    ];
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("edit"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::Rebase)
    );
    assert_eq!(git_command_output(path, ["ls-files", "-u"]), "");
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("continue"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "last\nfirst\nsecond\ninitial"
    );
    assert_eq!(
        git_command_output(path, ["log", "-1", "--format=%B", "HEAD^"]),
        "first\n\ncombine"
    );
    assert_eq!(
        git_command_output(path, ["ls-files"]),
        "combine\nfirst\nfix\nlast\nsecond\ntracked"
    );
    assert!(!repository.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn reword_replaces_a_wrapped_subject_and_preserves_the_body(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(
        path,
        [
            "commit",
            "--allow-empty",
            "-m",
            "Fix the thing\nthat broke\n\nBody\n\nDetails",
        ],
    );
    let plan = repository.rebase_plan("HEAD^".into()).await.expect("plan");
    assert_eq!(
        plan.commits.first().expect("commit").subject.as_str(),
        "Fix the thing that broke"
    );
    let actions = vec![(plan.head, RebaseAction::RewordSubject("New".into()))];
    repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect("reword");
    assert_eq!(
        git_command_output(path, ["log", "-1", "--format=%B"]),
        "New\n\nBody\n\nDetails"
    );
}

#[gpui::test]
async fn reword_preserves_message_bytes_in_a_quoted_linked_worktree(cx: &mut TestAppContext) {
    let (directory, main) = setup_repository(cx);
    let name = if cfg!(windows) {
        "topic 'with spaces'"
    } else {
        "topic 'with spaces' \"$(touch expanded)\""
    };
    git_command(directory.path(), ["worktree", "add", "-b", "topic", name]);
    let path = directory.path().join(name);
    git_command(&path, ["commit", "--allow-empty", "-m", "original"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open worktree");
    let plan = repository.rebase_plan("main".into()).await.expect("plan");
    let message =
        "It's \"literal\" $(touch expanded) `touch backticks`\n\n# body\ntrailing spaces  \n\n";
    let actions = vec![(plan.head, RebaseAction::Reword(message.into()))];
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("reword"),
        OperationOutcome::Completed
    );
    let commit = repository
        .git_binary_in_worktree()
        .expect("git")
        .run_raw(&["cat-file", "commit", "HEAD"])
        .await
        .expect("commit");
    assert_eq!(commit.split_once("\n\n").expect("message").1, message);
    assert!(!path.join("expanded").exists());
    assert!(!path.join("backticks").exists());
    assert!(!repository.git_dir.join("zed-rebase").exists());
    assert!(!main.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn reword_survives_conflict_until_abort_skip_or_continue(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let files = repository.git_dir.join("zed-rebase");
    let run = || {
        fs::read_dir(&files)
            .expect("rebase files")
            .next()
            .expect("run")
            .expect("entry")
            .path()
    };
    let start = || {
        repository.rebase_interactive(
            plan.clone(),
            vec![(plan.head, RebaseAction::Reword("rewritten".into()))],
            operation_environment(),
        )
    };
    fs::write(path.join("tracked"), "dirty\n").expect("dirty worktree");
    start().await.expect_err("dirty worktree");
    assert!(!files.exists());
    git_command(path, ["restore", "tracked"]);
    assert_eq!(start().await.expect("conflict"), OperationOutcome::Stopped);
    let message = run().join(plan.head.to_string());
    start().await.expect_err("second interactive rebase");
    repository
        .rebase("topic".into(), operation_environment())
        .await
        .expect_err("second plain rebase");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            run().metadata().expect("metadata").permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        fs::read_to_string(&message).expect("saved message"),
        "rewritten"
    );
    repository
        .continue_operation(operation_environment())
        .await
        .expect_err("unresolved");
    assert!(message.exists());
    repository
        .abort_operation(operation_environment())
        .await
        .expect("abort");
    assert!(!files.exists());
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD"]),
        plan.head.to_string()
    );

    assert_eq!(start().await.expect("conflict"), OperationOutcome::Stopped);
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("skip"),
        OperationOutcome::Completed
    );
    assert!(!files.exists());
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD"]),
        plan.upstream_oid.to_string()
    );
    git_command(path, ["reset", "--hard", &plan.head.to_string()]);

    assert_eq!(start().await.expect("conflict"), OperationOutcome::Stopped);
    let external = run();
    git_command(path, ["rebase", "--abort"]);
    assert!(external.exists());
    assert_eq!(
        start().await.expect("reuse after external abort"),
        OperationOutcome::Stopped
    );
    assert!(!external.exists());
    fs::write(path.join("tracked"), "resolved\n").expect("resolve");
    git_command(path, ["add", "tracked"]);
    let message = run().join(plan.head.to_string());
    let saved = fs::read(&message).expect("message survived conflict");
    fs::remove_file(&message).expect("simulate failed amend");
    repository
        .continue_operation(operation_environment())
        .await
        .expect_err("missing message");
    fs::write(&message, saved).expect("restore message");
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("continue"),
        OperationOutcome::Completed
    );
    assert!(!files.exists());
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "rewritten\ntopic change\ninitial"
    );
}

#[gpui::test]
async fn stopped_rewords_are_isolated_between_worktrees(cx: &mut TestAppContext) {
    let (directory, main) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    git_command(path, ["worktree", "add", "-b", "linked", "other", "main"]);
    let other = path.join("other");
    let linked =
        RealGitRepository::new(&other.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open worktree");
    for (repository, message) in [(&main, "main message"), (&linked, "linked message")] {
        let plan = repository.rebase_plan("topic".into()).await.expect("plan");
        let actions = vec![(plan.head, RebaseAction::Reword(message.into()))];
        assert_eq!(
            repository
                .rebase_interactive(plan, actions, operation_environment())
                .await
                .expect("conflict"),
            OperationOutcome::Stopped
        );
    }
    main.abort_operation(operation_environment())
        .await
        .expect("abort main");
    assert!(!main.git_dir.join("zed-rebase").exists());
    assert!(linked.git_dir.join("zed-rebase").is_dir());
    fs::write(other.join("tracked"), "resolved\n").expect("resolve");
    git_command(&other, ["add", "tracked"]);
    assert_eq!(
        linked
            .continue_operation(operation_environment())
            .await
            .expect("continue linked"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(&other, ["log", "-1", "--format=%s"]),
        "linked message"
    );
    assert!(!linked.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn skipping_a_reword_preserves_the_next_pick(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge(path);
    git_command(path, ["commit", "--allow-empty", "-m", "later"]);
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let [first, second] = plan.commits.as_ref() else {
        panic!("expected two commits")
    };
    let actions = vec![
        (first.sha, RebaseAction::Reword("skipped".into())),
        (second.sha, RebaseAction::Pick),
    ];
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("conflict"),
        OperationOutcome::Stopped
    );
    assert_eq!(
        repository
            .skip_operation(operation_environment())
            .await
            .expect("skip"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "later\ntopic change\ninitial"
    );
    assert!(!repository.git_dir.join("zed-rebase").exists());
}

#[gpui::test]
async fn reword_then_squash_preserves_both_messages(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    for name in ["original", "additional"] {
        fs::write(path.join("tracked"), name).expect("write");
        git_command(path, ["commit", "-am", name]);
    }
    let plan = repository.rebase_plan("HEAD~2".into()).await.expect("plan");
    let [first, second] = plan.commits.as_ref() else {
        panic!("expected two commits")
    };
    let actions = vec![
        (first.sha, RebaseAction::Reword("changed".into())),
        (second.sha, RebaseAction::Squash),
    ];
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("squash"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["log", "-1", "--format=%B"]),
        "changed\n\nadditional"
    );
    assert_eq!(
        git_command_output(path, ["show", "HEAD:tracked"]),
        "additional"
    );
}

#[gpui::test]
async fn plain_rebase_cleans_terminal_leftovers_but_preserves_stray_files(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    let files = repository.git_dir.join("zed-rebase");
    fs::create_dir(&files).expect("directory");
    let stray = files.join(".DS_Store");
    fs::write(&stray, "keep").expect("stray file");
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::Edit)];
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("edit"),
        OperationOutcome::Stopped
    );
    git_command(path, ["rebase", "--continue"]);
    assert_eq!(fs::read_dir(&files).expect("leftovers").count(), 2);
    assert_eq!(
        repository
            .rebase("topic".into(), operation_environment())
            .await
            .expect("rebase"),
        OperationOutcome::Completed
    );
    assert_eq!(fs::read_dir(&files).expect("stray only").count(), 1);
    assert_eq!(fs::read_to_string(stray).expect("preserved"), "keep");
}

#[gpui::test]
async fn empty_reword_does_not_amend_the_upstream_cherry_pick(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["checkout", "-b", "topic"]);
    fs::write(path.join("tracked"), "new\n").expect("write");
    git_command(path, ["commit", "-am", "change"]);
    git_command(path, ["checkout", "main"]);
    git_command(path, ["commit", "--allow-empty", "-m", "other"]);
    git_command(path, ["cherry-pick", "topic"]);
    git_command(path, ["checkout", "topic"]);
    for setting in [
        "rebase.autoSquash",
        "rebase.updateRefs",
        "rebase.rebaseMerges",
    ] {
        git_command(path, ["config", setting, "true"]);
    }
    let plan = repository.rebase_plan("main".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::Reword("must not appear".into()))];
    let target = plan.upstream_oid;
    assert_eq!(
        repository
            .rebase_interactive(plan, actions, operation_environment())
            .await
            .expect("empty pick"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["rev-parse", "HEAD"]),
        target.to_string()
    );
}

async fn plan_missing_tip(
    path: &Path,
    repository: &RealGitRepository,
) -> (RebasePlan, Vec<(Oid, RebaseAction)>) {
    diverge_without_conflicts(path);
    let mut plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::Pick)];
    // Model a commit arriving between the tips check and Git reading the todo.
    fs::write(path.join("tracked"), "keep").expect("write");
    git_command(path, ["commit", "-am", "omitted"]);
    plan.head = git_command_output(path, ["rev-parse", "HEAD"])
        .parse()
        .expect("head");
    (plan, actions)
}

#[gpui::test]
async fn rejected_todo_restores_the_branch_before_continue_can_drop_a_commit(
    cx: &mut TestAppContext,
) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let (plan, actions) = plan_missing_tip(path, &repository).await;
    let head = plan.head.to_string();
    let error = repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("omitted commit");
    assert_eq!(
        git_command_output(path, ["branch", "--show-current"]),
        "main"
    );
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("restored"),
        "keep"
    );
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        None
    );
    assert!(!repository.git_dir.join("zed-rebase").exists());
    assert!(error.to_string().contains("stale"), "{error}");
}

#[cfg(unix)]
#[gpui::test]
async fn failed_abort_preserves_the_rejection_and_warns_against_continue(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let (plan, actions) = plan_missing_tip(path, &repository).await;
    let head = plan.head.to_string();
    install_hook(&repository, "post-checkout", ": > .git/index.lock");
    let error = repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("abort blocked by index lock");
    assert!(repository.git_dir.join("rebase-merge/dropped").exists());
    assert!(error.to_string().contains("Abort the rebase"), "{error:#}");
    assert!(error.to_string().contains("Continue"), "{error:#}");
    assert!(error.to_string().contains("Skip"), "{error:#}");
    assert!(format!("{error:#}").contains("index.lock"), "{error:#}");
    let rejection = error
        .downcast_ref::<GitBinaryCommandError>()
        .expect("start error");
    assert!(rejection.stderr.contains("omitted"), "{rejection}");
    fs::remove_file(repository.git_dir.join("index.lock")).expect("release index");
    let error = repository
        .continue_operation(operation_environment())
        .await
        .expect_err("must not resume a rejected todo");
    assert!(error.to_string().contains("omitted"), "{error}");
    assert!(repository.git_dir.join("rebase-merge/dropped").exists());
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), head);
    let error = repository
        .skip_operation(operation_environment())
        .await
        .expect_err("must not skip past a rejected todo");
    assert!(error.to_string().contains("omitted"), "{error}");
    assert!(repository.git_dir.join("rebase-merge/dropped").exists());
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), head);
    repository
        .abort_operation(operation_environment())
        .await
        .expect("retry abort");
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), head);
}

#[gpui::test]
async fn continue_preserves_a_terminal_rebase_that_accepted_an_omission(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    let included = git_command_output(path, ["rev-parse", "HEAD"]);
    git_command(path, ["commit", "--allow-empty", "-m", "omitted"]);
    let editor = format!("sequence.editor=printf 'break\\npick {included}\\n' >");
    git_command(path, ["-c", &editor, "rebase", "-i", "topic"]);
    assert!(!repository.git_dir.join("rebase-merge/dropped").exists());
    assert_eq!(
        repository
            .continue_operation(operation_environment())
            .await
            .expect("resume terminal rebase"),
        OperationOutcome::Completed
    );
    assert_eq!(
        git_command_output(path, ["log", "--format=%s"]),
        "main change\ntopic change\ninitial"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn rejected_todo_does_not_abort_a_different_onto(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let (plan, actions) = plan_missing_tip(directory.path(), &repository).await;
    let head = plan.head.to_string();
    install_hook(
        &repository,
        "post-checkout",
        r#"echo "$1" > .git/rebase-merge/onto"#,
    );
    repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("rejected todo");
    assert_eq!(
        fs::read_to_string(repository.git_dir.join("rebase-merge/onto"))
            .expect("preserved")
            .trim(),
        head
    );
}

#[cfg(unix)]
#[gpui::test]
async fn pre_rebase_failure_does_not_abort_without_the_editor_sentinel(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    diverge_without_conflicts(directory.path());
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::Pick)];
    install_hook(
        &repository,
        "pre-rebase",
        r#"mkdir -p .git/rebase-merge
echo "$1" > .git/rebase-merge/onto
: > .git/rebase-merge/marker
exit 1"#,
    );
    let trace = repository.git_dir.join("trace");
    let mut environment = operation_environment();
    Arc::make_mut(&mut environment)
        .insert("GIT_TRACE".into(), trace.to_string_lossy().into_owned());
    repository
        .rebase_interactive(plan, actions, environment)
        .await
        .expect_err("pre-rebase failed");
    assert!(repository.git_dir.join("rebase-merge/marker").exists());
    assert!(
        !fs::read_to_string(trace)
            .expect("trace")
            .contains("rebase --abort")
    );
}

#[cfg(unix)]
#[gpui::test]
async fn failed_first_pick_keeps_the_rebase_in_progress(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    diverge_without_conflicts(directory.path());
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let actions = vec![(plan.head, RebaseAction::Pick)];
    install_hook(&repository, "prepare-commit-msg", "exit 1");
    repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("first pick failed");
    assert!(repository.git_dir.join("rebase-merge/done").exists());
    assert_eq!(
        repository.operation_in_progress().await.expect("operation"),
        Some(GitOperation::Rebase)
    );
}

#[gpui::test]
async fn refuses_to_abort_an_external_rebase_with_no_completed_steps(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let output = repository
        .git_binary_in_worktree()
        .expect("git")
        .build_command(&["rebase", "-i", "topic"])
        .envs(operation_environment().iter())
        .env("GIT_SEQUENCE_EDITOR", "echo invalid >")
        .kill_on_drop(true)
        .output()
        .await
        .expect("external rebase");
    assert!(!output.status.success());
    let state = repository.git_dir.join(crate::REBASE_MERGE_DIR);
    assert!(!state.join("done").exists());
    let todo = fs::read(state.join("git-rebase-todo")).expect("external todo");
    let actions = vec![(plan.head, RebaseAction::Pick)];
    let error = repository
        .rebase_interactive(plan, actions, operation_environment())
        .await
        .expect_err("external operation");
    assert!(error.to_string().contains("in progress"));
    assert_eq!(
        fs::read(state.join("git-rebase-todo")).expect("untouched"),
        todo
    );
    git_command(path, ["rebase", "--abort"]);
}

#[gpui::test]
async fn stale_and_invalid_plans_do_not_start_a_rebase(cx: &mut TestAppContext) {
    use RebaseAction::*;
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    diverge_without_conflicts(path);
    git_command(path, ["commit", "--allow-empty", "-m", "extra"]);
    let plan = repository.rebase_plan("topic".into()).await.expect("plan");
    let [first, last] = plan.commits.as_ref() else {
        panic!("unexpected plan")
    };
    for actions in [
        vec![(first.sha, Pick)],
        vec![(first.sha, Pick), (first.sha, Drop)],
        vec![(first.sha, Drop), (last.sha, Fixup)],
        vec![(first.sha, Squash), (last.sha, Pick)],
        vec![(first.sha, Pick), (plan.upstream_oid, Pick)],
        vec![(first.sha, Reword(" \n".into())), (last.sha, Pick)],
        vec![(first.sha, Reword("hello\0world".into())), (last.sha, Pick)],
    ] {
        repository
            .rebase_interactive(plan.clone(), actions, operation_environment())
            .await
            .expect_err("invalid actions");
    }
    let assert_stale = async || {
        let before = git_command_output(path, ["show-ref", "--head"]);
        let branch = git_command_output(path, ["branch", "--show-current"]);
        let error = repository
            .rebase_interactive(
                plan.clone(),
                vec![(first.sha, Drop), (last.sha, Pick)],
                operation_environment(),
            )
            .await
            .expect_err("stale plan");
        assert!(error.to_string().contains("stale"));
        assert_eq!(git_command_output(path, ["show-ref", "--head"]), before);
        assert_eq!(
            git_command_output(path, ["branch", "--show-current"]),
            branch
        );
        assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
        assert!(!repository.git_dir.join("zed-rebase").exists());
        assert_eq!(
            repository.operation_in_progress().await.expect("operation"),
            None
        );
    };
    git_command(path, ["checkout", "-b", "other"]);
    assert_stale().await;
    git_command(path, ["checkout", "main"]);
    git_command(path, ["branch", "-f", "topic", "topic^"]);
    assert_stale().await;
    git_command(
        path,
        ["branch", "-f", "topic", &plan.upstream_oid.to_string()],
    );
    git_command(path, ["commit", "--allow-empty", "-m", "new tip"]);
    assert_stale().await;
}
