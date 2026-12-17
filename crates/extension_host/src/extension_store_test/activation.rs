use super::*;
use crate::{ExtensionSettings, ExtensionStatus};
use settings::Settings;

mod debug_sessions;
mod language_servers;
pub(super) use language_servers::check_language_server_reenable;

fn set_disabled(id: &str, disabled: bool, cx: &mut TestAppContext) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings
                .extension
                .disabled_extensions
                .insert(id.into(), disabled);
        });
    });
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
}

#[gpui::test]
async fn snippets_follow_extension_activation_and_uninstall(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let (proxy, registry) = cx.update(|cx| {
        project::snippet_provider::init(cx);
        (
            ExtensionHostProxy::global(cx),
            project::snippet_provider::SnippetRegistry::global(cx),
        )
    });
    for id in ["first", "second", "third"] {
        let snippet = json!({id: {"body": id}}).to_string();
        fs.insert_tree(
            format!("/extensions/installed/{id}"),
            json!({
                "extension.toml": format!(r#"
                    id = "{id}"
                    name = "{id}"
                    version = "1.0.0"
                    schema_version = 1
                    snippets = ["ruby.json", "snippets.json"]
                "#),
                "ruby.json": snippet,
                "snippets.json": snippet,
            }),
        )
        .await;
    }
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    let names = || {
        [Some("ruby".into()), None].map(|kind| {
            registry
                .get_snippets(&kind)
                .iter()
                .map(|snippet| snippet.name.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(names(), [["first", "second", "third"]; 2]);

    fs.insert_tree(
        "/extensions/installed/first",
        json!({
            "extension.toml": r#"
            id = "first"
            name = "first"
            version = "2.0.0"
            schema_version = 1
            snippets = "ruby.json"
        "#,
            "ruby.json": r#"{"replacement": {"body": "updated"}}"#,
        }),
    )
    .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    let [ruby, global] = names();
    assert_eq!(ruby, ["replacement", "second", "third"]);
    assert_eq!(global, ["second", "third"]);

    set_disabled("first", true, cx);
    assert_eq!(names(), [["second", "third"]; 2]);
    set_disabled("first", false, cx);
    let [ruby, global] = names();
    assert_eq!(ruby, ["second", "third", "replacement"]);
    assert_eq!(global, ["second", "third"]);

    let uninstall = store.update(cx, |store, cx| {
        store.uninstall_extension("first".into(), cx)
    });
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    uninstall.await.expect("uninstall extension");
    assert_eq!(names(), [["second", "third"]; 2]);
}

#[gpui::test]
async fn disabled_extension_stays_installed_across_updates_and_restart(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let proxy = Arc::new(ExtensionHostProxy::new());
    let themes = Arc::new(ThemeRegistry::new(Box::new(())));
    theme_extension::init(proxy.clone(), themes.clone(), cx.executor());
    let languages = Arc::new(LanguageRegistry::test(cx.executor()));
    language_extension::init(LspAccess::Noop, proxy.clone(), languages.clone());
    let manifest = r#"
        id = "example"
        name = "Example"
        version = "1.0.0"
        schema_version = 1
        [grammars.example]
        repository = "https://example.org/grammar"
        rev = "v1"
    "#;
    fs.insert_tree(
        "/extensions/installed/example",
        json!({
            "extension.toml": manifest,
            "languages": {"example": {"config.toml": r#"
                name = "Example"
                grammar = "example"
                path_suffixes = ["ex"]
            "#}},
            "themes": {"example.json": r#"{
                "name": "Example", "author": "Test",
                "themes": [{"name": "Example Dark", "appearance": "dark", "style": {}}]
            }"#},
            "icon_themes": {"icons.json": r#"{
                "name": "Example", "author": "Test",
                "themes": [{"name": "Example Icons", "appearance": "dark"}]
            }"#}
        }),
    )
    .await;
    let check_loaded = |store: &Entity<ExtensionStore>, loaded, cx: &TestAppContext| {
        store.read_with(cx, |store, _| {
            let index = &store.extension_index;
            assert_eq!(
                index.languages.contains_key(&LanguageName::new("Example")),
                loaded
            );
            assert_eq!(index.themes.contains_key("Example Dark"), loaded);
            assert_eq!(index.icon_themes.contains_key("Example Icons"), loaded);
        });
        assert_eq!(
            languages.language_name_for_extension("ex").is_some(),
            loaded
        );
        assert_eq!(
            languages.grammar_names().contains(&"example".into()),
            loaded
        );
        assert_eq!(themes.get("Example Dark").is_ok(), loaded);
        assert_eq!(themes.get_icon_theme("Example Icons").is_ok(), loaded);
    };
    let store = create_extension_store_with(fs.clone(), proxy.clone(), cx);
    let index_path = Path::new("/extensions/index.json");
    let read_cache = async |disabled_ids: &[&str]| {
        let contents = fs.load(index_path).await.expect("saved extension index");
        assert!(!contents.contains("\"disabled\""));
        let mut cache: serde_json::Value = serde_json::from_str(&contents).expect("cached index");
        if disabled_ids.is_empty() {
            assert!(cache.get("displaced").is_none());
        } else {
            let displaced = cache
                .as_object_mut()
                .expect("index object")
                .remove("displaced");
            assert_eq!(
                displaced.expect("disabled snapshot")["disabled_ids"],
                json!(disabled_ids)
            );
        }
        cache
    };
    let original = read_cache(&[]).await;
    check_loaded(&store, true, cx);
    set_disabled("example", true, cx);
    check_loaded(&store, false, cx);
    assert_eq!(read_cache(&["example"]).await, original);

    fs.insert_file(
        "/extensions/installed/example/extension.toml",
        manifest.replace("1.0.0", "2.0.0").into_bytes(),
    )
    .await;
    let upgrade = store.update(cx, |store, cx| store.reload(Some("example".into()), cx));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    upgrade.await;
    cx.run_until_parked();
    check_loaded(&store, false, cx);
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.extension_status("example"),
            ExtensionStatus::Installed("2.0.0".into())
        );
        assert!(
            store
                .installed_extensions()
                .get("example")
                .is_some_and(|entry| entry.disabled)
        );
        assert!(store.path_to_extension_theme("Example Dark").is_none());
        assert!(
            store
                .path_to_extension_icon_theme("Example Icons")
                .is_none()
        );
        assert!(store.extension_themes("example").next().is_none());
        assert!(store.extension_icon_themes("example").next().is_none());
    });
    let index = read_cache(&["example"]).await;
    assert!(index["languages"].get("Example").is_some());
    assert!(index["themes"].get("Example Dark").is_some());
    assert!(index["icon_themes"].get("Example Icons").is_some());

    drop(store);
    let reads = fs.read_dir_call_count();
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    assert_eq!(fs.read_dir_call_count(), reads);
    check_loaded(&store, false, cx);
    set_disabled("example", false, cx);
    check_loaded(&store, true, cx);
    assert_eq!(read_cache(&[]).await, index);
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.extension_status("example"),
            ExtensionStatus::Installed("2.0.0".into())
        );
    });
}

#[gpui::test]
async fn disabled_winner_falls_back_after_reload_and_cached_start(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    for (id, color) in [
        ("first", "#ff0000"),
        ("middle", "#00ff00"),
        ("winner", "#0000ff"),
    ] {
        insert_language_extension(&fs, id, "Shared", id).await;
        fs.insert_tree(
            format!("/extensions/installed/{id}/themes"),
            json!({
                "shared.json": json!({
                    "name": "Shared", "author": "Test",
                    "themes": [{"name": "Shared Dark", "appearance": "dark", "style": {"background": color}}]
                }).to_string()
            }),
        )
        .await;
    }
    let start = |cx: &mut TestAppContext| {
        let proxy = Arc::new(ExtensionHostProxy::new());
        let themes = Arc::new(ThemeRegistry::new(Box::new(())));
        theme_extension::init(proxy.clone(), themes.clone(), cx.executor());
        let languages = Arc::new(LanguageRegistry::test(cx.executor()));
        language_extension::init(LspAccess::Noop, proxy.clone(), languages.clone());
        (
            create_extension_store_with(fs.clone(), proxy, cx),
            languages,
            themes,
        )
    };
    let background = |themes: &ThemeRegistry| {
        themes
            .get("Shared Dark")
            .expect("active theme")
            .colors()
            .background
    };
    let (store, languages, themes) = start(cx);
    let shared = Some(LanguageName::new("Shared"));
    assert_eq!(languages.language_name_for_extension("winner"), shared);
    assert_eq!(background(&themes), gpui::rgb(0x0000ff).into());
    set_disabled("winner", true, cx);
    assert_eq!(background(&themes), gpui::rgb(0x00ff00).into());
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.extension_themes("middle").next().map(AsRef::as_ref),
            Some("Shared Dark")
        );
    });
    assert_eq!(languages.language_name_for_extension("winner"), None);
    assert_eq!(languages.language_name_for_extension("middle"), shared);
    set_disabled("middle", true, cx);
    assert_eq!(languages.language_name_for_extension("first"), shared);
    assert_eq!(background(&themes), gpui::rgb(0xff0000).into());
    drop(store);

    let cached_reads = fs.read_dir_call_count();
    let (store, languages, themes) = start(cx);
    assert_eq!(fs.read_dir_call_count(), cached_reads);
    assert_eq!(background(&themes), gpui::rgb(0xff0000).into());
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.extension_themes("first").next().map(AsRef::as_ref),
            Some("Shared Dark")
        );
    });
    assert_eq!(languages.language_name_for_extension("first"), shared);
    assert_eq!(languages.language_name_for_extension("middle"), None);
    assert_eq!(languages.language_name_for_extension("winner"), None);
    let reads = fs.read_dir_call_count();
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings.extension.extension_auto_update = Some(false)
        });
    });
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    cx.run_until_parked();
    assert_eq!(fs.read_dir_call_count(), reads);
    set_disabled("winner", false, cx);
    assert_eq!(languages.language_name_for_extension("winner"), shared);
    assert_eq!(background(&themes), gpui::rgb(0x0000ff).into());
}

