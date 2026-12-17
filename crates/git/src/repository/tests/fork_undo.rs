use super::*;

#[gpui::test]
async fn discard_undo_with_crlf_committed_before_text_attributes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    git_command(path, ["config", "core.autocrlf", "false"]);
    let file = path.join("example.txt");
    fs::write(&file, b"original\r\n").expect("write CRLF");
    git_command(path, ["add", "example.txt"]);
    git_command(path, ["commit", "-m", "CRLF"]);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    repository.set_trusted(true);
    let checkout = async || {
        fs::write(&file, b"edited\r\n").expect("edit");
        let backup = repository
            .backup_discard(DiscardPaths {
                all: vec![repo_path("example.txt")],
                ..Default::default()
            })
            .await
            .expect("backup");
        git_command(path, ["checkout", "HEAD", "--", "example.txt"]);
        assert_eq!(fs::read(&file).expect("checkout"), b"original\r\n");
        backup
    };
    for attributes in ["* text=auto\n", "*.txt text\n"] {
        fs::write(path.join(".gitattributes"), attributes).expect("attributes");
        git_command(path, ["add", ".gitattributes"]);
        git_command(path, ["commit", "-m", "attributes"]);
        let backup = checkout()
            .await
            .finish(Ok(()))
            .await
            .expect("record discard");
        repository
            .restore_discard(Arc::new(backup))
            .await
            .expect("undo");
        assert_eq!(fs::read(&file).expect("restored"), b"edited\r\n");
    }

    let backup = checkout().await;
    fs::write(&file, b"concurrent change\r\n").expect("concurrent edit");
    let error = backup.finish(Ok(())).await.err().expect("refuse edit");
    assert!(error.to_string().contains("Files changed while discarding"));
}

#[cfg(unix)]
#[gpui::test]
async fn untracked_undo_refuses_obstructions_and_restores_raw_files_without_head(
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    fs::write(path.join(".gitattributes"), "*.bin text eol=lf\n").expect("attributes");
    fs::create_dir(path.join("sub")).expect("subdirectory");
    let file = path.join("sub/file.bin");
    let link = path.join("link");
    fs::write(&file, b"\x00\xff\r\n").expect("binary file");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).expect("executable");
    symlink("missing", &link).expect("dangling link");
    let backup = repository
        .backup_discard(DiscardPaths {
            untracked: vec![repo_path("link"), repo_path("sub/file.bin")],
            ..Default::default()
        })
        .await
        .expect("backup");
    fs::remove_file(&link).expect("remove link");
    fs::remove_file(&file).expect("remove file");
    fs::remove_dir(path.join("sub")).expect("remove directory");
    let backup = Arc::new(backup.finish(Ok(())).await.expect("record"));
    let undo = || repository.restore_discard(backup.clone());
    symlink(".", path.join("sub")).expect("redirect");
    undo().await.expect_err("redirected parent");
    assert!(!path.join("file.bin").exists());
    fs::remove_file(path.join("sub")).expect("clear symlink");
    fs::create_dir(path.join("sub")).expect("subdirectory");
    fs::write(path.join(".gitignore"), "*.bin\n").expect("ignore");
    fs::write(&file, "later").expect("collision");
    undo().await.expect_err("ignored file");
    assert_eq!(fs::read(&file).expect("later bytes"), b"later");
    assert!(!link.is_symlink());
    fs::remove_file(&file).expect("clear collision");
    undo().await.expect("retry");
    assert_eq!(fs::read(&file).expect("raw"), b"\x00\xff\r\n");
    assert_eq!(
        fs::metadata(&file).expect("mode").permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(fs::read_link(link).expect("link"), Path::new("missing"));
    assert!(git_command_output(path, ["ls-files"]).is_empty());
}

