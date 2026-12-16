#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result, bail};
use gpui::BackgroundExecutor;
use lathe_extension_host::{ApiVersion, Linkers, State};
use release_channel::ReleaseChannel;
use semver::Version;
use wasmtime::{Store, component::Component};

use super::{
    Extension, WasmState, authorize_access_to_unreleased_wasm_api_version, latest, since_v0_6_0,
};
use crate::wasm_host::WasmHost;

pub(in crate::wasm_host) async fn load_state(
    host: &WasmHost,
    extension_id: Arc<str>,
    version: ApiVersion,
    wasm_path: Option<PathBuf>,
) -> Result<Box<State>> {
    // The bytes-only loader has no source for declarations, so it gets none.
    let manifest = if let Some(mut path) = wasm_path {
        path.set_file_name("extension.toml");
        host.fs
            .load(&path)
            .await
            .with_context(|| format!("loading {path:?}"))?
    } else {
        String::new()
    };
    State::new(version, extension_id, &manifest, host.lathe_hooks.clone())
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
