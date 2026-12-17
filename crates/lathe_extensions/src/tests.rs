use std::path::{Path, PathBuf};

use super::*;
use anyhow::{Context as _, Result};
use command_palette::CommandPalette;
use command_palette_hooks::{
    CommandPaletteFilter, GlobalCommandPaletteInterceptor, provided_commands,
};
use db::kvp::KeyValueStore;
use extension::{ExtensionHostProxy, ExtensionManifest};
use extension_host::wasm_host::WasmHost;
use fs::{Fs as _, RealFs};
use gpui::{Entity, TestAppContext, UpdateGlobal as _, VisualTestContext, point, px};
use lathe_extension_host::{ApiVersion, Capability::*, Hooks as _, State};
use permissions::{PermissionStore, key};
use picker::PickerDelegate as _;
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace};

const ID: &str = "test-lathe-extension";
const MANIFEST: &str = include_str!("../../../extensions/test-lathe-extension/extension.toml");
const SAVED: &str = r#"{"source":"first","decisions":{"buffer:read":true,"ui:status":false}}"#;

#[test]
fn extension_text_stays_on_one_line() {
    assert_eq!(
        single_line(" \nLathe\u{0}\t  host\u{2028}test\r"),
        "Lathe host test"
    );
    assert_eq!(single_line("\u{202E}abc"), "abc");
    assert_eq!(
        single_line("a\u{2066}b\u{200F}c\u{FEFF} \u{2069} d"),
        "abc d"
    );
}

fn setup(cx: &mut TestAppContext) -> (Arc<AppState>, Entity<ExtensionStore>) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_global(db::AppDatabase::test_new());
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        let app = AppState::test(cx);
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |settings| {
                settings
                    .extension
                    .auto_install_extensions
                    .insert("html".into(), false);
            });
        });
        gpui_tokio::init(cx);
        extension::init(cx);
        extension_host::init(
            ExtensionHostProxy::global(cx),
            app.fs.clone(),
            app.client.clone(),
            app.managed_resources.clone(),
            cx,
        );
        editor::init(cx);
        menu::init();
        workspace::init(app.clone(), cx);
        command_palette::init(cx);
        init(cx);
        (app, ExtensionStore::global(cx))
    })
}

#[gpui::test]
async fn uninstall_without_loading(cx: &mut TestAppContext) {
    let (app, store) = setup(cx);
    app.fs
        .as_fake()
        .insert_tree(
            paths::extensions_dir(),
            serde_json::json!({"installed": {}, "work": {}}),
        )
        .await;
    check_uninstall(&store, cx).await;
}

#[gpui::test]
async fn replacing_dev_extension_clears_grants(cx: &mut TestAppContext) {
    reinstall_dev_extension("second", cx)
        .await
        .expect("different source");
}

#[gpui::test]
async fn dev_reinstall_through_symlinked_path_keeps_grants(cx: &mut TestAppContext) {
    reinstall_dev_extension("alias", cx)
        .await
        .expect("same source");
}

async fn reinstall_dev_extension(parent: &str, cx: &mut TestAppContext) -> Result<()> {
    let (app, store) = setup(cx);
    let fs = RealFs::new(None, cx.executor());
    let work = tempfile::tempdir()?;
    let root = work.path();
    let host = test_host(&app, &store, &fs, root, cx);
    let binary = build_fixtures().await?.join("test_lathe_extension.wasm");
    for folder in ["first", "second"] {
        let source = root.join(folder).join(ID);
        std::fs::create_dir_all(&source)?;
        std::fs::write(source.join("extension.toml"), MANIFEST)?;
        std::fs::copy(&binary, source.join("extension.wasm"))?;
    }
    fs.create_symlink(&root.join("alias"), root.join("first"))
        .await?;
    let first = fs.canonicalize(&root.join("first").join(ID)).await?;
    let database = cx.update(|cx| KeyValueStore::global(cx));
    let saved = serde_json::json!({"source": first, "decisions": {"buffer:read": true, "ui:status": false}});
    database.write_kvp(key(ID), saved.to_string()).await?;
    let async_cx = cx.to_async();
    let load = async |path: &Path| {
        let manifest = ExtensionManifest::load(fs.clone(), path).await?;
        WasmExtension::load(path, &Arc::new(manifest), host.clone(), &async_cx).await
    };
    let installed = root.join("installed");
    fs.create_symlink(&installed, first).await?;
    let original = load(&installed).await?;
    let permissions = cx.update(Permissions::global);
    assert!(permissions.grants().allows(ID, BufferRead));
    original.unload_lathe();
    cx.update(|cx| Permissions::unload(&ID.into(), cx));
    fs.remove_file(&installed, Default::default()).await?;
    fs.create_symlink(&installed, root.join(parent).join(ID))
        .await?;
    let replacement = load(&installed).await?;
    cx.run_until_parked();
    let stored: serde_json::Value =
        serde_json::from_str(&database.read_kvp(&key(ID))?.context("saved permissions")?)?;
    if parent == "alias" {
        assert!(permissions.grants().allows(ID, BufferRead));
        assert_eq!(stored, saved);
    } else {
        assert!(!permissions.grants().allows(ID, BufferRead));
        let second = fs.canonicalize(&root.join("second").join(ID)).await?;
        assert_eq!(
            stored,
            serde_json::json!({"source": second, "decisions": {}})
        );
    }
    replacement.unload_lathe();
    Ok(())
}

