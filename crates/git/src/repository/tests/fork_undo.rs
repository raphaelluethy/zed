use super::*;

#[gpui::test]
async fn undo_only_moves_the_expected_tip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    git_command(path, ["commit", "--allow-empty", "-m", "first"]);
    let first = git_command_output(path, ["rev-parse", "HEAD"]);
    git_command(path, ["commit", "--allow-empty", "-m", "second"]);
    let second = git_command_output(path, ["rev-parse", "HEAD"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");

    repository
        .compare_and_swap_ref("refs/heads/main", &first, &second)
        .await
        .expect("restore tip");
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), first);
    git_command(path, ["commit", "--allow-empty", "-m", "third"]);
    let third = git_command_output(path, ["rev-parse", "HEAD"]);
    repository
        .compare_and_swap_ref("refs/heads/main", &first, &second)
        .await
        .expect_err("ref moved");
    assert_eq!(git_command_output(path, ["rev-parse", "HEAD"]), third);
}
