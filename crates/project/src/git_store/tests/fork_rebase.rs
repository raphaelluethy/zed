use super::*;
use git::repository::{GitOperation, OperationOutcome, RebaseAction, RebaseCommit, RebasePlan};

fn sample_plan() -> RebasePlan {
    let head = Oid::from_bytes(&[1; 20]).expect("head");
    RebasePlan {
        upstream: "main".into(),
        upstream_oid: Oid::from_bytes(&[2; 20]).expect("main"),
        head,
        head_ref: "refs/heads/topic".into(),
        checkout: None,
        commits: Arc::from([RebaseCommit {
            sha: head,
            subject: "change".into(),
            is_merge: false,
        }]),
    }
}

#[gpui::test]
async fn remote_repository_rejects_rebases_without_jobs(cx: &mut TestAppContext) {
    init_test(cx);
    let repository = cx.new(|cx| {
        Repository::remote(
            RepositoryId(1),
            Path::new(util::path!("/project")).into(),
            None,
            None,
            PathStyle::local(),
            ProjectId(1),
            AnyProtoClient::new(rpc::NoopProtoClient::new()),
            WeakEntity::new_invalid(),
            Arc::new(Semaphore::new(MAX_CONCURRENT_OBJECT_READS)),
            cx,
        )
    });
    let next_job = repository.read_with(cx, |repository, _| repository.job_id);
    let error = repository
        .read_with(cx, |repository, cx| {
            repository.rebase_plan("main".into(), cx)
        })
        .await
        .expect_err("remote rebase plan");
    assert_eq!(error.to_string(), "Not supported in remote projects");
    repository.update(cx, |repository, cx| {
        for receiver in [
            repository.rebase("topic".into(), cx),
            repository.rebase_branch("main".into(), "topic".into(), cx),
            repository.rebase_interactive(sample_plan(), Vec::new(), cx),
        ] {
            let error = receiver
                .now_or_never()
                .expect("immediate rejection")
                .expect("receive rejection")
                .expect_err("remote rebase");
            assert_eq!(error.to_string(), "Not supported in remote projects");
        }
        assert_eq!(repository.job_id, next_job);
    });
}

#[gpui::test]
async fn interactive_rebase_checks_the_plan_when_the_job_runs(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let dot_git = Path::new(util::path!("/project/.git"));
    fs.with_git_state(dot_git, false, |state| {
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
    let actions = vec![(plan.head, RebaseAction::Edit)];
    let enqueue = |repository: &mut Repository, cx: &mut Context<Repository>| {
        repository.rebase_interactive(plan.clone(), actions.clone(), cx)
    };
    let (release, held) = oneshot::channel::<()>();
    let blocker = repository.update(cx, |repository, _| {
        repository.send_job("hold", None, move |_, _| held)
    });
    let rebase = repository.update(cx, enqueue);
    cx.run_until_parked();
    fs.with_git_state(dot_git, false, |state| {
        state.fork_operations.rebase_plan = None;
    })
    .expect("invalidate plan");
    release.send(()).expect("release job");
    blocker.await.expect("job").expect("released");
    let error = rebase.await.expect("rebase job").expect_err("stale plan");
    assert!(error.to_string().contains("stale"));
    fs.with_git_state(dot_git, false, |state| {
        assert!(state.fork_operations.started.is_empty());
        state.fork_operations.rebase_plan = Some(plan.clone());
    })
    .expect("restore plan");
    assert_eq!(
        repository
            .update(cx, enqueue)
            .await
            .expect("job")
            .expect("edit"),
        OperationOutcome::Stopped
    );
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.merge.operation, Some(GitOperation::Rebase))
    });
    fs.with_git_state(dot_git, false, |state| {
        assert_eq!(state.fork_operations.rebase_actions, actions)
    })
    .expect("actions");
    assert_eq!(
        repository
            .update(cx, |repository, cx| repository.continue_operation(cx))
            .await
            .expect("job")
            .expect("continue"),
        OperationOutcome::Completed
    );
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