#[gpui::test]
async fn disabled_extension_edits_skip_rebuilds(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "first", "First", "one").await;
    insert_language_extension(&fs, "second", "Second", "two").await;
    let store = create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx);
    set_disabled("first", true, cx);
    let reads = fs.read_dir_call_count();
    fs.touch_path("/extensions/installed/first/languages/lang/config.toml")
        .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    cx.run_until_parked();
    assert_eq!(fs.read_dir_call_count() - reads, 0);

    fs.insert_file(
        "/extensions/installed/first/languages/lang/config.toml",
        b"name = \"Edited\"\npath_suffixes = [\"one\"]".to_vec(),
    )
    .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    assert_eq!(fs.read_dir_call_count(), reads);
    set_disabled("first", false, cx);
    store.read_with(cx, |store, _| {
        assert!(
            store
                .extension_index
                .languages
                .contains_key(&LanguageName::new_static("Edited"))
        )
    });
    set_disabled("first", true, cx);
    let reads = fs.read_dir_call_count();
    fs.touch_path("/extensions/installed/second/languages/lang/config.toml")
        .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    cx.run_until_parked();
    assert!(fs.read_dir_call_count() > reads);

    fs.remove_dir(
        Path::new("/extensions/installed/first"),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .expect("remove disabled extension");
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert!(!store.installed_extensions().contains_key("first"))
    });
    insert_language_extension(&fs, "first", "First", "one").await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert!(
            store
                .installed_extensions()
                .get("first")
                .is_some_and(|entry| entry.disabled)
        )
    });
}

