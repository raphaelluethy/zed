use super::fork_operations::{diverge, operation_environment, setup_repository};
use super::*;

#[gpui::test]
async fn rebase_replays_the_current_branch(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    git_command(path, ["checkout", "-b", "topic"]);
    git_command(path, ["commit", "--allow-empty", "-m", "topic change"]);
    git_command(path, ["checkout", "main"]);
    git_command(path, ["commit", "--allow-empty", "-m", "main change"]);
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
