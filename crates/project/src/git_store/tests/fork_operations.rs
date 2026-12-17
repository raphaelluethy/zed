use super::*;
use git::repository::{ConflictResolution, ConflictStages, GitOperation, OperationOutcome};

#[gpui::test]
async fn queued_conflict_resolution_refreshes_the_snapshot(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[("tracked", "old".into())]).await;
    let root = Path::new(util::path!("/project"));
    let dot_git = root.join(".git");
    fs.insert_tree(root, json!({"tracked": "conflict"})).await;
    cx.run_until_parked();
    fs.pause_events();
    fs.with_git_state(&dot_git, false, |state| {
        state.unmerged_paths.insert(
            repo_path("tracked"),
            UnmergedStatus {
                first_head: UnmergedStatusCode::Updated,
                second_head: UnmergedStatusCode::Updated,
            },
        );
        state.fork_operations.conflict_stages.insert(
            repo_path("tracked"),
            ConflictStages {
                ours: Some(b"old".to_vec()),
                theirs: Some(b"new".to_vec()),
                ..Default::default()
            },
        );
    })
    .expect("seed conflict");
    let outcome = repository
        .update(cx, |repository, cx| repository.merge("topic".into(), cx))
        .await
        .expect("merge job")
        .expect("merge");
    assert_eq!(outcome, OperationOutcome::Stopped);
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.merge.operation, Some(GitOperation::Merge))
    });
    let error = repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect_err("still conflicted");
    assert!(error.to_string().contains("unresolved conflicts"));
    cx.run_until_parked();
    fs.with_git_state(&dot_git, false, |state| state.load_revisions_calls.clear())
        .expect("reset read log after status scan");
    let stages = repository
        .read_with(cx, |repository, cx| {
            repository.load_conflict_stages(repo_path("tracked"), cx)
        })
        .await
        .expect("read stages");
    assert_eq!(stages.theirs.as_deref(), Some(b"new".as_slice()));
    fs.with_git_state(&dot_git, false, |state| {
        assert!(state.load_revisions_calls.is_empty())
    })
    .expect("stage reads bypass load_revisions");
    repository
        .update(cx, |repository, cx| {
            repository.resolve_conflict(repo_path("tracked"), ConflictResolution::Theirs, cx)
        })
        .await
        .expect("resolution job")
        .expect("take theirs");
    assert_eq!(
        fs.load(&root.join("tracked")).await.expect("worktree"),
        "new"
    );
    fs.with_git_state(&dot_git, false, |state| {
        assert_eq!(
            state
                .index_contents
                .get(&repo_path("tracked"))
                .map(Vec::as_slice),
            Some(b"new".as_slice())
        );
        assert!(state.unmerged_paths.is_empty());
    })
    .expect("index");
    let outcome = repository
        .update(cx, |repository, cx| repository.continue_operation(cx))
        .await
        .expect("continue job")
        .expect("continue");
    assert_eq!(outcome, OperationOutcome::Completed);
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.merge.operation, None)
    });
    fs.unpause_events_and_flush();
}

