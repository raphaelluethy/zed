use std::{
    cell::{Cell, RefCell},
    hash::BuildHasher,
    path::Path,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use collections::{BTreeMap, BTreeSet, FxBuildHasher};
use db::kvp::KeyValueStore;
use extension_host::{ExtensionSettings, ExtensionStatus, ExtensionStore};
use gpui::{App, AppContext as _, Context, Global, SharedString, Task, WeakEntity, Window};
use project::{Event, WorktreeId, project_settings::SettingsObserverEvent};
use settings::{Settings, SettingsFile, SettingsStore};
use ui::prelude::*;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    AppState, RemoteConnectionIdentity, Workspace,
    notifications::{
        NotificationId, NotifyTaskExt, simple_message_notification::MessageNotification,
    },
};

use super::{MAX_IDS, registry_ids};
use crate::{ExtensionFilter, ExtensionsPage};

#[cfg(test)]
mod tests;

const DEBOUNCE: Duration = Duration::from_millis(250);

type CheckedLists = BTreeMap<WorktreeId, (String, String)>;

#[derive(Default)]
struct ActiveInstalls(Rc<RefCell<BTreeSet<String>>>);

impl Global for ActiveInstalls {}

struct Recommendations {
    worktree: WorktreeId,
    name: String,
    key: String,
    fingerprint: String,
    ids: Vec<Arc<str>>,
}

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let project = workspace.project();
        if window.is_none() || project.read(cx).is_via_collab() {
            return;
        }

        let observer = project.read(cx).settings_observer().clone();
        let checked = Rc::new(RefCell::new(BTreeMap::default()));
        let pending = Rc::new(Cell::new(check(checked.clone(), cx)));
        cx.on_release({
            let pending = pending.clone();
            move |_, _| pending.set(Task::ready(()))
        })
        .detach();
        cx.subscribe(project, {
            let checked = checked.clone();
            let pending = pending.clone();
            move |workspace, _, event, cx| match event {
                Event::WorktreeAdded(_) => pending.set(check(checked.clone(), cx)),
                Event::WorktreeRemoved(id) => {
                    if let Some((key, _)) = checked.borrow_mut().remove(id) {
                        workspace.dismiss_notification(&notification_id(&key), cx);
                    }
                    pending.set(check(checked.clone(), cx));
                }
                _ => {}
            }
        })
        .detach();
        cx.subscribe(&observer, move |_, _, event, cx| {
            if let SettingsObserverEvent::LocalSettingsUpdated(_) = event {
                pending.set(check(checked.clone(), cx));
            }
        })
        .detach();
    })
    .detach();
}

fn project_key(remote: Option<RemoteConnectionIdentity<'_>>, root: &Path) -> String {
    let identity = match remote {
        Some(RemoteConnectionIdentity::Ssh {
            host,
            username,
            port,
        }) => serde_json::json!(["ssh", host, username, port]),
        Some(RemoteConnectionIdentity::Wsl { distro_name, user }) => {
            serde_json::json!(["wsl", distro_name, user])
        }
        Some(RemoteConnectionIdentity::Docker {
            container_id,
            remote_user,
        }) => serde_json::json!(["docker", container_id, remote_user]),
        // Feature unification can expose Mock even outside cfg(test).
        other => other.map_or_else(
            || serde_json::json!(["local"]),
            |remote| serde_json::json!(["other", FxBuildHasher.hash_one(remote)]),
        ),
    };
    format!(
        "recommended_extensions:{identity}:{}",
        root.as_os_str().as_encoded_bytes().escape_ascii()
    )
}

fn notification_id(key: &str) -> NotificationId {
    NotificationId::composite::<Recommendations>(SharedString::from(key))
}

fn dismiss_in_all_windows(key: &str, cx: &mut App) {
    let Some(state) = AppState::try_global(cx) else {
        return;
    };
    let id = notification_id(key);
    let workspaces = state
        .workspace_store
        .read(cx)
        .workspaces()
        .cloned()
        .collect::<Vec<_>>();
    for workspace in workspaces {
        if let Some(workspace) = workspace.upgrade() {
            workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        }
    }
}

