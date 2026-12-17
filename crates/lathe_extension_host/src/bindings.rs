use std::sync::OnceLock;

use anyhow::{Context as _, Result, anyhow};
use wasmtime::{
    Store,
    component::{Component, HasSelf, Instance, Linker},
};

use crate::{ApiVersion, Slot};

pub(crate) mod v1 {
    wasmtime::component::bindgen!({
        path: "wit/deps/lathe-extension-0.1.0",
        world: "extension",
        imports: { default: async },
        exports: { default: async },
    });
}

pub(crate) mod v2 {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "guest",
        imports: { default: async },
        exports: { default: async },
        with: { "lathe:extension@0.1.0": super::v1::lathe::extension },
    });
}

pub enum Bindings {
    V0_1(v1::Extension),
    V0_2(v2::Guest),
}

/// Each Zed linker gets its own pair. Never add imports to the shared Zed linker.
pub struct Linkers<T: 'static> {
    v1: OnceLock<wasmtime::Result<Linker<T>>>,
    v2: OnceLock<wasmtime::Result<Linker<T>>>,
}

impl<T: Send + 'static> Linkers<T> {
    pub const fn new() -> Self {
        Self {
            v1: OnceLock::new(),
            v2: OnceLock::new(),
        }
    }

    pub async fn instantiate(
        &self,
        store: &mut Store<T>,
        component: &Component,
        base: &Linker<T>,
        slot: fn(&mut T) -> &mut Slot,
    ) -> Result<Instance> {
        let version = slot(store.data_mut())
            .as_ref()
            .context("missing Lathe state")?
            .version;
        let cache = match version {
            ApiVersion::V0_1 => &self.v1,
            ApiVersion::V0_2 => &self.v2,
        };
        let linker = cache
            .get_or_init(|| {
                let mut linker = base.clone();
                match version {
                    ApiVersion::V0_1 => {
                        v1::Extension::add_to_linker::<_, HasSelf<Slot>>(&mut linker, slot)?
                    }
                    ApiVersion::V0_2 => {
                        v2::Guest::add_to_linker::<_, HasSelf<Slot>>(&mut linker, slot)?
                    }
                }
                Ok(linker)
            })
            .as_ref()
            .map_err(|error| anyhow!("linking Lathe imports: {error:#}"))?;

        let instance = linker
            .instantiate_async(&mut *store, component)
            .await
            .map_err(anyhow::Error::from)
            .context("instantiating Lathe extension")?;
        let bindings = match version {
            ApiVersion::V0_1 => v1::Extension::new(&mut *store, &instance).map(Bindings::V0_1),
            ApiVersion::V0_2 => v2::Guest::new(&mut *store, &instance).map(Bindings::V0_2),
        }
        .map_err(anyhow::Error::from)
        .context("binding Lathe exports")?;
        slot(store.data_mut())
            .as_mut()
            .context("missing Lathe state")?
            .bindings = Some(bindings);
        Ok(instance)
    }
}

/// A guest call needs the entire store, including its host data. Put the
/// bindings back even if the caller drops the future at a yield point.
pub async fn with_bindings<T: 'static, R>(
    store: &mut Store<T>,
    slot: fn(&mut T) -> &mut Slot,
    call: impl AsyncFnOnce(&Bindings, &mut Store<T>) -> Result<R>,
) -> Result<R> {
    struct Restore<'a, T: 'static> {
        store: &'a mut Store<T>,
        slot: fn(&mut T) -> &mut Slot,
        bindings: Option<Bindings>,
    }

    impl<T> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            if let Some(state) = (self.slot)(self.store.data_mut()) {
                state.in_command = false;
                state.requests = None;
                state.bindings = self.bindings.take();
            }
        }
    }

    let state = slot(store.data_mut())
        .as_mut()
        .context("not a Lathe extension")?;
    let bindings = state.bindings.take();
    let guard = Restore {
        store,
        slot,
        bindings,
    };
    let bindings = guard
        .bindings
        .as_ref()
        .context("Lathe bindings unavailable")?;
    call(bindings, guard.store).await
}
