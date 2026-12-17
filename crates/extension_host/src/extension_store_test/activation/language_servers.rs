use super::*;

pub(crate) async fn check_language_server_reenable(
    project: &Entity<Project>,
    buffer: Entity<language::Buffer>,
    handle: project::lsp_store::OpenLspBufferHandle,
    project_dir: &Path,
    cx: &mut TestAppContext,
) {
    let events =
        cx.update(|cx| extension::ExtensionEvents::try_global(cx).expect("extension events"));
    let toggle = async |disabled, cx: &mut TestAppContext| {
        let mut changes = cx.events(&events);
        set_disabled("test-extension", disabled, cx);
        futures::select! {
            _ = async {
                while !matches!(changes.next().await.expect("activation event"), extension::Event::ExtensionsInstalledChanged) {}
            }.fuse() => {},
            _ = cx.executor().timer(Duration::from_secs(5)).fuse() => panic!("timed out waiting for activation"),
        }
        cx.run_until_parked();
    };
    let server_count = |cx: &TestAppContext| {
        project.read_with(cx, |project, cx| {
            project.language_server_statuses(cx).count()
        })
    };
    let await_registration = async |buffer: &Entity<language::Buffer>, cx: &TestAppContext| {
        let registration = project.condition::<project::Event>(cx, |project, cx| {
            project
                .lsp_store()
                .read(cx)
                .language_server_ids_for_opened_buffer(buffer.read(cx).remote_id())
                .is_some_and(|servers| servers.len() == 1)
        });
        futures::select! {
            _ = registration.fuse() => {},
            _ = cx.executor().timer(Duration::from_secs(5)).fuse() => panic!("timed out waiting for buffer registration"),
        }
    };
    await_registration(&buffer, cx).await;
    assert_eq!(server_count(cx), 1);
    toggle(true, cx).await;
    assert_eq!(server_count(cx), 0);
    toggle(false, cx).await;
    await_registration(&buffer, cx).await;

    toggle(true, cx).await;
    drop((handle, buffer));
    toggle(false, cx).await;
    assert_eq!(server_count(cx), 0);
    let (new_buffer, _new_handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(project_dir.join("new.gleam"), cx)
        })
        .await
        .expect("open new buffer");
    await_registration(&new_buffer, cx).await;
    assert_eq!(server_count(cx), 1);

    project.update(cx, |project, cx| {
        project.stop_language_servers_for_buffers(vec![new_buffer.clone()], HashSet::default(), cx);
    });
    cx.run_until_parked();
    assert_eq!(server_count(cx), 0);
    toggle(true, cx).await;
    toggle(false, cx).await;
    cx.condition(&new_buffer, |buffer, _| {
        buffer
            .language()
            .is_some_and(|language| language.name() == LanguageName::new_static("Gleam"))
    })
    .await;
    cx.run_until_parked();
    project.read_with(cx, |project, cx| {
        let store = project.lsp_store();
        for worktree in project.worktrees(cx) {
            assert!(
                !store
                    .read(cx)
                    .has_language_server_seed_for_worktree(worktree.read(cx).id())
            );
        }
    });
}

