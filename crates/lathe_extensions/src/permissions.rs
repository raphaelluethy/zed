use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use futures::{StreamExt as _, channel::mpsc};
use fuzzy::{StringMatch, StringMatchCandidate, match_strings};
use gpui::{App, AppContext as _, Context, Global, Subscription, Task, Window};
use lathe_extension_host::{Capability, Grants, Hooks};
use parking_lot::Mutex;
use picker::{Picker, PickerDelegate};
use serde::{Deserialize, Serialize};
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use util::ResultExt as _;
use workspace::notifications::{
    NotificationId, NotifyResultExt as _, dismiss_app_notification, show_app_notification,
    simple_message_notification::MessageNotification,
};

use super::{LatheExtensions, installed, single_line};

#[derive(Deserialize, Serialize)]
pub(super) struct SavedPermissions {
    source: PathBuf,
    decisions: BTreeMap<Capability, bool>,
}

enum PermissionRequest {
    Refresh,
    SourceChanged {
        id: Arc<str>,
        prompt: Option<NotificationId>,
    },
}

#[derive(Default)]
struct Entry {
    generation: u64,
    source: Option<PathBuf>,
    decisions: BTreeMap<Capability, bool>,
    pending: BTreeSet<Capability>,
    prompt: Option<NotificationId>,
    loaded: bool,
    dirty: bool,
    delete: bool,
    writing: bool,
}

pub(super) struct PermissionStore {
    permissions: Arc<Permissions>,
    writes: BTreeMap<Arc<str>, Task<()>>,
    _requests: Task<()>,
    _quit: Subscription,
}

impl Global for PermissionStore {}

pub(super) struct Permissions {
    grants: Grants,
    entries: Mutex<BTreeMap<Arc<str>, Entry>>,
    requests: mpsc::UnboundedSender<Result<PermissionRequest>>,
    database: KeyValueStore,
}

pub(super) fn key(id: &str) -> String {
    format!("lathe_extension_permissions:{id}")
}

fn description(capability: Capability) -> &'static str {
    match capability {
        Capability::BufferRead => "read the active buffer",
        Capability::BufferWrite => "change the active buffer",
        Capability::EventsOpen => "observe files opening",
        Capability::EventsSave => "observe file saves",
        Capability::EventsChange => "observe buffer changes",
        Capability::UiStatus => "show notifications and status items",
        Capability::UiPrompt => "prompt for input",
        Capability::TasksSpawn => "run terminal tasks",
        Capability::UiViews => "display views",
        Capability::UiDecorations => "decorate text in the editor",
        Capability::DiagnosticsRead => "read diagnostics",
        Capability::AgentThreads => "start agent threads",
        Capability::WorkspaceRead => "read workspace files",
        Capability::WorkspaceWrite => "edit workspace files",
        Capability::WorkspaceManage => "manage workspace folders",
    }
}

impl Hooks for Permissions {
    fn grants(&self) -> &Grants {
        &self.grants
    }

    fn load_grants(&self, id: &Arc<str>, source: &Path) -> Result<()> {
        let generation = {
            let mut entries = self.entries.lock();
            let entry = entries.entry(id.clone()).or_default();
            if entry.source.get_or_insert_with(|| source.to_owned()) != source {
                entry.source = Some(source.to_owned());
                self.source_changed(id, entry);
                return Ok(());
            }
            // A reload may race a queued write. Keep the newer in-memory decisions.
            if entry.loaded || entry.writing || entry.dirty || entry.delete {
                entry.loaded = true;
                self.publish(id, entry);
                return Ok(());
            }
            entry.generation
        };
        let saved = self
            .database
            .read_kvp(&key(id))
            .and_then(|value| Ok(value.as_deref().map(serde_json::from_str).transpose()?))
            .with_context(|| format!("reading permissions for {id}"))
            .log_err()
            .flatten();
        self.finish_load(id, generation, saved);
        Ok(())
    }

    fn request_permission(&self, id: &Arc<str>, capability: Capability) {
        let mut entries = self.entries.lock();
        let Some(entry) = entries.get_mut(id) else {
            return;
        };
        let notify = entry.loaded
            && !entry.decisions.contains_key(&capability)
            && entry.pending.insert(capability);
        drop(entries);
        if notify
            && self
                .requests
                .unbounded_send(Ok(PermissionRequest::Refresh))
                .is_err()
        {
            log::debug!("extension permissions UI closed");
        }
    }
}

