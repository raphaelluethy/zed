use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use collections::BTreeMap;
use db::kvp::KeyValueStore;
use extension_host::{ExtensionSettings, ExtensionStatus, ExtensionStore};
use gpui::{App, AppContext as _, Context, SharedString, Task, WeakEntity, Window};
use project::{Event, WorktreeId, project_settings::SettingsObserverEvent};
use settings::{Settings, SettingsFile, SettingsStore};
use ui::prelude::*;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    Workspace,
    notifications::{
        NotificationId, NotifyTaskExt, simple_message_notification::MessageNotification,
    },
};

use super::{MAX_IDS, registry_ids};
use crate::{ExtensionFilter, ExtensionsPage};

#[cfg(test)]
mod tests;

const DEBOUNCE: Duration = Duration::from_millis(250);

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
        cx.subscribe(project, {
            let checked = checked.clone();
            let pending = pending.clone();
            move |workspace, _, event, cx| match event {
                Event::WorktreeAdded(_) => pending.set(check(checked.clone(), cx)),
                Event::WorktreeRemoved(id) => {
                    checked.borrow_mut().remove(id);
                    workspace.dismiss_notification(&notification_id(*id), cx);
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

fn notification_id(worktree: WorktreeId) -> NotificationId {
    NotificationId::composite::<Recommendations>(worktree.to_usize())
}

fn check(
    checked: Rc<RefCell<BTreeMap<WorktreeId, String>>>,
    cx: &mut Context<Workspace>,
) -> Task<()> {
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
            if store.read_with(cx, |store, _| list.missing(store).next().is_none()) {
                continue;
            }
            let database = cx.update(|cx| KeyValueStore::global(cx));
            let key = list.key.clone();
            let Some(saved) = cx
                .background_spawn(async move { database.read_kvp(&key).log_err() })
                .await
            else {
                continue;
            };
            checked
                .borrow_mut()
                .insert(list.worktree, list.fingerprint.clone());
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
    checked: &mut BTreeMap<WorktreeId, String>,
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
            if checked.remove(&worktree).is_some() {
                stale.push(worktree);
            }
            continue;
        }
        if ids.len() > MAX_IDS {
            // An empty fingerprint remembers the warning until the list is valid again.
            if checked
                .insert(worktree, String::new())
                .is_none_or(|old| !old.is_empty())
            {
                log::warn!(
                    "Ignoring recommended_extensions for {:?}: more than {MAX_IDS} entries",
                    tree.abs_path()
                );
                stale.push(worktree);
            }
            continue;
        }
        let ids = registry_ids(ids.iter().map(AsRef::as_ref));
        let fingerprint = ids.join(",");
        if !ids.is_empty() && checked.get(&worktree) == Some(&fingerprint) {
            continue;
        }
        if checked.remove(&worktree).is_some() {
            stale.push(worktree);
        }
        if !ids.is_empty() {
            lists.push(Recommendations {
                worktree,
                name: tree.root_name_str().to_owned(),
                key: format!(
                    "recommended_extensions:{:?}:{:?}",
                    project.remote_connection_identity(cx),
                    tree.abs_path()
                ),
                fingerprint,
                ids,
            });
        }
    }
    for worktree in stale {
        workspace.dismiss_notification(&notification_id(worktree), cx);
    }
    lists
}

impl Recommendations {
    fn missing<'a>(&'a self, store: &'a ExtensionStore) -> impl Iterator<Item = &'a Arc<str>> {
        self.ids
            .iter()
            .filter(|id| store.extension_status(id) == ExtensionStatus::NotInstalled)
    }

    fn show(self, workspace: &mut Workspace, cx: &mut Context<Workspace>) {
        let store = ExtensionStore::global(cx);
        let mut ids = self.missing(store.read(cx)).cloned().collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let workspace_handle = cx.weak_entity();
        workspace.show_notification(notification_id(self.worktree), cx, |cx| {
            cx.new(|cx| {
                let notification = self.notification(ids.clone(), workspace_handle.clone(), cx);
                let subscription = cx.subscribe(
                    &store,
                    move |notification: &mut MessageNotification, store, event, cx| {
                        if let extension_host::Event::ExtensionsUpdated = event {
                            let store = store.read(cx);
                            if self.missing(store).eq(&ids) {
                                return;
                            }
                            ids.clear();
                            ids.extend(self.missing(store).cloned());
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
            install_all(ids.clone(), cx).detach_and_notify_err(
                workspace_handle.clone(),
                window,
                cx,
            );
        })
        .secondary_message("Dismiss")
        .secondary_on_click(move |_, cx| {
            let database = KeyValueStore::global(cx);
            let key = key.clone();
            let fingerprint = fingerprint.clone();
            db::write_and_log(cx, move || async move {
                database.write_kvp(key, fingerprint).await
            });
        })
    }
}

fn install_all(ids: Vec<Arc<str>>, cx: &App) -> Task<anyhow::Result<()>> {
    let store = ExtensionStore::global(cx);
    cx.spawn(async move |cx| {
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