#[gpui::test]
async fn reenable_while_closed_refreshes_edited_language_once(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "first", "First", "one").await;
    let start = |cx: &mut TestAppContext| {
        create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx)
    };
    set_disabled("first", true, cx);
    let before = fs.read_dir_call_count();
    let store = start(cx);
    let rebuild_reads = fs.read_dir_call_count() - before;
    assert!(rebuild_reads > 0);

    let reads = fs.read_dir_call_count();
    fs.insert_file(
        "/extensions/installed/first/languages/lang/config.toml",
        b"name = \"Edited\"\npath_suffixes = [\"one\"]".to_vec(),
    )
    .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
    assert_eq!(fs.read_dir_call_count(), reads);
    drop(store);
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |settings| {
            settings.extension.disabled_extensions.clear()
        });
    });
    for expected_reads in [rebuild_reads, 0] {
        let reads = fs.read_dir_call_count();
        let store = start(cx);
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
        store.read_with(cx, |store, _| {
            let languages = &store.extension_index.languages;
            assert!(languages.contains_key(&LanguageName::new_static("Edited")));
            assert!(!languages.contains_key(&LanguageName::new_static("First")));
        });
        assert_eq!(fs.read_dir_call_count() - reads, expected_reads);
    }
}

#[gpui::test]
async fn disjoint_names_skip_cached_rebuilds(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "first", "First", "one").await;
    insert_language_extension(&fs, "second", "Second", "two").await;
    set_disabled("first", true, cx);
    let start = |cx: &mut TestAppContext| {
        create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx)
    };
    drop(start(cx));
    let reads = fs.read_dir_call_count();
    for _ in 0..3 {
        let store = start(cx);
        store.read_with(cx, |store, _| {
            let languages = &store.extension_index.languages;
            assert_eq!(languages.len(), 1);
            assert!(languages.contains_key(&LanguageName::new_static("Second")));
        });
    }
    assert_eq!(fs.read_dir_call_count() - reads, 0);
}