#[gpui::test]
async fn successive_real_rebase_edits_change_merge_details(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let git = async |arguments: &[&str]| {
        let output = util::command::new_command("git")
            .current_dir(directory.path())
            .env("GIT_CONFIG_GLOBAL", "")
            .env("GIT_CONFIG_SYSTEM", "")
            .args(["-c", "user.name=test", "-c", "user.email=test@zed.dev"])
            .args(arguments)
            .output()
            .await
            .expect("run git");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git output")
            .trim()
            .to_owned()
    };
    git(&["init", "-b", "main"]).await;
    for message in ["base", "first", "second"] {
        std::fs::write(directory.path().join("tracked"), message).expect("write change");
        git(&["add", "tracked"]).await;
        git(&["commit", "-m", message]).await;
    }
    let backend: Arc<dyn GitRepository> = Arc::new(
        git::repository::RealGitRepository::new(
            &directory.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .expect("open real repository"),
    );
    let mut details = MergeDetails::default();
    let first = git(&["rev-parse", "HEAD^"]).await;
    let second = git(&["rev-parse", "HEAD"]).await;
    let environment = Arc::new(HashMap::from_iter([
        ("GIT_CONFIG_GLOBAL".into(), String::new()),
        ("GIT_CONFIG_SYSTEM".into(), String::new()),
        ("GIT_COMMITTER_NAME".into(), "test".into()),
        ("GIT_COMMITTER_EMAIL".into(), "test@zed.dev".into()),
    ]));
    git(&[
        "-c",
        "sequence.editor=sed -i.bak -e s/^pick/edit/",
        "rebase",
        "-i",
        "HEAD~2",
    ])
    .await;
    for (head, outcome) in [
        (first, OperationOutcome::Stopped),
        (second, OperationOutcome::Completed),
    ] {
        assert_eq!(git(&["status", "--porcelain"]).await, "");
        assert!(details.update(&backend, Vec::new()).await);
        assert_eq!(details.operation, Some(GitOperation::Rebase));
        assert_eq!(details.operation_head.as_deref(), Some(head.as_str()));
        assert!(!details.update(&backend, Vec::new()).await);
        assert_eq!(
            backend
                .continue_operation(environment.clone())
                .await
                .expect("continue"),
            outcome
        );
    }
    assert!(details.update(&backend, Vec::new()).await);
    assert_eq!(details.operation, None);
    assert_eq!(details.operation_head, None);
}

#[gpui::test]
async fn external_rebase_stops_notify_without_conflicted_paths(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    cx.run_until_parked();
    let changed = std::rc::Rc::new(std::cell::Cell::new(false));
    let _subscription = cx.update(|cx| {
        let changed = changed.clone();
        cx.subscribe(&repository, move |_, event, _| {
            if matches!(event, RepositoryEvent::StatusesChanged) {
                changed.set(true);
            }
        })
    });
    for head in [Some("first"), Some("second"), None] {
        fs.with_git_state(Path::new(util::path!("/project/.git")), true, |state| {
            state.fork_operations.operation_in_progress = head.map(|_| GitOperation::Rebase);
            if let Some(head) = head {
                state.refs.insert("REBASE_HEAD".into(), head.into());
            } else {
                state.refs.remove("REBASE_HEAD");
            }
        })
        .expect("simulate external rebase");
        cx.run_until_parked();
        assert!(changed.replace(false));
        repository.read_with(cx, |repository, _| {
            assert_eq!(
                repository.merge.operation,
                head.map(|_| GitOperation::Rebase)
            );
            assert_eq!(repository.merge.operation_head.as_deref(), head);
            assert!(repository.merge.merge_heads_by_conflicted_path.is_empty());
        });
    }
}

#[gpui::test]
async fn hard_reset_restores_tracked_files_and_preserves_untracked_files(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let root = Path::new(util::path!("/project"));
    let dot_git = root.join(".git");
    fs.set_head_for_repo(&dot_git, &[("tracked", "original".into())], "original");
    fs.set_index_for_repo(
        &dot_git,
        &[("tracked", "edited".into()), ("added", "new".into())],
    );
    fs.insert_tree(
        root,
        json!({"tracked": "dirty", "added": "new", "untracked": "keep"}),
    )
    .await;
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert!(repository.status_for_path(&repo_path("tracked")).is_some());
    });
    fs.pause_events();

    repository
        .update(cx, |repository, cx| {
            repository.hard_reset("HEAD".into(), cx)
        })
        .await
        .expect("reset job")
        .expect("hard reset");

    assert_eq!(
        fs.load(&root.join("tracked"))
            .await
            .expect("read tracked file"),
        "original"
    );
    assert!(!fs.is_file(&root.join("added")).await);
    assert_eq!(
        fs.load(&root.join("untracked"))
            .await
            .expect("read untracked file"),
        "keep"
    );
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| {
        assert_eq!(repository.status_for_path(&repo_path("tracked")), None);
    });
    fs.unpause_events_and_flush();
}

#[gpui::test]
async fn detached_checkout_clears_branch_and_keeps_previous_tip(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let root = Path::new(util::path!("/project"));
    let dot_git = root.join(".git");
    fs.set_branch_name(&dot_git, Some("main"));
    fs.set_head_for_repo(&dot_git, &[("nested/file", "old".into())], "first");
    let delegate = AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {});
    repository
        .update(cx, |repository, cx| {
            repository.commit(
                "delete nested file".into(),
                None,
                CommitOptions::default(),
                delegate,
                cx,
            )
        })
        .await
        .expect("commit job")
        .expect("commit deletion");
    let tip = repository
        .update(cx, |repository, _| repository.head_sha())
        .await
        .expect("head job")
        .expect("read head")
        .expect("current tip");
    fs.with_git_state(&dot_git, true, |state| {
        state
            .refs
            .insert("refs/heads/target".into(), "first".into());
    })
    .expect("set branch target");
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| assert!(repository.branch.is_some()));
    fs.pause_events();

    repository
        .update(cx, |repository, cx| {
            repository.checkout_detached("target".into(), cx)
        })
        .await
        .expect("checkout job")
        .expect("detach at target branch");
    cx.run_until_parked();
    repository.read_with(cx, |repository, _| assert!(repository.branch.is_none()));
    fs.unpause_events_and_flush();
    let detached = repository
        .update(cx, |repository, _| repository.head_sha())
        .await
        .expect("head job")
        .expect("read detached head");
    assert_eq!(detached.as_deref(), Some("first"));
    assert_eq!(
        fs.load(&root.join("nested/file"))
            .await
            .expect("restored file"),
        "old"
    );
    let diff = repository
        .read_with(cx, |repository, cx| {
            repository.load_range_diff("target".into(), tip.clone(), cx)
        })
        .await
        .expect("compare with outgoing HEAD");
    assert_eq!(diff.files.len(), 1);
    repository
        .update(cx, |repository, cx| repository.checkout_detached(tip, cx))
        .await
        .expect("checkout job")
        .expect("return to outgoing HEAD");
    assert!(!fs.is_file(&root.join("nested/file")).await);
}

