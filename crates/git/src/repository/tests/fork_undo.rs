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
