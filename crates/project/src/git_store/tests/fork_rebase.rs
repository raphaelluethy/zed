use super::*;
use git::repository::{GitOperation, OperationOutcome};

#[gpui::test]
async fn rebase_jobs_share_the_operation_queue(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let dot_git = Path::new(util::path!("/project/.git"));
    fs.with_git_state(dot_git, false, |state| {
        state.unmerged_paths.insert(
            repo_path("tracked"),
            UnmergedStatus {
                first_head: UnmergedStatusCode::Updated,
                second_head: UnmergedStatusCode::Updated,
            },
        );
    })
    .expect("seed conflict");
    let outcome = repository
        .update(cx, |repository, cx| repository.rebase("topic".into(), cx))
        .await
        .expect("rebase job")
        .expect("rebase");
    assert_eq!(outcome, OperationOutcome::Stopped);
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.merge.operation, Some(GitOperation::Rebase));
    });
    repository
        .update(cx, |repository, cx| repository.abort_operation(cx))
        .await
        .expect("abort job")
        .expect("abort");
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.merge.operation, None)
    });
    let outcome = repository
        .update(cx, |repository, cx| {
            repository.rebase_branch("main".into(), "topic".into(), cx)
        })
        .await
        .expect("branch rebase job")
        .expect("branch rebase");
    assert_eq!(outcome, OperationOutcome::Completed);
    fs.with_git_state(dot_git, false, |state| {
        assert_eq!(
            state.fork_operations.started,
            [
                (GitOperation::Rebase, vec!["topic".into()]),
                (GitOperation::Rebase, vec!["main".into(), "topic".into()]),
            ]
        );
    })
    .expect("recorded rebase");
}
