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
}
