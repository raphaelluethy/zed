use super::*;
use language::Point;

#[gpui::test]
async fn confirm_jumps_to_matched_symbol(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/dir"),
        json!({ "test.rs": "fn first() {}\nfn target() {}" }),
    )
    .await;
    let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(language::rust_lang());
    let mut servers = languages.register_fake_lsp("Rust", FakeLspAdapter::default());
    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/dir/test.rs"), cx)
        })
        .await
        .expect("open test.rs");
    let server = servers.next().await.expect("start fake language server");
    server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|_, _| async {
        let mut target = symbol("target", path!("/dir/test.rs"));
        target.location.range = lsp::Range::new(lsp::Position::new(1, 3), lsp::Position::new(1, 9));
        Ok(Some(lsp::WorkspaceSymbolResponse::Flat(vec![
            symbol("first", path!("/dir/test.rs")),
            target,
        ])))
    });

    let (root, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let picker = cx.new_window_entity(|window, cx| {
        let delegate = ProjectSymbolsDelegate::new(workspace.downgrade(), project);
        Picker::nonsearchable_uniform_list(delegate, window, cx)
    });
    picker.update_in(cx, |picker, window, cx| {
        picker.update_matches("target".into(), window, cx);
    });
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        let symbol = picker.delegate.symbol_for_match(0).expect("target match");
        assert_eq!(symbol.name, "target");
        assert!(picker.delegate.symbol_for_match(1).is_none());
        picker.delegate.confirm(false, window, cx);
    });
    cx.run_until_parked();
    let editor = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
        .expect("confirm opens an editor");
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        assert_eq!(
            editor.selections.newest::<Point>(&snapshot).head(),
            Point::new(1, 3)
        );
    });
}
