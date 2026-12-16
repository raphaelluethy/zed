use super::fork_operations::{diverge, operation_environment, setup_repository};
use super::*;

fn diverge_without_conflicts(path: &Path) {
    git_command(path, ["checkout", "-b", "topic"]);
    git_command(path, ["commit", "--allow-empty", "-m", "topic change"]);
    git_command(path, ["checkout", "main"]);
    git_command(path, ["commit", "--allow-empty", "-m", "main change"]);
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
    assert!(trace.contains("git rebase main topic"), "{trace}");
    assert!(!trace.contains("git checkout"), "{trace}");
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
}
