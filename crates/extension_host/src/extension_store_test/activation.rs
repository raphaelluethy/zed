use super::*;
use crate::{ExtensionSettings, ExtensionStatus};
use settings::Settings;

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
    let check_loaded = |loaded| {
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
    check_loaded(true);
    set_disabled("example", true, cx);
    check_loaded(false);

    fs.insert_file(
        "/extensions/installed/example/extension.toml",
        manifest.replace("1.0.0", "2.0.0").into_bytes(),
    )
    .await;
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    check_loaded(false);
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
    let index = fs
        .load(Path::new("/extensions/index.json"))
        .await
        .expect("saved extension index");
    assert!(!index.contains("\"disabled\""));
    let cached: ExtensionIndex = serde_json::from_str(&index).expect("upstream extension index");
    assert!(cached.languages.contains_key(&LanguageName::new("Example")));
    assert!(cached.themes.contains_key("Example Dark"));
    assert!(cached.icon_themes.contains_key("Example Icons"));

    drop(store);
    let reads = fs.read_dir_call_count();
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    assert_eq!(fs.read_dir_call_count(), reads);
    check_loaded(false);
    set_disabled("example", false, cx);
    check_loaded(true);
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
    for id in ["first", "middle", "winner"] {
        insert_language_extension(&fs, id, "Shared", id).await;
        fs.insert_tree(
            format!("/extensions/installed/{id}/themes"),
            json!({
                "shared.json": r#"{
                "name": "Shared", "author": "Test",
                "themes": [{"name": "Shared Dark", "appearance": "dark", "style": {}}]
            }"#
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
    let (store, languages, themes) = start(cx);
    let shared = Some(LanguageName::new("Shared"));
    assert_eq!(languages.language_name_for_extension("winner"), shared);
    set_disabled("winner", true, cx);
    assert!(themes.get("Shared Dark").is_ok());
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
    drop(store);

    let (store, languages, themes) = start(cx);
    assert!(themes.get("Shared Dark").is_ok());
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
    let _store = create_extension_store_with(fs, proxy, cx);
    let first = languages
        .language_for_name("first")
        .await
        .expect("first language");
    set_disabled("second", true, cx);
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
    let (options, _counter, syncs) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(options, cx).await;
    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    let synced = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            remote_sync_extension_ids(&store.extension_index)
        })
    };
    assert_eq!(synced(cx), ["dependency", "example"]);

    set_disabled("dependency", true, cx);
    assert_eq!(synced(cx), ["example"]);
    set_disabled("example", true, cx);
    assert_eq!(syncs.load(Ordering::SeqCst), 3);
    assert!(synced(cx).is_empty());
    set_disabled("example", false, cx);
    assert_eq!(syncs.load(Ordering::SeqCst), 4);
    assert_eq!(synced(cx), ["example"]);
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
