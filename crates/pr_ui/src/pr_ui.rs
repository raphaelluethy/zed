mod connect;
mod loader;
mod rollup;
#[cfg(test)]
mod tests;
mod view;

use fs::Fs;
use git::pull_requests::StateFilter;
use gpui::{
    Action, AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable, Render, Subscription,
    WeakEntity, actions, uniform_list,
};
use project::git_store::{GitStore, GitStoreEvent};
use settings::{IntoGpui, PanelSettingsContent, SettingsStore};
use std::sync::Arc;
use ui::{ContextMenu, IconPosition, PopoverMenu, Tooltip, prelude::*};
use workspace::{
    HideStatusItem, MultiWorkspaceEvent, Panel, Workspace,
    dock::{DockPosition, PanelEvent},
};

use connect::ConnectModal;
use loader::{Accounts, Choice, Loader, Row, State};

actions!(
    pull_request_panel,
    [
        /// Toggles focus on the pull request panel.
        ToggleFocus,
    ]
);

pub struct PullRequestPanel {
    workspace: WeakEntity<Workspace>,
    accounts: Option<Entity<Accounts>>,
    focus_handle: FocusHandle,
    visibility: Vec<Subscription>,
    sections: Vec<Entity<Loader>>,
    repositories: Option<Subscription>,
    limit: Arc<async_lock::Semaphore>,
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
        } else {
            self.hide(cx);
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
            accounts: None,
            focus_handle: cx.focus_handle(),
            visibility: Vec::new(),
            sections: Vec::new(),
            repositories: None,
            limit: Arc::new(async_lock::Semaphore::new(4)),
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
        if !visible {
            self.hide(cx);
        } else if self.repositories.is_none() {
            let store = workspace.read(cx).project().read(cx).git_store().clone();
            self.repositories = Some(cx.subscribe(&store, |this, store, event, cx| {
                if matches!(
                    event,
                    GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_)
                ) {
                    this.sync_sections(&store, cx);
                }
            }));
            self.sync_sections(&store, cx);
        }
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        self.repositories = None;
        for loader in &self.sections {
            loader.update(cx, |loader, cx| loader.set_visible(false, cx));
        }
    }

    fn sync_sections(&mut self, store: &Entity<GitStore>, cx: &mut Context<Self>) {
        let mut repositories = store.read(cx).repositories().clone();
        self.sections.retain(|section| {
            let repo = &section.read(cx).repository;
            if repositories.get(&repo.read(cx).id) == Some(repo) {
                repositories.remove(&repo.read(cx).id);
                return true;
            }
            section.update(cx, |loader, cx| loader.set_visible(false, cx));
            false
        });
        for repository in repositories.into_values() {
            let accounts = self.accounts.get_or_insert_with(|| {
                cx.new(|_| Accounts {
                    workspace: self.workspace.clone(),
                    hosts: Default::default(),
                })
            });
            let loader = cx.new(|_| Loader::new(repository, self.limit.clone(), accounts.clone()));
            cx.observe(&loader, |_, _, cx| cx.notify()).detach();
            self.sections.push(loader);
        }
        self.sections
            .sort_by_key(|loader| loader.read(cx).repository.entity_id());
        for section in &self.sections {
            section.update(cx, |loader, cx| loader.set_visible(true, cx));
        }
        cx.notify();
    }

    fn connect(&self, loader: Entity<Loader>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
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

    fn account_menu(
        &self,
        loader: &Entity<Loader>,
        origin: SharedString,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let accounts = self.accounts.as_ref()?.clone();
        let current = accounts.read(cx).logins(&origin).first()?.clone();
        let panel = cx.weak_entity();
        let loader = loader.clone();
        Some(
            PopoverMenu::new("account-switcher")
                .trigger(
                    Button::new("account", current.clone())
                        .size(ButtonSize::Compact)
                        .disabled(loader.read(cx).busy())
                        .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                )
                .menu(move |window, cx| {
                    Some(ContextMenu::build(window, cx, |mut menu, _, cx| {
                        for login in accounts.read(cx).logins(&origin).iter().cloned() {
                            let loader = loader.clone();
                            let origin = origin.clone();
                            menu = menu.toggleable_entry(
                                login.clone(),
                                login == current,
                                IconPosition::Start,
                                None,
                                move |_, cx| {
                                    loader.update(cx, |loader, cx| {
                                        loader.refresh(
                                            Some((&origin, Choice::Login(login.clone()))),
                                            cx,
                                        )
                                    });
                                },
                            );
                        }
                        let loader = loader.clone();
                        let panel = panel.clone();
                        menu.separator()
                            .entry("Add account…", None, move |window, cx| {
                                if let Some(panel) = panel.upgrade() {
                                    panel.update(cx, |panel, cx| {
                                        panel.connect(loader.clone(), window, cx)
                                    });
                                }
                            })
                    }))
                }),
        )
    }

    fn render_contents(&self, loader: &Entity<Loader>, cx: &Context<Self>) -> AnyElement {
        let (message, action): (SharedString, _) = match &loader.read(cx).state {
            State::Unsupported => (
                "This repository needs a GitHub or GitLab remote.".into(),
                None,
            ),
            State::Loading => ("Loading pull requests…".into(), None),
            State::Disconnected => (
                "Connect an account to see pull requests.".into(),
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
                "Rate limit reached. Pull requests will refresh automatically.".into(),
                None,
            ),
            State::Failed(error) => (error.clone(), None),
            State::Ready(rows) if rows.is_empty() => ("No matching pull requests.".into(), None),
            State::Ready(rows) => {
                let login = loader
                    .read(cx)
                    .session
                    .as_ref()
                    .map(|session| &session.login);
                let own = rows.partition_point(|row| row.summary.author.as_ref() == login);
                let list = |start: usize, len: usize, authored: bool| {
                    let loader = loader.clone();
                    let workspace = self.workspace.clone();
                    uniform_list(("pull-requests", start), len, move |range, _, cx| {
                        let range = start + range.start..start + range.end;
                        loader.update(cx, |loader, cx| loader.load_metadata(range.clone(), cx));
                        let state = loader.read(cx);
                        let (State::Ready(rows), Some(session)) = (&state.state, &state.session)
                        else {
                            return Vec::new();
                        };
                        rows.get(range)
                            .unwrap_or_default()
                            .iter()
                            .map(|row| {
                                let number = row.summary.pull_request.number;
                                let session = session.clone();
                                let workspace = workspace.clone();
                                render_row(row, authored)
                                    .id(number as usize)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                                    .on_click(move |_, window, cx| {
                                        if let Some(workspace) = workspace.upgrade() {
                                            workspace.update(cx, |workspace, cx| {
                                                let languages = workspace
                                                    .project()
                                                    .read(cx)
                                                    .languages()
                                                    .clone();
                                                let view = cx.new(|cx| {
                                                    view::PullRequestView::new(
                                                        session.clone(),
                                                        number,
                                                        languages,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                                workspace.add_item_to_center(
                                                    Box::new(view),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                            })
                            .collect()
                    })
                    .size_full()
                };
                let header = |label: &'static str| {
                    div()
                        .ml_3()
                        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
                };
                return v_flex()
                    .size_full()
                    .when(own > 0, |this| {
                        this.child(header("Your pull requests"))
                            .child(list(0, own, true).when(own < rows.len(), |this| {
                                this.h(rems(own as f32 * 5.))
                                    .max_h(gpui::relative(0.5))
                                    .flex_none()
                            }))
                    })
                    .when(own < rows.len(), |this| {
                        this.when(own > 0, |this| this.child(header("Other pull requests")))
                            .child(list(own, rows.len() - own, false).flex_1().min_h_0())
                    })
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
                let loader = loader.clone();
                this.child(
                    Button::new("connect-github", text)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.connect(loader.clone(), window, cx)
                        })),
                )
            })
            .into_any_element()
    }
}

fn render_row(row: &Row, authored: bool) -> Div {
    v_flex()
        .w_full()
        .px_3()
        .py_1p5()
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .child(Label::new(row.summary.title.clone()).truncate().flex_1())
                .when(row.summary.draft, |this| {
                    this.child(
                        Label::new("Draft")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    Label::new(row.metadata.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                )
                .when_some(row.checks.as_ref(), |this, (text, color)| {
                    this.child(
                        Label::new(text.clone())
                            .size(LabelSize::Small)
                            .color(*color),
                    )
                }),
        )
        .when(authored, |this| {
            let text = match &row.reviewers {
                Some(Ok(reviewers)) => reviewers.clone(),
                Some(Err(_)) => "Reviewers unavailable".into(),
                None => "Loading reviewers…".into(),
            };
            this.child(
                div()
                    .id("reviewers")
                    .tooltip(Tooltip::text(text.clone()))
                    .child(Label::new(text).size(LabelSize::Small).truncate()),
            )
        })
}

struct Resize(gpui::EntityId);

impl Render for Resize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for PullRequestPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("pr-sections")
            .overflow_y_scroll()
            .size_full()
            .track_focus(&self.focus_handle)
            .key_context("PullRequestPanel")
            .when(self.sections.is_empty(), |this| {
                this.child(
                    Label::new("Open a Git repository to see pull requests.").color(Color::Muted),
                )
            })
            .children(self.sections.iter().map(|loader| {
                let state = loader.read(cx);
                let id = loader.entity_id();
                v_flex()
                    .id(("repository", id))
                    .w_full()
                    .flex_none()
                    .when(self.sections.len() == 1, |this| this.h_full())
                    .when(self.sections.len() > 1, |this| {
                        this.h(state.height.unwrap_or(px(280.)))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .h_9()
                            .px_2()
                            .gap_2()
                            .flex_none()
                            .border_b_1()
                            .border_color(cx.theme().colors().border_variant)
                            .when(state.target.is_none(), |this| {
                                this.child(Label::new(state.repository.read(cx).display_name()))
                            })
                            .when_some(state.target.as_ref(), |this, target| {
                                this.child(
                                    Label::new(target.label.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate()
                                        .flex_1(),
                                )
                                .children(self.account_menu(loader, target.origin.clone(), cx))
                                .child(
                                    IconButton::new("refresh-pull-requests", IconName::RotateCw)
                                        .disabled(state.busy())
                                        .tooltip(Tooltip::text("Refresh Pull Requests"))
                                        .on_click({
                                            let loader = loader.clone();
                                            move |_, _, cx| {
                                                loader.update(cx, |loader, cx| {
                                                    loader.refresh(None, cx)
                                                });
                                            }
                                        }),
                                )
                            }),
                    )
                    .when(matches!(state.state, State::Ready(_)), |this| {
                        this.child(
                            h_flex().px_2().gap_1().children(
                                [
                                    (StateFilter::Open, "Open"),
                                    (StateFilter::Closed, "Closed"),
                                    (StateFilter::All, "All"),
                                ]
                                .map(|(filter, label)| {
                                    let loader = loader.clone();
                                    Button::new(label, label)
                                        .size(ButtonSize::Compact)
                                        .toggle_state(state.filter == filter)
                                        .disabled(state.busy())
                                        .on_click(move |_, _, cx| {
                                            loader.update(cx, |loader, cx| {
                                                loader.filter = filter;
                                                loader.state = State::Loading;
                                                loader.refresh(None, cx);
                                            })
                                        })
                                }),
                            ),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_contents(loader, cx)),
                    )
                    .when(
                        state.next.is_some() && matches!(state.state, State::Ready(_)),
                        |this| {
                            let loader = loader.clone();
                            this.child(
                                Button::new("more", "Load more")
                                    .disabled(state.busy())
                                    .on_click(move |_, _, cx| loader.update(cx, Loader::load_more)),
                            )
                        },
                    )
                    .when(self.sections.len() > 1, |this| {
                        let loader = loader.clone();
                        this.on_drag_move::<Resize>({
                            let loader = loader.clone();
                            move |event, _, cx| {
                                if event.drag(cx).0 == id {
                                    loader.update(cx, |loader, cx| {
                                        loader.height = Some(
                                            (event.event.position.y - event.bounds.top())
                                                .max(px(160.)),
                                        );
                                        cx.notify();
                                    });
                                }
                            }
                        })
                        .child(
                            div()
                                .id("resize")
                                .flex_none()
                                .h(px(5.))
                                .w_full()
                                .cursor_row_resize()
                                .bg(cx.theme().colors().border_variant)
                                .hover(|style| style.bg(cx.theme().colors().border_focused))
                                .on_drag(Resize(id), move |_, _, _, cx| cx.new(|_| Resize(id)))
                                .on_click(move |event, _, cx| {
                                    if event.click_count() == 2 {
                                        loader.update(cx, |loader, cx| {
                                            loader.height = None;
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                    })
            }))
    }
}
