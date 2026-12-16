mod connect;
mod loader;
#[cfg(test)]
mod tests;

use fs::Fs;
use gpui::{
    Action, AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable, Render, Subscription,
    WeakEntity, actions, uniform_list,
};
use settings::{IntoGpui, PanelSettingsContent, SettingsStore};
use ui::{Tooltip, prelude::*};
use workspace::{
    HideStatusItem, MultiWorkspaceEvent, Panel, Workspace,
    dock::{DockPosition, PanelEvent},
};

use connect::ConnectModal;
use loader::{Loader, Row, State};

actions!(
    pull_request_panel,
    [
        /// Toggles focus on the pull request panel.
        ToggleFocus,
    ]
);

pub struct PullRequestPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    visibility: Vec<Subscription>,
    loader: Option<Entity<Loader>>,
}

impl Focusable for PullRequestPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for PullRequestPanel {}

fn settings(cx: &App) -> Option<&PanelSettingsContent> {
    cx.global::<SettingsStore>()
        .merged_settings()
        .pull_request_panel
        .as_ref()
}

impl Panel for PullRequestPanel {
    fn persistent_name() -> &'static str {
        "PullRequestPanel"
    }

    fn panel_key() -> &'static str {
        "PullRequestPanel"
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        settings(cx)
            .and_then(|panel| panel.dock)
            .map(Into::into)
            .unwrap_or(DockPosition::Right)
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
            content.pull_request_panel.get_or_insert_default().dock = Some(position.into());
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        settings(cx)
            .and_then(|panel| panel.default_width)
            .map(IntoGpui::into_gpui)
            .unwrap_or(px(360.))
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        settings(cx)
            .and_then(|panel| panel.button)
            .unwrap_or(true)
            .then_some(IconName::PullRequest)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Pull Requests")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn hide_button_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|content| {
            content.pull_request_panel.get_or_insert_default().button = Some(false);
        }))
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.visibility.clear();
        if active {
            // A dock can select its active panel while still closed during restoration.
            cx.defer_in(window, Self::sync_visibility);
        } else if let Some(loader) = &self.loader {
            loader.update(cx, |loader, cx| loader.set_visible(false, cx));
        }
    }
}

