use crate::{
    Event, ExtensionIndex, ExtensionIndexEntry, ExtensionIndexIconThemeEntry,
    ExtensionIndexLanguageEntry, ExtensionIndexThemeEntry, ExtensionSettings, ExtensionStore,
};
use collections::{BTreeMap, HashSet};
use gpui::Context;
use language::LanguageName;
use settings::{Settings, SettingsStore};
use std::{path::PathBuf, sync::Arc};

impl ExtensionStore {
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
    ) -> (Vec<(Arc<str>, ExtensionIndexEntry)>, bool) {
        let disabled = &ExtensionSettings::get_global(cx).disabled_extensions;
        let mut disabled_changed = false;
        let suppressed = index
            .extensions
            .extract_if(.., |id, entry| {
                if disabled.get(id) == Some(&true) {
                    entry.disabled = true;
                    disabled_changed |= self.extension_index.extensions.get(id) != Some(entry);
                }
                crate::SUPPRESSED_EXTENSIONS.contains(id.as_ref())
            })
            .collect();

        if !disabled.is_empty()
            && let Some(displaced) = displaced
        {
            displaced.restore(self, index);
        }
        disabled_changed |= self.extension_index.extensions.len() != index.extensions.len();
        (suppressed, disabled_changed)
    }

    pub(super) fn queue_shadow_rebuild_if_needed(&mut self, cx: &mut Context<Self>) {
        let disabled = &ExtensionSettings::get_global(cx).disabled_extensions;
        if !disabled.values().any(|disabled| *disabled) {
            return;
        }

        // The cache records names only for winning providers. For the others
        // we can tell which categories they provide, but not the exact names.
        let index = &self.extension_index;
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

    pub(super) fn active_themes<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Arc<str>> {
        self.active_extension(id)
            .into_iter()
            .flat_map(|_| &self.themes)
            .filter_map(move |(name, entry)| (entry.extension.as_ref() == id).then_some(name))
    }

    pub(super) fn active_icon_themes<'a>(
        &'a self,
        id: &'a str,
    ) -> impl Iterator<Item = &'a Arc<str>> {
        self.active_extension(id)
            .into_iter()
            .flat_map(|_| &self.icon_themes)
            .filter_map(move |(name, entry)| (entry.extension.as_ref() == id).then_some(name))
    }

    pub(super) fn active_theme(&self, name: &str) -> Option<&ExtensionIndexThemeEntry> {
        self.themes
            .get(name)
            .filter(|entry| self.active_extension(&entry.extension).is_some())
    }

    pub(super) fn active_icon_theme(&self, name: &str) -> Option<&ExtensionIndexIconThemeEntry> {
        self.icon_themes
            .get(name)
            .filter(|entry| self.active_extension(&entry.extension).is_some())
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
