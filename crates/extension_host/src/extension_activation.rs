use crate::{
    Event, ExtensionIndex, ExtensionIndexEntry, ExtensionIndexIconThemeEntry,
    ExtensionIndexLanguageEntry, ExtensionIndexThemeEntry, ExtensionSettings, ExtensionStore,
};
use collections::{BTreeMap, HashSet};
use gpui::Context;
use language::LanguageName;
use settings::{Settings, SettingsStore};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

impl ExtensionIndexEntry {
    pub(super) fn snippet_paths(&self, installed_dir: &Path) -> impl Iterator<Item = PathBuf> {
        self.manifest.snippets.iter().flat_map(move |snippets| {
            let root = installed_dir.join(self.manifest.id.as_ref());
            snippets.paths().map(move |path| root.join(path))
        })
    }
}

impl ExtensionStore {
    pub fn wait_for_initial_index(&self) -> impl Future<Output = ()> + use<> {
        self.initial_index_load.clone()
    }

    pub fn is_suppressed(id: &str) -> bool {
        crate::SUPPRESSED_EXTENSIONS.contains(id)
    }

    pub(super) fn observe_disabled_extensions(cx: &mut Context<Self>) {
        let mut previous = ExtensionSettings::get_global(cx)
            .disabled_extensions
            .clone();
        cx.observe_global::<SettingsStore>(move |store, cx| {
            let current = &ExtensionSettings::get_global(cx).disabled_extensions;
            if current != &previous {
                previous.clone_from(current);
                drop(store.reload(None, cx));
            }
        })
        .detach();
    }

    pub(super) fn prepare_activation(
        &mut self,
        index: &mut ExtensionIndex,
        displaced: Option<DisplacedResources>,
        cx: &mut Context<Self>,
    ) -> bool {
        let disabled = &ExtensionSettings::get_global(cx).disabled_extensions;
        let old = &self.extension_index.extensions;
        let mut disabled_changed = old.len() != index.extensions.len();
        if disabled.is_empty() {
            return disabled_changed;
        }
        for (id, &disabled) in disabled {
            if disabled && let Some(entry) = index.extensions.get_mut(id) {
                entry.disabled = true;
                disabled_changed = disabled_changed || old.get(id) != Some(entry);
            }
        }

        if let Some(displaced) = displaced {
            displaced.restore(self, index);
        } else {
            // The reload loop coalesces this with any pending stale-index rebuild.
            self.queue_shadow_rebuild_if_needed(index, cx);
        }
        let active = |id: &Arc<str>| {
            index
                .extensions
                .get(id)
                .is_some_and(|entry| !entry.disabled)
        };
        index.languages.retain(|_, entry| active(&entry.extension));
        index.themes.retain(|_, entry| active(&entry.extension));
        index
            .icon_themes
            .retain(|_, entry| active(&entry.extension));
        disabled_changed
    }

    fn queue_shadow_rebuild_if_needed(&mut self, index: &ExtensionIndex, cx: &mut Context<Self>) {
        // The cache records names only for winning providers. For the others
        // we can tell which categories they provide, but not the exact names.
        let inactive = |id: &Arc<str>| index.extensions.get(id).is_some_and(|entry| entry.disabled);
        let languages = index
            .languages
            .values()
            .any(|entry| inactive(&entry.extension));
        let themes = index
            .themes
            .values()
            .any(|entry| inactive(&entry.extension));
        let icons = index
            .icon_themes
            .values()
            .any(|entry| inactive(&entry.extension));
        if index.active_extensions().any(|(_, entry)| {
            (languages && !entry.manifest.languages.is_empty())
                || (themes && !entry.manifest.themes.is_empty())
                || (icons && !entry.manifest.icon_themes.is_empty())
        }) {
            drop(self.reload(None, cx));
        }
    }

    pub(super) fn apply_inactive_index_update(
        &mut self,
        index: ExtensionIndex,
        metadata_changed: bool,
        cx: &mut Context<Self>,
    ) {
        // A disabled extension can change on disk without triggering a load or unload.
        if metadata_changed {
            self.extension_index = index;
            cx.notify();
            cx.emit(Event::ExtensionsUpdated);
        }
    }