impl PullRequestPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update(&mut cx, Self::new)
    }

    fn new(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<Self> {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<Self>(window, cx);
        });
        let workspace = cx.weak_entity();
        cx.new(|cx| Self {
            workspace,
            focus_handle: cx.focus_handle(),
            visibility: Vec::new(),
            loader: None,
        })
    }

    fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            self.set_active(false, window, cx);
            return;
        };
        let root = workspace.read(cx);
        let Some(dock) = root.all_docks().into_iter().find(|dock| {
            dock.read(cx)
                .visible_panel()
                .is_some_and(|panel| panel.panel_id() == cx.entity_id())
        }) else {
            self.set_active(false, window, cx);
            return;
        };
        let multi_workspace = root.multi_workspace().and_then(WeakEntity::upgrade);
        let visible = window.is_visible()
            && root.zoomed_item().is_none()
            && multi_workspace
                .as_ref()
                .is_none_or(|multi| multi.read(cx).workspace() == &workspace);
        if self.visibility.is_empty() {
            // Dock::remove_panel clears the active index before closing the dock.
            let dock = dock.clone();
            self.visibility
                .push(cx.observe_in(&dock, window, |this, dock, window, cx| {
                    if dock
                        .read(cx)
                        .visible_panel()
                        .is_none_or(|panel| panel.panel_id() != cx.entity_id())
                    {
                        this.sync_visibility(window, cx);
                    }
                }));
            self.visibility
                .push(cx.observe_window_visibility(window, |this, _, window, cx| {
                    this.sync_visibility(window, cx)
                }));
            self.visibility.push(cx.subscribe_in(
                &workspace,
                window,
                |this, _, event, window, cx| {
                    if matches!(event, workspace::Event::ZoomChanged) {
                        this.sync_visibility(window, cx);
                    }
                },
            ));
            if let Some(multi_workspace) = multi_workspace {
                self.visibility.push(cx.subscribe_in(
                    &multi_workspace,
                    window,
                    |this, _, event, window, cx| {
                        if matches!(event, MultiWorkspaceEvent::ActiveWorkspaceChanged { .. }) {
                            this.sync_visibility(window, cx);
                        }
                    },
                ));
            }
        }
        if visible && self.loader.is_none() {
            let store = workspace.read(cx).project().read(cx).git_store().clone();
            let loader = cx.new(|_| Loader::new(store));
            cx.observe(&loader, |_, _, cx| cx.notify()).detach();
            self.loader = Some(loader);
        }
        if let Some(loader) = &self.loader {
            loader.update(cx, |loader, cx| loader.set_visible(visible, cx));
        }
    }

    fn connect(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(loader) = self.loader.clone() else {
            return;
        };
        let Some(target) = &loader.read(cx).target else {
            return;
        };
        let origin = target.origin.clone();
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                ConnectModal::new(loader, origin, window, cx)
            });
        });
    }

    fn render_contents(&self, loader: &Entity<Loader>, cx: &Context<Self>) -> AnyElement {
        let (message, action): (SharedString, _) = match &loader.read(cx).state {
            State::NoRepository => ("Open a Git repository to see pull requests.".into(), None),
            State::Unsupported => (
                "This repository needs a GitHub or GitHub Enterprise remote.".into(),
                None,
            ),
            State::Loading => ("Loading pull requests…".into(), None),
            State::Disconnected => (
                "Connect to GitHub to see open pull requests.".into(),
                Some("Connect"),
            ),
            State::Authentication => (
                "Authentication failed. Check your personal access token.".into(),
                Some("Reconnect"),
            ),
            State::NotFound => (
                "Repository not found. Check the remote URL and your token’s access.".into(),
                Some("Reconnect"),
            ),
            State::RateLimited => (
                "GitHub’s rate limit was reached. Pull requests will refresh automatically.".into(),
                None,
            ),
            State::Failed(error) => (error.clone(), None),
            State::Ready(rows) if rows.is_empty() => ("No open pull requests.".into(), None),
            State::Ready(rows) => {
                let loader = loader.clone();
                return uniform_list("pull-requests", rows.len(), move |range, _, cx| {
                    let State::Ready(rows) = &loader.read(cx).state else {
                        return Vec::new();
                    };
                    rows.get(range)
                        .unwrap_or_default()
                        .iter()
                        .map(render_row)
                        .collect()
                })
                .size_full()
                .into_any_element();
            }
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_2()
            .child(Label::new(message).text_center().color(Color::Muted))
            .when_some(action, |this, text| {
                this.child(
                    Button::new("connect-github", text)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                )
            })
            .into_any_element()
    }
}

fn render_row(row: &Row) -> Div {
    v_flex()
        .w_full()
        .px_3()
        .py_1p5()
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .child(Label::new(row.title.clone()).truncate().flex_1())
                .when(row.draft, |this| {
                    this.child(
                        Label::new("Draft")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                }),
        )
        .child(
            Label::new(row.metadata.clone())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(),
        )
}

impl Render for PullRequestPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .key_context("PullRequestPanel")
            .child(
                h_flex()
                    .w_full()
                    .h_9()
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new("Pull Requests"))
                    .when_some(self.loader.as_ref(), |this, loader| {
                        let state = loader.read(cx);
                        this.when_some(state.target.as_ref(), |this, target| {
                            this.child(
                                Label::new(target.label.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate()
                                    .flex_1(),
                            )
                            .child(
                                IconButton::new("refresh-pull-requests", IconName::RotateCw)
                                    .disabled(state.busy())
                                    .tooltip(Tooltip::text("Refresh Pull Requests"))
                                    .on_click({
                                        let loader = loader.clone();
                                        move |_, _, cx| {
                                            loader
                                                .update(cx, |loader, cx| loader.refresh(None, cx));
                                        }
                                    }),
                            )
                        })
                    }),
            )
            .when_some(self.loader.as_ref(), |this, loader| {
                this.child(self.render_contents(loader, cx))
            })
    }
}