#[gpui::test]
async fn discard_backup_preserves_raw_bytes_and_staging_without_touching_stashes(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("tracked"), "base").expect("base");
    git_command(path, ["add", "tracked"]);
    git_command(path, ["commit", "-m", "base"]);
    fs::write(path.join("tracked"), "staged").expect("staged");
    git_command(path, ["add", "tracked"]);
    fs::write(path.join("other"), "unrelated").expect("other");
    git_command(path, ["add", "other"]);
    fs::write(path.join("tracked"), "unstaged").expect("worktree");
    fs::write(path.join(".gitattributes"), "raw text eol=lf\n").expect("attributes");
    fs::write(path.join("raw"), "one\r\ntwo\r\n").expect("raw");
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    repository.set_trusted(true);
    let backup = repository
        .backup_discard(DiscardPaths {
            unstaged: vec![repo_path("tracked")],
            untracked: vec![repo_path("raw")],
            ..Default::default()
        })
        .await
        .expect("backup");
    let reference = backup.reference().to_owned();
    assert!(reference.starts_with("refs/zed/discard/"));
    let snapshot = git_command_output(path, ["show", "-s", "--format=%T %P %B", &reference]);
    let original = git_command_output(path, ["rev-parse", &reference]);
    backup.keep_for_recovery().await.expect("retain");
    assert_eq!(
        git_command_output(path, ["show", "-s", "--format=%T %P %B", &reference]),
        snapshot
    );
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    for revision in [reference.clone(), format!("{reference}^"), original] {
        let dates = git_command_output(path, ["show", "-s", "--format=%at %ct", &revision]);
        for date in dates.split_whitespace() {
            assert!(
                date.parse::<u64>().expect("timestamp").abs_diff(now) < 60,
                "{dates}"
            );
        }
    }
    drop(backup);
    git_command(path, ["gc", "--prune=now"]);
    assert_eq!(
        git_command_output(path, ["show", &format!("{reference}:raw")]),
        "one\r\ntwo"
    );
    assert_eq!(
        git_command_output(path, ["show", &format!("{reference}^:tracked")]),
        "staged"
    );
    assert_eq!(
        git_command_output(path, ["ls-tree", "--name-only", &format!("{reference}^")]),
        "tracked"
    );
    assert_eq!(git_command_output(path, ["show", ":tracked"]), "staged");
    assert_eq!(
        fs::read_to_string(path.join("tracked")).expect("tracked"),
        "unstaged"
    );
    assert!(git_command_output(path, ["stash", "list"]).is_empty());
}

#[gpui::test]
async fn discard_session_sweeps_only_old_unowned_worktree_refs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("file"), "raw").expect("file");
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("repository");
    let backup = repository
        .backup_discard(DiscardPaths {
            untracked: vec![repo_path("file")],
            ..Default::default()
        })
        .await
        .expect("backup");
    let live = backup.reference();
    let (prefix, _) = live.rsplit_once('/').expect("namespace");
    let old = format!("{prefix}/old");
    let recent = format!("{prefix}/recent");
    let other = "refs/zed/discard/other/old";
    let mut env = checkpoint_author_envs();
    env.insert("GIT_COMMITTER_DATE".into(), "2001-01-01T00:00:00Z".into());
    let oid = repository
        .git_binary()
        .envs(env)
        .run(&["commit-tree", &format!("{live}^{{tree}}"), "-m", "old"])
        .await
        .expect("create old commit");
    for name in [old.as_str(), other] {
        git_command(path, ["update-ref", name, &oid]);
    }
    git_command(path, ["update-ref", &recent, live]);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path.join(".git/zed-discard.lock"))
        .expect("lock");
    lock.try_lock_shared().expect("shared lock");
    drop(
        repository
            .start_discard_session()
            .await
            .expect("second session"),
    );
    assert_eq!(git_command_output(path, ["rev-parse", &old]), oid);
    drop(lock);
    let _session = repository
        .start_discard_session()
        .await
        .expect("first session");
    let refs = git_command_output(
        path,
        ["for-each-ref", "--format=%(refname)", "refs/zed/discard"],
    );
    assert_eq!(
        refs.lines().collect::<HashSet<_>>(),
        HashSet::from([live, recent.as_str(), other])
    );
    DiscardBackup::delete_refs([&backup]).await;
    assert!(git_command_output(path, ["for-each-ref", live]).is_empty());
}

#[gpui::test]
async fn discard_added_before_initial_commit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("create repository");
    let path = directory.path();
    git_init_repo(path);
    fs::write(path.join("added"), "staged").expect("added");
    git_command(path, ["add", "added"]);
    fs::write(path.join("added"), "working").expect("edit");
    let repository =
        RealGitRepository::new(&path.join(".git"), None, Some("git".into()), cx.executor())
            .expect("open repository");
    repository.set_trusted(false);
    let save = || {
        repository.backup_discard(DiscardPaths {
            added: vec![repo_path("added")],
            ..Default::default()
        })
    };
    let backup = save().await.expect("backup");
    assert!(backup.finish(Err(anyhow!("unstage failed"))).await.is_err());
    assert!(git_command_output(path, ["for-each-ref", "refs/zed/discard"]).is_empty());
    let backup = save().await.expect("retry");
    git_command(path, ["reset", "--quiet", "--", "added"]);
    fs::remove_file(path.join("added")).expect("trash");
    let backup = backup.finish(Ok(())).await.expect("record");
    repository
        .restore_discard(Arc::new(backup))
        .await
        .expect("undo");
    assert_eq!(git_command_output(path, ["show", ":added"]), "staged");
    assert_eq!(fs::read(path.join("added")).expect("read"), b"working");
}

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
