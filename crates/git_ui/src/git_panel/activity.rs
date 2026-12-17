use super::*;
use project::git_store::JobInfo;
use settings::{GitActivityPanelSettingsContent, IntoGpui};
use workspace::MultiWorkspaceEvent;

actions!(
    git_panel,
    [
        /// Toggles focus on the Git Activity panel.
        ToggleActivityFocus,
    ]
);

pub(super) fn sort_jobs(jobs: &mut [(SharedString, JobInfo)]) {
    jobs.sort_by(|(name_a, job_a), (name_b, job_b)| {
        job_a
            .start
            .cmp(&job_b.start)
            .then_with(|| name_a.cmp(name_b))
            .then_with(|| job_a.message.cmp(&job_b.message))
    });
}

pub(super) struct GitActivityPanel {
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    zoomed: bool,
    store: Entity<GitStore>,
    visibility: Vec<Subscription>,
    observations: Vec<Subscription>,
    jobs: Vec<(SharedString, JobInfo)>,
    timer: Option<Task<()>>,
}

pub(super) fn register(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if workspace.panel::<GitActivityPanel>(cx).is_some() {
        return;
    }
    workspace.register_action(|workspace, _: &ToggleActivityFocus, window, cx| {
        workspace.toggle_panel_focus::<GitActivityPanel>(window, cx);
    });
    let panel = cx.new(|cx| GitActivityPanel {
        workspace: workspace.weak_handle(),
        focus: cx.focus_handle(),
        zoomed: false,
        store: workspace.project().read(cx).git_store().clone(),
        visibility: Vec::new(),
        observations: Vec::new(),
        jobs: Vec::new(),
        timer: None,
    });
    workspace.add_panel(panel, window, cx);
}

fn settings(cx: &App) -> Option<&GitActivityPanelSettingsContent> {
    cx.global::<SettingsStore>()
        .merged_settings()
        .git_activity_panel
        .as_ref()
}

impl Focusable for GitActivityPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for GitActivityPanel {}

impl Panel for GitActivityPanel {
    fn persistent_name() -> &'static str {
        "GitActivityPanel"
    }

    fn panel_key() -> &'static str {
        Self::persistent_name()
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        settings(cx)
            .and_then(|panel| panel.dock)
            .map(Into::into)
            .unwrap_or(DockPosition::Bottom)
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
            content.git_activity_panel.get_or_insert_default().dock = Some(position.into());
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        settings(cx)
            .and_then(|panel| panel.default_size)
            .map(IntoGpui::into_gpui)
            .unwrap_or(px(240.))
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::ArrowCircle)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Git Activity")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleActivityFocus)
    }

    fn activation_priority(&self) -> u32 {
        9
    }

    fn is_zoomed(&self, _: &Window, _: &App) -> bool {
        self.zoomed
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, _: &mut Context<Self>) {
        self.zoomed = zoomed;
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.visibility.clear();
        self.stop();
        if active {
            // Restoration can select a panel in a closed dock.
            cx.defer_in(window, Self::sync_visibility);
        }
    }
}

impl GitActivityPanel {
    fn stop(&mut self) {
        self.observations.clear();
        self.jobs.clear();
        self.timer = None;
    }

    fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return self.stop();
        };
        let root = workspace.read(cx);
        let Some(dock) = root
            .all_docks()
            .into_iter()
            .find(|dock| {
                dock.read(cx)
                    .visible_panel()
                    .is_some_and(|panel| panel.panel_id() == cx.entity_id())
            })
            .cloned()
        else {
            self.visibility.clear();
            return self.stop();
        };
        let multi = root.multi_workspace().and_then(WeakEntity::upgrade);
        let visible = window.is_visible()
            && root
                .zoomed_item()
                .and_then(gpui::AnyWeakView::upgrade)
                .is_none_or(|item| item.entity_id() == cx.entity_id())
            && multi
                .as_ref()
                .is_none_or(|multi| multi.read(cx).workspace() == &workspace);
        if self.visibility.is_empty() {
            self.visibility.push(
                cx.observe_window_visibility(window, |panel, _, window, cx| {
                    panel.sync_visibility(window, cx);
                }),
            );
            self.visibility
                .push(cx.observe_in(&dock, window, |panel, dock, window, cx| {
                    if dock
                        .read(cx)
                        .visible_panel()
                        .is_none_or(|item| item.panel_id() != cx.entity_id())
                    {
                        panel.sync_visibility(window, cx);
                    }
                }));
            self.visibility.push(cx.subscribe_in(
                &workspace,
                window,
                |panel, _, event, window, cx| {
                    if matches!(event, workspace::Event::ZoomChanged) {
                        panel.sync_visibility(window, cx);
                    }
                },
            ));
            if let Some(multi) = multi {
                self.visibility.push(cx.subscribe_in(
                    &multi,
                    window,
                    |panel, _, event, window, cx| {
                        if matches!(event, MultiWorkspaceEvent::ActiveWorkspaceChanged { .. }) {
                            panel.sync_visibility(window, cx);
                        }
                    },
                ));
            }
        }
        if !visible {
            self.stop();
        } else if self.observations.is_empty() {
            self.watch_repositories(cx);
        }
    }

    fn watch_repositories(&mut self, cx: &mut Context<Self>) {
        self.observations.clear();
        self.observations
            .push(cx.subscribe(&self.store, |panel, _, event, cx| {
                if matches!(
                    event,
                    GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_)
                ) {
                    panel.watch_repositories(cx);
                }
            }));
        // Job start and completion notify the repository without emitting JobsUpdated.
        for repository in self
            .store
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect_vec()
        {
            self.observations
                .push(cx.observe(&repository, |panel, _, cx| panel.refresh(cx)));
        }
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let mut jobs = Vec::new();
        for repository in self.store.read(cx).repositories().values() {
            let repository = repository.read(cx);
            jobs.extend(
                repository
                    .active_jobs()
                    .map(|job| (repository.display_name(), job.clone())),
            );
        }
        sort_jobs(&mut jobs);
        if self.jobs == jobs {
            return;
        }
        self.jobs = jobs;
        if self.jobs.is_empty() {
            self.timer = None;
        } else if self.timer.is_none() {
            self.timer = Some(cx.spawn(async move |panel, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if panel.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }
}

impl Render for GitActivityPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context("GitActivityPanel")
            .track_focus(&self.focus)
            .child(div().p_2().child(Label::new("Git Activity")))
            .map(|root| {
                if self.jobs.is_empty() {
                    return root.child(
                        div()
                            .p_2()
                            .debug_selector(|| "git-activity-empty".into())
                            .child(Label::new("No Git operations running").color(Color::Muted)),
                    );
                }
                root.child(
                    uniform_list(
                        "git-activity",
                        self.jobs.len(),
                        cx.processor(|panel, range: Range<usize>, _, cx| {
                            let now = cx.background_executor().now();
                            range
                                .filter_map(|index| panel.jobs.get(index))
                                .map(|(name, job)| {
                                    let elapsed =
                                        now.saturating_duration_since(job.start).as_secs();
                                    h_flex()
                                        .h_8()
                                        .px_2()
                                        .gap_2()
                                        .debug_selector(|| {
                                            format!("git-activity-{name}-{}-{elapsed}", job.message)
                                        })
                                        .child(
                                            Label::new(name.clone())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .overflow_hidden()
                                                .child(Label::new(job.message.clone()).truncate()),
                                        )
                                        .child(
                                            Label::new(format!("{elapsed}s")).color(Color::Muted),
                                        )
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .w_full(),
                )
            })
    }
}
