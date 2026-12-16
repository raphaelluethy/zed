use super::*;
use dap::{DapRegistry, FakeAdapter, StartDebuggingRequestArguments};
use extension::ExtensionDebugAdapterProviderProxy;
use project::debugger::session::{Session, SessionEndReason, SessionQuirks, SessionStateEvent};

fn boot_session(
    project: &Entity<Project>,
    adapter: &'static str,
    cx: &mut TestAppContext,
) -> (Entity<Session>, gpui::Task<anyhow::Result<()>>) {
    let (store, worktree) = project.read_with(cx, |project, cx| {
        (
            project.dap_store(),
            project.worktrees(cx).next().expect("test worktree"),
        )
    });
    let session = store.update(cx, |store, cx| {
        store.new_session(
            None,
            adapter.into(),
            Default::default(),
            None,
            SessionQuirks::default(),
            cx,
        )
    });
    let binary = DebugAdapterBinary {
        command: Some("fake".into()),
        arguments: Vec::new(),
        envs: HashMap::default(),
        cwd: None,
        connection: None,
        request_args: StartDebuggingRequestArguments {
            request: StartDebuggingRequestArgumentsRequest::Launch,
            configuration: json!({"request": "launch"}),
        },
    };
    let boot = session.update(cx, |session, cx| {
        session.boot(binary, worktree, store.downgrade(), cx)
    });
    (session, boot)
}

async fn start_session(
    project: &Entity<Project>,
    adapter: &'static str,
    cx: &mut TestAppContext,
) -> Entity<Session> {
    let (session, boot) = boot_session(project, adapter, cx);
    boot.await.expect("boot fake adapter");
    cx.run_until_parked();
    assert!(session.read_with(cx, |session, _| session.is_started()));
    session
}

async fn setup(
    cx: &mut TestAppContext,
) -> (
    Entity<Project>,
    Entity<ExtensionStore>,
    Arc<ExtensionHostProxy>,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/project", json!({})).await;
    fs.insert_tree(
        "/extensions/installed/fake-extension",
        json!({
            "extension.toml": r#"
            id = "fake-extension"
            name = "Fake Extension"
            version = "1.0.0"
            schema_version = 1
            [debug_adapters.example]
            [debug_adapters.fake-adapter]
        "#
        }),
    )
    .await;
    let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
    let proxy = Arc::new(ExtensionHostProxy::new());
    cx.update(|cx| debug_adapter_extension::init(proxy.clone(), cx));
    let store = create_extension_store_with(fs, proxy.clone(), cx);
    (project, store, proxy)
}

fn register_adapter(proxy: &ExtensionHostProxy, id: &'static str) {
    let schema = TempTree::new(json!({"schema.json": "{}"}));
    proxy.register_debug_adapter(
        Arc::new(FakeExtension(id)),
        "example".into(),
        &schema.path().join("schema.json"),
    );
}

#[gpui::test]
async fn disable_during_untracked_boot_does_not_start_adapter(cx: &mut TestAppContext) {
    let (project, _store, proxy) = setup(cx).await;
    register_adapter(&proxy, "fake-extension");
    let _intercept = project::debugger::test::intercept_debug_sessions(cx, |_| {});
    let (client, release) = cx.update(Session::pause_next_boot);
    let (session, boot) = boot_session(&project, "example", cx);
    let client = client.await.expect("adapter connected");
    set_disabled("fake-extension", true, cx);
    assert!(session.read_with(cx, |session, _| session.is_terminated()));
    release.send(()).expect("resume boot");
    boot.await.expect("finish cancelled boot");
    assert!(session.read_with(cx, |session, _| session.as_running().is_none()));
    let error = client
        .request::<dap::requests::Threads>(dap::ThreadsArgument {})
        .await
        .expect_err("client was shut down");
    assert_eq!(error.to_string(), "client is closed");
}

#[gpui::test]
async fn disable_and_uninstall_stop_only_extension_debug_sessions(cx: &mut TestAppContext) {
    let (project, store, proxy) = setup(cx).await;
    let registry = cx.update(|cx| DapRegistry::global(cx).clone());
    let register = |id| {
        register_adapter(&proxy, id);
        assert_eq!(
            registry
                .adapter("example")
                .and_then(|adapter| adapter.extension_id())
                .as_deref(),
            Some(id)
        );
    };
    registry.add_adapter(Arc::new(FakeAdapter::new()));
    let _intercept = project::debugger::test::intercept_debug_sessions(cx, |_| {});
    let builtin = start_session(&project, FakeAdapter::ADAPTER_NAME, cx).await;
    for uninstall in [false, true] {
        register("fake-extension");
        let session = start_session(&project, "example", cx).await;
        let mut events = cx.events::<SessionStateEvent, _>(&session);

        proxy.unregister_debug_adapter("example".into());
        for provider in ["fake-extension", "second-extension", "fake-extension"] {
            register(provider);
            cx.update(|cx| {
                extension::ExtensionEvents::try_global(cx)
                    .expect("extension events")
                    .update(cx, |events, cx| {
                        events.emit(extension::Event::ExtensionsInstalledChanged, cx)
                    });
            });
            assert!(
                !session.read_with(cx, |session, _| session.is_terminated()),
                "provider: {provider}"
            );
        }

        if uninstall {
            let task = store.update(cx, |store, cx| {
                store.uninstall_extension("fake-extension".into(), cx)
            });
            cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
            task.await.expect("uninstall extension");
        } else {
            set_disabled("fake-extension", true, cx);
        }
        cx.run_until_parked();
        assert!(registry.adapter("example").is_none());
        session.read_with(cx, |session, cx| {
            assert!(session.is_terminated());
            assert!(
                session
                    .output(Default::default())
                    .0
                    .any(|event| event.output.contains("fake-extension"))
            );
            let dap_store = project.read(cx).dap_store();
            assert!(
                dap_store
                    .read(cx)
                    .session_by_id(session.session_id())
                    .is_none()
            );
            assert_eq!(dap_store.read(cx).sessions().count(), 1);
            assert!(!builtin.read(cx).is_terminated());
            assert!(registry.adapter(FakeAdapter::ADAPTER_NAME).is_some());
        });
        assert_eq!(
            events.try_recv().expect("shutdown event"),
            SessionStateEvent::Shutdown(SessionEndReason::StopRequested)
        );
        if !uninstall {
            set_disabled("fake-extension", false, cx);
        }
    }
}
