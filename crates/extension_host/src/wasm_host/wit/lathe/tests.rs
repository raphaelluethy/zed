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
fn version_parser_preserves_zed_behavior_and_rejects_bad_lathe_markers() -> Result<()> {
    let header = b"\0asm\x01\0\0\0";
    let version = b"\0\x16\x0fzed:api-version\0\0\0\x06\0\x01";
    let latest = b"\0\x16\x0fzed:api-version\0\0\0\x08\0\0";
    let invalid = b"\0\x11\x0fzed:api-version\0";
    for bytes in [
        header.to_vec(),
        [header.as_slice(), invalid].concat(),
        [header.as_slice(), version].concat(),
        [header.as_slice(), version, latest].concat(),
        [header.as_slice(), version, b"\0"].concat(),
    ] {
        let expected = parse_wasm_extension_version("test", &bytes).map(|version| (version, None));
        let actual = parse_wasm_extension_versions("test", &bytes);
        assert_eq!(
            actual.map_err(|error| format!("{error:#}")),
            expected.map_err(|error| format!("{error:#}")),
        );
    }

    let lathe = b"\0\x18\x11lathe:api-version\0\0\0\x02\0\0";
    let malformed = b"\0\x13\x11lathe:api-version\0";
    for (bytes, expected) in [
        (
            [header.as_slice(), version, malformed].concat(),
            "invalid or unsupported lathe:api-version",
        ),
        (
            [header.as_slice(), lathe, version, lathe].concat(),
            "duplicate lathe:api-version section",
        ),
    ] {
        assert_eq!(
            parse_wasm_extension_version("test", &bytes)?,
            semver::Version::new(0, 6, 1)
        );
        let error = parse_wasm_extension_versions("test", &bytes).expect_err("bad Lathe marker");
        assert_eq!(error.to_string(), expected);
    }
    Ok(())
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
    drop(extension.clone());
    let contributions = extension
        .lathe
        .as_ref()
        .context("expected Lathe commands")?;
    assert_eq!(
        contributions.commands.get("read").map(AsRef::as_ref),
        Some("Read Buffer")
    );
    assert!(probe(&extension, "late").await?.is_err());
    assert!(extension.run_lathe_command("unknown".into()).await.is_err());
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
        extension
            .run_lathe_command("read".into())
            .await
            .expect_err("buffer stub")
            .to_string(),
        "not available yet"
    );
    let bytes = fs.load_bytes(&directory.join("extension.wasm")).await?;
    let bytes_only = host
        .load_extension(bytes.clone(), &extension.manifest, &cx)
        .await?;
    assert!(
        bytes_only
            .lathe
            .as_ref()
            .is_some_and(|guest| guest.declared.is_empty())
    );
    assert_eq!(probe(&bytes_only, "read").await?, denied);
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

    let v2_directory = root.join("extensions/test-lathe-extension-v2");
    let v2 = load(&v2_directory).await?;
    assert!(
        v2.lathe
            .as_ref()
            .is_some_and(|lathe| lathe.commands.contains_key("read"))
    );
    v2.call(|_, store| {
        with_bindings(
            store,
            |state| &mut state.lathe,
            async |bindings, _| {
                assert!(matches!(bindings, Bindings::V0_2(_)));
                Ok(())
            },
        )
        .boxed()
    })
    .await??;
    for (operation, expected) in [
        ("manage", "unsupported"),
        ("execute", "unsupported"),
        ("settings", "not available yet"),
    ] {
        let result = v2
            .call(move |zed, store| zed.call_suggest_docs_packages(store, operation).boxed())
            .await?
            .map_err(anyhow::Error::from)?;
        assert_eq!(result, Err(expected.into()));
    }

    // Neither Zed linker should resolve Lathe imports without the marker.
    let v2_bytes = fs.load_bytes(&v2_directory.join("extension.wasm")).await?;
    for (mut bytes, manifest) in [(bytes, &extension.manifest), (v2_bytes, &v2.manifest)] {
        let marker = b"lathe:api-version";
        let offset = bytes
            .windows(marker.len())
            .position(|name| name == marker)
            .context("builder stripped lathe:api-version")?;
        *bytes.get_mut(offset).context("missing marker")? = b'x';
        let error = host
            .load_extension(bytes, manifest, &cx)
            .await
            .expect_err("unmarked Lathe imports");
        assert!(
            format!("{error:#}").contains("lathe:extension/"),
            "{error:#}"
        );
    }

    // ExtensionBuilder cannot select Cargo features. Build the upstream guest
    // alongside the partial world without overwriting its other test's extension.wasm.
    let target = v2_directory.join("target");
    let output = util::command::new_command("cargo")
        .current_dir(&root)
        .args(["build", "--target", "wasm32-wasip2", "--target-dir"])
        .arg(&target)
        .args([
            "-p",
            "zed_test_extension",
            "-p",
            "test_lathe_extension_v2",
            "--features",
            "test_lathe_extension_v2/extension-only",
        ])
        .env("RUSTC_WRAPPER", "")
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let artifacts = target.join("wasm32-wasip2/debug");
    let partial = fs
        .load_bytes(&artifacts.join("test_lathe_extension_v2.wasm"))
        .await?;
    let error = host
        .load_extension(partial, &v2.manifest, &cx)
        .await
        .expect_err("missing alpha.5 exports");
    assert_eq!(error.to_string(), "binding Lathe exports");

    let manifest =
        ExtensionManifest::load(fs.clone(), &root.join("extensions/test-extension")).await?;
    let upstream = fs
        .load_bytes(&artifacts.join("zed_test_extension.wasm"))
        .await?;
    let upstream = host
        .load_extension(upstream, &Arc::new(manifest), &cx)
        .await?;
    assert!(upstream.lathe.is_none());
    assert!(upstream.run_lathe_command("read".into()).await.is_err());
    upstream
        .call(|_, store| async move { assert!(store.data().lathe.is_none()) }.boxed())
        .await?;
    drop(upstream.clone());
    assert!(upstream.call(|_, _| async {}.boxed()).await.is_err());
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