#[gpui::test]
async fn range_diff_reads_both_versions_while_a_job_is_blocked(cx: &mut TestAppContext) {
    init_test(cx);
    let (fs, _project, repository) = setup_repository(cx, &[]).await;
    let dot_git = Path::new(util::path!("/project/.git"));
    fs.set_head_for_repo(dot_git, &[("tracked", "old".into())], "base");
    fs.set_index_for_repo(dot_git, &[("tracked", "new".into())]);
    let delegate = AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {});
    repository
        .update(cx, |repository, cx| {
            repository.commit("new".into(), None, CommitOptions::default(), delegate, cx)
        })
        .await
        .expect("commit job")
        .expect("commit staged changes");

    let (release, held) = oneshot::channel::<()>();
    let job = repository.update(cx, |repository, _| {
        repository.send_job("hold", None, move |_, _| held)
    });
    let diff = repository.read_with(cx, |repository, cx| {
        repository.load_range_diff("base".into(), "HEAD".into(), cx)
    });
    cx.run_until_parked();
    let diff = diff
        .now_or_never()
        .expect("range read waited on job queue")
        .expect("read range");
    let [file] = diff.files.as_slice() else {
        panic!("unexpected changes: {:?}", diff.files);
    };
    assert_eq!(file.path, repo_path("tracked"));
    assert_eq!(file.old_text.as_deref(), Some("old"));
    assert_eq!(file.new_text.as_deref(), Some("new"));
    release.send(()).expect("release job");
    job.await.expect("queued job").expect("job completed");
}

#[gpui::test]
async fn range_diff_shares_object_read_limit(cx: &mut TestAppContext) {
    init_test(cx);
    let (gate, repository, oids) = setup_gated_blob_reads(cx, MAX_CONCURRENT_OBJECT_READS).await;
    let _holding = oids
        .iter()
        .map(|oid| {
            repository.read_with(cx, |repository, cx| repository.load_blob_content(*oid, cx))
        })
        .collect::<Vec<_>>();
    cx.run_until_parked();
    assert_eq!(gate.waiting(), MAX_CONCURRENT_OBJECT_READS);
    let mut diff = repository.read_with(cx, |repository, cx| {
        repository.load_range_diff("missing".into(), "HEAD".into(), cx)
    });
    cx.run_until_parked();
    assert!((&mut diff).now_or_never().is_none());
    assert!(gate.release(*oids.first().expect("held read")));
    cx.run_until_parked();
    let error = diff
        .now_or_never()
        .expect("range read still blocked")
        .expect_err("unknown commit");
    assert!(error.to_string().contains("missing"));
    gate.open();
}

#[gpui::test]
async fn remote_repository_rejects_fork_operations(cx: &mut TestAppContext) {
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

    repository.update(cx, |repository, cx| {
        let next_job = repository.job_id;
        assert_eq!(repository.merge.operation, None);
        use crate::git_store::fork_undo::RecordedOperation;
        for operation in [
            RecordedOperation::Merge("topic".into()),
            RecordedOperation::Discard(Default::default()),
        ] {
            let error = repository
                .run_recorded(operation, cx)
                .now_or_never()
                .expect("immediate rejection")
                .expect("receive rejection")
                .expect_err("remote recorded operation");
            assert_eq!(error.to_string(), "Not supported in remote projects");
        }
        for receiver in [
            repository.merge("topic".into(), cx),
            repository.cherry_pick(vec!["topic".into()], cx),
            repository.revert(vec!["topic".into()], cx),
            repository.continue_operation(cx),
            repository.skip_operation(cx),
            repository.abort_operation(cx),
        ] {
            let error = receiver
                .now_or_never()
                .expect("immediate rejection")
                .expect("receive rejection")
                .expect_err("remote operation");
            assert_eq!(error.to_string(), "Not supported in remote projects");
        }
        for receiver in [
            repository.undo(None, cx),
            repository.hard_reset("HEAD".into(), cx),
            repository.checkout_detached("HEAD".into(), cx),
            repository.resolve_conflict(repo_path("tracked"), ConflictResolution::Ours, cx),
        ] {
            let error = receiver
                .now_or_never()
                .expect("remote rejection should be immediate")
                .expect("receive rejection")
                .expect_err("remote mutation");
            assert_eq!(error.to_string(), "Not supported in remote projects");
        }
        assert_eq!(repository.job_id, next_job);
    });
    let error = repository
        .read_with(cx, |repository, cx| {
            repository.load_conflict_stages(repo_path("tracked"), cx)
        })
        .await
        .expect_err("remote conflict read");
    assert_eq!(error.to_string(), "Not supported in remote projects");
    let error = repository
        .read_with(cx, |repository, cx| {
            repository.load_range_diff("base".into(), "head".into(), cx)
        })
        .await
        .expect_err("remote range diff");
    assert_eq!(error.to_string(), "Not supported in remote projects");
}
