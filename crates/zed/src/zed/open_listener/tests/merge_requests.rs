use super::*;

#[gpui::test]
async fn merge_exit_status_follows_the_file_on_disk_at_close(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let root = Path::new(path!("/merge"));
    app_state
        .fs
        .as_fake()
        .insert_tree(
            root,
            json!({
                "remote": "remote\n", "local": "local\n", "base": "base\n", "merged": "manual\n"
            }),
        )
        .await;
    for (save, output, expected) in [
        (false, "manual\n", 1),
        (true, "manual\n", 0),
        (true, "<<<<<<< unresolved\n", 1),
    ] {
        let request = CliRequest::Merge {
            paths: Box::new(["remote", "local", "base", "merged"].map(|name| root.join(name))),
            open_behavior: cli::OpenBehavior::ExistingWindow,
        };
        let (send, responses) = std::sync::mpsc::channel();
        let state = app_state.clone();
        let handler = cx.spawn(|mut cx| async move {
            handle_cli_request(
                request,
                mpsc::unbounded().1,
                Box::new(SyncResponseSender(send)),
                state,
                &mut cx,
            )
            .await;
        });
        cx.run_until_parked();
        assert!(
            !responses
                .try_iter()
                .any(|response| matches!(response, CliResponse::Exit { .. }))
        );
        let window = cx
            .windows()
            .into_iter()
            .find_map(|window| window.downcast::<MultiWorkspace>())
            .expect("merge window");
        if save {
            window
                .update(cx, |multi, window, cx| {
                    multi.workspace().update(cx, |workspace, cx| {
                        workspace.save_active_item(workspace::pane::SaveIntent::Save, window, cx)
                    })
                })
                .expect("window")
                .await
                .expect("save");
            cx.run_until_parked();
            app_state
                .fs
                .as_fake()
                .insert_file(root.join("merged"), output.as_bytes().to_vec())
                .await;
        }
        window
            .update(cx, |multi, window, cx| {
                assert!(multi.workspace().read(cx).active_item(cx).is_some());
                window.remove_window();
            })
            .expect("window");
        handler.await;
        let exit = responses.try_iter().find_map(|response| match response {
            CliResponse::Exit { status } => Some(status),
            _ => None,
        });
        assert_eq!(exit, Some(expected));
    }
}
