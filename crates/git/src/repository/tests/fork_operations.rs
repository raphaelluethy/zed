use super::*;

fn setup_repository(cx: &mut TestAppContext) -> (tempfile::TempDir, RealGitRepository) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository directory");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("tracked"), "initial\n").expect("write tracked file");
    git_command(path, ["add", "tracked"]);
    git_command(path, ["commit", "-m", "initial"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    (directory, repository)
}

#[gpui::test]
async fn hard_reset_moves_branch_and_discards_staged_and_unstaged_changes(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let path = directory.path();
    let initial = git_command_output(path, ["rev-parse", "HEAD"]);
    let file = path.join("tracked");
    fs::write(&file, "second\n").expect("change tracked file");
    git_command(path, ["commit", "-am", "second"]);
    fs::write(&file, "staged\n").expect("write staged version");
    git_command(path, ["add", "tracked"]);
    fs::write(&file, "unstaged\n").expect("write unstaged version");

    repository
        .hard_reset(initial.clone(), Arc::default())
        .await
        .expect("reset to initial commit");

    assert_eq!(
        git_command_output(path, ["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    assert_eq!(git_command_output(path, ["rev-parse", "main"]), initial);
    assert_eq!(
        fs::read_to_string(file).expect("read tracked file"),
        "initial\n"
    );
    assert_eq!(git_command_output(path, ["status", "--porcelain"]), "");
}

#[gpui::test]
async fn rejects_option_like_revisions(cx: &mut TestAppContext) {
    let (directory, repository) = setup_repository(cx);
    let option = "--output=x";
    let error = repository
        .hard_reset(option.into(), Arc::default())
        .await
        .expect_err("invalid revision");
    assert!(
        error
            .to_string()
            .contains("revisions cannot start with '-'")
    );
    assert!(!directory.path().join("x").exists());
}
