use crate::{
    Event, ExtensionIndex, ExtensionIndexEntry, ExtensionIndexIconThemeEntry,
    ExtensionIndexLanguageEntry, ExtensionIndexThemeEntry, ExtensionSettings, ExtensionStore,
};
use collections::{BTreeMap, BTreeSet, HashSet};
use gpui::Context;
use language::LanguageName;
use serde::{Deserialize, Serialize};
use settings::{Settings, SettingsStore};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

fn disabled_ids(cx: &gpui::App) -> BTreeSet<Arc<str>> {
    ExtensionSettings::get_global(cx)
        .disabled_extensions
        .iter()
        .filter(|(_, disabled)| **disabled)
        .map(|(id, _)| id.clone())
        .collect()
}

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

    pub(super) fn observe_disabled_extensions(
        cx: &mut Context<Self>,
    ) -> impl Fn(&str, &Path) -> bool + use<> {
        let disabled = Arc::new(RwLock::new(
            ExtensionSettings::get_global(cx)
                .disabled_extensions
                .clone(),
        ));
        let previous = disabled.clone();
        cx.observe_global::<SettingsStore>(move |store, cx| {
            let current = &ExtensionSettings::get_global(cx).disabled_extensions;
            if current != &*previous.read().unwrap_or_else(PoisonError::into_inner) {
                previous
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone_from(current);
                drop(store.reload(None, cx));
            }
        })
        .detach();

        // Directory events include installs and removals, even for disabled extensions.
        move |id, path| {
            path.components().nth(1).is_none()
                || disabled
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(id)
                    != Some(&true)
        }
    }

    pub(super) fn prepare_activation(
        &mut self,
        index: &mut ExtensionIndex,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut displaced = index.displaced.take().unwrap_or_default();
        let mut disabled = disabled_ids(cx);
        if displaced.disabled_ids != disabled {
            // The watcher skipped edits to these extensions. Don't load stale names
            // if settings changed while Zed was closed or the index was rebuilding.
            disabled.append(&mut displaced.disabled_ids);
            drop(self.reload(None, cx));
        }
        let old = &self.extension_index.extensions;
        let mut disabled_changed = old.len() != index.extensions.len();
        if disabled.is_empty() {
            return disabled_changed;
        }
        for id in &disabled {
            if let Some(entry) = index.extensions.get_mut(id) {
                entry.disabled = true;
                disabled_changed = disabled_changed || old.get(id) != Some(entry);
            }
        }

        displaced.restore(self, index);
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

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct DisplacedResources {
    #[serde(default)]
    disabled_ids: BTreeSet<Arc<str>>,
    #[serde(default)]
    languages: Vec<(LanguageName, ExtensionIndexLanguageEntry)>,
    #[serde(default)]
    themes: Vec<(Arc<str>, ExtensionIndexThemeEntry)>,
    #[serde(default)]
    icon_themes: Vec<(Arc<str>, ExtensionIndexIconThemeEntry)>,
}

impl DisplacedResources {
    pub(super) fn new(cx: &gpui::App) -> Self {
        Self {
            disabled_ids: disabled_ids(cx),
            ..Self::default()
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.disabled_ids.is_empty()
            && self.languages.is_empty()
            && self.themes.is_empty()
            && self.icon_themes.is_empty()
    }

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