impl Permissions {
    pub(super) fn global(cx: &mut App) -> Arc<Self> {
        if let Some(store) = cx.try_global::<PermissionStore>() {
            return store.permissions.clone();
        }
        let (permissions, requests) = Self::new(cx);
        let quit = cx.on_app_quit(|cx| {
            let store = cx.global_mut::<PermissionStore>();
            let writes = std::mem::take(&mut store.writes);
            let permissions = store.permissions.clone();
            let executor = cx.background_executor().clone();
            async move {
                futures::future::join_all(writes.into_values()).await;
                let failed = permissions
                    .entries
                    .lock()
                    .iter()
                    .filter_map(|(id, entry)| (entry.dirty || entry.delete).then_some(id.clone()))
                    .collect::<Vec<_>>();
                if !failed.is_empty() {
                    executor
                        .spawn(async move {
                            for id in failed {
                                permissions.flush(&id).await;
                            }
                        })
                        .await;
                }
            }
        });
        cx.set_global(PermissionStore {
            permissions: permissions.clone(),
            writes: BTreeMap::new(),
            _requests: requests,
            _quit: quit,
        });
        permissions
    }

    pub(super) fn new(cx: &App) -> (Arc<Self>, Task<()>) {
        let (requests, mut receiver) = mpsc::unbounded::<Result<PermissionRequest>>();
        let task = cx.spawn(async move |cx| {
            while let Some(request) = receiver.next().await {
                cx.update(|cx| match request.notify_app_err(cx) {
                    Some(PermissionRequest::Refresh) => Self::refresh(cx),
                    Some(PermissionRequest::SourceChanged { id, prompt }) => {
                        if let Some(prompt) = prompt {
                            dismiss_app_notification(&prompt, cx);
                        }
                        Self::global(cx).persist(&id, cx);
                    }
                    None => {}
                });
            }
        });
        let permissions = Arc::new(Self {
            grants: Grants::default(),
            entries: Mutex::default(),
            requests,
            database: KeyValueStore::global(cx),
        });
        (permissions, task)
    }

    pub(super) fn prompt_id(&self, id: &str) -> Option<NotificationId> {
        self.entries.lock().get(id)?.prompt.clone()
    }

    pub(super) fn retry_prompt(id: &str, cx: &mut App) {
        let permissions = &cx.global::<LatheExtensions>().permissions;
        let prompt = permissions
            .entries
            .lock()
            .get_mut(id)
            .and_then(|entry| entry.prompt.take());
        if let Some(prompt) = prompt {
            dismiss_app_notification(&prompt, cx);
            Self::refresh(cx);
        }
    }

    pub(super) fn finish_load(
        &self,
        id: &Arc<str>,
        generation: u64,
        saved: Option<SavedPermissions>,
    ) {
        let mut entries = self.entries.lock();
        let entry = entries.entry(id.clone()).or_default();
        if entry.generation != generation || entry.loaded {
            return;
        }
        if let Some(saved) = saved {
            if entry.source.as_ref() != Some(&saved.source) {
                self.source_changed(id, entry);
                return;
            }
            entry.decisions = saved.decisions;
        } else {
            entry.decisions.clear();
        }
        entry.loaded = true;
        self.publish(id, entry);
    }

    fn source_changed(&self, id: &Arc<str>, entry: &mut Entry) {
        entry.generation += 1;
        entry.decisions.clear();
        entry.pending.clear();
        entry.loaded = true;
        entry.dirty = true;
        self.publish(id, entry);
        let request = PermissionRequest::SourceChanged {
            id: id.clone(),
            prompt: entry.prompt.take(),
        };
        if self.requests.unbounded_send(Ok(request)).is_err() {
            log::debug!("extension permissions UI closed");
        }
    }

    fn publish(&self, id: &Arc<str>, entry: &Entry) {
        let allowed = entry
            .decisions
            .iter()
            .filter_map(|(capability, allowed)| allowed.then_some(*capability))
            .collect();
        self.grants.set(id.clone(), allowed);
    }

    pub(super) fn unload(id: &Arc<str>, cx: &mut App) {
        let permissions = cx.global::<LatheExtensions>().permissions.clone();
        let prompt = permissions.entries.lock().get_mut(id).and_then(|entry| {
            entry.loaded = false;
            entry.pending.clear();
            entry.prompt.take()
        });
        if let Some(prompt) = prompt {
            dismiss_app_notification(&prompt, cx);
        }
        permissions.grants.set(id.clone(), BTreeSet::new());
    }

