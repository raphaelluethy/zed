use super::*;

#[gpui::test]
async fn undo_only_moves_the_expected_tip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    git_command(path, ["commit", "--allow-empty", "-m", "first"]);
    let head = || {
        git_command_output(path, ["rev-parse", "HEAD"])
            .parse::<Oid>()
            .expect("commit ID")
    };
    let first = head();
    git_command(path, ["commit", "--allow-empty", "-m", "second"]);
    let second = head();
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");

    repository
        .compare_and_swap_ref("refs/heads/main", first, second)
        .await
        .expect("restore tip");
    assert_eq!(head(), first);
    git_command(path, ["commit", "--allow-empty", "-m", "third"]);
    let third = head();
    repository
        .compare_and_swap_ref("refs/heads/main", first, second)
        .await
        .expect_err("ref moved");
    assert_eq!(head(), third);
    let attached = repository.undo_head().await.expect("read branch");
    assert_eq!(attached.reference, "refs/heads/main");
    assert_eq!(attached.oid, third);
    git_command(path, ["checkout", "--detach"]);
    let detached = repository.undo_head().await.expect("read detached HEAD");
    assert_eq!(detached.reference, "HEAD");
    assert_eq!(detached.oid, third);
    repository
        .compare_and_swap_ref("HEAD", second, third)
        .await
        .expect("restore detached HEAD");
    assert_eq!(head(), second);
    assert_eq!(
        git_command_output(path, ["rev-parse", "main"]),
        third.to_string()
    );
}

#[gpui::test]
async fn hard_undo_sync_protects_files_created_after_the_clean_check(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("tracked"), "old").expect("write file");
    git_command(path, ["add", "tracked"]);
    git_command(path, ["commit", "-m", "base"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    let after = repository.undo_head().await.expect("base").oid;
    fs::write(path.join("created"), "committed").expect("write file");
    git_command(path, ["add", "created"]);
    git_command(path, ["commit", "-m", "next"]);
    let before = repository.undo_head().await.expect("next").oid;
    git_command(path, ["reset", "--hard", "HEAD^"]);
    repository
        .compare_and_swap_ref("refs/heads/main", before, after)
        .await
        .expect("move tip");
    fs::write(path.join("created"), "local").expect("untracked collision");
    let sync = || repository.sync_after_undo(after, before, RestoreMode::Hard, Arc::default());
    sync().await.expect_err("must not replace untracked file");
    assert_eq!(
        fs::read_to_string(path.join("created")).expect("untracked file"),
        "local"
    );
    fs::remove_file(path.join("created")).expect("clear collision");
    fs::write(path.join("tracked"), "unrelated").expect("local edit");
    sync().await.expect("unrelated changes are safe");
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("unrelated file"),
        "unrelated"
    );
    assert_eq!(
        fs::read_to_string(path.join("created")).expect("restored file"),
        "committed"
    );
}
