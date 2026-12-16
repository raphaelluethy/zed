use super::*;
use git::repository::{GitOperation, OperationOutcome, RebaseCommit, RebasePlan};

pub(super) fn sample_plan() -> RebasePlan {
    let head = Oid::from_bytes(&[1; 20]).expect("head");
    RebasePlan {
        upstream: "main".into(),
        upstream_oid: Oid::from_bytes(&[2; 20]).expect("main"),
        head,
        head_ref: "refs/heads/topic".into(),
        commits: Arc::from([RebaseCommit {
            sha: head,
            subject: "change".into(),
            is_merge: false,
        }]),
    }
}

#[gpui::test]
async fn rebase_plan_reads_the_local_backend(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    fs.with_git_state(Path::new(util::path!("/project/.git")), false, |state| {
        state.fork_operations.rebase_plan = Some(sample_plan());
    })
    .expect("seed plan");
    let plan = repository
        .read_with(cx, |repository, cx| {
            repository.rebase_plan("main".into(), cx)
        })
        .await
        .expect("plan");
    assert_eq!(plan, sample_plan());
}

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