    pub(super) fn uninstall(id: &Arc<str>, cx: &mut App) {
        let permissions = Self::global(cx);
        let mut entries = permissions.entries.lock();
        let entry = entries.entry(id.clone()).or_default();
        let prompt = entry.prompt.take();
        *entry = Entry {
            generation: entry.generation + 1,
            delete: true,
            writing: entry.writing,
            ..Entry::default()
        };
        drop(entries);
        if let Some(prompt) = prompt {
            dismiss_app_notification(&prompt, cx);
        }
        permissions.grants.set(id.clone(), BTreeSet::new());
        permissions.persist(id, cx);
    }

    pub(super) fn refresh(cx: &mut App) {
        let permissions = cx.global::<LatheExtensions>().permissions.clone();
        let extensions = installed(cx);
        let mut entries = permissions.entries.lock();
        let mut prompts = Vec::new();
        for extension in extensions {
            let manifest = &extension.manifest;
            let Some(entry) = entries.get_mut(&manifest.id) else {
                continue;
            };
            if entry.prompt.is_some() || entry.pending.is_empty() {
                continue;
            }
            let Some(lathe) = &extension.lathe else {
                continue;
            };
            // Never extend a prompt that the user may already be clicking.
            let prompt: Arc<[_]> = entry
                .pending
                .intersection(&lathe.declared)
                .copied()
                .collect();
            if !prompt.is_empty() {
                // A workspace can suppress the previous notification ID indefinitely.
                static NEXT_PROMPT: AtomicUsize = AtomicUsize::new(0);
                let notification = NotificationId::composite::<Permissions>(
                    NEXT_PROMPT.fetch_add(1, Ordering::Relaxed),
                );
                entry.prompt = Some(notification.clone());
                prompts.push((manifest.clone(), notification, prompt));
            }
        }
        drop(entries);
        for (manifest, notification, prompt) in prompts {
            let id = manifest.id.clone();
            let capabilities = prompt
                .iter()
                .map(|capability| description(*capability))
                .collect::<Vec<_>>()
                .join(", ");
            let message = format!(
                "Allow {} ({id}) to {capabilities}? Run the command again after allowing access.",
                single_line(&manifest.name)
            );
            show_app_notification(notification.clone(), cx, move |cx| {
                let answer = |allowed| {
                    let id = id.clone();
                    let prompt = prompt.clone();
                    let notification = notification.clone();
                    move |_: &mut Window, cx: &mut Context<MessageNotification>| {
                        let permissions = &cx.global::<LatheExtensions>().permissions;
                        if permissions.prompt_id(&id).as_ref() == Some(&notification) {
                            Self::decide(&id, &prompt, allowed, cx);
                        }
                    }
                };
                cx.new(|cx| {
                    MessageNotification::new(message.clone(), cx)
                        .with_title("Extension permission")
                        .show_close_button(false)
                        .primary_message("Allow")
                        .primary_on_click(answer(true))
                        .secondary_message("Deny")
                        .secondary_on_click(answer(false))
                })
            });
        }
    }

    fn decide(id: &Arc<str>, capabilities: &[Capability], allowed: bool, cx: &mut App) {
        let permissions = cx.global::<LatheExtensions>().permissions.clone();
        let mut entries = permissions.entries.lock();
        let Some(entry) = entries.get_mut(id) else {
            return;
        };
        for capability in capabilities {
            entry.decisions.insert(*capability, allowed);
            entry.pending.remove(capability);
        }
        let prompt = entry.prompt.take();
        entry.dirty = true;
        permissions.publish(id, entry);
        drop(entries);
        if let Some(prompt) = prompt {
            dismiss_app_notification(&prompt, cx);
        }
        permissions.persist(id, cx);
        Self::refresh(cx);
    }

    fn persist(self: Arc<Self>, id: &Arc<str>, cx: &mut App) {
        let writes = &mut cx.global_mut::<PermissionStore>().writes;
        writes.retain(|_, task| !task.is_ready());
        let mut entries = self.entries.lock();
        let Some(entry) = entries.get_mut(id) else {
            return;
        };
        if std::mem::replace(&mut entry.writing, true) {
            return;
        }
        drop(entries);
        let task = cx.background_spawn({
            let id = id.clone();
            async move { self.flush(&id).await }
        });
        cx.global_mut::<PermissionStore>()
            .writes
            .insert(id.clone(), task);
    }