#[gpui::test]
async fn replacement_while_closed_clears_grants(cx: &mut TestAppContext) {
    let (_app, _store) = setup(cx);
    let database = cx.update(|cx| KeyValueStore::global(cx));
    database
        .write_kvp(key(ID), SAVED.into())
        .await
        .expect("seed grants");
    let permissions = cx.update(Permissions::global);
    permissions
        .load_grants(&ID.into(), Path::new("second"))
        .expect("load replacement");
    assert!(!permissions.grants().allows(ID, BufferRead));
    cx.run_until_parked();
    let row = database
        .read_kvp(&key(ID))
        .expect("query grants")
        .expect("rewritten row");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&row).expect("permissions"),
        serde_json::json!({"source": "second", "decisions": {}})
    );
}

#[gpui::test]
async fn uninstall_disabled_extension(cx: &mut TestAppContext) {
    let (app, store) = setup(cx);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |settings| {
                settings
                    .extension
                    .disabled_extensions
                    .insert(ID.into(), true);
            });
        });
    });
    let directory = paths::extensions_dir().join("installed").join(ID);
    app.fs
        .as_fake()
        .insert_tree(paths::extensions_dir().join("work"), serde_json::json!({}))
        .await;
    app.fs
        .as_fake()
        .insert_tree(
            &directory,
            serde_json::json!({"extension.toml": MANIFEST, "extension.wasm": ""}),
        )
        .await;
    cx.executor()
        .advance_clock(extension_host::RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert!(
            store
                .installed_extensions()
                .get(ID)
                .is_some_and(|entry| entry.disabled)
        );
    });
    check_uninstall(&store, cx).await;
}

async fn check_uninstall(store: &Entity<ExtensionStore>, cx: &mut TestAppContext) {
    let database = cx.update(|cx| KeyValueStore::global(cx));
    database
        .write_kvp(key(ID), SAVED.into())
        .await
        .expect("seed grants");
    let task = store.update(cx, |store, cx| store.uninstall_extension(ID.into(), cx));
    cx.executor()
        .advance_clock(extension_host::RELOAD_DEBOUNCE_DURATION);
    task.await.expect("uninstall");
    cx.run_until_parked();
    assert_eq!(database.read_kvp(&key(ID)).expect("query grants"), None);
    // Complete a read from before uninstall after the background delete has finished.
    let permissions = cx.update(Permissions::global);
    permissions.finish_load(
        &ID.into(),
        0,
        Some(serde_json::from_str(SAVED).expect("saved grants")),
    );
    assert!(!permissions.grants().allows(ID, BufferRead));
}

#[gpui::test]
async fn command_and_permissions(cx: &mut TestAppContext) {
    exercise_extension(cx).await.expect("Lathe integration");
}

fn test_host(
    app: &AppState,
    store: &Entity<ExtensionStore>,
    fs: &Arc<RealFs>,
    root: &Path,
    cx: &mut TestAppContext,
) -> Arc<WasmHost> {
    store.update(cx, |store, cx| {
        store.wasm_host = WasmHost::new(
            fs.clone(),
            app.client.http_client(),
            app.managed_resources.clone(),
            ExtensionHostProxy::global(cx),
            root.join("work"),
            cx,
        );
        store.wasm_host.clone()
    })
}

async fn build_fixtures() -> Result<PathBuf> {
    let repo = util::dev_repo_root().context("test requires a checkout")?;
    let target = repo.join("extensions/test-lathe-extension/target");
    let output = util::command::new_command("cargo")
        .current_dir(&repo)
        .args(["build", "--target", "wasm32-wasip2", "--target-dir"])
        .arg(&target)
        .args(["-p", "test_lathe_extension", "-p", "zed_test_extension"])
        .env("RUSTC_WRAPPER", "")
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(target.join("wasm32-wasip2/debug"))
}

