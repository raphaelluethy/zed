use crate::ProjectSymbolsDelegate;
use futures::StreamExt;
use gpui::{TestAppContext, VisualContext};
use language::FakeLspAdapter;
use picker::{Picker, PickerDelegate};
use project::Project;
use serde_json::json;
use util::path;
use workspace::{AppState, MultiWorkspace};

#[gpui::test]
async fn detached_queries_skip_empty_and_track_replacements(cx: &mut TestAppContext) {
    let state = cx.update(|cx| {
        let state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        state
    });
    state
        .fs
        .as_fake()
        .insert_tree(path!("/dir"), json!({ "test.rs": "" }))
        .await;
    let project = Project::test(state.fs.clone(), [path!("/dir").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(language::rust_lang());
    let mut servers = languages.register_fake_lsp("Rust", FakeLspAdapter::default());
    let _buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/dir/test.rs"), cx)
        })
        .await
        .expect("open test.rs");
    let server = servers.next().await.expect("start Rust server");
    let mut requests =
        server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(|params, _| async move {
            if params.query == "error" {
                anyhow::bail!("server unavailable");
            }
            Ok(None)
        });
    let (root, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().downgrade());
    let _standalone = cx.new_window_entity(|window, cx| {
        let delegate = ProjectSymbolsDelegate::new(workspace.clone(), project.clone());
        Picker::uniform_list(delegate, window, cx)
    });
    cx.run_until_parked();
    assert!(requests.try_recv().is_ok());

    let detached = cx.new_window_entity(|window, cx| {
        let delegate = ProjectSymbolsDelegate::new(workspace, project).skip_empty_queries();
        Picker::uniform_list(delegate, window, cx)
    });
    cx.run_until_parked();
    assert!(requests.try_recv().is_err());
    detached.update_in(cx, |picker, window, cx| {
        picker.update_matches("one".into(), window, cx);
        picker.update_matches("missing".into(), window, cx);
        assert!(picker.delegate.is_updating_matches());
    });
    cx.run_until_parked();
    detached.read_with(cx, |picker, _| {
        assert!(!picker.delegate.is_updating_matches());
        assert_eq!(picker.delegate.match_count(), 0);
    });
    detached.update_in(cx, |picker, window, cx| {
        picker.set_query("error", window, cx)
    });
    cx.run_until_parked();
    assert!(!detached.read_with(cx, |picker, _| picker.delegate.is_updating_matches()));
}