#[gpui::test]
async fn stale_index_with_disabled_winner_rebuilds_once(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "first", "Shared", "one").await;
    insert_language_extension(&fs, "winner", "Shared", "two").await;
    let start = |cx: &mut TestAppContext| {
        create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx)
    };
    let before = fs.read_dir_call_count();
    drop(start(cx));
    let single_rebuild = fs.read_dir_call_count() - before;
    assert!(single_rebuild > 0);

    let path = Path::new("/extensions/index.json");
    let mut legacy: serde_json::Value =
        serde_json::from_str(&fs.load(path).await.expect("cached index")).expect("valid index");
    legacy
        .as_object_mut()
        .expect("index object")
        .remove("displaced");
    fs.insert_file(path, legacy.to_string().into_bytes()).await;
    let reads = fs.read_dir_call_count();
    drop(start(cx));
    assert_eq!(fs.read_dir_call_count(), reads);
    set_disabled("winner", true, cx);
    let check_start = |expected_reads, cx: &mut TestAppContext| {
        let before = fs.read_dir_call_count();
        let store = start(cx);
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION * 2);
        cx.run_until_parked();
        assert_eq!(fs.read_dir_call_count() - before, expected_reads);
        store.read_with(cx, |store, _| {
            let language = store
                .extension_index
                .languages
                .get(&LanguageName::new("Shared"));
            assert_eq!(
                language.map(|entry| entry.extension.as_ref()),
                Some("first")
            );
        });
    };
    check_start(single_rebuild, cx);
    check_start(0, cx);
    fs.touch_path("/extensions/installed").await;
    check_start(single_rebuild, cx);
}

#[gpui::test]
async fn cached_start_rebuilds_once_per_changed_disabled_set(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "first", "Shared", "one").await;
    insert_language_extension(&fs, "winner", "Shared", "two").await;
    insert_remote_relevant_extension(&fs, "server").await;
    let start = |cx: &mut TestAppContext| {
        create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx)
    };
    let before = fs.read_dir_call_count();
    drop(start(cx));
    let single_rebuild = fs.read_dir_call_count() - before;
    assert!(single_rebuild > 0);
    for id in ["first", "winner", "server"] {
        set_disabled(id, true, cx);
        let reads = fs.read_dir_call_count();
        drop(start(cx));
        assert_eq!(fs.read_dir_call_count() - reads, single_rebuild);
        drop(start(cx));
        assert_eq!(fs.read_dir_call_count() - reads, single_rebuild);
    }
}

#[gpui::test]
async fn disabling_one_grammar_provider_keeps_the_other_loaded(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    for id in ["first", "second"] {
        insert_language_extension(&fs, id, id, id).await;
        let manifest = format!(
            r#"
            id = "{id}"
            name = "{id}"
            version = "1.0.0"
            schema_version = 1
            [grammars.shared]
            repository = "https://example.org/grammar"
            rev = "v1"
        "#
        );
        fs.insert_file(
            format!("/extensions/installed/{id}/extension.toml"),
            manifest.into_bytes(),
        )
        .await;
    }
    let proxy = Arc::new(ExtensionHostProxy::new());
    let languages = Arc::new(LanguageRegistry::test(cx.executor()));
    language_extension::init(LspAccess::Noop, proxy.clone(), languages.clone());
    let _store = create_extension_store_with(fs, proxy.clone(), cx);
    let first = languages
        .language_for_name("first")
        .await
        .expect("first language");
    struct RecordingGrammarProxy {
        languages: Arc<LanguageRegistry>,
        paths: Arc<Mutex<Vec<PathBuf>>>,
    }
    impl extension::ExtensionGrammarProxy for RecordingGrammarProxy {
        fn register_grammars(&self, grammars: Vec<(Arc<str>, PathBuf)>) {
            self.paths
                .lock()
                .extend(grammars.iter().map(|(_, path)| path.clone()));
            self.languages.register_wasm_grammars(grammars);
        }
    }
    let paths = Arc::new(Mutex::new(Vec::new()));
    proxy.register_grammar_proxy(RecordingGrammarProxy {
        languages: languages.clone(),
        paths: paths.clone(),
    });
    set_disabled("second", true, cx);
    assert_eq!(
        *paths.lock(),
        [Path::new(
            "/extensions/installed/first/grammars/shared.wasm"
        )]
    );
    assert!(languages.grammar_names().contains(&"shared".into()));
    let surviving = languages
        .language_for_name("first")
        .await
        .expect("still loaded");
    assert!(Arc::ptr_eq(&first, &surviving));
    set_disabled("first", true, cx);
    assert!(!languages.grammar_names().contains(&"shared".into()));
}