    async fn flush(&self, id: &Arc<str>) {
        loop {
            let decisions = {
                let mut entries = self.entries.lock();
                let Some(entry) = entries.get_mut(id) else {
                    return;
                };
                if std::mem::take(&mut entry.delete) {
                    None
                } else if std::mem::take(&mut entry.dirty) {
                    entry.source.clone().map(|source| SavedPermissions {
                        source,
                        decisions: entry.decisions.clone(),
                    })
                } else {
                    entry.writing = false;
                    // A KV read that started before uninstall can still finish after this delete.
                    if !entry.loaded && entry.generation == 0 {
                        entries.remove(id);
                    }
                    return;
                }
            };
            let result = async {
                match &decisions {
                    Some(decisions) => {
                        self.database
                            .write_kvp(key(id), serde_json::to_string(decisions)?)
                            .await
                    }
                    None => self.database.delete_kvp(key(id)).await,
                }
            }
            .await;
            if let Err(error) = result {
                let error = error.context(format!("saving permissions for {id}"));
                log::error!("{error:#}");
                if self.requests.unbounded_send(Err(error)).is_err() {
                    log::debug!("extension permissions UI closed");
                }
                let mut entries = self.entries.lock();
                let Some(entry) = entries.get_mut(id) else {
                    return;
                };
                // A newer decision or uninstall supersedes the failed write.
                if entry.dirty || entry.delete {
                    continue;
                }
                entry.delete = decisions.is_none();
                entry.dirty = decisions.is_some();
                entry.writing = false;
                return;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct PermissionPicker {
    rows: Vec<(Arc<str>, Capability, SharedString)>,
    candidates: Arc<Vec<StringMatchCandidate>>,
    matches: Vec<StringMatch>,
    selected: usize,
}

impl PermissionPicker {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Picker<Self>>) -> Self {
        cx.observe_global_in::<LatheExtensions>(window, |picker, window, cx| {
            picker.delegate.load_rows(cx);
            picker.refresh(window, cx);
        })
        .detach();
        cx.observe_global_in::<PermissionStore>(window, |_, _, cx| cx.notify())
            .detach();
        let mut picker = Self::default();
        picker.load_rows(cx);
        picker
    }

    fn load_rows(&mut self, cx: &App) {
        self.rows.clear();
        for extension in installed(cx) {
            let Some(lathe) = &extension.lathe else {
                continue;
            };
            let manifest = &extension.manifest;
            let name = single_line(&manifest.name);
            for capability in &lathe.declared {
                let label = format!("{name} ({}): {}", manifest.id, description(*capability));
                self.rows
                    .push((manifest.id.clone(), *capability, label.into()));
            }
        }
        self.rows.sort_by(|left, right| left.2.cmp(&right.2));
        self.matches.clear();
        self.candidates = Arc::new(
            self.rows
                .iter()
                .enumerate()
                .map(|(index, (_, _, label))| StringMatchCandidate::new(index, label))
                .collect(),
        );
    }
}

impl PickerDelegate for PermissionPicker {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "lathe-extension-permissions"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(&mut self, index: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected = index;
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Filter permissions… Enter to toggle".into()
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        Some(
            if self.rows.is_empty() {
                "No Lathe extensions request permissions"
            } else {
                "No matching permissions"
            }
            .into(),
        )
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let candidates = self.candidates.clone();
        let background = cx.background_executor().clone();
        cx.spawn_in(window, async move |picker, cx| {
            let matches = match_strings(
                candidates.clone(),
                query.trim(),
                false,
                true,
                candidates.len(),
                Default::default(),
                background,
            )
            .await;
            picker
                .update(cx, |picker, _| {
                    picker.delegate.matches = matches;
                    picker.delegate.selected = 0;
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _: bool, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some((id, capability, _)) = self
            .matches
            .get(self.selected)
            .and_then(|matched| self.rows.get(matched.candidate_id))
        else {
            return;
        };
        if !installed(cx).any(|extension| {
            extension.manifest.id == *id
                && extension
                    .lathe
                    .as_ref()
                    .is_some_and(|lathe| lathe.declared.contains(capability))
        }) {
            return;
        }
        let allowed = cx
            .global::<LatheExtensions>()
            .permissions
            .grants
            .allows(id, *capability);
        Permissions::decide(id, &[*capability], !allowed, cx);
        cx.notify();
    }

    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<ListItem> {
        let matched = self.matches.get(index)?;
        let (id, capability, label) = self.rows.get(matched.candidate_id)?;
        let permissions = &cx.global::<LatheExtensions>().permissions;
        let decision = permissions
            .entries
            .lock()
            .get(id)?
            .decisions
            .get(capability)
            .copied();
        let (status, color) = match decision {
            None => ("Ask", Color::Muted),
            Some(true) => ("Allowed", Color::Success),
            Some(false) => ("Denied", Color::Muted),
        };
        Some(
            ListItem::new(("permission", index))
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(HighlightedLabel::new(label.clone(), matched.positions.clone()).truncate())
                .end_slot(Label::new(status).color(color).size(LabelSize::Small)),
        )
    }
}
