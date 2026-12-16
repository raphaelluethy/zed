use std::{path::Path, sync::Arc};

use anyhow::{Context as _, Result, bail};
use extension::{
    ExtensionHostProxy, ExtensionManifest,
    extension_builder::{CompileExtensionOptions, ExtensionBuilder},
};
use fs::{Fs, RealFs};
use futures::FutureExt as _;
use gpui::{AppContext as _, Task, TestAppContext};
use http_client::FakeHttpClient;
use lathe_extension_host::{Bindings, Capability, Grants, with_bindings};
use managed_resources::{ManagedResourceStore, ResourcePermission};
use settings::SettingsStore;

use crate::wasm_host::{
    WasmExtension, WasmHost, parse_wasm_extension_version, parse_wasm_extension_versions,
};

#[test]
fn unmarked_modules_match_the_upstream_version_parser() {
    let header = b"\0asm\x01\0\0\0";
    let version = b"\0\x16\x0fzed:api-version\0\0\0\x06\0\x01";
    let invalid = b"\0\x11\x0fzed:api-version\0";
    for bytes in [
        header.to_vec(),
        [header.as_slice(), invalid].concat(),
        [header.as_slice(), version].concat(),
        [header.as_slice(), version, b"\0"].concat(),
    ] {
        let expected = parse_wasm_extension_version("test", &bytes).map(|version| (version, None));
        let actual = parse_wasm_extension_versions("test", &bytes);
        assert_eq!(
            actual.map_err(|error| format!("{error:#}")),
            expected.map_err(|error| format!("{error:#}")),
        );
    }
}

#[gpui::test]
async fn test_lathe_extensions(cx: &mut TestAppContext) {
    exercise_host(cx).await.expect("Lathe extension host");
}

async fn exercise_host(cx: &mut TestAppContext) -> Result<()> {
    cx.executor().allow_parking();
    let fs = RealFs::new(None, cx.executor());
    let client = FakeHttpClient::with_200_response();
    let work = tempfile::tempdir()?;
    let host = cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        extension::init(cx);
        gpui_tokio::init(cx);
        WasmHost::new(
            fs.clone(),
            client.clone(),
            cx.new(|_| {
                ManagedResourceStore::new(Default::default(), |_, _| {
                    Task::ready(ResourcePermission::Allowed)
                })
            }),
            Arc::new(ExtensionHostProxy::default()),
            work.path().to_owned(),
            cx,
        )
    });
    let root = util::dev_repo_root().context("test requires a checkout")?;
    let builder = ExtensionBuilder::new(client, root.join("target"));
    let cx = cx.to_async();
    let load = async |directory: &Path| {
        let mut manifest = ExtensionManifest::load(fs.clone(), directory).await?;
        builder
            .compile_extension(
                directory,
                &mut manifest,
                CompileExtensionOptions::dev(),
                fs.clone(),
            )
            .await?;
        WasmExtension::load(directory, &Arc::new(manifest), host.clone(), &cx).await
    };

    let directory = root.join("extensions/test-lathe-extension");
    let extension = load(&directory).await?;
    let denied = probe(&extension, "read").await?;
    assert!(
        denied
            .as_ref()
            .is_err_and(|message| message.contains("permission denied"))
    );
    let grants = Arc::new(Grants::default());
    assert!(host.lathe_hooks.set(grants.clone()).is_ok());
    assert_eq!(probe(&extension, "read").await?, denied);
    grants.set(
        extension.manifest.id.clone(),
        [Capability::BufferRead].into(),
    );
    assert_eq!(
        probe(&extension, "read").await?,
        Err("not available yet".into())
    );
    grants.set(extension.manifest.id.clone(), Default::default());
    assert_eq!(probe(&extension, "read").await?, denied);

    extension
        .call(|_, store| {
            async move {
                let cancelled = with_bindings(
                    store,
                    |state| &mut state.lathe,
                    async |_, _| std::future::pending::<Result<()>>().await,
                );
                assert!(cancelled.now_or_never().is_none());
            }
            .boxed()
        })
        .await?;
    assert_eq!(probe(&extension, "ok").await?, Ok(()));
    assert_eq!(
        probe(&extension, "settings").await?,
        Err("not available yet".into())
    );

    // A previous Lathe load must not have extended the ordinary Zed linker.
    let mut bytes = fs.load_bytes(&directory.join("extension.wasm")).await?;
    let marker = b"lathe:api-version";
    let offset = bytes
        .windows(marker.len())
        .position(|name| name == marker)
        .context("builder stripped lathe:api-version")?;
    *bytes.get_mut(offset).context("missing marker")? = b'x';
    let error = host
        .load_extension(bytes, &extension.manifest, &cx)
        .await
        .expect_err("unmarked Lathe imports");
    assert!(
        format!("{error:#}").contains("lathe:extension/"),
        "{error:#}"
    );

    let extension = load(&root.join("extensions/test-lathe-extension-v2")).await?;
    for (operation, expected) in [
        ("manage", "unsupported"),
        ("execute", "unsupported"),
        ("settings", "not available yet"),
    ] {
        let result = extension
            .call(move |zed, store| zed.call_suggest_docs_packages(store, operation).boxed())
            .await?
            .map_err(anyhow::Error::from)?;
        assert_eq!(result, Err(expected.into()));
    }
    Ok(())
}

async fn probe(extension: &WasmExtension, operation: &'static str) -> Result<Result<(), String>> {
    extension
        .call(move |_, store| {
            with_bindings(
                store,
                |state| &mut state.lathe,
                async move |bindings, store| {
                    let Bindings::V0_1(guest) = bindings else {
                        bail!("expected Lathe 0.1")
                    };
                    guest
                        .lathe_extension_command_handler()
                        .call_run_command(store, operation)
                        .await
                        .map_err(anyhow::Error::from)
                },
            )
            .boxed()
        })
        .await?
}
