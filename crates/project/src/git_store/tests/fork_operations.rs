use super::*;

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

    let error = repository
        .update(cx, |repository, cx| {
            repository.hard_reset("HEAD".into(), cx)
        })
        .await
        .expect("reset job")
        .expect_err("remote hard reset");
    assert_eq!(error.to_string(), "Not supported in remote projects");
    let error = repository
        .update(cx, |repository, cx| {
            repository.checkout_detached("HEAD".into(), cx)
        })
        .await
        .expect("checkout job")
        .expect_err("remote detached checkout");
    assert_eq!(error.to_string(), "Not supported in remote projects");
    let error = repository
        .read_with(cx, |repository, cx| {
            repository.load_range_diff("base".into(), "head".into(), cx)
        })
        .await
        .expect_err("remote range diff");
    assert_eq!(error.to_string(), "Not supported in remote projects");
}
