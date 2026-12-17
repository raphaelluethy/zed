use super::{LanguageServerRegistryProxy, LspAccess};
use anyhow::Result;
use collections::HashSet;
use futures::future::join_all;
use gpui::{App, AppContext as _, Task};
use language::LanguageName;
use lsp::{LanguageServerName, LanguageServerSelector};

pub(super) fn remove(
    proxy: &LanguageServerRegistryProxy,
    language: &LanguageName,
    name: &LanguageServerName,
    cx: &mut App,
) -> Task<Result<()>> {
    if !proxy
        .language_registry
        .lsp_adapters(language)
        .iter()
        .any(|adapter| &adapter.name == name && adapter.adapter.is_extension())
    {
        return Task::ready(Ok(()));
    }
    proxy.language_registry.remove_lsp_adapter(language, name);
    let stores = match &proxy.lsp_access {
        LspAccess::ViaLspStore(store) => store.upgrade().into_iter().collect(),
        LspAccess::ViaWorkspaces(provider) => match provider(cx) {
            Ok(stores) => stores,
            Err(error) => return Task::ready(Err(error)),
        },
        LspAccess::Noop => return Task::ready(Ok(())),
    };
    let shutdown = join_all(stores.into_iter().map(|store| {
        store.update(cx, |store, cx| {
            store.shutdown_extension_servers_for_buffers(
                Vec::new(),
                HashSet::from_iter([LanguageServerSelector::Name(name.clone())]),
                false,
                cx,
            )
        })
    }));
    cx.background_spawn(async move { shutdown.await.into_iter().collect() })
}
