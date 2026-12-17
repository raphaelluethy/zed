#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result, bail};
use futures::FutureExt as _;
use gpui::{App, AppContext as _, AsyncApp, BackgroundExecutor, Global};
use lathe_extension_host::{
    ApiVersion, Bindings, HookHandle, Linkers, Requests, State, with_bindings,
};
use release_channel::ReleaseChannel;
use semver::Version;
use wasmtime::{Store, component::Component};

use super::{
    Extension, WasmState, authorize_access_to_unreleased_wasm_api_version, latest, since_v0_6_0,
};
use crate::wasm_host::{WasmExtension, WasmHost};

pub struct LatheInitializer(pub fn(&HookHandle, &mut App));

impl Global for LatheInitializer {}

pub(in crate::wasm_host) async fn prepare(state: Box<State>, cx: &AsyncApp) -> Result<Box<State>> {
    if state.hooks.get().is_none() {
        cx.update(|cx| {
            if let Some(initializer) = cx.try_global::<LatheInitializer>() {
                (initializer.0)(&state.hooks, cx);
            }
        });
    }
    cx.background_spawn(async move {
        state.load_grants()?;
        Ok(state)
    })
    .await
}

impl WasmExtension {
    pub fn same_instance(&self, other: &Self) -> bool {
        self.tx.same_receiver(&other.tx)
    }

    pub fn unload_lathe(&self) {
        if self.lathe.is_some() {
            self.tx.close_channel();
        }
    }

    pub async fn run_lathe_command(
        &self,
        command_id: Arc<str>,
        requests: Option<Requests>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.lathe
                .as_ref()
                .is_some_and(|lathe| lathe.commands.contains_key(&command_id)),
            "unknown command {command_id} for extension {}",
            self.manifest.id
        );
        self.call(move |_, store| {
            with_bindings(
                store,
                |state| &mut state.lathe,
                async move |bindings, store| {
                    let state = store
                        .data_mut()
                        .lathe
                        .as_mut()
                        .context("missing Lathe state")?;
                    state.in_command = true;
                    state.requests = requests;
                    let result = match bindings {
                        Bindings::V0_1(guest) => {
                            guest
                                .lathe_extension_command_handler()
                                .call_run_command(store, &command_id)
                                .await
                        }
                        Bindings::V0_2(guest) => {
                            guest
                                .lathe_extension0_1_0_command_handler()
                                .call_run_command(store, &command_id)
                                .await
                        }
                    };
                    result
                        .map_err(anyhow::Error::from)?
                        .map_err(anyhow::Error::msg)
                },
            )
            .boxed()
        })
        .await?
    }
}

pub(in crate::wasm_host) async fn load_state(
    host: &WasmHost,
    extension_id: Arc<str>,
    version: ApiVersion,
    wasm_path: Option<PathBuf>,
) -> Result<Box<State>> {
    // The bytes-only loader has no source for declarations, so it gets none.
    let (source, manifest) = if let Some(path) = wasm_path {
        let directory = path.parent().context("missing extension directory")?;
        let source = host
            .fs
            .canonicalize(directory)
            .await
            .with_context(|| format!("resolving {directory:?}"))?;
        let path = source.join("extension.toml");
        let manifest = host
            .fs
            .load(&path)
            .await
            .with_context(|| format!("loading {path:?}"))?;
        (Some(source), manifest)
    } else {
        (None, String::new())
    };
    State::new(
        version,
        extension_id,
        source,
        &manifest,
        host.lathe_hooks.clone(),
    )
}

pub(super) async fn instantiate(
    executor: &BackgroundExecutor,
    store: &mut Store<WasmState>,
    channel: ReleaseChannel,
    version: Version,
    component: &Component,
) -> Result<Extension> {
    static LATEST: Linkers<WasmState> = Linkers::new();
    static V0_6: Linkers<WasmState> = Linkers::new();

    let (linkers, base) = if version >= latest::MIN_VERSION {
        authorize_access_to_unreleased_wasm_api_version(channel)?;
        (&LATEST, latest::linker(executor))
    } else if version >= since_v0_6_0::MIN_VERSION {
        (&V0_6, since_v0_6_0::linker(executor))
    } else {
        bail!("Lathe extensions require zed_extension_api 0.6.0 or later")
    };
    let instance = linkers
        .instantiate(store, component, base, |state| &mut state.lathe)
        .await?;
    if version >= latest::MIN_VERSION {
        latest::Extension::new(store, &instance).map(Extension::V0_8_0)
    } else {
        since_v0_6_0::Extension::new(store, &instance).map(Extension::V0_6_0)
    }
    .map_err(anyhow::Error::from)
    .context("binding Zed exports")
}