fn check(checked: Rc<RefCell<CheckedLists>>, cx: &mut Context<Workspace>) -> Task<()> {
    cx.spawn(async move |workspace, cx| {
        cx.background_executor().timer(DEBOUNCE).await;
        let Ok(lists) = workspace.update(cx, |workspace, cx| {
            changed_lists(workspace, &mut checked.borrow_mut(), cx)
        }) else {
            return;
        };
        if lists.is_empty() {
            return;
        }
        let store = cx.update(|cx| ExtensionStore::global(cx));
        store
            .read_with(cx, |store, _| store.wait_for_initial_index())
            .await;
        for list in lists {
            if store.read_with(cx, |store, cx| list.missing(store, cx).next().is_none()) {
                continue;
            }
            let database = cx.update(|cx| KeyValueStore::global(cx));
            let key = list.key.clone();
            #[cfg(test)]
            let reads = cx.update(|cx| cx.try_global::<tests::KvReadCounter>().cloned());
            let Some(saved) = cx
                .background_spawn(async move {
                    #[cfg(test)]
                    if let Some(reads) = reads {
                        reads.record();
                    }
                    database.read_kvp(&key).log_err()
                })
                .await
            else {
                continue;
            };
            checked
                .borrow_mut()
                .insert(list.worktree, (list.key.clone(), list.fingerprint.clone()));
            if saved.as_ref() == Some(&list.fingerprint) {
                continue;
            }
            workspace
                .update(cx, |workspace, cx| list.show(workspace, cx))
                .ok();
        }
    })
}

fn changed_lists(
    workspace: &mut Workspace,
    checked: &mut CheckedLists,
    cx: &mut Context<Workspace>,
) -> Vec<Recommendations> {
    let project = workspace.project().read(cx);
    let settings = cx.global::<SettingsStore>();
    let mut lists = Vec::new();
    let mut stale = Vec::new();
    for tree in project.visible_worktrees(cx) {
        let tree = tree.read(cx);
        let worktree = tree.id();
        let file = SettingsFile::Project((worktree, RelPath::empty_arc()));
        let ids = settings
            .get_content_for_file(file)
            .and_then(|content| content.project.recommended_extensions.as_deref())
            .unwrap_or_default();
        if ids.is_empty() || !ExtensionSettings::get_global(cx).suggest_extensions {
            if let Some((key, _)) = checked.remove(&worktree) {
                stale.push(key);
            }
            continue;
        }
        let key = project_key(project.remote_connection_identity(cx), &tree.abs_path());
        if ids.len() > MAX_IDS {
            // An empty fingerprint remembers the warning until the list is valid again.
            let previous = checked.insert(worktree, (key, String::new()));
            if previous.as_ref().is_none_or(|(_, old)| !old.is_empty()) {
                log::warn!(
                    "Ignoring recommended_extensions for {:?}: more than {MAX_IDS} entries",
                    tree.abs_path()
                );
                if let Some((key, _)) = previous {
                    stale.push(key);
                }
            }
            continue;
        }
        let ids = registry_ids(ids.iter().map(AsRef::as_ref));
        let fingerprint = ids.join(",");
        if !ids.is_empty()
            && checked
                .get(&worktree)
                .is_some_and(|(old_key, old)| *old_key == key && *old == fingerprint)
        {
            continue;
        }
        if let Some((old_key, _)) = checked.remove(&worktree) {
            stale.push(old_key);
        }
        if !ids.is_empty() {
            lists.push(Recommendations {
                worktree,
                name: tree.root_name_str().to_owned(),
                key,
                fingerprint,
                ids,
            });
        }
    }
    for key in stale {
        workspace.dismiss_notification(&notification_id(&key), cx);
    }
    lists
}

