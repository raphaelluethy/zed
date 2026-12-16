use crate::{
    ExtensionIndex, ExtensionIndexEntry, ExtensionIndexIconThemeEntry, ExtensionIndexLanguageEntry,
    ExtensionIndexThemeEntry, ExtensionSettings, ExtensionStore,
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
        let mut may_shadow = false;
        let suppressed = index
            .extensions
            .extract_if(.., |id, entry| {
                if disabled.get(id) == Some(&true) {
                    entry.disabled = true;
                    disabled_changed |= self.extension_index.extensions.get(id) != Some(entry);
                    let manifest = &entry.manifest;
                    may_shadow |= !manifest.languages.is_empty()
                        || !manifest.grammars.is_empty()
                        || !manifest.themes.is_empty()
                        || !manifest.icon_themes.is_empty();
                }
                crate::SUPPRESSED_EXTENSIONS.contains(id.as_ref())
            })
            .collect();

        if may_shadow && index.extensions.len() > 1 {
            if let Some(displaced) = displaced {
                displaced.restore(self, index);
            } else {
                // A cached index has no record of the providers it shadowed.
                drop(self.reload(None, cx));
            }
        }
        disabled_changed |= self.extension_index.extensions.len() != index.extensions.len();
        (suppressed, disabled_changed)
    }

    pub(super) fn restore_shared_grammars(
        &self,
        index: &ExtensionIndex,
        unloading: &[Arc<str>],
        grammars: &mut Vec<(Arc<str>, PathBuf)>,
    ) {
        for id in unloading {
            if !index.extensions.get(id).is_some_and(|entry| entry.disabled) {
                continue;
            }
            let Some(previous) = self.extension_index.extensions.get(id) else {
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
    pub languages: Vec<(LanguageName, ExtensionIndexLanguageEntry)>,
    pub themes: Vec<(Arc<str>, ExtensionIndexThemeEntry)>,
    pub icon_themes: Vec<(Arc<str>, ExtensionIndexIconThemeEntry)>,
}

impl DisplacedResources {
    pub(super) fn restore(self, store: &mut ExtensionStore, index: &mut ExtensionIndex) {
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
