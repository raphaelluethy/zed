use std::sync::Arc;

use extension_host::{ExtensionSettings, ExtensionStore};
use gpui::{App, Entity, SharedString, Window};
use settings::{Settings, update_settings_file};
use ui::{ContextMenu, ContextMenuEntry, prelude::*};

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
    ExtensionStore::global(cx)
        .read(cx)
        .installed_extensions()
        .get(&id)?;
    Some(ContextMenu::build(window, cx, |menu, _, cx| {
        menu_entries(menu, &id, cx)
    }))
}

pub(super) fn menu_entries(menu: ContextMenu, id: &Arc<str>, cx: &App) -> ContextMenu {
    let store = ExtensionStore::global(cx).read(cx);
    let Some(entry) = store.installed_extensions().get(id) else {
        return menu;
    };
    let disabled = entry.disabled;
    let menu = menu.item(
        ContextMenuEntry::new(if disabled { "Enable" } else { "Disable" })
            .disabled(store.outstanding_operations().contains_key(id))
            .handler({
                let id = id.clone();
                move |_, cx| set_disabled(id.clone(), !disabled, cx)
            }),
    );
    if entry.dev {
        return menu;
    }

    let auto_update = ExtensionSettings::get_global(cx).should_auto_update(id);
    let label = if auto_update {
        "Turn Off Auto-Update"
    } else {
        "Turn On Auto-Update"
    };
    let id = id.clone();
    menu.entry(label, None, move |_, cx| {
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
