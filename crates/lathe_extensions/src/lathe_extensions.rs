mod buffers;
mod permissions;
#[cfg(test)]
mod tests;

use std::{cell::RefCell, sync::Arc};

use command_palette_hooks::ProvidedCommand;
use extension::ExtensionEvents;
use extension_host::{
    ExtensionStore,
    wasm_host::{LatheInitializer, WasmExtension},
};
use futures::channel::mpsc;
use gpui::{App, Context, Global, Subscription, Task, Window, actions};
use lathe_extension_host::HookHandle;
use permissions::{PermissionPicker, Permissions};
use picker::Picker;
use schemars::JsonSchema;
use serde::Deserialize;
use util::ResultExt as _;
use workspace::Workspace;

actions!(
    lathe_extensions,
    [
        /// Review and change the permissions of installed Lathe extensions.
        ManagePermissions,
    ]
);

/// Run a command registered by a Lathe extension.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, gpui::Action)]
#[action(namespace = extension)]
#[serde(deny_unknown_fields)]
pub struct RunCommand {
    pub extension_id: Arc<str>,
    #[serde(alias = "command")]
    pub command_id: Arc<str>,
}

struct LatheExtensions {
    extensions: Vec<WasmExtension>,
    commands: Vec<ProvidedCommand>,
    permissions: Arc<Permissions>,
    running: RefCell<Vec<Task<()>>>,
    _subscriptions: Vec<Subscription>,
}

impl Global for LatheExtensions {}

pub fn init(cx: &mut App) {
    cx.set_global(LatheInitializer(install));
    // An extension may be uninstalled without ever loading in this session.
    cx.subscribe(&ExtensionStore::global(cx), |_, event, cx| {
        if let extension_host::Event::ExtensionUninstalled(id) = event {
            Permissions::uninstall(id, cx);
        }
    })
    .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(run_command);
        workspace.register_action(|workspace, _: &ManagePermissions, window, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                let delegate = PermissionPicker::new(window, cx);
                Picker::uniform_list(delegate, window, cx)
            });
        });
    })
    .detach();
}

fn install(handle: &HookHandle, cx: &mut App) {
    let Some(store) = ExtensionStore::try_global(cx) else {
        return;
    };
    if !Arc::ptr_eq(handle, &store.read(cx).wasm_host.lathe_hooks) {
        return;
    }
    let permissions = Permissions::global(cx);
    if handle.set(permissions.clone()).is_err() {
        return;
    }
    let mut subscriptions = vec![cx.subscribe(&store, |_, event, cx| {
        if matches!(event, extension_host::Event::ExtensionsUpdated) {
            refresh(cx);
        }
    })];
    if let Some(events) = ExtensionEvents::try_global(cx) {
        subscriptions.push(cx.subscribe(&events, |_, event, cx| {
            if matches!(event, extension::Event::ExtensionsInstalledChanged) {
                refresh(cx);
            }
        }));
    }
    cx.set_global(LatheExtensions {
        extensions: Vec::new(),
        commands: Vec::new(),
        permissions,
        running: RefCell::default(),
        _subscriptions: subscriptions,
    });
    command_palette_hooks::register_provider(|cx| &cx.global::<LatheExtensions>().commands, cx);
}

fn installed(cx: &App) -> impl Iterator<Item = &WasmExtension> {
    cx.try_global::<LatheExtensions>()
        .into_iter()
        .flat_map(|state| &state.extensions)
}

fn single_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        match character {
            '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}' => continue,
            _ if character.is_whitespace() || character.is_control() => space = !line.is_empty(),
            _ => {
                if space {
                    line.push(' ');
                    space = false;
                }
                line.push(character);
            }
        }
    }
    line
}

fn refresh(cx: &mut App) {
    let store = ExtensionStore::global(cx);
    let store = store.read(cx);
    let current = store
        .wasm_extensions
        .iter()
        .filter_map(|(_, extension)| extension.lathe.as_ref().map(|_| extension));
    let previous = &cx.global::<LatheExtensions>().extensions;
    if current.clone().count() == previous.len()
        && current
            .clone()
            .zip(previous)
            .all(|(extension, old)| old.same_instance(extension))
    {
        return;
    }
    let extensions = current.cloned().collect::<Vec<_>>();
    let state = cx.global_mut::<LatheExtensions>();
    let old = std::mem::replace(&mut state.extensions, extensions);
    let mut commands = Vec::new();
    for extension in &state.extensions {
        let manifest = &extension.manifest;
        if let Some(lathe) = &extension.lathe {
            let name = single_line(&manifest.name);
            for (id, title) in &lathe.commands {
                commands.push(ProvidedCommand {
                    name: format!("{name}: {}", single_line(title)).into(),
                    action: Box::new(RunCommand {
                        extension_id: manifest.id.clone(),
                        command_id: id.clone(),
                    }),
                });
            }
        }
    }
    state.commands = commands;
    for extension in old {
        if !installed(cx).any(|new| new.same_instance(&extension)) {
            extension.unload_lathe();
            Permissions::unload(&extension.manifest.id, cx);
        }
    }
    Permissions::refresh(cx);
}

fn run_command(
    workspace: &mut Workspace,
    action: &RunCommand,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let extension = installed(cx)
        .find(|extension| extension.manifest.id == action.extension_id)
        .cloned();
    let Some(extension) = extension else {
        workspace.show_error(
            format!("Extension {} is not loaded", action.extension_id),
            cx,
        );
        return;
    };
    if let Some(prompt) = cx
        .global::<LatheExtensions>()
        .permissions
        .prompt_id(&action.extension_id)
        && !workspace.has_notification(&prompt)
    {
        Permissions::retry_prompt(&action.extension_id, cx);
    }
    let command = action.command_id.clone();
    let mut call = buffers::Call::command(workspace, cx);
    let task = cx.spawn_in(window, async move |workspace, cx| {
        let (sender, requests) = mpsc::unbounded();
        let (result, ()) = futures::join!(
            extension.run_lathe_command(command.clone(), Some(sender)),
            call.serve(requests, cx),
        );
        if let Err(error) = result {
            let denied = error.to_string().starts_with("permission denied:");
            if denied {
                // The guest can finish before the UI drains its permission requests.
                cx.update(|_, cx| Permissions::refresh(cx)).log_err();
            }
            workspace
                .update(cx, |workspace, cx| {
                    if denied
                        && let Some(prompt) = cx
                            .global::<LatheExtensions>()
                            .permissions
                            .prompt_id(&extension.manifest.id)
                        && workspace.has_notification(&prompt)
                    {
                        return;
                    }
                    workspace.show_error(
                        single_line(&format!(
                            "{}: {command} failed: {error:#}",
                            extension.manifest.name
                        )),
                        cx,
                    );
                })
                .log_err();
        }
    });
    let mut running = cx.global::<LatheExtensions>().running.borrow_mut();
    running.retain(|task| !task.is_ready());
    running.push(task);
}