#[gpui::test]
async fn disabling_resyncs_without_the_extension(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_remote_relevant_extension(&fs, "example").await;
    insert_language_extension(&fs, "dependency", "example-lang", "ex").await;
    let store = create_extension_store_with(fs, Arc::new(ExtensionHostProxy::new()), cx);
    let (options, server, _) = RemoteClient::fake_server(cx, server_cx);
    let requests = server_cx.new(|_| Vec::<Vec<String>>::new());
    server.add_request_handler::<proto::Ping, _, _, _>(requests.downgrade(), |_, _, _| async {
        Ok(proto::Ack {})
    });
    server.add_request_handler::<proto::SyncExtensions, _, _, _>(
        requests.downgrade(),
        |requests, envelope, mut cx| async move {
            let mut ids = envelope
                .payload
                .extensions
                .into_iter()
                .map(|extension| extension.id)
                .collect::<Vec<_>>();
            ids.sort();
            requests.update(&mut cx, |requests, _| requests.push(ids));
            Ok(proto::SyncExtensionsResponse::default())
        },
    );
    let client = RemoteClient::connect_mock(options, cx).await;
    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    set_disabled("dependency", true, cx);
    set_disabled("example", true, cx);
    set_disabled("example", false, cx);
    requests.read_with(server_cx, |requests, _| {
        assert_eq!(
            requests,
            &[
                vec!["dependency", "example"],
                vec!["example"],
                vec![],
                vec!["example"]
            ]
        );
    });
}

#[gpui::test]
async fn update_requests_include_disabled_opt_ins_and_skip_empty_checks(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    insert_language_extension(&fs, "ordinary", "Ordinary", "one").await;
    insert_language_extension(&fs, "opt-in", "Optional", "two").await;
    let store = create_extension_store_with(fs, Arc::new(ExtensionHostProxy::new()), cx);
    set_disabled("opt-in", true, cx);
    let requests = Arc::new(Mutex::new(Vec::new()));
    store.update(cx, |store, _| {
        store.http_client = FakeHttpClient::create({
            let requests = requests.clone();
            move |request| {
                let uri = request.uri();
                assert_eq!(uri.path(), "/extensions/updates");
                let ids = uri
                    .query()
                    .expect("query")
                    .split('&')
                    .find_map(|part| part.strip_prefix("ids="))
                    .expect("extension ids");
                requests.lock().push(ids.to_owned());
                async { Ok(Response::new(r#"{"data":[]}"#.into())) }
            }
        });
    });
    for opt_in in [true, false] {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.extension.extension_auto_update = Some(false);
                settings
                    .extension
                    .auto_update_extensions
                    .insert("opt-in".into(), opt_in);
            });
        });
        let updates = store
            .update(cx, |store, cx| {
                store.fetch_extensions_with_update_available(cx)
            })
            .await
            .expect("check for updates");
        assert!(updates.is_empty());
        assert_eq!(*requests.lock(), ["opt-in"]);
    }
}

#[gpui::test]
fn auto_update_overrides_apply_in_both_directions(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| assert!(ExtensionSettings::get_global(cx).should_auto_update("ordinary")));

    for default in [false, true] {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.extension.extension_auto_update = Some(default);
                settings
                    .extension
                    .auto_update_extensions
                    .extend([(Arc::from("pinned"), false), (Arc::from("opt-in"), true)]);
                settings
                    .extension
                    .disabled_extensions
                    .insert("ordinary".into(), true);
            });
        });
        cx.update(|cx| {
            let settings = ExtensionSettings::get_global(cx);
            assert_eq!(settings.should_auto_update("ordinary"), default);
            assert!(!settings.should_auto_update("pinned"));
            assert!(settings.should_auto_update("opt-in"));
        });
    }
}