    pub(super) fn restore_shared_grammars(
        &self,
        index: &ExtensionIndex,
        removed: &[Arc<str>],
        grammars: &mut Vec<(Arc<str>, PathBuf)>,
        cx: &gpui::App,
    ) {
        if removed.is_empty() {
            return;
        }
        for id in ExtensionSettings::get_global(cx).disabled_extensions.keys() {
            if !index.extensions.get(id).is_some_and(|entry| entry.disabled) {
                continue;
            }
            let Some(previous) = self.extension_index.active_extension(id) else {
                continue;
            };
            for name in previous.manifest.grammars.keys() {
                if grammars.iter().any(|(registered, _)| registered == name) {
                    continue;
                }
                if let Some((owner, _)) = index
                    .active_extensions()
                    .rev()
                    .find(|(_, entry)| entry.manifest.grammars.contains_key(name))
                {
                    let path = self
                        .installed_dir
                        .join(owner.as_ref())
                        .join("grammars")
                        .join(name.as_ref())
                        .with_extension("wasm");
                    grammars.push((name.clone(), path));
                }
            }
        }
    }
}

impl ExtensionIndex {
    pub(super) fn active_extension(&self, id: &str) -> Option<&ExtensionIndexEntry> {
        self.extensions.get(id).filter(|entry| !entry.disabled)
    }

    pub(super) fn active_extensions(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&Arc<str>, &ExtensionIndexEntry)> {
        self.extensions.iter().filter(|(_, entry)| !entry.disabled)
    }
}

// The on-disk index only records the last provider of each name. Keep earlier
// providers until the rebuild finishes, in case the winner is disabled.
#[derive(Default)]
pub(super) struct DisplacedResources {
    languages: Vec<(LanguageName, ExtensionIndexLanguageEntry)>,
    themes: Vec<(Arc<str>, ExtensionIndexThemeEntry)>,
    icon_themes: Vec<(Arc<str>, ExtensionIndexIconThemeEntry)>,
}

impl DisplacedResources {
    pub(super) fn insert_language(
        &mut self,
        index: &mut ExtensionIndex,
        name: LanguageName,
        entry: ExtensionIndexLanguageEntry,
    ) {
        if let Some(previous) = index.languages.insert(name.clone(), entry) {
            self.languages.push((name, previous));
        }
    }

    pub(super) fn insert_theme(
        &mut self,
        index: &mut ExtensionIndex,
        name: Arc<str>,
        entry: ExtensionIndexThemeEntry,
    ) {
        if let Some(previous) = index.themes.insert(name.clone(), entry) {
            self.themes.push((name, previous));
        }
    }

    pub(super) fn insert_icon_theme(
        &mut self,
        index: &mut ExtensionIndex,
        name: Arc<str>,
        entry: ExtensionIndexIconThemeEntry,
    ) {
        if let Some(previous) = index.icon_themes.insert(name.clone(), entry) {
            self.icon_themes.push((name, previous));
        }
    }

    fn restore(self, store: &mut ExtensionStore, index: &mut ExtensionIndex) {
        let old = &store.extension_index;
        let modified = &mut store.modified_extensions;
        let extensions = &index.extensions;
        restore_providers(
            self.languages,
            &old.languages,
            &mut index.languages,
            extensions,
            modified,
            |entry| &entry.extension,
        );
        restore_providers(
            self.themes,
            &old.themes,
            &mut index.themes,
            extensions,
            modified,
            |entry| &entry.extension,
        );
        restore_providers(
            self.icon_themes,
            &old.icon_themes,
            &mut index.icon_themes,
            extensions,
            modified,
            |entry| &entry.extension,
        );
    }
}

fn restore_providers<K: Ord, V>(
    displaced: Vec<(K, V)>,
    old: &BTreeMap<K, V>,
    new: &mut BTreeMap<K, V>,
    extensions: &BTreeMap<Arc<str>, ExtensionIndexEntry>,
    modified: &mut HashSet<Arc<str>>,
    owner: impl Fn(&V) -> &Arc<str>,
) {
    for (name, fallback) in displaced.into_iter().rev() {
        if let Some(current) = new.get_mut(&name)
            && extensions
                .get(owner(current))
                .is_some_and(|entry| entry.disabled)
            && extensions
                .get(owner(&fallback))
                .is_some_and(|entry| !entry.disabled)
        {
            if old.get(&name).map(&owner) != Some(owner(&fallback)) {
                modified.insert(owner(&fallback).clone());
            }
            *current = fallback;
        }
    }
}