#[gpui::test]
async fn disabling_extension_keeps_same_name_builtin_server_running(cx: &mut TestAppContext) {
    use extension::ExtensionLanguageServerProxy;

    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/project", json!({"main.rs": ""})).await;
    let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
    let (languages, store) = project.read_with(cx, |project, _| {
        (project.languages().clone(), project.lsp_store())
    });
    languages.add(language::rust_lang());
    let mut servers = languages.register_fake_lsp(
        "Rust",
        language::FakeLspAdapter {
            name: "builtin",
            ..Default::default()
        },
    );
    let (_buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(Path::new("/project/main.rs"), cx)
        })
        .await
        .expect("open Rust buffer");
    let _server = servers.next().await.expect("built-in server");
    cx.run_until_parked();
    let server_ids = |cx: &TestAppContext| {
        project.read_with(cx, |project, cx| {
            project
                .language_server_statuses(cx)
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        })
    };
    let original = server_ids(cx);
    assert_eq!(original.len(), 1);

    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(
        LspAccess::ViaLspStore(store.downgrade()),
        proxy.clone(),
        languages.clone(),
    );
    fs.insert_tree(
        "/extensions/installed/fake-extension",
        json!({"extension.toml": r#"
            id = "fake-extension"
            name = "Fake Extension"
            version = "1.0.0"
            schema_version = 1
            [language_servers.builtin]
            language = "Rust"
        "#}),
    )
    .await;
    let _store = create_extension_store_with(fs, proxy.clone(), cx);
    let language = LanguageName::new_static("Rust");
    let name = LanguageServerName("builtin".into());
    proxy.register_language_server(
        Arc::new(FakeExtension("fake-extension")),
        name.clone(),
        language.clone(),
    );
    assert_eq!(languages.lsp_adapters(&language).len(), 1);
    set_disabled("fake-extension", true, cx);
    assert_eq!(server_ids(cx), original);
    assert!(
        languages
            .lsp_adapter(&language, &name)
            .is_some_and(|adapter| !adapter.adapter.is_extension())
    );
}

#[gpui::test]
async fn remote_server_stops_on_upgrade_and_uninstall_but_not_disable(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (options, server, _) = RemoteClient::fake_server(cx, server_cx);
    let stops = server_cx.new(|_| Vec::<proto::StopLanguageServers>::new());
    server.subscribe_to_entity(proto::REMOTE_SERVER_PROJECT_ID, &stops);
    server.add_entity_message_handler::<proto::UpdateUserSettings, Vec<proto::StopLanguageServers>, _, _>(
        |_, _, _| async { Ok(()) },
    );
    server.add_request_handler(
        stops.downgrade(),
        |_, _: TypedEnvelope<proto::Ping>, _| async { Ok(proto::Ack {}) },
    );
    server.add_request_handler(
        stops.downgrade(),
        |stops, request: TypedEnvelope<proto::StopLanguageServers>, mut cx| async move {
            stops.update(&mut cx, |stops, _| stops.push(request.payload));
            Ok(proto::Ack {})
        },
    );
    let remote = RemoteClient::connect_mock(options, cx).await;
    let fs = FakeFs::new(cx.executor());
    let local = Project::test(fs.clone(), [], cx).await;
    let languages = Arc::new(LanguageRegistry::test(cx.executor()));
    let project = cx.update(|cx| {
        Project::remote(
            remote,
            local.read(cx).client(),
            managed_resources(cx),
            local.read(cx).user_store(),
            languages.clone(),
            fs.clone(),
            false,
            cx,
        )
    });
    let proxy = Arc::new(ExtensionHostProxy::new());
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    language_extension::init(
        LspAccess::ViaWorkspaces(Arc::new(move |_| Ok(vec![lsp_store.clone()]))),
        proxy.clone(),
        languages,
    );
    let manifest = r#"
        id = "example"
        name = "Example"
        version = "1.0.0"
        schema_version = 1
        [language_servers.example-lsp]
        language = "Example"
    "#;
    let path = "/extensions/installed/example/extension.toml";
    fs.insert_tree(
        "/extensions/installed/example",
        json!({"extension.toml": manifest}),
    )
    .await;
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    let assert_stops = |expected| {
        stops.read_with(server_cx, |stops, _| {
            assert_eq!(stops.len(), expected);
            for stop in stops {
                assert!(!stop.all);
                assert!(stop.buffer_ids.is_empty());
                assert_eq!(
                    stop.also_servers,
                    [proto::LanguageServerSelector {
                        selector: Some(proto::language_server_selector::Selector::Name(
                            "example-lsp".into()
                        )),
                    }]
                );
            }
        })
    };
    assert_stops(0);
    set_disabled("example", true, cx);
    assert_stops(0);
    set_disabled("example", false, cx);
    assert_stops(0);
    fs.insert_file(path, manifest.replace("1.0.0", "2.0.0").into_bytes())
        .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_stops(1);
    let task = store.update(cx, |store, cx| {
        store.uninstall_extension("example".into(), cx)
    });
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    task.await.expect("uninstall example");
    assert_stops(2);
}