impl Recommendations {
    fn missing<'a>(
        &'a self,
        store: &'a ExtensionStore,
        cx: &'a App,
    ) -> impl Iterator<Item = &'a Arc<str>> {
        let settings = ExtensionSettings::get_global(cx);
        self.ids.iter().filter(move |id| {
            store.extension_status(id) == ExtensionStatus::NotInstalled
                && settings.auto_install_extensions.get(*id) != Some(&true)
        })
    }

    fn show(self, workspace: &mut Workspace, cx: &mut Context<Workspace>) {
        if !ExtensionSettings::get_global(cx).suggest_extensions
            || cx
                .try_global::<ActiveInstalls>()
                .is_some_and(|active| active.0.borrow().contains(&self.key))
        {
            return;
        }
        let store = ExtensionStore::global(cx);
        let mut ids = self
            .missing(store.read(cx), cx)
            .cloned()
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let workspace_handle = cx.weak_entity();
        workspace.show_notification(notification_id(&self.key), cx, |cx| {
            cx.new(|cx| {
                let notification = self.notification(ids.clone(), workspace_handle.clone(), cx);
                let subscription = cx.subscribe(
                    &store,
                    move |notification: &mut MessageNotification, store, event, cx| {
                        if let extension_host::Event::ExtensionsUpdated = event {
                            let store = store.read(cx);
                            if self.missing(store, cx).eq(&ids) {
                                return;
                            }
                            ids.clear();
                            ids.extend(self.missing(store, cx).cloned());
                            if ids.is_empty() {
                                notification.dismiss(cx);
                            } else {
                                *notification =
                                    self.notification(ids.clone(), workspace_handle.clone(), cx);
                                cx.notify();
                            }
                        }
                    },
                );
                cx.on_release(move |_, _| drop(subscription)).detach();
                notification
            })
        });
    }

    fn notification(
        &self,
        ids: Vec<Arc<str>>,
        workspace_handle: WeakEntity<Workspace>,
        cx: &mut App,
    ) -> MessageNotification {
        let message = SharedString::from(if ids.len() <= 3 {
            format!("{} recommends: {}", self.name, ids.join(", "))
        } else {
            format!("{} recommends {} extensions", self.name, ids.len())
        });
        let filter = SharedString::from(ids.join(","));
        let install_key = self.key.clone();
        let key = self.key.clone();
        let fingerprint = self.fingerprint.clone();
        MessageNotification::new_from_builder(cx, {
            let workspace = workspace_handle.clone();
            move |_, cx| {
                let workspace = workspace.clone();
                let filter = filter.clone();
                v_flex()
                    .items_start()
                    .gap_1()
                    .child(Label::new(message.clone()))
                    .child(
                        Button::new("view-extensions", "View Extensions")
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(move |notification, _, window, cx| {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        view_extensions(&filter, workspace, window, cx)
                                    })
                                    .log_err();
                                notification.dismiss(cx);
                            })),
                    )
                    .into_any_element()
            }
        })
        .show_close_button(false)
        .primary_message("Install All")
        .primary_on_click(move |window, cx| {
            dismiss_in_all_windows(&install_key, cx);
            install_all(install_key.clone(), ids.clone(), cx).detach_and_notify_err(
                workspace_handle.clone(),
                window,
                cx,
            );
        })
        .secondary_message("Dismiss")
        .secondary_on_click(move |_, cx| {
            dismiss_in_all_windows(&key, cx);
            let database = KeyValueStore::global(cx);
            let key = key.clone();
            let fingerprint = fingerprint.clone();
            db::write_and_log(cx, move || async move {
                database.write_kvp(key, fingerprint).await
            });
        })
    }
}

fn install_all(key: String, ids: Vec<Arc<str>>, cx: &mut App) -> Task<anyhow::Result<()>> {
    let active = cx.default_global::<ActiveInstalls>().0.clone();
    if !active.borrow_mut().insert(key.clone()) {
        return Task::ready(Ok(()));
    }
    let release = util::defer(move || {
        active.borrow_mut().remove(&key);
    });
    let store = ExtensionStore::global(cx);
    cx.spawn(async move |cx| {
        let _release = release;
        let mut failed = Vec::new();
        for id in ids {
            let task = store.update(cx, |store, cx| {
                (store.extension_status(&id) == ExtensionStatus::NotInstalled)
                    .then(|| store.install_latest_extension_task(id.clone(), cx))
            });
            if let Some(task) = task
                && let Err(error) = task.await
            {
                log::error!("Failed to install {id}: {error:#}");
                failed.push(id);
            }
        }
        anyhow::ensure!(
            failed.is_empty(),
            "Failed to install: {}",
            failed.join(", ")
        );
        Ok(())
    })
}

fn view_extensions(
    ids: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(page) = workspace.item_of_type::<ExtensionsPage>(cx) {
        page.update(cx, |page, cx| {
            page.filter = ExtensionFilter::All;
            page.provides_filter = None;
            page.remote_extensions.clear();
            page.displayed_extensions.clear();
            page.focus_extension(ids, window, cx);
        });
        workspace.activate_item(&page, true, true, window, cx);
    } else {
        let page = ExtensionsPage::new(workspace, None, Some(ids), window, cx);
        workspace.add_item_to_active_pane(Box::new(page), None, true, window, cx);
    }
}