async fn exercise_extension(cx: &mut TestAppContext) -> Result<()> {
    let (app, store) = setup(cx);
    let fs = RealFs::new(None, cx.executor());
    let work = tempfile::tempdir()?;
    let host = test_host(&app, &store, &fs, work.path(), cx);
    cx.update(|cx| {
        vim::init(cx);
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |settings| settings.vim_mode = Some(true));
        });
    });
    let project = Project::test(app.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let intercept = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            GlobalCommandPaletteInterceptor::intercept(":42", workspace.downgrade(), cx)
                .expect("Vim interceptor")
        })
    };
    let before = intercept(cx).await;
    assert_eq!(before.results.len(), 1);

    let repo = util::dev_repo_root().context("test requires a checkout")?;
    let target = build_fixtures().await?;
    let async_cx = cx.to_async();
    let load = async |directory: &str, binary: &str| {
        let source = repo.join("extensions").join(directory);
        let destination = work.path().join(directory);
        std::fs::create_dir_all(&destination)?;
        std::fs::copy(
            source.join("extension.toml"),
            destination.join("extension.toml"),
        )?;
        std::fs::copy(target.join(binary), destination.join("extension.wasm"))?;
        let manifest = ExtensionManifest::load(fs.clone(), &destination).await?;
        WasmExtension::load(&destination, &Arc::new(manifest), host.clone(), &async_cx).await
    };
    let add = |extension: WasmExtension, cx: &mut VisualTestContext| {
        store.update(cx, |store, cx| {
            store
                .wasm_extensions
                .push((extension.manifest.clone(), extension));
            ExtensionEvents::try_global(cx)
                .expect("extension events")
                .update(cx, |events, cx| {
                    events.emit(extension::Event::ExtensionsInstalledChanged, cx);
                });
        });
        cx.run_until_parked();
    };
    add(load("test-extension", "zed_test_extension.wasm").await?, cx);
    cx.dispatch_action(ManagePermissions);
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.notification_ids().is_empty());
        let picker = workspace
            .active_modal::<Picker<PermissionPicker>>(cx)
            .expect("empty picker");
        assert_eq!(picker.read(cx).delegate.match_count(), 0);
    });
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(!cx.has_global::<PermissionStore>());
        assert_eq!(provided_commands(cx).count(), 0);
        assert!(
            !window
                .available_actions(cx)
                .iter()
                .any(|action| action.name() == "extension::RunCommand")
        );
    });
    let database = cx.update(|_, cx| KeyValueStore::global(cx));
    database.write_kvp(key(ID), "{bad json".into()).await?;
    let extension = load(ID, "test_lathe_extension.wasm").await?;
    add(extension.clone(), cx);
    assert!(
        workspace.read_with(cx, |workspace, _| workspace.notification_ids().is_empty()),
        "guest init must not prompt for ui:status"
    );
    let after = intercept(cx).await;
    assert_eq!(before.exclusive, after.exclusive);
    assert_eq!(before.results.len(), after.results.len());
    for (left, right) in before.results.iter().zip(after.results) {
        assert_eq!(left.string, right.string);
        assert_eq!(left.positions, right.positions);
        assert!(left.action.partial_eq(&*right.action));
    }
    cx.simulate_accessibility_activation();
    let source = fs.canonicalize(&work.path().join(ID)).await?;
    let mut state = State::new(
        ApiVersion::V0_1,
        ID.into(),
        Some(source.clone()),
        MANIFEST,
        host.lathe_hooks.clone(),
    )?;
    state.in_command = true;
    let prompts = |cx: &VisualTestContext| {
        workspace.read_with(cx, |workspace, _| workspace.notification_ids())
    };
    assert!(state.require(BufferWrite).is_err());
    cx.run_until_parked();
    assert!(prompts(cx).is_empty());
    workspace.update_in(cx, |workspace, window, cx| {
        let mut commands = provided_commands(cx);
        let command = commands.next().expect("palette command");
        assert_eq!(command.name.as_ref(), "Lathe host test: Read Buffer");
        for field in ["command_id", "command"] {
            let data = serde_json::json!({"extension_id": ID, (field): "read"});
            let action = cx
                .build_action("extension::RunCommand", Some(data))
                .expect("keymap action");
            assert!(command.action.partial_eq(&*action));
        }
        assert_eq!(
            commands.next().expect("write").name.as_ref(),
            "Lathe host test: Write Buffer"
        );
        assert!(commands.next().is_none());
        drop(commands);
        CommandPaletteFilter::global_mut(cx).hide_namespace("extension");
        assert_eq!(provided_commands(cx).count(), 0);
        CommandPaletteFilter::global_mut(cx).show_namespace("extension");
        CommandPalette::toggle(workspace, "Lathe host test: Read Buffer", window, cx);
    });
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    cx.update(|_, cx| cx.global::<LatheExtensions>().running.borrow_mut().pop())
        .context("dispatched RunCommand")?
        .await;
    cx.run_until_parked();
    let permissions = cx.update(|_, cx| Permissions::global(cx));
    assert_eq!(
        prompts(cx),
        [permissions.prompt_id(ID).context("read prompt")?]
    );
    for suppress in [false, true] {
        let prompt = prompts(cx).pop().context("visible prompt")?;
        workspace.update(cx, |workspace, cx| {
            if suppress {
                workspace.suppress_notification(&prompt, cx);
            } else {
                workspace.clear_all_notifications(cx);
            }
        });
        assert!(prompts(cx).is_empty());
        cx.dispatch_action(RunCommand {
            extension_id: ID.into(),
            command_id: "read".into(),
        });
        cx.run_until_parked();
        cx.update(|_, cx| cx.global::<LatheExtensions>().running.borrow_mut().pop())
            .context("retried RunCommand")?
            .await;
        cx.run_until_parked();
        assert_ne!(prompts(cx), [prompt]);
        assert_eq!(
            prompts(cx),
            [permissions.prompt_id(ID).context("new prompt")?]
        );
    }
    let read = permissions.prompt_id(ID).context("read prompt")?;
    extension
        .call(|_, store| {
            Box::pin(async move {
                assert!(
                    store
                        .data()
                        .lathe
                        .as_ref()
                        .is_some_and(|state| !state.in_command)
                );
            })
        })
        .await?;
    assert!(state.require(BufferRead).is_err());
    assert!(state.require(UiStatus).is_err());
    cx.run_until_parked();
    assert_eq!(prompts(cx), [read]);
    click("Allow", cx);
    assert_eq!(state.require(BufferRead), Ok(()));
    assert!(state.require(UiStatus).is_err());
    assert_eq!(
        prompts(cx),
        [permissions.prompt_id(ID).context("status prompt")?]
    );
    click("Deny", cx);
    assert!(state.require(UiStatus).is_err());
    cx.run_until_parked();
    assert!(prompts(cx).is_empty());

    let (restarted, _requests) = cx.update(|_, cx| Permissions::new(cx));
    restarted.load_grants(&ID.into(), &source)?;
    assert!(restarted.grants().allows(ID, BufferRead));
    assert!(!restarted.grants().allows(ID, UiStatus));

    cx.dispatch_action(ManagePermissions);
    cx.run_until_parked();
    let picker = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<Picker<PermissionPicker>>(cx)
        })
        .context("permissions picker")?;
    picker.update_in(cx, |picker, window, cx| {
        assert_eq!(picker.delegate.match_count(), 2);
        picker.delegate.set_selected_index(1, window, cx);
    });
    cx.dispatch_action(RunCommand {
        extension_id: ID.into(),
        command_id: "read".into(),
    });
    cx.run_until_parked();
    cx.update(|_, cx| cx.global::<LatheExtensions>().running.borrow_mut().pop())
        .context("command with picker open")?
        .await;
    cx.run_until_parked();
    workspace.update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
    picker.update_in(cx, |picker, window, cx| {
        assert_eq!(picker.delegate.selected_index(), 1);
        picker.set_query("actbuf", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.delegate.match_count()),
        1
    );
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(
        extension
            .run_lathe_command("read".into(), None)
            .await
            .expect_err("revoked")
            .to_string()
            .contains("permission denied")
    );
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(
        extension
            .run_lathe_command("read".into(), None)
            .await
            .expect_err("headless")
            .to_string(),
        "no workspace"
    );

    let unload = |cx: &mut VisualTestContext| {
        store.update(cx, |store, cx| {
            store.wasm_extensions.clear();
            cx.emit(extension_host::Event::ExtensionsUpdated);
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(provided_commands(cx).count(), 0));
    };
    unload(cx);
    let replacement = load(ID, "test_lathe_extension.wasm").await?;
    add(replacement.clone(), cx);
    assert!(extension.call(|_, _| Box::pin(async {})).await.is_err());
    replacement.call(|_, _| Box::pin(async {})).await?;
    assert_eq!(state.require(BufferRead), Ok(()));
    assert!(state.require(UiStatus).is_err());
    cx.run_until_parked();
    assert!(prompts(cx).is_empty());
    unload(cx);
    store.update(cx, |_, cx| {
        cx.emit(extension_host::Event::ExtensionUninstalled(ID.into()))
    });
    state.load_grants()?;
    assert!(state.require(BufferRead).is_err());
    cx.run_until_parked();
    assert_eq!(database.read_kvp(&key(ID))?, None);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    Ok(())
}

#[gpui::test]
async fn edit_invoking_buffer(cx: &mut TestAppContext) {
    exercise_buffer(cx).await.expect("buffer command");
}

async fn exercise_buffer(cx: &mut TestAppContext) -> Result<()> {
    use gpui::AppContext as _;
    let (app, store) = setup(cx);
    let fs = RealFs::new(None, cx.executor());
    let work = tempfile::tempdir()?;
    let host = test_host(&app, &store, &fs, work.path(), cx);
    let source = work.path().join(ID);
    std::fs::create_dir(&source)?;
    std::fs::write(
        source.join("extension.toml"),
        MANIFEST.replace("ui:status", "buffer:write"),
    )?;
    std::fs::copy(
        build_fixtures().await?.join("test_lathe_extension.wasm"),
        source.join("extension.wasm"),
    )?;
    let manifest = Arc::new(ExtensionManifest::load(fs.clone(), &source).await?);
    let extension = WasmExtension::load(&source, &manifest, host.clone(), &cx.to_async()).await?;
    host.lathe_hooks
        .get()
        .context("permissions")?
        .grants()
        .set(ID.into(), [BufferRead, BufferWrite].into());
    store.update(cx, |store, cx| {
        store.wasm_extensions.push((manifest, extension.clone()));
        cx.emit(extension_host::Event::ExtensionsUpdated);
    });
    let project = Project::test(app.fs.clone(), [], cx).await;
    let (root, cx) = cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = root.read_with(cx, |root, _| root.workspace().clone());
    let buffer = cx.new(|cx| language::Buffer::local("aé", cx));
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        let editor = cx.new(|cx| editor::Editor::for_buffer(buffer.clone(), None, window, cx));
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        buffer.update(cx, |buffer, cx| buffer.edit([(3..3, "z")], None, cx));
        run_command(
            workspace,
            &RunCommand {
                extension_id: ID.into(),
                command_id: "write".into(),
            },
            window,
            cx,
        );
        let oversized = "a".repeat(1023) + "\n";
        let other = cx.new(|cx| language::Buffer::local(oversized.repeat(16384) + "x", cx));
        let other = cx.new(|cx| editor::Editor::for_buffer(other, None, window, cx));
        workspace.add_item_to_active_pane(Box::new(other), None, true, window, cx);
        editor
    });
    cx.update(|_, cx| cx.global::<LatheExtensions>().running.borrow_mut().pop())
        .context("command")?
        .await;
    editor.update(cx, |editor, cx| {
        editor::test::assert_text_with_selections(editor, "AB«éˇ»C", cx)
    });
    assert!(workspace.read_with(cx, |workspace, _| workspace.notification_ids().is_empty()));
    buffer.update(cx, |buffer, cx| {
        buffer.undo(cx);
        assert_eq!(buffer.text(), "aéz");
    });
    let mut call = workspace.read_with(cx, buffers::Call::command);
    let mut window = cx.update(|window, cx| window.to_async(cx));
    let (sender, requests) = mpsc::unbounded();
    let (read, ()) = futures::join!(
        extension.run_lathe_command("read".into(), Some(sender)),
        call.serve(requests, &mut window),
    );
    assert!(
        read.expect_err("16 MiB + 1 byte")
            .to_string()
            .contains("16 MiB")
    );
    cx.update(|window, _| window.remove_window());
    Ok(())
}

fn click(label: &str, cx: &mut VisualTestContext) {
    let center = cx
        .update(|window, _| {
            let bounds = window
                .last_a11y_tree_update()?
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))?
                .1
                .bounds()?;
            let scale = window.scale_factor();
            Some(point(
                px((bounds.x0 + bounds.x1) as f32 / (2. * scale)),
                px((bounds.y0 + bounds.y1) as f32 / (2. * scale)),
            ))
        })
        .expect("notification button");
    cx.simulate_click(center, Default::default());
    cx.run_until_parked();
}
