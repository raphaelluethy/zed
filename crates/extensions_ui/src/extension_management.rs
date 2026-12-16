pub(super) mod recommendations;

use std::sync::Arc;

use cloud_api_types::ExtensionMetadata;
use extension_host::{ExtensionSettings, ExtensionStore};
use gpui::{App, Context, Entity, SharedString, Task, Window};
use release_channel::ReleaseChannel;
use settings::{Settings, update_settings_file};
use ui::{ContextMenu, ContextMenuEntry, prelude::*};

use crate::ExtensionsPage;

const MAX_IDS: usize = 100;

fn registry_ids<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<Arc<str>> {
    let mut ids = ids
        .map(str::trim)
        .filter(|id| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
                && !ExtensionStore::is_suppressed(id)
        })
        .map(Arc::from)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(super) fn search_ids(query: &str) -> Vec<Arc<str>> {
    if !query.contains(',') {
        return vec![Arc::from(query)];
    }
    if query.split(',').nth(MAX_IDS).is_some() {
        return Vec::new();
    }
    registry_ids(query.split(','))
}

pub(super) fn fetch_id_list(
    ids: &str,
    store: &Entity<ExtensionStore>,
    cx: &mut Context<ExtensionsPage>,
) -> Task<anyhow::Result<Vec<ExtensionMetadata>>> {
    let ids = search_ids(ids);
    let release_channel = ReleaseChannel::global(cx);
    let store = store.clone();
    cx.spawn(async move |_, cx| {
        let mut results = Vec::new();
        let mut failure = None;
        for batch in ids.chunks(4) {
            let requests = store.update(cx, |store, cx| {
                batch
                    .iter()
                    .map(|id| store.fetch_extension_versions(id, cx))
                    .collect::<Vec<_>>()
            });
            for (id, request) in batch.iter().zip(requests) {
                match request.await {
                    Ok(versions) => results.extend(
                        versions
                            .into_iter()
                            .filter(|version| {
                                version.id == *id
                                    && extension_host::is_version_compatible(
                                        release_channel,
                                        version,
                                    )
                            })
                            .max_by_key(|version| version.published_at),
                    ),
                    Err(error) => failure = Some(error),
                }
            }
        }
        if results.is_empty()
            && let Some(error) = failure
        {
            return Err(error);
        }
        Ok(results)
    })
}

fn set_disabled(id: Arc<str>, disabled: bool, cx: &App) {
    let fs = ExtensionStore::global(cx).read(cx).fs.clone();
    update_settings_file(fs, cx, move |settings, _| {
        let extensions = &mut settings.extension.disabled_extensions;
        if disabled {
            extensions.insert(id, true);
        } else {
            extensions.remove(&id);
        }
    });
}

pub(super) fn is_disabled(id: &str, store: &ExtensionStore) -> bool {
    store
        .installed_extensions()
        .get(id)
        .is_some_and(|entry| entry.disabled)
}

pub(super) fn is_remote_disabled(id: &str, store: &ExtensionStore) -> bool {
    store
        .installed_extensions()
        .get(id)
        .is_some_and(|entry| !entry.dev && entry.disabled)
}

pub(super) fn enable_button(id: Arc<str>, cx: &App) -> Button {
    let store = ExtensionStore::global(cx).read(cx);
    Button::new(SharedString::from(format!("enable-{id}")), "Enable")
        .style(ButtonStyle::Tinted(ui::TintColor::Accent))
        .disabled(store.outstanding_operations().contains_key(&id))
        .on_click(move |_, _, cx| set_disabled(id.clone(), false, cx))
}

pub(super) fn local_menu(
    id: Arc<str>,
    _authors: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ContextMenu>> {
    let store = ExtensionStore::global(cx).read(cx);
    let entry = store.installed_extensions().get(&id)?;
    let activation = activation_entry(&id, entry.disabled, store);
    let dev = entry.dev;
    Some(ContextMenu::build(window, cx, |menu, _, cx| {
        menu.item(activation)
            .when(!dev, |menu| menu.item(auto_update_entry(&id, cx)))
    }))
}

pub(super) fn remote_menu_entries(menu: ContextMenu, id: &Arc<str>, cx: &App) -> ContextMenu {
    let store = ExtensionStore::global(cx).read(cx);
    let Some(entry) = store
        .installed_extensions()
        .get(id)
        .filter(|entry| !entry.dev)
    else {
        return menu;
    };
    menu.item(activation_entry(id, entry.disabled, store))
        .item(auto_update_entry(id, cx))
}

fn activation_entry(id: &Arc<str>, disabled: bool, store: &ExtensionStore) -> ContextMenuEntry {
    ContextMenuEntry::new(if disabled { "Enable" } else { "Disable" })
        .disabled(store.outstanding_operations().contains_key(id))
        .handler({
            let id = id.clone();
            move |_, cx| set_disabled(id.clone(), !disabled, cx)
        })
}

fn auto_update_entry(id: &Arc<str>, cx: &App) -> ContextMenuEntry {
    let auto_update = ExtensionSettings::get_global(cx).should_auto_update(id);
    let label = if auto_update {
        "Turn Off Auto-Update"
    } else {
        "Turn On Auto-Update"
    };
    let id = id.clone();
    ContextMenuEntry::new(label).handler(move |_, cx| {
        let id = id.clone();
        let fs = ExtensionStore::global(cx).read(cx).fs.clone();
        update_settings_file(fs, cx, move |settings, _| {
            settings
                .extension
                .auto_update_extensions
                .insert(id, !auto_update);
        });
    })
}
